//! Opt-in mini routing precedes all ordinary store and remote command paths.
use super::*;
use crate::mini_backend::{MiniBackend, UnboundBackend};
use quipu::store::graph_owner::mini_fork::local::{unbound::UnboundMini, MiniQuipu};

/// The mini file as opened: a home-bound fork, or a standalone UNBOUND proposal store.
enum Opened {
    Bound(Box<MiniQuipu>),
    Unbound(Box<UnboundMini>),
}

fn read_descriptor(path: &std::path::Path) -> Result<Json> {
    serde_json::from_slice(
        &std::fs::read(path)
            .map_err(|e| SdError::refused(format!("cannot read mini descriptor: {e}")))?,
    )
    .map_err(|e| SdError::refused(format!("invalid mini descriptor JSON: {e}")))
}

// Quipu's open_recorded can migrate an older store. Reject mismatches before
// that writable open, then recheck against the handle that will run the command.
fn precheck_bound_descriptor(path: &std::path::Path, descriptor: &Json) -> Result<()> {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| SdError::refused(format!("cannot read mini identity: {e}")))?;
    let recorded: String = db
        .query_row(
            "SELECT entry FROM mini_quipu_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|e| SdError::refused(format!("cannot read recorded mini entry: {e}")))?;
    let entry = serde_json::from_str(&recorded)
        .map_err(|e| SdError::refused(format!("invalid recorded mini entry: {e}")))?;
    MiniBackend::check_descriptor(&entry, descriptor)?;
    Ok(())
}

pub(super) fn run(cli: &Cli) -> Outcome {
    let mut identity = json!({"store_id":null,"log_epoch":null,"base_cut":null});
    let live_mode = cli.mini_home.is_some();
    let mut live_meta = Json::Null;
    let mut execute = || {
        let result = (|| {
            let _lock = if cli.command.writes() && !matches!(cli.command, Command::Sync(_)) {
                Some(store::lock_writer(
                    cli.mini.as_deref().expect("mini selected"),
                )?)
            } else {
                None
            };
            let path = cli.mini.as_deref().expect("mini selected");
            let descriptor = cli
                .mini_descriptor
                .as_deref()
                .map(read_descriptor)
                .transpose()?;
            // A standalone mini is selected only by its descriptor, before any
            // open: the bound reader must never touch an UNBOUND file.
            let unbound = descriptor
                .as_ref()
                .is_some_and(|d| d.get("base") == Some(&json!("UNBOUND")));
            let (mini, owner) = if unbound {
                let d = descriptor.as_ref().expect("descriptor");
                let field = |key: &str| {
                    d.get(key).and_then(Json::as_str).ok_or_else(|| {
                        SdError::refused(format!(
                            "unbound mini descriptor needs a string {key}; nothing was written"
                        ))
                    })
                };
                let mini = UnboundMini::open(path, field("owner")?, field("fork_name")?).map_err(
                    |err| match err {
                        quipu::Error::MiniQuipuRefused {
                            reason: quipu::mini_quipu_refusal::Refusal::WrongOwner,
                            message,
                        } => SdError::refused(format!(
                            "cannot verify unbound mini descriptor: {message}; nothing was written"
                        )),
                        other => SdError::from(other),
                    },
                )?;
                let owner = UnboundBackend::check_descriptor(mini.entry(), d)?;
                let entry = mini.entry();
                identity = json!({"store_id":entry.store_id,"log_epoch":entry.log_epoch,"base_cut":"UNBOUND"});
                (Opened::Unbound(Box::new(mini)), Some(owner))
            } else {
                if let Some(d) = &descriptor {
                    precheck_bound_descriptor(path, d)?;
                }
                let mini = MiniQuipu::open_recorded(path)?;
                let owner = descriptor
                    .as_ref()
                    .map(|d| MiniBackend::check_descriptor(mini.entry(), d))
                    .transpose()?;
                let entry = mini.entry();
                identity = json!({"store_id":entry.store_id,"log_epoch":entry.log_epoch,"base_cut":entry.base});
                (Opened::Bound(Box::new(mini)), owner)
            };
            if let Some(owner) = &owner {
                identity["descriptor_owner"] = json!(owner);
                identity["descriptor_owner_verified"] = json!(false);
            }
            match &cli.command {
                Command::Sync(_) if unbound => {
                    return Err(SdError::refused(
                        "unbound mini proposals cannot merge; they are held for a lead decision",
                    ))
                }
                Command::Sync(_) => {
                    return Err(SdError::refused(
                        "mini proposals merge back through `quipu mini merge`",
                    ))
                }
                Command::Create(_)
                | Command::Update(_)
                | Command::Comments { .. }
                | Command::Show(_)
                | Command::List(_)
                | Command::Ready(_)
                | Command::Count(_)
                | Command::Close(_) => (),
                Command::Reopen(_)
                | Command::Defer(_)
                | Command::Undefer(_)
                | Command::Dep { .. }
                    if live_mode => {}
                _ => {
                    return Err(SdError::refused(
                        "this command is unavailable in mini proposal mode",
                    ))
                }
            }
            if cli.command.writes() && cli.at.is_some() {
                return Err(SdError::usage(
                    "--at pins a read; a write always applies to the current state",
                ));
            }
            let inputs = config::Inputs::from_env(None, None, cli.graph.clone())?;
            let mut cfg = config::resolve(&inputs)?;
            let (graph, _) = config::project_graph(&cfg, false)?;
            let graph = graph.ok_or_else(|| {
                SdError::usage("mini mode requires the project's graph or --graph")
            })?;
            cfg.graph = Some(graph.clone());
            result::record_graph(&graph);
            let ctx = Ctx {
                now: now(),
                actor: actor(cli),
                prefix: cfg.prefix.clone(),
                claims: claims(cli)?,
            };
            let mini = match mini {
                Opened::Bound(mini) => *mini,
                Opened::Unbound(mini) => {
                    if live_mode {
                        return Err(SdError::refused(
                            "an unbound mini has no home; live mode is unavailable and nothing was written",
                        ));
                    }
                    let mut backend = UnboundBackend::new(*mini, &graph);
                    result::request_phase(cli.command.writes());
                    return dispatch(cli, &cfg, &ctx, &mut backend);
                }
            };
            if let Some(home) = &cli.mini_home {
                let live = super::mini_live::Live {
                    home: super::mini_live::HomeTarget::Local(home.clone()),
                    mini: cli.mini.as_deref().expect("mini selected"),
                    entry: mini.entry().clone(),
                    owner: owner.expect("--mini-home requires --mini-descriptor"),
                    quipu: cli.mini_quipu.clone().unwrap_or_else(|| "quipu".into()),
                };
                result::request_phase(cli.command.writes());
                let (outcome, meta) = live.run(cli, &cfg, &ctx, &graph, mini)?;
                live_meta = meta;
                return Ok(outcome);
            }
            let mut backend = MiniBackend::new(mini, &graph);
            result::request_phase(cli.command.writes());
            dispatch(cli, &cfg, &ctx, &mut backend)
        })();
        match result {
            Ok(o) => o,
            Err(e) => error_outcome(cli.wants_json(), &e, vec![]),
        }
    };
    let mut o = if cli.result_json {
        result::capture(cli, cli.graph.clone(), execute)
    } else {
        execute()
    };
    if cli.wants_json() || cli.result_json {
        if let Ok(mut value) = serde_json::from_str::<Json>(&o.stdout) {
            if !value.is_object() {
                value = json!({"data": value});
            }
            let object = value.as_object_mut().expect("object");
            if live_mode {
                object.insert("mode".into(), json!("mini-live"));
                object.insert("live".into(), live_meta.clone());
            } else {
                object.insert("mode".into(), json!("mini-proposal"));
            }
            for (key, value) in identity.as_object().expect("identity").iter() {
                object.insert(key.clone(), value.clone());
            }
            o.stdout = format!("{}\n", serde_json::to_string_pretty(&value).expect("JSON"));
        }
    } else if o.code == 0 && live_mode {
        let note = match live_meta.get("applied").and_then(Json::as_str) {
            Some("home") => "\nmini-live: applied at home first, then mirrored into the mini\n",
            None if live_meta == json!("mini-proposal") => {
                "\nmini-live: narrative kept as a local proposal; it merges before close\n"
            }
            _ => "",
        };
        o.stderr.push_str(note);
    } else if o.code == 0 && identity["base_cut"] == json!("UNBOUND") {
        o.stderr.push_str(
            "\nmini-proposal: local proposal in an UNBOUND mini; merge held for a lead decision\n",
        );
    } else if o.code == 0 {
        o.stderr
            .push_str("\nmini-proposal: local proposal only; merge through quipu mini merge\n");
    }
    o
}
