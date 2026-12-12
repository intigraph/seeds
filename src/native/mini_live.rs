//! Live mode wiring: the home store, the merge seam on the `quipu` command
//! line, and the routing of one command. The rules live in
//! [`crate::mini_live`]; this file only opens files and runs processes.
use super::*;
use crate::mini_backend::MiniBackend;
use crate::mini_live::{
    self as live, LiveCloseReq, LiveRouter, LiveStores, MergeBack, MergeReceipt, MergeReply,
};
use quipu::store::graph_owner::mini_fork::{local::MiniQuipu, MiniForkEntry};
use std::path::{Path, PathBuf};

/// Where live mode's home is. Only a local store file is implemented; a
/// remote home would add a variant here with the same compare-and-set rules.
pub(super) enum HomeTarget {
    /// A local home store file, opened in place under the seeds writer lock.
    Local(PathBuf),
}

/// Open the mini's registered home without creating anything: the file must
/// exist, carry the mini's recorded home store id and epoch, and already
/// hold the project graph.
fn open_home(target: &HomeTarget, graph: &str, entry: &MiniForkEntry) -> Result<QuipuBackend> {
    let HomeTarget::Local(path) = target;
    if !path.is_file() {
        return Err(SdError::refused(
            "the --mini-home store does not exist; nothing was written",
        ));
    }
    let store = quipu::Store::open(&path.to_string_lossy())
        .map_err(|e| SdError::failed(format!("cannot open the mini home store: {e}")))?;
    if store.store_id()? != entry.base.store_id || store.log_epoch()? != entry.base.log_epoch {
        return Err(SdError::refused(
            "the --mini-home store is not this mini's registered home (store id or epoch \
             differs); nothing was written",
        ));
    }
    QuipuBackend::existing(store, graph)
}

/// Opens home and the mini on demand; the caller holds both writer locks.
struct Stores<'a> {
    home: &'a HomeTarget,
    mini: &'a Path,
    graph: &'a str,
    entry: MiniForkEntry,
}
impl LiveStores for Stores<'_> {
    fn home(&mut self) -> Result<Box<dyn Backend>> {
        Ok(Box::new(open_home(self.home, self.graph, &self.entry)?))
    }
    fn local(&mut self) -> Result<Box<dyn Backend>> {
        Ok(Box::new(MiniBackend::new(
            MiniQuipu::open_recorded(self.mini)?,
            self.graph,
        )))
    }
}

/// The registered merge path, through `quipu mini status|merge|receipt`
/// (the same commands the disposable acceptance runs).
struct QuipuMiniCli {
    bin: PathBuf,
    owner: String,
    name: String,
    timestamp: String,
}
impl QuipuMiniCli {
    fn call(&self, args: &[&str]) -> Result<(Option<i32>, Option<Json>)> {
        let out = std::process::Command::new(&self.bin)
            .arg("mini")
            .args(args)
            .args(["--owner", &self.owner, "--name", &self.name])
            .output()
            .map_err(|e| SdError::failed(format!("cannot run quipu for the mini merge: {e}")))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let reply = stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .and_then(|l| serde_json::from_str::<Json>(l).ok())
            .filter(Json::is_object);
        Ok((out.status.code(), reply))
    }
    fn receipt_of(value: &Json) -> Option<MergeReceipt> {
        let r = value.get("receipt").filter(|r| r.is_object())?;
        Some(MergeReceipt {
            merge_id: r.get("merge_id")?.as_str()?.into(),
            incoming: r.get("incoming")?.as_str()?.into(),
            held: r.get("held").and_then(Json::as_u64).unwrap_or(0),
        })
    }
    fn error_code(value: &Json) -> String {
        value["error"]["code"]
            .as_str()
            .or_else(|| value["error"].as_str())
            .unwrap_or("unknown")
            .to_string()
    }
}
impl MergeBack for QuipuMiniCli {
    fn head(&mut self) -> Result<String> {
        let (code, reply) = self.call(&["status"])?;
        let head = reply
            .as_ref()
            .filter(|_| code == Some(0))
            .map(|v| &v["mini_head"])
            .and_then(|h| {
                Some(format!(
                    "{}@{}#{}",
                    h["store_id"].as_str()?,
                    h["log_epoch"].as_str()?,
                    h["tx"].as_i64()?
                ))
            });
        head.ok_or_else(|| {
            SdError::refused(format!(
                "quipu mini status did not report the mini head ({}); nothing was merged",
                reply.as_ref().map_or("no reply".into(), Self::error_code)
            ))
        })
    }
    fn merge(&mut self) -> Result<MergeReply> {
        let (code, reply) = self.call(&["merge", "--timestamp", &self.timestamp])?;
        let Some(value) = reply else {
            return Ok(MergeReply::Lost(format!(
                "no JSON reply, exit {}",
                code.map_or("by signal".into(), |c| c.to_string())
            )));
        };
        Ok(match value["outcome"].as_str() {
            Some("OK" | "ALREADY_APPLIED") => match Self::receipt_of(&value) {
                Some(r) => MergeReply::Applied(r),
                None => MergeReply::Lost("reply without a receipt".into()),
            },
            Some("HELD") => MergeReply::Held(value),
            _ => MergeReply::Refused(
                SdError::refused(format!("quipu mini merge: {}", Self::error_code(&value)))
                    .with_details(value),
            ),
        })
    }
    fn receipt(&mut self, incoming: &str) -> Result<Option<MergeReceipt>> {
        let (code, reply) = self.call(&["receipt", "--incoming", incoming])?;
        match (code, reply) {
            (Some(0), Some(v)) => Self::receipt_of(&v).map(Some).ok_or_else(|| {
                SdError::new(
                    ErrorKind::Indeterminate,
                    "quipu mini receipt replied without a receipt",
                )
            }),
            (_, Some(v)) if Self::error_code(&v) == "receipt-unknown" => Ok(None),
            (_, v) => Err(SdError::new(
                ErrorKind::Indeterminate,
                format!(
                    "cannot read the mini merge receipt for {incoming} ({}); nothing was \
                     merged or closed",
                    v.as_ref().map_or("no reply".into(), Self::error_code)
                ),
            )),
        }
    }
}

/// Everything one live command needs.
pub(super) struct Live<'a> {
    pub home: HomeTarget,
    pub mini: &'a Path,
    pub entry: MiniForkEntry,
    pub owner: String,
    pub quipu: PathBuf,
}

impl Live<'_> {
    /// How home writes name this mini: fork name and mini store id.
    fn label(&self) -> String {
        format!("{}@{}", self.entry.name, self.entry.store_id)
    }

    /// Run one command. Reads use the mini; writes route through home.
    pub(super) fn run(
        &self,
        cli: &Cli,
        cfg: &Resolved,
        ctx: &Ctx,
        graph: &str,
        mini: MiniQuipu,
    ) -> Result<(Outcome, Json)> {
        if !cli.command.writes() {
            let mut backend = MiniBackend::new(mini, graph);
            return Ok((dispatch(cli, cfg, ctx, &mut backend)?, json!("mini")));
        }
        let HomeTarget::Local(home_path) = &self.home;
        let _home_lock = store::lock_writer(home_path)?;
        if let Command::Close(a) = &cli.command {
            drop(mini); // the merge process opens the mini file itself
            return self.close(cli, ctx, graph, a);
        }
        let mut home = open_home(&self.home, graph, &self.entry)?;
        let routed = {
            let mut router = LiveRouter::new(&mut home, &self.label());
            dispatch(cli, cfg, ctx, &mut router).map(|o| (o, router.home_writes))
        };
        match routed {
            Err(e) if live::is_narrative_signal(&e) => {
                let mut backend = MiniBackend::new(mini, graph);
                Ok((
                    dispatch(cli, cfg, ctx, &mut backend)?,
                    json!("mini-proposal"),
                ))
            }
            Err(e) => Err(e),
            Ok((outcome, writes)) => {
                let narrative = writes
                    .iter()
                    .flat_map(|w| w.narrative_written.iter().cloned())
                    .collect();
                let mut local = MiniBackend::new(mini, graph);
                let mirror = live::mirror(
                    &mut local,
                    &home,
                    &live::touched_ids(&writes),
                    &narrative,
                    ctx,
                    "seeds:live-mirror",
                )
                .unwrap_or_else(|e| live::MirrorReport {
                    tx: None,
                    skipped: vec![format!("mirror failed: {}", e.message)],
                });
                Ok((
                    outcome,
                    json!({"applied":"home",
                        "home_tx": writes.last().map(|w| w.tx),
                        "mirror_tx": mirror.tx, "mirror_skipped": mirror.skipped}),
                ))
            }
        }
    }

    fn close(
        &self,
        cli: &Cli,
        ctx: &Ctx,
        graph: &str,
        a: &cli::CloseArgs,
    ) -> Result<(Outcome, Json)> {
        let [id] = a.ids.as_slice() else {
            return Err(SdError::usage("live mini close takes exactly one item id"));
        };
        if a.suggest_next {
            return Err(SdError::usage(
                "--suggest-next is unavailable in live mini mode",
            ));
        }
        let mut stores = Stores {
            home: &self.home,
            mini: self.mini,
            graph,
            entry: self.entry.clone(),
        };
        let mut merger = QuipuMiniCli {
            bin: self.quipu.clone(),
            owner: self.owner.clone(),
            name: self.entry.name.clone(),
            timestamp: ctx.now.clone(),
        };
        let report = live::close_live(
            &mut stores,
            &mut merger,
            ctx,
            &LiveCloseReq {
                id: id.clone(),
                reason: a.reason.clone(),
                outcome: a.outcome.clone(),
                force: a.force,
                transition_comment: a.transition_comment.clone(),
                mini_label: self.label(),
            },
        )?;
        let json_out = cli.wants_json();
        let seeds = vec![report.seed.clone()];
        let text = format!(
            "closed {}{} after mini merge {}",
            output::seed_line(&report.seed),
            tx_note(report.home_tx),
            report.receipt.merge_id
        );
        Ok((
            ok(
                json_out,
                output::with_tx(output::seeds_json(&seeds), Some(report.home_tx)),
                text,
                report.warnings,
            ),
            json!({"applied":"home", "home_tx": report.home_tx,
                "merge": {"merge_id": report.receipt.merge_id,
                    "incoming": report.receipt.incoming,
                    "read_back": report.receipt_read_back},
                "mirror_tx": report.mirror.tx, "mirror_skipped": report.mirror.skipped}),
        ))
    }
}
