//! The native `sd` CLI: arguments, configuration, the store file, the clock.
//!
//! Everything in this module may touch the filesystem, the environment and the
//! system clock; nothing outside it may (enforced by `clippy.toml`'s
//! disallowed lists, which this module opts out of). It turns a parsed
//! [`cli::Cli`] into calls on [`crate::engine`] and prints the result.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

mod actor_policy;
mod agent_context;
mod archive_cli;
#[cfg(unix)]
mod ask_native;
pub mod attest;
pub mod cli;
mod command_context;
pub mod config;
mod create_spans;
pub mod credentials;
mod cutover;
mod haul;
mod intake;
mod list_spans;
pub mod prime;
mod project_artifact;
pub mod provenance;
#[cfg(unix)]
pub mod read_stream;
pub mod remote;
mod replica;
mod result;
mod retained_history_cli;
mod show;
mod spend;
pub mod store;
pub mod stream_projection;
#[cfg(test)]
pub(crate) mod test_tcp;
pub mod transfer;
mod waits;

use serde_json::Value as Json;

use crate::backend::{Backend, Ctx, Presence};
use crate::engine::{self, Filter};
use crate::error::{ErrorKind, Result, SdError};
use crate::output;
use crate::pendant;
use crate::quipu_backend::QuipuBackend;
use crate::sync;
use cli::{
    BlockersCommand, Cli, Command, CommentsCommand, ConfigCommand, DepCommand, EpicCommand,
    LabelCommand, MsgCommand,
};
use config::{Location, Resolved};
use serde_json::json;

/// What a run produced: the exit code and the two streams.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    /// Process exit code.
    pub code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// Run a parsed command against the configuration in the environment.
mod mini;
mod mini_live;

pub fn run(cli: &Cli) -> Outcome {
    if cli.owner_read()
        && (!cfg!(unix)
            || cli.mini.is_some()
            || cli.command.writes()
            || !matches!(
                cli.command.name(),
                "list"
                    | "show"
                    | "ready"
                    | "blocked"
                    | "count"
                    | "search"
                    | "stats"
                    | "graph"
                    | "changelog"
                    | "lint"
                    | "orphans"
                    | "stale"
                    | "epic status"
                    | "epic close-eligible"
                    | "dep list"
                    | "comments list"
                    | "label list"
                    | "label list-all"
                    | "spec-state"
            ))
    {
        return error_outcome(
            cli.wants_json(),
            &SdError::usage("owner-qualified --at requires a historical remote board read"),
            vec![],
        );
    }
    if cli.mini.is_some() {
        return mini::run(cli);
    }
    if cli.result_json {
        return result::run(cli);
    }
    run_legacy(cli)
}

fn run_legacy(cli: &Cli) -> Outcome {
    let _command_context = command_context::Scope::new(&cli.command);
    // This must precede even init/merge-driver and the other early exits.
    // A launcher may ask about a mutating command, but admission never runs it.
    #[cfg(unix)]
    if matches!(cli.command, Command::AskSettle(_))
        && (cli.credential_admission || cli.authentication_admission)
    {
        return error_outcome(true, &SdError::refused("native settlement uses only its admitted dedicated credential; generic admission is unsupported"), vec![]);
    }
    #[cfg(unix)]
    if let Command::AskSettle(args) = &cli.command {
        if !args.execute && !args.reconcile {
            return error_outcome(
                cli.wants_json(),
                &SdError::refused(
                    "native Ask settlement is disabled; explicit execute or reconcile required",
                ),
                vec![],
            );
        }
    }
    if cli.credential_admission || cli.authentication_admission {
        let result =
            config::Inputs::from_env(cli.store.clone(), cli.quipu.clone(), cli.graph.clone())
                .and_then(|i| config::resolve(&i))
                .and_then(|cfg| {
                    if cli.authentication_admission {
                        authentication_admission(&cfg)
                    } else {
                        credential_admission(&cfg)
                    }
                });
        return match result {
            Ok(value) => ok(true, value.clone(), value.to_string(), vec![]),
            Err(e) => error_outcome(true, &e, vec![]),
        };
    }
    if let Some(f) = cli.format.as_deref() {
        if !matches!(f, "text" | "json" | "csv") {
            let e = SdError::usage(format!(
                "--format {f:?} is not supported; sd prints text, json (--format json is --json) \
                 or csv (list and search). br's toon format is not implemented"
            ));
            return error_outcome(false, &e, Vec::new());
        }
    }
    if let Err(e) = csv_usage(cli) {
        return error_outcome(false, &e, Vec::new());
    }

    if let Command::Prime(a) = &cli.command {
        return prime::run(cli, a);
    }
    if let Command::MergeDriver(a) = &cli.command {
        // Needs no store and no configuration: git runs it mid-merge.
        return match merge_driver(a) {
            Ok(o) => o,
            Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
        };
    }
    if let Some(pointer) = mapped_pointer(&cli.command) {
        let e = SdError::new(ErrorKind::Elsewhere, pointer);
        return error_outcome(cli.wants_json(), &e, Vec::new());
    }
    if let Command::Completions(a) = &cli.command {
        // Needs no store and no configuration.
        return match completions(a) {
            Ok(o) => o,
            Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
        };
    }
    if let Command::Capabilities { command_path } = &cli.command {
        return match capabilities(command_path.as_deref()) {
            Ok(v) => ok(
                cli.wants_json(),
                v.clone(),
                serde_json::to_string_pretty(&v).unwrap_or_default(),
                vec![],
            ),
            Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
        };
    }
    if let Command::Schema { target } = &cli.command {
        // Needs no store and no configuration. The output is JSON either way.
        let value = if target == "all" {
            Some(crate::schema::all(env!("CARGO_PKG_VERSION")))
        } else {
            crate::schema::target(target)
        };
        return match value {
            Some(v) => ok(
                cli.wants_json(),
                v.clone(),
                serde_json::to_string_pretty(&v).unwrap_or_default(),
                vec![],
            ),
            None => {
                let names: Vec<&str> = crate::schema::TARGETS.iter().map(|(n, _)| *n).collect();
                let e = SdError::usage(format!(
                    "unknown schema {target:?}; one of all, {}",
                    names.join(", ")
                ));
                error_outcome(cli.wants_json(), &e, Vec::new())
            }
        };
    }
    if let Command::Version(a) = &cli.command {
        // Needs no store and no configuration.
        if a.check {
            return match version_check(cli.wants_json()) {
                Ok(o) => o,
                Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
            };
        }
        return version(cli.wants_json(), a.short);
    }
    if let Command::Info(a) = &cli.command {
        // "Show and exit": about this build, not the ledger, so no store.
        if a.whats_new {
            return whats_new(cli.wants_json());
        }
        if a.thanks {
            return thanks(cli.wants_json());
        }
    }
    if matches!(cli.command, Command::MigrateProject) {
        return match project_artifact::migrate(cli) {
            Ok(o) => o,
            Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
        };
    }
    if let Command::Init(a) = &cli.command {
        return match init(cli, a) {
            Ok(o) => o,
            Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
        };
    }
    let result = config::Inputs::from_env(cli.store.clone(), cli.quipu.clone(), cli.graph.clone())
        .and_then(|i| config::resolve(&i).map(|cfg| (i, cfg)))
        .and_then(|(inputs, cfg)| match &cli.command {
            Command::Config { command } => config_outcome(cli.wants_json(), &inputs, &cfg, command),
            Command::Key { command } => key_outcome(cli.wants_json(), &inputs, &cfg, command),
            // Reads only the configuration: never creates a project id or a store.
            Command::Where => Ok(where_outcome(cli.wants_json(), &cfg)),
            Command::Identity => identity_outcome(cli.wants_json(), &cfg),
            _ => run_with(cli, &cfg),
        });
    match result {
        Ok(o) => o,
        Err(e) => error_outcome(cli.wants_json(), &e, Vec::new()),
    }
}

/// `sd version`: br's keys. seeds does not embed its commit, branch or
/// compiler, so those are null rather than guessed.
fn version(json: bool, short: bool) -> Outcome {
    let v = env!("CARGO_PKG_VERSION");
    let mut features = vec!["native"];
    if cfg!(feature = "shacl") {
        features.push("shacl");
    }
    let value = serde_json::json!({
        "tool": "seeds",
        "version": v,
        "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        "commit": null, "branch": null, "rust_version": null,
        "target": format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
        "features": features,
    });
    let text = if short {
        v.to_string()
    } else {
        format!("sd {v} (seeds)")
    };
    ok(json, value, text, vec![])
}

/// Where `sd version --check` learns the latest release (GitHub's API for
/// the repository's latest release; seeds is not on crates.io).
const RELEASES_URL: &str = "https://api.github.com/repos/scbrown/seeds/releases/latest";

/// `major.minor.patch` as numbers, from `1.2.3`, `v1.2.3` or a release tag
/// such as `seeds-ai-v1.2.3`. `None` for anything else (a pre-release too):
/// an answer that cannot be compared is not "up to date".
fn release_version(s: &str) -> Option<(u64, u64, u64)> {
    let v = s.rsplit_once('v').map_or(s, |(_, v)| v);
    let mut parts = v.trim().split('.').map(|p| p.parse::<u64>().ok());
    let out = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(out)
}

/// `sd version --check`.
fn version_check(json: bool) -> Result<Outcome> {
    let current = env!("CARGO_PKG_VERSION");
    let url = std::env::var("SEEDS_RELEASES_URL").unwrap_or_else(|_| RELEASES_URL.into());
    let cannot = |why: String| {
        SdError::new(
            crate::error::ErrorKind::Unreachable,
            format!("cannot tell whether sd {current} is current: {why}"),
        )
    };
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(10))
        .build();
    let text = agent
        .get(&url)
        .set("User-Agent", concat!("sd/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| cannot(e.to_string()))?
        .into_string()
        .map_err(|e| cannot(format!("reading {url}: {e}")))?;
    let body: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| cannot(format!("{url} answered something other than JSON: {e}")))?;
    let tag = body["tag_name"]
        .as_str()
        .ok_or_else(|| cannot(format!("{url} named no tag_name")))?;
    let latest = release_version(tag)
        .ok_or_else(|| cannot(format!("the latest release tag {tag:?} is not a version")))?;
    let mine = release_version(current).ok_or_else(|| {
        cannot(format!(
            "this build's version {current:?} is not comparable"
        ))
    })?;
    let latest_s = format!("{}.{}.{}", latest.0, latest.1, latest.2);
    let available = latest > mine;
    let value = serde_json::json!({
        "current_version": current,
        "latest_version": latest_s,
        "update_available": available,
        "source": url,
    });
    let text = if available {
        format!("sd {current}: {latest_s} is available")
    } else {
        format!("sd {current} is up to date (latest release {latest_s})")
    };
    let mut o = ok(json, value, text, vec![]);
    if available {
        o.code = 1;
    }
    Ok(o)
}

fn location_parts(cfg: &Resolved) -> (Option<String>, Option<String>, &'static str) {
    match &cfg.location {
        Location::Store(p) => (Some(p.display().to_string()), None, "local"),
        Location::Url(u) => (None, Some(u.clone()), "remote"),
    }
}

/// `sd where`: where the ledger lives, from the configuration alone.
fn where_outcome(json: bool, cfg: &Resolved) -> Outcome {
    let (store, url, mode) = location_parts(cfg);
    let dir = cfg
        .project_id_file
        .parent()
        .map(|p| p.display().to_string());
    let pendant = cfg.pendant.as_ref().map(|p| p.display().to_string());
    let value = serde_json::json!({
        "path": dir, "prefix": cfg.prefix, "database_path": store, "jsonl_path": null,
        "quipu_url": url, "mode": mode, "graph": cfg.graph, "pendant_path": pendant,
        "location_source": cfg.location_source,
    });
    let mut lines = vec![match (&store, &url) {
        (Some(s), _) => format!("local store {s}"),
        (_, Some(u)) => format!("quipu server {u}"),
        _ => unreachable!("a location is a store or a url"),
    }];
    lines.push(format!("  from {}", cfg.location_source));
    lines.push(format!("  prefix {}", cfg.prefix));
    if let Some(g) = &cfg.graph {
        lines.push(format!("  graph {g}"));
    }
    if let Some(p) = &pendant {
        lines.push(format!("  pendant {p}"));
    }
    ok(json, value, lines.join("\n"), vec![])
}

/// The resolved configuration as flat `section.key` pairs. A token is shown as
/// set or unset, never its value.
fn config_pairs(cfg: &Resolved) -> Vec<(&'static str, Json)> {
    let (store, url, _) = location_parts(cfg);
    let path = |p: &Option<std::path::PathBuf>| {
        p.as_ref()
            .map_or(Json::Null, |p| Json::String(p.display().to_string()))
    };
    let mut pairs = vec![
        (
            "comments.warn_count",
            serde_json::json!(cfg.comment_warn_count),
        ),
        (
            "comments.warn_chars",
            serde_json::json!(cfg.comment_warn_chars),
        ),
        ("quipu.store", serde_json::json!(store)),
        ("quipu.read_stream_config", path(&cfg.read_stream_config)),
        ("quipu.url", serde_json::json!(url)),
        (
            "quipu.location_source",
            serde_json::json!(cfg.location_source),
        ),
        (
            "quipu.token",
            serde_json::json!(if cfg.selected_credential.is_some() {
                "(set: selected descriptor)"
            } else {
                match (&cfg.token, &cfg.token_file) {
                    (Some(_), _) => "(set: SEEDS_QUIPU_TOKEN)",
                    (None, Some(_)) => "(set: token_file)",
                    (None, None) => "(unset)",
                }
            }),
        ),
        ("quipu.token_file", path(&cfg.token_file)),
        (
            "quipu.read_token",
            if cfg.read_token_file.is_some() {
                "(set: read_token_file)".into()
            } else {
                "(unset)".into()
            },
        ),
        ("quipu.trusted_hosts", serde_json::json!(cfg.trusted_hosts)),
        (
            "quipu.allow_plain_http_hosts",
            serde_json::json!(cfg.allow_plain_http_hosts),
        ),
        (
            "quipu.actor_principal_mode",
            serde_json::json!(cfg.actor_principal_mode),
        ),
        ("project.prefix", serde_json::json!(cfg.prefix)),
        ("project.graph", serde_json::json!(cfg.graph)),
        (
            "project.id_file",
            serde_json::json!(cfg.project_id_file.display().to_string()),
        ),
        ("pendant.dir", path(&cfg.pendant)),
        ("sync.remote", serde_json::json!(cfg.sync_remote)),
    ];
    // Listed only when on, so an unconfigured project's output is unchanged.
    if let Some(spend) = &cfg.spend {
        pairs.extend([
            ("spend.query", serde_json::json!(spend.query)),
            ("spend.item_param", serde_json::json!(spend.item_param)),
            ("spend.timeout_ms", serde_json::json!(spend.timeout_ms)),
        ]);
    }
    pairs
}

/// `sd config`: read-only over the resolved layers. Writing is not built: a
/// prefix or graph change would re-point the project at another ledger (see
/// `sd init`), so the file is edited deliberately, by hand.
fn config_outcome(
    json: bool,
    inputs: &config::Inputs,
    cfg: &Resolved,
    command: &ConfigCommand,
) -> Result<Outcome> {
    let text_of = |v: &Json| match v {
        Json::String(s) => s.clone(),
        Json::Null => "(none)".into(),
        other => other.to_string(),
    };
    match command {
        ConfigCommand::List { project, user } if *project || *user => {
            let (p, u) = config::config_paths(inputs);
            let path = if *project { p } else { u };
            let which = if *project { "project" } else { "user" };
            let Some(path) = path else {
                return Err(SdError::usage(format!(
                    "there is no {which} config location here"
                )));
            };
            let pairs = match std::fs::read_to_string(&path) {
                Ok(text) => file_pairs(&text, &path.display().to_string())?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => {
                    return Err(SdError::usage(format!(
                        "cannot read {}: {e}",
                        path.display()
                    )))
                }
            };
            let value = Json::Object(pairs.iter().cloned().collect());
            let text = if pairs.is_empty() {
                format!("{} sets nothing", path.display())
            } else {
                pairs
                    .iter()
                    .map(|(k, v)| format!("{k} = {}", text_of(v)))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(ok(json, value, text, vec![]))
        }
        ConfigCommand::List { .. } => {
            let pairs = config_pairs(cfg);
            let value = Json::Object(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
            );
            let text = pairs
                .iter()
                .map(|(k, v)| format!("{k} = {}", text_of(v)))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(ok(json, value, text, vec![]))
        }
        ConfigCommand::Get { key } => {
            let pairs = config_pairs(cfg);
            let Some((_, v)) = pairs.iter().find(|(k, _)| k == key) else {
                return Err(SdError::usage(format!(
                    "unknown key {key:?}; sd config list shows every key"
                )));
            };
            Ok(ok(
                json,
                serde_json::json!({"key": key, "value": v}),
                text_of(v),
                vec![],
            ))
        }
        ConfigCommand::Path => {
            let (project, user) = config::config_paths(inputs);
            let row = |p: &Option<std::path::PathBuf>| {
                serde_json::json!({"path": p.as_ref().map(|p| p.display().to_string()),
                                   "exists": p.as_ref().is_some_and(|p| p.exists())})
            };
            let value = serde_json::json!({"project": row(&project), "user": row(&user)});
            let line = |name: &str, p: &Option<std::path::PathBuf>| match p {
                Some(p) => format!(
                    "{name} config: {} ({})",
                    p.display(),
                    if p.exists() { "exists" } else { "absent" }
                ),
                None => format!("{name} config: (none: not inside a project)"),
            };
            Ok(ok(
                json,
                value,
                format!("{}\n{}", line("Project", &project), line("User", &user)),
                vec![],
            ))
        }
        ConfigCommand::Set { .. } | ConfigCommand::Delete { .. } | ConfigCommand::Edit => {
            let (project, _) = config::config_paths(inputs);
            Err(SdError::new(
                ErrorKind::NotBuilt,
                format!(
                    "sd config does not write yet: edit {} by hand. A prefix or graph change \
                     moves the project to another ledger, which is why this is not a one-liner",
                    project.map_or_else(
                        || ".seeds/config.toml".to_string(),
                        |p| p.display().to_string()
                    )
                ),
            ))
        }
    }
}

/// `store.opens` for a ledger that answered an existence check instead of
/// being read whole. A graph without seeds is a warning, like a project id
/// that is not there yet: the first write creates it, or it is the wrong one.
fn presence_check(found: Presence, cfg: &Resolved) -> (&'static str, String) {
    let label = ledger_label(cfg);
    match found {
        Presence::Seeds => (
            "ok",
            format!("{label} answers and holds seeds (not counted; `sd info` counts them)"),
        ),
        Presence::Empty => (
            "ok",
            format!("{label} answers; the graph is empty (0 seeds)"),
        ),
        Presence::NoSeeds => (
            "warn",
            format!(
                "{label} answers, but the graph holds other facts and no seeds: check that it \
                 is this project's graph"
            ),
        ),
        Presence::Missing => (
            "warn",
            format!(
                "{label} answers, but the server does not list the graph: nothing was written \
                 to it yet (the first write creates it), it is the wrong graph, or this client \
                 may not read it"
            ),
        ),
        Presence::Unlisted => (
            "warn",
            format!(
                "{label} answers and shows no facts, and the server's graph list could not be \
                 read: UNKNOWN whether the graph exists"
            ),
        ),
    }
}

/// `sd doctor`: read-only checks. Every check is reported; the exit code is 1
/// when any check is an error (so a script or CI can gate on it), 0 otherwise.
fn doctor(json: bool, cfg: &Resolved, b: &mut dyn Backend, a: &cli::DoctorArgs) -> Result<Outcome> {
    let mut checks: Vec<(String, &'static str, String)> = Vec::new();
    // What to run for a check that is not ok, by check name (--robot-triage).
    let mut hints: std::collections::BTreeMap<&'static str, String> =
        std::collections::BTreeMap::new();
    let mut add = |name: &str, status: &'static str, msg: String| {
        checks.push((name.to_string(), status, msg));
    };
    add(
        "config.resolves",
        "ok",
        format!("from {}", cfg.location_source),
    );
    match std::fs::read_to_string(&cfg.project_id_file) {
        Ok(id)
            if (cfg
                .project_id_file
                .file_name()
                .is_some_and(|n| n == "project")
                && quipu::project_graph::validate_project_id(id.trim()).is_ok())
                || (!id.trim().is_empty()
                    && id.trim().chars().all(|c| c.is_ascii_alphanumeric())) =>
        {
            add("project.id", "ok", id.trim().to_string())
        }
        Ok(_) => add(
            "project.id",
            "error",
            format!(
                "{} does not hold a project id",
                cfg.project_id_file.display()
            ),
        ),
        Err(_) => add(
            "project.id",
            "warn",
            format!(
                "no {} yet (created by the first write)",
                cfg.project_id_file.display()
            ),
        ),
    }
    if let Location::Store(p) = &cfg.location {
        let gi = p.parent().map(|d| d.join(".gitignore"));
        match gi {
            Some(g) if g.exists() || !p.exists() => {
                add(".gitignore", "ok", g.display().to_string())
            }
            Some(g) => add(
                ".gitignore",
                "warn",
                format!(
                    "{} is missing: the local store could be committed",
                    g.display()
                ),
            ),
            None => {}
        }
    }
    // Why the checks that need every seed did not run, when they did not.
    let not_opened = || {
        (
            "skipped",
            "UNKNOWN: not checked, because store.opens failed".to_string(),
        )
    };
    let presence = b.presence();
    // Read every seed of a local store. A remote one is shared: reading a
    // whole board there can outrun the server's query budget and holds it up
    // for everyone else, so that takes an explicit --full.
    let mut whole = match &presence {
        Ok(None) => match b.snapshot(None) {
            Ok(s) => {
                add(
                    "store.opens",
                    "ok",
                    format!(
                        "{} seeds, {} comments at tx {}",
                        s.seeds.len(),
                        s.comments.len(),
                        s.tx
                    ),
                );
                Ok(s)
            }
            Err(e) => {
                add("store.opens", "error", e.message.clone());
                Err(not_opened())
            }
        },
        Ok(Some(found)) => {
            let (status, msg) = presence_check(*found, cfg);
            add("store.opens", status, msg);
            Err((
                "skipped",
                "not checked: it needs every seed of the remote ledger; `sd doctor --full` \
                 reads them all"
                    .to_string(),
            ))
        }
        Err(e) => {
            add("store.opens", "error", e.message.clone());
            Err(not_opened())
        }
    };
    let label = ledger_label(cfg);
    match &presence {
        // The server just failed a cheaper read: do not send it another.
        Err(_) => {
            let (status, msg) = not_opened();
            add("store.vocabulary", status, msg);
        }
        Ok(Some(_)) if !a.full => match b.legacy_present() {
            Ok(false) => add(
                "store.vocabulary",
                "ok",
                "no seeds:revision fact, which every item in seeds' old vocabulary has".into(),
            ),
            Ok(true) => add(
                "store.vocabulary",
                "error",
                old_vocabulary(&label, "old-vocabulary data").message,
            ),
            Err(e) => add("store.vocabulary", "error", e.message.clone()),
        },
        // The exact COUNT (slower than the existence check every other
        // command runs), so the report says how much there is. --quick runs
        // it too on a local store: an old-vocabulary ledger reads as empty,
        // which every other check would report as healthy.
        Ok(_) => match b.legacy_items() {
            Ok(0) => add(
                "store.vocabulary",
                "ok",
                "no items in seeds' old vocabulary".into(),
            ),
            Ok(n) => add(
                "store.vocabulary",
                "error",
                old_vocabulary(&label, &format!("{n} item(s)")).message,
            ),
            Err(e) => add("store.vocabulary", "error", e.message.clone()),
        },
    }
    if a.full && matches!(presence, Ok(Some(_))) {
        // Asked for by name, so failing to read it is an error, not a skip.
        whole = b.snapshot(None).map_err(|e| {
            (
                "error",
                format!("the whole ledger could not be read: {}", e.message),
            )
        });
    }
    hints.insert(
        "store.vocabulary",
        "sd cutover export (old sd), then sd cutover import (this sd) into a new store".into(),
    );
    // The same validation `sd import` applies to a pendant: shapes,
    // single-valued fields, dangling blocks edges. The one expensive check on
    // a local store (it exports the whole ledger), so --quick skips it.
    if a.quick {
        add("ledger.valid", "skipped", "skipped by --quick".into());
    } else if let Err((status, why)) = &whole {
        add("ledger.valid", status, why.clone());
    }
    if let Err((status, why)) = &whole {
        add("deps.targets_exist", status, why.clone());
        add("deps.no_cycles", status, why.clone());
    }
    if let Ok(snap) = &whole {
        if !a.quick {
            match pendant_of_snapshot(snap).and_then(|p| {
                let nt = p.export_nt().unwrap_or_default().to_string();
                Ok(crate::validate::validate_ledger(
                    &nt,
                    &pendant::parse_ntriples(&nt)?,
                ))
            }) {
                Ok(problems) if problems.is_empty() => {
                    add("ledger.valid", "ok", "shapes and fields conform".into())
                }
                Ok(problems) => add("ledger.valid", "error", problems.join("; ")),
                Err(e) => add("ledger.valid", "error", e.message.clone()),
            }
        }
        let dangling: Vec<String> = snap
            .seeds
            .values()
            .flat_map(|s| {
                s.dependencies()
                    .into_iter()
                    .map(move |(t, ty)| (s.id.clone(), t, ty))
            })
            .filter(|(_, t, _)| !snap.seeds.contains_key(t))
            .map(|(s, t, ty)| format!("{s} -{ty}-> {t}"))
            .collect();
        if let Some(first) = dangling.first() {
            if let Some((from, rest)) = first.split_once(" -") {
                if let Some((_, to)) = rest.split_once("-> ") {
                    hints.insert("deps.targets_exist", format!("sd dep remove {from} {to}"));
                }
            }
        }
        if dangling.is_empty() {
            add(
                "deps.targets_exist",
                "ok",
                "every dependency points at a seed".into(),
            );
        } else {
            add("deps.targets_exist", "error", dangling.join(", "));
        }
        // A cycle in `blocks` makes every seed on it permanently unready.
        let mut cycle: Option<Vec<String>> = None;
        let (mut done, mut stack): (std::collections::BTreeSet<String>, Vec<String>) =
            (std::collections::BTreeSet::new(), Vec::new());
        fn visit(
            id: &str,
            snap: &crate::model::Snapshot,
            done: &mut std::collections::BTreeSet<String>,
            stack: &mut Vec<String>,
            cycle: &mut Option<Vec<String>>,
        ) {
            if cycle.is_some() || done.contains(id) {
                return;
            }
            if let Some(i) = stack.iter().position(|s| s == id) {
                let mut c = stack[i..].to_vec();
                c.push(id.to_string());
                *cycle = Some(c);
                return;
            }
            stack.push(id.to_string());
            if let Some(s) = snap.seeds.get(id) {
                for t in &s.blocked_on {
                    visit(t, snap, done, stack, cycle);
                }
            }
            stack.pop();
            done.insert(id.to_string());
        }
        for id in snap.seeds.keys() {
            visit(id, snap, &mut done, &mut stack, &mut cycle);
        }
        match cycle {
            None => add("deps.no_cycles", "ok", "no blocks cycle".into()),
            Some(c) => {
                if c.len() >= 2 {
                    hints.insert("deps.no_cycles", format!("sd dep remove {} {}", c[0], c[1]));
                }
                add(
                    "deps.no_cycles",
                    "error",
                    format!("blocks cycle: {}", c.join(" -> ")),
                )
            }
        }
    }
    hints.insert("store.opens", "sd where".into());
    // `sd init --force` restores a missing .gitignore and never touches the
    // id, so it cannot fix project.id: that one carries no command.
    hints.insert(".gitignore", "sd init --force".into());
    if a.robot_triage {
        return Ok(doctor_triage(&checks, &hints));
    }
    let failed = checks.iter().any(|(_, s, _)| *s == "error");
    let value = serde_json::json!({
        "ok": !failed,
        "checks": checks.iter().map(|(n, s, m)| serde_json::json!({"name": n, "status": s, "message": m})).collect::<Vec<_>>(),
    });
    let text = checks
        .iter()
        .map(|(n, s, m)| format!("{:5} {n}: {m}", s))
        .collect::<Vec<_>>()
        .join("\n");
    let mut o = ok(json, value, text, vec![]);
    if failed {
        o.code = 1;
    }
    Ok(o)
}

/// `sd doctor --robot-triage`: every triage signal in one JSON read, in the
/// shape of br's `br.doctor.triage.v1` where sd has the same thing to say.
fn doctor_triage(
    checks: &[(String, &'static str, String)],
    hints: &std::collections::BTreeMap<&'static str, String>,
) -> Outcome {
    let count = |st: &str| checks.iter().filter(|(_, s, _)| *s == st).count();
    let (errors, warns) = (count("error"), count("warn"));
    let findings: Vec<serde_json::Value> = checks
        .iter()
        .filter(|(_, s, _)| *s != "ok")
        .map(|(n, s, m)| {
            serde_json::json!({
                "name": n, "status": s, "message": m,
                "recommended_command": if *s == "skipped" { None } else { hints.get(n.as_str()) },
            })
        })
        .collect();
    let recommended = checks
        .iter()
        .filter(|(_, s, _)| *s == "error")
        .chain(checks.iter().filter(|(_, s, _)| *s == "warn"))
        .find_map(|(n, _, _)| hints.get(n.as_str()).cloned())
        .unwrap_or_else(|| "sd doctor".into());
    let summary = match (errors, warns) {
        (0, 0) => "ledger healthy".to_string(),
        (0, w) => format!("{w} warning(s)"),
        (e, w) => format!("{e} error(s), {w} warning(s)"),
    };
    let value = serde_json::json!({
        "schema_version": "sd.doctor.triage.v1",
        "summary": summary,
        "findings": findings,
        "actions_planned": [],
        "recommended_command": recommended,
        "quick_ref": {"healthy": count("ok"), "warn": warns, "error": errors, "skipped": count("skipped")},
    });
    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
    let mut o = ok(true, value, text, vec![]);
    if errors > 0 {
        o.code = 1;
    }
    o
}

/// This build's changelog, as released (the file release tooling writes).
const CHANGELOG: &str = include_str!("../../CHANGELOG.md");

/// The first nonempty section of [`CHANGELOG`]: its `## [x.y.z]` heading
/// and body, up to the next release heading. Skip empty release placeholders.
fn latest_changes(changelog: &str) -> Option<(String, String)> {
    changelog.split("\n## [").skip(1).find_map(|section| {
        let (heading, body) = section.split_once('\n').unwrap_or((section, ""));
        let body = body.trim();
        (!body.is_empty()).then(|| (format!("[{heading}"), body.to_string()))
    })
}

/// `sd info --whats-new`.
fn whats_new(json: bool) -> Outcome {
    match latest_changes(CHANGELOG) {
        Some((release, changes)) => ok(
            json,
            serde_json::json!({"version": env!("CARGO_PKG_VERSION"), "release": release, "changes": changes}),
            format!("sd {} — {release}\n\n{changes}", env!("CARGO_PKG_VERSION")),
            vec![],
        ),
        None => ok(
            json,
            serde_json::json!({"version": env!("CARGO_PKG_VERSION"), "release": null, "changes": null}),
            format!(
                "no released changes recorded for sd {}",
                env!("CARGO_PKG_VERSION")
            ),
            vec![],
        ),
    }
}

/// `sd info --thanks`: where sd's shapes come from. Factual only.
fn thanks(json: bool) -> Outcome {
    let credits = [
        (
            "beads (bd)",
            "sd's issue model and --json output shapes follow bd's",
        ),
        (
            "beads_rust (br)",
            "sd's verbs and flags follow br's, so br users' scripts keep working",
        ),
        (
            "quipu",
            "the knowledge-graph store every seeds ledger lives in",
        ),
    ];
    let text = std::iter::once("Thanks to the projects sd builds on:".to_string())
        .chain(credits.iter().map(|(n, w)| format!("  {n}: {w}")))
        .collect::<Vec<_>>()
        .join("\n");
    ok(
        json,
        serde_json::json!({"thanks": credits.iter().map(|(n, w)| serde_json::json!({"project": n, "for": w})).collect::<Vec<_>>()}),
        text,
        vec![],
    )
}

/// The `schema` block of `sd info --schema`: what identifies the shapes a
/// ledger is validated against.
fn schema_info() -> serde_json::Value {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(crate::vocab::SHAPES_TURTLE.as_bytes());
    let prefixes: std::collections::BTreeMap<&str, &str> = crate::vocab::SHAPES_TURTLE
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("@prefix")?.trim();
            let (p, iri) = rest.split_once(':')?;
            Some((
                p.trim(),
                iri.trim()
                    .trim_end_matches('.')
                    .trim()
                    .trim_matches(['<', '>']),
            ))
        })
        .collect();
    let mut targets: Vec<String> = crate::vocab::SHAPES_TURTLE
        .lines()
        .filter_map(|l| l.trim().strip_prefix("sh:targetClass"))
        .map(|t| t.trim().trim_end_matches([';', '.']).trim())
        .map(|t| match t.split_once(':') {
            Some((p, local)) if prefixes.contains_key(p) => format!("{}{local}", prefixes[p]),
            _ => t.to_string(),
        })
        .collect();
    targets.sort();
    targets.dedup();
    serde_json::json!({
        "shapes_sha256": format!("{digest:x}"),
        "target_classes": targets,
        "vocabularies": {
            "seeds": crate::vocab::SEEDS,
            "schema": crate::vocab::SCHEMA,
            "quechua": crate::vocab::QUECHUA,
            "ical": crate::vocab::ICAL,
            "dcterms": crate::vocab::DCTERMS,
            "prov": crate::vocab::PROV,
            // Still on the provenance side graph's attribution claims.
            "aegis": crate::vocab::AEGIS,
        },
        "json_schemas": "sd schema",
    })
}

/// `sd info`: `where`, plus what the ledger holds.
fn info_outcome(
    json: bool,
    cfg: &Resolved,
    b: &dyn Backend,
    with_schema: bool,
    exact_comments: bool,
) -> Result<Outcome> {
    let (issues, comments, tx) = if exact_comments {
        let (issues, comments, tx) = b.ledger_counts()?;
        (issues, Some(comments), tx)
    } else {
        let (issues, tx) = b.ledger_issue_count()?;
        (issues, None, tx)
    };
    let (store, url, mode) = location_parts(cfg);
    let size = store
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len());
    let value = serde_json::json!({
        "database_path": store, "beads_dir": cfg.project_id_file.parent().map(|p| p.display().to_string()),
        "mode": mode, "quipu_url": url, "graph": cfg.graph,
        "issue_count": issues, "comment_count": comments, "tx": tx,
        "comment_count_status": if exact_comments { "exact" } else { "not_computed" },
        "config": {"issue_prefix": cfg.prefix}, "db_size": size, "jsonl_path": null,
    });
    let mut value = value;
    if with_schema {
        value["schema"] = schema_info();
    }
    let mut text = format!(
        "{} seeds, {} comments at tx {} ({mode}: {})",
        issues,
        comments
            .map(|n| n.to_string())
            .unwrap_or_else(|| "not computed (--exact-comments for admin count)".into()),
        tx,
        store.or(url).unwrap_or_default()
    );
    if with_schema {
        let s = &value["schema"];
        text.push_str(&format!(
            "\nshapes sha256 {}\ntarget classes: {}\njson schemas: sd schema",
            s["shapes_sha256"].as_str().unwrap_or_default(),
            s["target_classes"]
                .as_array()
                .map(|a| a
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        ));
    }
    let warnings = if exact_comments {
        vec!["ADMIN exact comments: measured cold memory exceeds 400 MB on a 30k-item board; excluded from routine automation; occupies both shared read slots".into()]
    } else {
        vec![]
    };
    Ok(ok(json, value, text, warnings))
}

/// Every leaf command path (e.g. `["comments", "add"]`) with its clap definition.
fn leaf_commands(
    cmd: &clap::Command,
    prefix: Vec<String>,
    out: &mut Vec<(Vec<String>, clap::Command)>,
) {
    for sub in cmd.get_subcommands().filter(|s| s.get_name() != "help") {
        let mut path = prefix.clone();
        path.push(sub.get_name().to_string());
        if sub.has_subcommands() {
            leaf_commands(sub, path, out);
        } else {
            out.push((path, sub.clone()));
        }
    }
}

/// `sd capabilities`: derived from sd's own definitions rather than written
/// out, so it cannot drift. read/write is `Command::writes`, the same flag that
/// decides whether a verb takes the store's write lock.
fn capabilities(command_path: Option<&str>) -> Result<Json> {
    use clap::{CommandFactory, Parser};
    let root = Cli::command();
    let mut leaves = Vec::new();
    leaf_commands(&root, Vec::new(), &mut leaves);
    let describe = |path: &[String], sub: &clap::Command| {
        // Parse the verb with a placeholder for each required positional to
        // learn its write class and whether it is a pointer elsewhere.
        let placeholder = |a: &clap::Arg| {
            let kind = a.get_value_parser().type_id();
            if [
                std::any::TypeId::of::<u64>(),
                std::any::TypeId::of::<u32>(),
                std::any::TypeId::of::<usize>(),
                std::any::TypeId::of::<i64>(),
                std::any::TypeId::of::<i32>(),
            ]
            .iter()
            .any(|id| kind == *id)
            {
                return "1".to_string();
            }
            a.get_possible_values()
                .first()
                .map_or_else(|| "x".to_string(), |v| v.get_name().to_string())
        };
        let attempt = |all: bool| {
            let mut argv: Vec<String> = vec!["sd".into()];
            argv.extend(path.iter().cloned());
            for a in sub.get_positionals().filter(|a| all || a.is_required_set()) {
                let n = a.get_num_args().map_or(1, |r| r.min_values().max(1));
                argv.extend(std::iter::repeat_n(placeholder(a), n));
            }
            for a in sub
                .get_arguments()
                .filter(|a| a.is_required_set() && a.get_long().is_some())
            {
                argv.push(format!("--{}", a.get_long().unwrap()));
                if a.get_action().takes_values() {
                    argv.push(placeholder(a));
                }
            }
            Cli::try_parse_from(&argv).ok()
        };
        let parsed = attempt(false).or_else(|| attempt(true));
        let operation = match &parsed {
            Some(c) if mapped_pointer(&c.command).is_some() => "elsewhere",
            Some(c) if c.command.writes() => "write",
            Some(_) => "read",
            None => "unknown",
        };
        serde_json::json!({
            "name": path.join(" "),
            "summary": sub.get_about().map(|s| s.to_string()),
            "aliases": sub.get_visible_aliases().collect::<Vec<_>>(),
            "operation": operation,
            "pins_with_at": operation == "read" && !matches!(parsed.as_ref().map(|c| &c.command),
                Some(Command::SpecEvents | Command::SpecChanges | Command::SpecReceipt { .. } | Command::SpecQueryDefinition)),
            "flags": sub.get_arguments()
                .filter(|a| !a.is_global_set() && a.get_long().is_some())
                .map(|a| format!("--{}", a.get_long().unwrap_or_default()))
                .collect::<Vec<_>>(),
        })
    };
    if let Some(p) = command_path {
        let want: Vec<String> = p.split_whitespace().map(str::to_string).collect();
        return leaves
            .iter()
            .find(|(path, _)| *path == want)
            .map(|(path, sub)| describe(path, sub))
            .ok_or_else(|| SdError::usage(format!("unknown command path {p:?}")));
    }
    Ok(serde_json::json!({
        "tool": "sd",
        "version": env!("CARGO_PKG_VERSION"),
        "contract_version": "sd.capabilities.v1",
        "commands": leaves.iter().map(|(p, s)| describe(p, s)).collect::<Vec<_>>(),
        "global_flags": root.get_arguments()
            .filter(|a| a.get_long().is_some())
            .map(|a| serde_json::json!({
                "flag": format!("--{}", a.get_long().unwrap_or_default()),
                "description": a.get_help().map(|h| h.to_string()),
            }))
            .collect::<Vec<_>>(),
        "output_formats": ["text", "json"],
        "exit_codes": std::iter::once(serde_json::json!({"code": 0, "name": "OK", "description": "success"}))
            .chain(ErrorKind::ALL.iter().map(|k| serde_json::json!({
                "code": k.exit_code(), "name": k.name(), "description": k.description()})))
            .collect::<Vec<_>>(),
        "env_vars": ["SEEDS_ACTOR", "SEEDS_QUIPU_STORE", "SEEDS_QUIPU_URL", "SEEDS_GRAPH",
                     "SEEDS_PREFIX", "SEEDS_SYNC_REMOTE", "SEEDS_QUIPU_TOKEN",
                     "SEEDS_QUIPU_TOKEN_FILE", "SEEDS_MAX_WRITE_BYTES",
                     "SEEDS_MAX_WRITE_CLAUSES"],
        "safety": [
            "remote creates reserve IDs across work, ephemeral, archive and operations-log graphs",
            "every write is one quipu transaction: all named seeds change, or none do",
            "a sync over the server's request limit is pushed in dependency-ordered batches, one transaction each; a re-run resumes",
            "a write over the request limit is refused before it is sent (exit 5), never reported as unknown",
            "a lost response is read back; an unconfirmed write is exit 8, never a blind retry",
            "an unreachable server is exit 7; sd never falls back to a local store",
            "a token is never sent to a project-chosen server unless the user trusts its host",
            "a signed write carries no bearer, and a key signs only for a server trusted with the token",
            "--at pins any read to a past transaction; writes always apply to now",
            "delete is a tombstone: history is kept, sync carries it without deleting data",
        ],
        "json_schemas": "sd schema",
    }))
}

/// Where a br verb that sd does not own lives. These exit 21 (ELSEWHERE) with
/// the pointer on stderr, so desire-path records every attempt (aegis-w3k75d.8).
fn mapped_pointer(c: &Command) -> Option<String> {
    let (verb, where_) = match c {
        Command::Query(_) => (
            "query",
            "saved queries are quipu stored queries: ask quipu (quipu ask / the quipu_ask tool)",
        ),
        Command::Upgrade(_) => (
            "upgrade",
            "sd is installed and upgraded by tambo: tambo update-release --tool seeds",
        ),
        Command::Gate(_) => ("gate", "workflow gates are shuttle's"),
        Command::Scheduler(_) => ("scheduler", "ranking ready work for a swarm is shuttle's"),
        Command::Audit(_) => (
            "audit",
            "provenance is quipu's: every sd write is a transaction recording its actor and \
             source; read past states with sd show --at <tx>",
        ),
        Command::RobotDocs(_) => (
            "robot-docs",
            "the automation docs are the seeds book and sd <verb> --help",
        ),
        _ => return None,
    };
    Some(format!("`sd {verb}` is not an sd verb: {where_}"))
}

/// `sd completions <shell> [-o dir]`: clap's generator over the real CLI
/// definition, so completions can never drift from the verbs.
fn completions(a: &cli::CompletionsArgs) -> Result<Outcome> {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let mut buf = Vec::new();
    clap_complete::generate(a.shell, &mut cmd, "sd", &mut buf);
    let script = String::from_utf8(buf)
        .map_err(|e| SdError::failed(format!("completion script is not UTF-8: {e}")))?;
    match &a.output {
        None => Ok(ok(false, Json::Null, script, vec![])),
        Some(dir) => {
            let name = match a.shell {
                clap_complete::Shell::Bash => "sd.bash".to_string(),
                clap_complete::Shell::Zsh => "_sd".to_string(),
                clap_complete::Shell::Fish => "sd.fish".to_string(),
                clap_complete::Shell::PowerShell => "_sd.ps1".to_string(),
                clap_complete::Shell::Elvish => "sd.elv".to_string(),
                other => format!("sd.{other}"),
            };
            let path = std::path::Path::new(dir).join(name);
            std::fs::write(&path, script)
                .map_err(|e| SdError::failed(format!("cannot write {}: {e}", path.display())))?;
            Ok(ok(
                false,
                Json::Null,
                format!("wrote {}", path.display()),
                vec![],
            ))
        }
    }
}

/// `sd init`: in the current directory, never a parent project's.
fn init(cli: &Cli, a: &cli::InitArgs) -> Result<Outcome> {
    if cli.store.is_some() || cli.quipu.is_some() || cli.graph.is_some() {
        return Err(SdError::usage(
            "init creates project configuration in the current directory; \
             --store, --quipu and --graph are not supported with init",
        ));
    }
    let cwd = std::env::current_dir()
        .map_err(|e| SdError::failed(format!("cannot read the current directory: {e}")))?;
    // The default prefix follows the usual layers (env, user config); a parent
    // project's file is deliberately not consulted.
    let default_prefix = std::env::var("SEEDS_PREFIX")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| config::DEFAULT_PREFIX.to_string());
    let r = config::init_project(&cwd, a.prefix.as_deref(), &default_prefix, a.force)?;
    let graph = crate::vocab::project_graph_iri(&format!("{}-{}", r.prefix, r.project_id));
    let value = serde_json::json!({
        "path": r.dir.display().to_string(), "prefix": r.prefix, "project_id": r.project_id,
        "graph": graph, "created": r.created, "kept": r.kept,
    });
    let text = format!(
        "initialized {} (prefix {}, project id {}){}\ncommit .seeds/config.toml and \
         .seeds/project-id: together they name this project's ledger",
        r.dir.display(),
        r.prefix,
        r.project_id,
        if r.kept.is_empty() {
            String::new()
        } else {
            format!("; kept {}", r.kept.join(", "))
        }
    );
    Ok(ok(cli.wants_json(), value, text, vec![]))
}

fn error_outcome(json: bool, e: &SdError, warnings: Vec<String>) -> Outcome {
    let mut stderr = warnings.join("\n");
    if !stderr.is_empty() {
        stderr.push('\n');
    }
    stderr.push_str(&format!("sd: {}", e.message));
    Outcome {
        code: e.exit_code(),
        stdout: if json {
            {
                let mut value = output::error_json(e.kind.name(), &e.message);
                if let Some(details) = &e.details {
                    value["error"]["details"] = details.clone();
                }
                value.to_string()
            }
        } else {
            String::new()
        },
        stderr,
    }
}

fn now() -> String {
    quipu::time::now_iso()
}

/// A `--due` as br stores it: a bare `YYYY-MM-DD`, or `tomorrow`, means
/// 09:00 in the LOCAL time zone (`$TZ`, else the system's), written as an
/// RFC 3339 UTC instant. So `--due 2026-10-01` on a US-Eastern host in
/// summer is `2026-10-01T13:00:00Z`, and `--overdue` agrees with br on the
/// due day. Every other form (`+1d`, an instant) passes through to the core.
fn resolve_due(value: &Option<String>, now: &str) -> Result<Option<String>> {
    use jiff::{civil::Date, tz::TimeZone, Timestamp};
    let Some(v) = value else { return Ok(None) };
    let t = v.trim();
    let tz = TimeZone::system();
    let date: Date = if t.eq_ignore_ascii_case("tomorrow") {
        // From the run's injected clock, like every other relative form.
        let now: Timestamp = now
            .parse()
            .map_err(|e| SdError::usage(format!("--due tomorrow: cannot read now {now:?}: {e}")))?;
        let today = now.to_zoned(tz.clone()).date();
        today
            .tomorrow()
            .map_err(|e| SdError::usage(format!("--due tomorrow: {e}")))?
    } else if t.len() == 10 && t.as_bytes()[4] == b'-' && t.as_bytes()[7] == b'-' {
        t.parse()
            .map_err(|_| SdError::usage(format!("cannot read --due {v:?}: not a date")))?
    } else {
        return Ok(Some(v.clone()));
    };
    let at = date
        .at(9, 0, 0, 0)
        .to_zoned(tz)
        .map_err(|e| SdError::usage(format!("--due {v:?}: {e}")))?;
    Ok(Some(
        at.timestamp().strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
    ))
}

fn actor(cli: &Cli) -> String {
    cli.actor
        .clone()
        .filter(|a| !a.trim().is_empty())
        .or_else(|| std::env::var("USER").ok().filter(|u| !u.is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

/// Run against an already-resolved configuration.
///
/// Four arrangements (see `docs/book/src/storage-modes.md`):
///
/// - **local** (the default): a quipu store file;
/// - **repo-local pendant** (`[pendant] dir`): a local working store plus a
///   pendant in the repository that every write is exported to and every
///   command first reconciles with;
/// - **remote** (`[quipu] url`): a quipu server over HTTP;
/// - **sync** (`[sync] remote`): a local store (with or without a pendant)
///   that `sd sync` merges with a remote.
pub fn run_with(cli: &Cli, cfg: &Resolved) -> Result<Outcome> {
    if cli.owner_read() && !matches!(cfg.location, Location::Url(_)) {
        return Err(SdError::usage(
            "owner-qualified --at requires a remote project",
        ));
    }
    #[cfg(unix)]
    if let Command::AskSettle(args) = &cli.command {
        return ask_native::run(cli, cfg, args);
    }
    // Route selection is configuration, not a conclusion drawn from an HTTP
    // error: a routed project never falls back to legacy history. Its server
    // must admit owner-qualified history; anything short of that admission
    // (unreachable, legacy-only, wrong owner) keeps the explicit refusal.
    let routed_history = match &cli.command {
        Command::History {
            id, retained_facts, ..
        } if std::env::var_os("SEEDS_GRAPH_SET_PROFILE").is_some() => {
            if *retained_facts || !matches!(cfg.location, Location::Url(_)) {
                return Err(routed_history_refusal(id, None));
            }
            // A profile this user cannot read can never be admitted: refuse
            // before any request rather than contacting the routed server.
            let profile = std::env::var_os("SEEDS_GRAPH_SET_PROFILE").unwrap_or_default();
            let readable = std::fs::read(&profile)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .is_some_and(|v| v.is_object());
            if !readable {
                return Err(routed_history_refusal(id, None));
            }
            result::take_routed_history();
            Some(id.clone())
        }
        _ => None,
    };
    transfer::validate_selection(&cli.command)?;
    retained_history_cli::validate(cli, cfg)?;
    // Admit before opening the backend: even connection/provenance reads
    // must stay behind the host budget. Keep the guard through the command.
    let _search_admission = match &cli.command {
        Command::Search(args) => Some(store::lock_search(args.full)?),
        Command::Info(args) if args.exact_comments => Some(store::lock_search(true)?),
        _ => None,
    };
    if (cfg.require_identity || cfg.actor_principal_mode == config::ActorPrincipalMode::Enforce)
        && cli.command.writes()
        && (cfg.signing.is_none() || !matches!(cfg.location, Location::Url(_)))
    {
        return Err(SdError::refused(
            "identity-required writes need an enrolled remote session key",
        ));
    }
    let ctx = Ctx {
        now: now(),
        actor: actor(cli),
        prefix: cfg.prefix.clone(),
        claims: claims(cli)?,
    };
    if cli.command.writes() && cli.at.is_some() {
        return Err(SdError::usage(
            "--at pins a read; a write always applies to the current state",
        ));
    }
    // The graph: configured, or derived from the project id, which is created
    // on first write or first use of a server (never by a plain local read).
    let create = match &cfg.location {
        Location::Store(_) if transfer::selected(&cli.command) && !cli.command.writes() => false,
        Location::Url(_) => true,
        Location::Store(_) => {
            cli.command.writes()
                || cfg.pendant.is_some()
                || matches!(cli.command, Command::Export(_))
        }
    };
    let (graph, note) = config::project_graph(cfg, create)?;
    let graph = match graph {
        Some(g) => g,
        None => {
            if let Location::Store(p) = &cfg.location {
                if p.exists() {
                    return Err(SdError::new(
                        ErrorKind::Config,
                        format!(
                            "{} exists but {} is missing, so seeds cannot tell which ledger in \
                             it is this project's; restore that file or set [project] graph",
                            p.display(),
                            cfg.project_id_file.display()
                        ),
                    ));
                }
            }
            // Nothing has been written from here: an empty graph answers.
            crate::vocab::project_graph_iri(&format!("{}-none", cfg.prefix))
        }
    };
    result::record_graph(&graph);
    let cfg = &Resolved {
        graph: Some(graph),
        ..cfg.clone()
    };
    #[cfg(unix)]
    if let Command::ReadStream {
        config,
        check,
        status,
        write_snapshot,
        check_snapshot,
        max_lag_tx,
        take_over_within,
    } = &cli.command
    {
        if *status {
            return read_stream::status(cfg, config);
        }
        if let (Some(staged), Some(max_lag_tx)) = (check_snapshot, max_lag_tx) {
            return read_stream::check_snapshot(cfg, config, staged, *max_lag_tx);
        }
        if let Some(staged) = write_snapshot {
            return read_stream::write_snapshot(cfg, config, staged);
        }
        let limit = take_over_within.map(std::time::Duration::from_secs);
        return read_stream::run(cfg, config, *check, limit);
    }
    #[cfg(unix)]
    if matches!(cli.command, Command::ReadStreamQuery) {
        if cli.at.is_some() {
            return Err(SdError::refused(
                "push projection queries cannot override their local cut",
            ));
        }
        let path = cfg.read_stream_config.as_ref().ok_or_else(|| {
            SdError::refused("push read UNKNOWN: user read_stream_config required")
        })?;
        return read_stream::read(cli, cfg, &ctx, path);
    }
    if let Command::Cutover(a) = &cli.command {
        return cutover::run(cli, cfg, &ctx, a);
    }
    let o = match &cfg.location {
        Location::Url(url) => run_remote(cli, cfg, &ctx, url),
        Location::Store(_) if std::env::var_os("SEEDS_GRAPH_SET_PROFILE").is_some() => {
            Err(SdError::refused(
                "graph-set profile requires an explicit remote primary; no local fallback",
            ))
        }
        Location::Store(path) => run_local(cli, cfg, &ctx, path),
    };
    let o = match routed_history {
        Some(id) if !result::take_routed_history() => {
            o.map_err(|e| routed_history_refusal(&id, Some(&e)))?
        }
        _ => o?,
    };
    let o = spend::decorate(cli, cfg, o);
    Ok(with_notes(o, note.into_iter().collect()))
}

/// Routed history this server did not admit: name the legacy read instead.
/// An explicit legacy read, never a fallback after a routed failure.
/// Require both coordinates so an unset variable cannot select a
/// default store or the routed project's graph by accident.
fn legacy_history_command(id: &str) -> String {
    format!(
        "env -u SEEDS_GRAPH_SET_PROFILE sd --quipu \"${{SEEDS_LEGACY_QUIPU_URL:?set the legacy Quipu URL}}\" --graph \"${{SEEDS_LEGACY_GRAPH:?set the legacy graph IRI}}\" history -- {}",
        attest::sh_quote(id),
    )
}

/// Admitted routed history whose earliest owner version is above revision 1:
/// the seed was migrated at cutover and its earlier versions are only in the
/// legacy store. Refuse explicitly (never print the routed part as every
/// version); any other history failure is returned unchanged.
fn routed_precutover_refusal(id: &str, e: SdError) -> SdError {
    let Some(earliest) = e
        .details
        .as_ref()
        .filter(|d| d["code"] == "history_earliest_version_not_initial")
        .and_then(|d| d["earliest_revision"].as_u64())
    else {
        return e;
    };
    let command = legacy_history_command(id);
    SdError::usage(format!(
        "{id} was migrated to this routed owner at revision {earliest}; its earlier versions are only in the pre-cutover legacy store. Read them with: {command}"
    ))
    .with_details(serde_json::json!({
        "code": "history_precutover_routed",
        "earliest_routed_revision": earliest,
        "legacy_command": command,
    }))
}

fn routed_history_refusal(id: &str, capability: Option<&SdError>) -> SdError {
    let command = legacy_history_command(id);
    let mut details = serde_json::json!({
        "code": "history_unsupported_routed",
        "legacy_command": command,
    });
    if let Some(e) = capability {
        details["capability"] = serde_json::json!(e.to_string());
    }
    SdError::usage(format!(
        "history is not available on routed projects yet; read pre-cutover history from the legacy store with: {command}"
    ))
    .with_details(details)
}

/// The bearer for writes to `url`, if one is configured AND may go there: a
/// token is never sent to a server URL that came from a project file unless
/// the user's own config lists its host in `trusted_hosts`.
fn admit_selected_destination(cfg: &Resolved, url: &str, from_project: bool) -> Result<()> {
    if cfg.signing.is_some() {
        return Err(SdError::new(
            ErrorKind::Config,
            "selected bearer cannot be combined with a signing identity",
        ));
    }
    if !admission_url_ok(url)
        || !cfg.token_allowed(url, from_project)
        || (!remote::secure_enough(url)
            && !remote::plain_http_allowed(url, &cfg.allow_plain_http_hosts))
    {
        return Err(SdError::new(
            ErrorKind::Config,
            "selected credential destination is not admitted",
        ));
    }
    Ok(())
}

/// Admission does not authenticate the key: it reports which existing native
/// path a launcher must use. The signed path must not fetch/select a bearer.
fn authentication_admission(cfg: &Resolved) -> Result<Json> {
    let Location::Url(url) = &cfg.location else {
        return Err(SdError::new(
            ErrorKind::Config,
            "authentication admission requires a remote destination",
        ));
    };
    if let Some(signing) = &cfg.signing {
        if cfg.selected_credential.is_some() {
            return Err(SdError::new(
                ErrorKind::Config,
                "selected bearer cannot be combined with a signing identity",
            ));
        }
        // Signed-only native connections permit HTTP without a bearer. Project
        // URLs still need the user's trust before any key could sign for them.
        if !admission_url_ok(url) || !cfg.token_allowed(url, cfg.location_from_project) {
            return Err(SdError::new(
                ErrorKind::Config,
                "signing destination is not admitted",
            ));
        }
        return Ok(json!({
            "contract": "seeds-authentication-admission/v1", "admitted": true,
            "destination": url, "authentication": "attested_session",
            "provider_required": false, "authenticated": false,
            "signing_session": signing.session,
        }));
    }
    // A bearer-only path cannot satisfy a locally required signing identity.
    if cfg.require_identity || cfg.actor_principal_mode == config::ActorPrincipalMode::Enforce {
        return Err(SdError::refused(
            "identity-required writes need an enrolled remote session key",
        ));
    }
    admit_selected_destination(cfg, url, cfg.location_from_project)?;
    Ok(json!({
        "contract": "seeds-authentication-admission/v1", "admitted": true,
        "destination": url, "authentication": "bearer",
        "provider_required": true, "authenticated": false,
    }))
}

fn admission_url_ok(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && !url.chars().any(char::is_whitespace)
    })
}

fn credential_admission(cfg: &Resolved) -> Result<Json> {
    let Location::Url(url) = &cfg.location else {
        return Err(SdError::new(
            ErrorKind::Config,
            "named credentials require a remote destination",
        ));
    };
    admit_selected_destination(cfg, url, cfg.location_from_project)?;
    Ok(
        json!({"contract": "seeds-credential-admission/v1", "admitted": true,
              "destination": url, "destination_binding": true}),
    )
}

fn token(cfg: &Resolved, url: &str, from_project: bool) -> Result<Option<String>> {
    if let Some(selected) = &cfg.selected_credential {
        admit_selected_destination(cfg, url, from_project)?;
        if !selected.permits_destination(url) {
            return Err(SdError::new(
                ErrorKind::Config,
                "selected credential destination changed after admission",
            ));
        }
        return selected.read().map(Some);
    }
    if !cfg.token_allowed(url, from_project) {
        if cfg.token.is_some() || cfg.token_file.is_some() {
            eprintln!(
                "sd: not sending your quipu token to {url}: that URL comes from the project's \
                 config. Add its host to trusted_hosts in ~/.config/seeds/config.toml to allow it."
            );
        }
        return Ok(None);
    }
    if let Some(t) = &cfg.token {
        return Ok(Some(t.trim().to_string()));
    }
    match &cfg.token_file {
        Some(f) => std::fs::read_to_string(f)
            .map(|t| Some(t.trim().to_string()))
            .map_err(|e| {
                SdError::new(
                    ErrorKind::Config,
                    format!("cannot read the quipu token file {}: {e}", f.display()),
                )
            }),
        None => Ok(None),
    }
}

fn read_token(cfg: &Resolved, url: &str, from_project: bool) -> Result<Option<String>> {
    // A selected descriptor credential is the connection's whole authority:
    // never add an ambient read bearer beside it.
    if cfg.selected_credential.is_some() || !cfg.token_allowed(url, from_project) {
        return Ok(None);
    }
    cfg.read_token_file
        .as_ref()
        .map(|file| {
            std::fs::read_to_string(file)
                .map(|token| token.trim().to_owned())
                .map_err(|e| {
                    SdError::new(
                        ErrorKind::Config,
                        format!(
                            "cannot read the quipu read token file {}: {e}",
                            file.display()
                        ),
                    )
                })
        })
        .transpose()
}

/// `sd key init` / `sd key show` (aegis-bys8d1).
fn key_outcome(
    json: bool,
    inputs: &config::Inputs,
    cfg: &Resolved,
    command: &cli::KeyCommand,
) -> Result<Outcome> {
    const YEAR: u64 = 365 * 24 * 3600;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (signer, key_file, agent, created) = match command {
        cli::KeyCommand::Init {
            session,
            introducer,
            agent,
        } => {
            let session = match session {
                Some(s) => s.clone(),
                None => default_session()?,
            };
            let dir = inputs.user_config_dir.as_ref().ok_or_else(|| {
                SdError::new(
                    ErrorKind::Config,
                    "no user config directory (set XDG_CONFIG_HOME or HOME)",
                )
            })?;
            let file = dir
                .join("seeds")
                .join("keys")
                .join(format!("{session}.key"));
            if !attest::session_ok(&session) {
                return Err(SdError::usage(format!(
                    "session {session:?} must be 1-128 characters of A-Z a-z 0-9 . _ @ - \
                     (it names a key file and goes into a shell command); pass --session"
                )));
            }
            let introducer = introducer.as_deref().ok_or_else(|| {
                SdError::usage(
                    "sd key init needs --introducer <who>: the lead or human who will register \
                     the key on the quipu host (a key is never self-registered)",
                )
            })?;
            attest::generate(&file)?;
            let signer = attest::Signer::load(&file, &session, introducer)?;
            let agent = agent.clone().unwrap_or_else(|| session.clone());
            (signer, file, agent, true)
        }
        cli::KeyCommand::Show => {
            let s = cfg.signing.as_ref().ok_or_else(|| {
                SdError::new(
                    ErrorKind::Config,
                    "no signing key configured: run `sd key init --introducer <who>`",
                )
            })?;
            let signer = attest::Signer::load(&s.key_file, &s.session, &s.introducer)?;
            (signer, s.key_file.clone(), s.session.clone(), false)
        }
    };
    let register = signer.register_command(&agent, now, now + YEAR);
    let config_lines = format!(
        "[quipu]\nsigning_key_file = {}\nsigning_session = {}\nsigning_introducer = {}",
        toml_str(&key_file.display().to_string()),
        toml_str(&signer.session),
        toml_str(&signer.introducer)
    );
    let value = serde_json::json!({
        "created": created,
        "key_file": key_file.display().to_string(),
        "session": signer.session,
        "introducer": signer.introducer,
        "agent": agent,
        "public_key": signer.public_key_hex(),
        "key_id": signer.key_id(),
        "register_command": register,
        "config": config_lines,
    });
    let mut text = String::new();
    if created {
        text.push_str(&format!(
            "created {} (owner-only; never overwritten)\n\n",
            key_file.display()
        ));
    }
    text.push_str(&format!(
        "public key  {}\nkey_id      {}\nsession     {}\n\n",
        signer.public_key_hex(),
        signer.key_id(),
        signer.session
    ));
    if created {
        text.push_str(&format!(
            "1. add to ~/.config/seeds/config.toml (user config only):\n\n{config_lines}\n\n"
        ));
    }
    text.push_str(&format!(
        "{}have {} run this ONCE on the quipu host (never self-register):\n\n  {register}\n",
        if created { "2. " } else { "" },
        signer.introducer
    ));
    Ok(ok(json, value, text.trim_end().to_string(), vec![]))
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// `seeds-<host>-<user>`, from the kernel hostname, $HOSTNAME, or hostname(1), and $USER.
fn default_session() -> Result<String> {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .or_else(provenance::hostname);
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty());
    match (host, user) {
        (Some(h), Some(u)) => Ok(format!("seeds-{h}-{u}")),
        _ => Err(SdError::usage(
            "cannot tell this host or user; pass --session: sd key init --session <SESSION> --introducer <LEAD>",
        )),
    }
}

/// The signing identity for writes to `url`, under the same trust gate as the
/// token. A write-v2 signature names the receiving store, but the store id is
/// whatever that server's `/stats` reports, and the legacy v1 names none: sign
/// only for servers you would send your token to.
fn signer(cfg: &Resolved, url: &str, from_project: bool) -> Result<Option<attest::Signer>> {
    let Some(s) = &cfg.signing else {
        return Ok(None);
    };
    if !cfg.token_allowed(url, from_project) {
        eprintln!(
            "sd: not signing writes for {url}: that URL comes from the project's config. Add its \
             host to trusted_hosts in ~/.config/seeds/config.toml to allow it."
        );
        return Ok(None);
    }
    attest::Signer::load(&s.key_file, &s.session, &s.introducer)
        .map(|signer| Some(signer.with_audience(s.audience.clone())))
}

fn with_notes(mut o: Outcome, notes: Vec<String>) -> Outcome {
    if notes.is_empty() {
        return o;
    }
    let notes: Vec<String> = notes.into_iter().map(|n| format!("sd: {n}")).collect();
    o.stderr = if o.stderr.is_empty() {
        notes.join("\n")
    } else {
        format!("{}\n{}", notes.join("\n"), o.stderr)
    };
    o
}

#[cfg(test)]
mod key_actor_tests {
    use super::*;
    #[test]
    fn actor_is_selected_by_verified_key_not_user_or_environment_claim() {
        let check = |claim| {
            actor_policy::select(
                config::ActorPrincipalMode::Enforce,
                claim,
                "synthetic-owner",
                "comment",
                "2026-01-01T00:00:00Z",
            )
        };
        assert!(check(None).is_ok());
        assert!(check(Some("synthetic-owner")).is_ok());
        assert!(check(Some("synthetic-other")).is_err());
        assert!(check(Some("")).is_err());
    }
}

fn identity_outcome(json: bool, cfg: &Resolved) -> Result<Outcome> {
    let Location::Url(url) = &cfg.location else {
        return Err(SdError::refused(
            "authenticated identity requires a configured Quipu server",
        ));
    };
    let remote = remote::RemoteBackend::connect_with_ca(
        url,
        cfg.graph(),
        None,
        signer(cfg, url, cfg.location_from_project)?,
        &cfg.allow_plain_http_hosts,
        cfg.ca_file.as_deref(),
        cfg.ca_sha256.as_deref(),
    )?;
    let result = remote.authenticated_identity().map(|value| {
        let text = value["principal"].as_str().unwrap_or_default().to_owned();
        ok(json, value, text, vec![])
    });
    match remote.replica() {
        Some(r) => with_replica(json, result, r),
        None => result,
    }
}

/// The read-stream client's typed Directive side-read: this caller's own
/// remote read principal and bounds, never a board read.
#[cfg(unix)]
pub(super) fn directive_typed_side_read(
    cfg: &Resolved,
    url: &str,
) -> Result<std::collections::BTreeSet<String>> {
    remote::RemoteBackend::connect_with_ca(
        url,
        cfg.graph(),
        token(cfg, url, cfg.location_from_project)?,
        signer(cfg, url, cfg.location_from_project)?,
        &cfg.allow_plain_http_hosts,
        cfg.ca_file.as_deref(),
        cfg.ca_sha256.as_deref(),
    )?
    .with_read_token(
        read_token(cfg, url, cfg.location_from_project)?,
        &cfg.allow_plain_http_hosts,
    )?
    .directive_typed_targets()
}

fn run_remote(cli: &Cli, cfg: &Resolved, ctx: &Ctx, url: &str) -> Result<Outcome> {
    if cfg.owner_snapshots && cli.legacy_tx().is_some() {
        return Err(SdError::refused(
            "split snapshots require --at owner-head or its at JSON",
        ));
    }
    if let Command::Show(a) = &cli.command {
        if a.operations_log {
            if cli.at.is_some() || a.ids.len() != 1 {
                return Err(SdError::usage(
                    "show --operations-log requires one current ID and no --at",
                ));
            }
            // Preserve the configured board binding even though its replica has no log.
            #[cfg(unix)]
            if let Some(path) = &cfg.read_stream_config {
                read_stream::Config::load(path, cfg)?;
            }
        }
    }
    // pendant_of currently assembles an unpinned snapshot in a local scratch
    // store. Do not silently turn a historical export into a current one.
    // Refuse before connect, vocabulary probes, or any destination write.
    if matches!(&cli.command, Command::Export(_)) && cli.at.is_some() {
        return Err(SdError::refused(
            "remote pendant export does not support --at; no historical source receipt is available",
        ));
    }
    #[cfg(unix)]
    if cli.at.is_none()
        && read_stream::eligible(&cli.command)
        && !read_stream::primary_scope(&cli.command)
    {
        if let Some(path) = &cfg.read_stream_config {
            return read_stream::read(cli, cfg, ctx, path);
        }
    }
    #[cfg(not(unix))]
    if cli.at.is_none()
        && cfg.read_stream_config.is_some()
        && matches!(
            cli.command,
            Command::List(_) | Command::Ready(_) | Command::Blocked(_) | Command::Show(_)
        )
    {
        return Err(SdError::refused(
            "push read IPC unsupported on this platform; no polling fallback",
        ));
    }
    let effective_signer = signer(cfg, url, cfg.location_from_project)?;
    if cli.command.writes()
        && (cfg.require_identity || cfg.actor_principal_mode == config::ActorPrincipalMode::Enforce)
        && effective_signer.is_none()
    {
        return Err(SdError::refused(
            "identity-required writes need an enrolled remote session key",
        ));
    }
    let simple = match &cli.command {
        Command::Show(a)
            if a.ids.len() == 1
                && !cli.owner_read()
                && !a.operations_log
                && std::env::var_os("SEEDS_GRAPH_SET_PROFILE").is_none() =>
        {
            Some(a)
        }
        _ => None,
    };
    let read_bearer = read_token(cfg, url, cfg.location_from_project)?;
    // A read bearer already takes precedence over signing on /query. Keep
    // an explicit store pin binding even when no signature is needed.
    let effective_signer = effective_signer.filter(|s| {
        simple.is_none()
            || read_bearer.is_none()
            || matches!(s.audience, attest::Audience::Store { pin: Some(_) })
    });
    let remote = remote::RemoteBackend::prepare(
        url,
        cfg.graph(),
        token(cfg, url, cfg.location_from_project)?,
        effective_signer,
        &cfg.allow_plain_http_hosts,
        cfg.ca_file.as_deref(),
        cfg.ca_sha256.as_deref(),
    )?;
    // The signed vocabulary and page reads also observe replica headers.
    // Graph-set routing still needs initialization during the health check.
    let small_list = cli.wants_json()
        && matches!(&cli.command, Command::List(a) if matches!(a.limit, Some(1..=50)))
        && std::env::var_os("SEEDS_GRAPH_SET_PROFILE").is_none();
    let mut remote = if simple.is_some() || small_list {
        remote
    } else {
        remote.check_health()?
    }
    .with_read_token(read_bearer, &cfg.allow_plain_http_hosts)?
    .with_owner_snapshots(cfg.owner_snapshots)?
    .with_max_write_bytes(cfg.max_write_bytes)
    .with_max_write_clauses(cfg.max_write_clauses);
    remote.set_lane_cap_config(cfg.lane_caps.clone());
    // Every outcome after the connect, an identity or vocabulary refusal
    // included, says when the server is a read replica.
    let connected = (|| {
        if let Some(a) = simple {
            if let Some(at) = cli.legacy_tx() {
                remote.pin_reads(at);
            }
            if let Some(snapshot) = remote.simple_show(&a.ids[0], &ledger_label(cfg))? {
                let views = engine::show_from_snapshot(&remote, &a.ids, cli.legacy_tx(), snapshot)?;
                return show::render(
                    a,
                    views,
                    Some((&remote, cli.legacy_tx())),
                    cli.wants_json(),
                    &ctx.now,
                );
            }
        }
        run_connected(cli, cfg, ctx, &mut remote)
    })();
    let replica = remote.replica().cloned();
    let result = archived_refusal(cli, &remote, connected);
    match replica {
        Some(r) => with_replica(cli.wants_json(), result, &r),
        None => result,
    }
}

/// A write that failed because its seed is not in the live graph, when the
/// board archive holds that seed (aegis-n0wc.1), is refused with the reason
/// and the way back, instead of a bare NOT_FOUND. Nothing was written.
fn archived_refusal(
    cli: &Cli,
    remote: &remote::RemoteBackend,
    result: Result<Outcome>,
) -> Result<Outcome> {
    match result {
        Err(e) if cli.command.writes() && e.kind == crate::error::ErrorKind::NotFound => {
            let Some(id) = e.message.strip_prefix("no seed with id ").map(str::trim) else {
                return Err(e);
            };
            match remote.snapshot_archived(&[id.to_string()]) {
                Ok(s) if s.seeds.contains_key(id) => Err(SdError::refused(format!(
                    "{id} is in the board archive and is read-only; restore it first with \
                     `sd unarchive {id} --execute`. Nothing was written."
                ))),
                _ => Err(e),
            }
        }
        other => other,
    }
}

/// [`run_remote`] once connected: the identity, the vocabulary check and the
/// verb.
#[cfg(unix)]
fn run_connected(
    cli: &Cli,
    cfg: &Resolved,
    ctx: &Ctx,
    remote: &mut remote::RemoteBackend,
) -> Result<Outcome> {
    if cli.owner_read() {
        let pin = remote.pin_owner(cli.at.as_ref().unwrap())?;
        let mut outcome = run_connected_inner(cli, cfg, ctx, remote)?;
        if cli.wants_json() {
            let data: Json = serde_json::from_str(&outcome.stdout)
                .map_err(|_| SdError::failed("invalid pinned read output"))?;
            outcome.stdout = format!("{}\n", json!({"at": pin, "data": data}));
        } else {
            outcome.stderr.push_str(&format!("\n--at {}\n", json!(pin)));
        }
        return Ok(outcome);
    }
    if let Some(outcome) = remote.graph_set_prepare(cli, ctx)? {
        return Ok(outcome);
    }
    let outcome = run_connected_inner(cli, cfg, ctx, remote)?;
    remote.graph_set_finish(cli, outcome)
}

#[cfg_attr(not(unix), allow(dead_code))]
fn run_connected_inner(
    cli: &Cli,
    cfg: &Resolved,
    ctx: &Ctx,
    remote: &mut remote::RemoteBackend,
) -> Result<Outcome> {
    if retained_history_cli::selected(cli) {
        return retained_history_cli::run(cli, cfg, remote);
    }
    let authenticated_ctx;
    let ctx = if cfg.signing.is_some()
        && cli.command.writes()
        && (cfg.require_identity || cfg.actor_principal_mode != config::ActorPrincipalMode::Off)
    {
        let identity = remote.authenticated_identity()?;
        let principal = identity["principal"].as_str().expect("identity validated");
        // Strict authentication is independent of attribution. Off preserves
        // the original actor and emits no observation after validating identity.
        let actor = if cfg.actor_principal_mode == config::ActorPrincipalMode::Off {
            ctx.actor.clone()
        } else {
            actor_policy::select(
                cfg.actor_principal_mode,
                cli.actor.as_deref(),
                principal,
                cli.command.name(),
                &ctx.now,
            )?
        };
        authenticated_ctx = Ctx {
            now: ctx.now.clone(),
            actor,
            prefix: ctx.prefix.clone(),
            claims: ctx.claims.clone(),
        };
        &authenticated_ctx
    } else {
        ctx
    };
    if matches!(&cli.command, Command::Export(_) | Command::Import(_)) {
        refuse_old_vocabulary(&ledger_label(cfg), remote)?;
    }
    if transfer::selected(&cli.command) {
        return transfer::run(cli, cfg, ctx, remote);
    }
    if let Command::Show(a) = &cli.command {
        if a.operations_log {
            let snapshot = remote.operations_record(&a.ids[0])?;
            let view = engine::view(&snapshot, &a.ids[0])?;
            return show::render(a, vec![view], None, cli.wants_json(), &ctx.now);
        }
    }
    if let Command::Archive(a) = &cli.command {
        return archive_cli::archive(cli.wants_json(), ctx, remote, a);
    }
    if let Command::Unarchive(a) = &cli.command {
        return archive_cli::unarchive(cli.wants_json(), ctx, remote, a);
    }
    if matches!(&cli.command, Command::Ready(a) if a.hauls) {
        remote.pin_haul_reads(cli.legacy_tx())?;
    }
    // A pinned show or list reads only what it prints, as of its pin, instead
    // of every fact of both graphs (about 40 queries on a large board).
    if let (Some(at), Command::Show(_) | Command::List(_)) = (cli.legacy_tx(), &cli.command) {
        remote.pin_reads(at);
    }
    match &cli.command {
        Command::Export(a) => {
            let dir = export_dir(a.to.as_deref(), cfg)?;
            let p = pendant_of(remote)?;
            let changed = store::write_pendant_dir(&dir, &p)?;
            remote_export_outcome(cli.wants_json(), &dir, &p, changed, cfg.graph())
        }
        Command::Import(a) => import_into(cli, ctx, remote, a),
        Command::Sync(_) => Err(SdError::usage(
            "sd sync runs from a local store ([quipu] store) to a [sync] remote; this \
             configuration's primary store is already the remote",
        )),
        _ => remote.with_write_tracking(|remote| dispatch(cli, cfg, ctx, remote)),
    }
}

/// Say that the answer came from a read replica, and how stale it is: on
/// stderr, so stdout and its `--json` shape are unchanged. Text mode gets one
/// `sd:` line; `--json` gets one JSON object line, `{"replica": {...}}`. A
/// failure (a refused write included) carries the notice in its message.
fn with_replica(json: bool, result: Result<Outcome>, r: &replica::Staleness) -> Result<Outcome> {
    match result {
        Ok(mut o) => {
            let line = if json {
                r.to_json().to_string()
            } else {
                format!("sd: {}", r.notice())
            };
            o.stderr = if o.stderr.is_empty() {
                line
            } else {
                format!("{line}\n{}", o.stderr)
            };
            Ok(o)
        }
        Err(mut e) => {
            e.message = format!("{} ({})", e.message, r.notice());
            Err(e)
        }
    }
}

/// The pendant's manifest describes its producer scratch store, not the remote
/// server or a historical transaction. Report the two origins separately and
/// keep an unpinned acquisition explicitly unverified.
fn remote_export_outcome(
    json: bool,
    dir: &std::path::Path,
    p: &pendant::Pendant,
    changed: bool,
    graph: &str,
) -> Result<Outcome> {
    let mut outcome = export_outcome(json, dir, p, changed);
    if json {
        let mut report: serde_json::Value = serde_json::from_str(&outcome.stdout)
            .map_err(|_| SdError::failed("cannot serialize remote export report"))?;
        let manifest: serde_json::Value = serde_json::from_str(
            p.files
                .get(pendant::MANIFEST_JSON)
                .ok_or_else(|| SdError::failed("exported pendant has no manifest"))?,
        )
        .map_err(|_| SdError::failed("exported pendant has an invalid manifest"))?;
        report["source"] = serde_json::json!({
            "graph": graph,
            "pin": null,
            "authority": "unverified",
            "snapshot_consistency": "unproven",
        });
        report["artifact_origin"] = serde_json::json!({
            "scope": manifest["scope"],
            "store_id": manifest["store_id"],
            "tx_anchor": manifest["tx_anchor"],
        });
        outcome.stdout = format!(
            "{}\n",
            serde_json::to_string(&report)
                .map_err(|_| SdError::failed("cannot serialize remote export report"))?
        );
    }
    Ok(with_notes(
        outcome,
        vec!["remote export is unpinned and snapshot consistency is unproven; manifest scope/store/tx describe the local artifact, not an authoritative remote source receipt".into()],
    ))
}

/// A pendant of any backend: load its snapshot into a scratch in-memory store
/// and export that. `export.nt` depends only on the ledger, so this is
/// byte-identical to exporting the store itself.
fn pendant_of(b: &dyn Backend) -> Result<pendant::Pendant> {
    pendant_of_snapshot(&b.snapshot(None)?)
}

/// [`pendant_of`] for a snapshot already read.
fn pendant_of_snapshot(snap: &crate::model::Snapshot) -> Result<pendant::Pendant> {
    // The scratch store's graph name does not appear in export.nt.
    let mut scratch = QuipuBackend::in_memory("https://seeds.local/project/scratch")?;
    let ctx = Ctx {
        now: now(),
        actor: "seeds".into(),
        prefix: String::new(),
        claims: Default::default(),
    };
    sync::import(&mut scratch, &ctx, snap, None, true)?;
    pendant::export(&scratch)
}

fn export_dir(to: Option<&str>, cfg: &Resolved) -> Result<std::path::PathBuf> {
    match (to, &cfg.pendant) {
        (Some(t), _) => Ok(std::path::PathBuf::from(t)),
        (None, Some(p)) => Ok(p.clone()),
        (None, None) => Err(SdError::usage(
            "no pendant directory configured ([pendant] dir); pass --to <dir>",
        )),
    }
}

fn export_outcome(
    json: bool,
    dir: &std::path::Path,
    p: &pendant::Pendant,
    changed: bool,
) -> Outcome {
    let seeds = p
        .export_nt()
        .map(|t| {
            t.lines()
                .filter(|l| l.contains(&format!("<{}>", crate::vocab::term::identifier())))
                .count()
        })
        .unwrap_or(0);
    let hash = p.export_hash().unwrap_or_default();
    let text = format!(
        "{} pendant at {} ({seeds} seeds, export.nt {hash})",
        if changed { "wrote" } else { "unchanged:" },
        dir.display()
    );
    ok(
        json,
        serde_json::json!({
            "status": "ok",
            "dir": dir.display().to_string(),
            "changed": changed,
            "seeds": seeds,
            "export_hash": hash,
            "files": p.files.keys().collect::<Vec<_>>(),
        }),
        text,
        vec![],
    )
}

fn import_into(cli: &Cli, ctx: &Ctx, b: &mut dyn Backend, a: &cli::ImportArgs) -> Result<Outcome> {
    let dir = std::path::Path::new(
        a.dir
            .as_deref()
            .ok_or_else(|| SdError::usage("pendant directory required"))?,
    );
    let p = store::read_pendant_dir(dir)?.ok_or_else(|| {
        SdError::new(
            ErrorKind::NotFound,
            format!(
                "no pendant at {} (no {})",
                dir.display(),
                pendant::EXPORT_NT
            ),
        )
    })?;
    let ledger = pendant::read(&p)?;
    let prefer = match a.prefer.as_deref() {
        Some("pendant") => Some(sync::Prefer::Incoming),
        Some("store") => Some(sync::Prefer::Existing),
        _ => None,
    };
    let r = sync::import(b, ctx, &ledger.snapshot, prefer, a.replace)?;
    let mut warnings = Vec::new();
    if let pendant::Seal::Broken(why) = &ledger.seal {
        warnings.push(format!(
            "the pendant's manifest does not match its data ({why}); its data validated and was used"
        ));
    }
    Ok(ok(
        cli.wants_json(),
        report_json(&r),
        report_text("imported", &r),
        warnings,
    ))
}

fn report_json(r: &sync::Report) -> serde_json::Value {
    serde_json::json!({
        "status": "ok",
        "created": r.created,
        "updated": r.updated,
        "removed": r.removed,
        "unchanged": r.unchanged,
        "comments_added": r.comments_added,
        "tx": r.tx,
        "wrote": r.wrote,
    })
}

fn report_text(verb: &str, r: &sync::Report) -> String {
    format!(
        "{verb}: {} created, {} updated, {} removed, {} unchanged, {} comments added{}",
        r.created.len(),
        r.updated.len(),
        r.removed.len(),
        r.unchanged,
        r.comments_added,
        if r.tx > 0 {
            format!(" (tx {})", r.tx)
        } else {
            String::new()
        }
    )
}

fn run_local(cli: &Cli, cfg: &Resolved, ctx: &Ctx, path: &std::path::Path) -> Result<Outcome> {
    result::request_phase(cli.command.writes());
    if transfer::selected(&cli.command) {
        if cli.command.writes() {
            let mut h = store::open_for_write(path, cfg.graph())?;
            h.backend.set_lane_cap_config(cfg.lane_caps.clone());
            refuse_old_vocabulary(&ledger_label(cfg), &h.backend)?;
            let notes = if let Some(dir) = &cfg.pendant {
                store::hydrate(&mut h.backend, path, dir, ctx)?
            } else {
                Vec::new()
            };
            let outcome = with_notes(transfer::run(cli, cfg, ctx, &mut h.backend)?, notes);
            if let Some(dir) = &cfg.pendant {
                store::export_to_pendant(&h.backend, path, dir)?;
            }
            return Ok(outcome);
        }
        let mut backend = match store::open_for_read(path, cfg.graph())? {
            Some(backend) => backend,
            None if cfg.pendant.is_some() => QuipuBackend::in_memory(cfg.graph())?,
            None => {
                return Err(SdError::new(
                    ErrorKind::NotFound,
                    "transfer requires an existing ledger",
                ))
            }
        };
        refuse_old_vocabulary(&ledger_label(cfg), &backend)?;
        if let Some(dir) = &cfg.pendant {
            backend = store::preview_hydrated(&backend, path, dir, ctx, cfg.graph())?;
        }
        return transfer::run(cli, cfg, ctx, &mut backend);
    }
    match &cli.command {
        Command::Export(a) => {
            let dir = export_dir(a.to.as_deref(), cfg)?;
            let h = store::open_for_write(path, cfg.graph())?;
            refuse_old_vocabulary(&ledger_label(cfg), &h.backend)?;
            let is_configured = cfg.pendant.as_deref() == Some(dir.as_path());
            let p = pendant::export(&h.backend)?;
            let changed = if is_configured {
                store::export_to_pendant(&h.backend, path, &dir)?
            } else {
                store::write_pendant_dir(&dir, &p)?
            };
            return Ok(export_outcome(cli.wants_json(), &dir, &p, changed));
        }
        Command::Import(a) => {
            let mut h = store::open_for_write(path, cfg.graph())?;
            h.backend.set_lane_cap_config(cfg.lane_caps.clone());
            refuse_old_vocabulary(&ledger_label(cfg), &h.backend)?;
            let o = import_into(cli, ctx, &mut h.backend, a)?;
            if let Some(dir) = &cfg.pendant {
                store::export_to_pendant(&h.backend, path, dir)?;
            }
            return Ok(o);
        }
        Command::Sync(a) => return run_sync(cli, cfg, ctx, path, a),
        _ => {}
    }
    if let Some(dir) = &cfg.pendant {
        // Mode 1: reconcile with the pendant, run, export.
        let mut h = store::open_for_write(path, cfg.graph())?;
        h.backend.set_lane_cap_config(cfg.lane_caps.clone());
        if !matches!(&cli.command, Command::Doctor(_)) {
            refuse_old_vocabulary(&ledger_label(cfg), &h.backend)?;
        }
        let notes = store::hydrate(&mut h.backend, path, dir, ctx)?;
        let o = dispatch(cli, cfg, ctx, &mut h.backend)?;
        if cli.command.writes() {
            store::export_to_pendant(&h.backend, path, dir)?;
        }
        return Ok(with_notes(o, notes));
    }
    if cli.command.writes() {
        let mut h = store::open_for_write(path, cfg.graph())?;
        h.backend.set_lane_cap_config(cfg.lane_caps.clone());
        return dispatch(cli, cfg, ctx, &mut h.backend);
    }
    match store::open_for_read(path, cfg.graph())? {
        Some(mut b) => dispatch(cli, cfg, ctx, &mut b),
        None => {
            // Nothing written yet: answer from an empty graph, and say so,
            // so an empty answer is never mistaken for "nothing matched".
            let mut empty = QuipuBackend::in_memory(cfg.graph())?;
            let o = dispatch(cli, cfg, ctx, &mut empty)?;
            Ok(with_notes(
                o,
                vec![format!(
                    "no seeds store at {} yet (it is created on first write)",
                    path.display()
                )],
            ))
        }
    }
}

fn run_sync(
    cli: &Cli,
    cfg: &Resolved,
    ctx: &Ctx,
    path: &std::path::Path,
    a: &cli::SyncArgs,
) -> Result<Outcome> {
    let url = a
        .remote
        .clone()
        .or_else(|| cfg.sync_remote.clone())
        .ok_or_else(|| {
            SdError::usage(
                "sd sync needs a remote: set [sync] remote, SEEDS_SYNC_REMOTE, or --remote",
            )
        })?;
    let from_project = a.remote.is_none() && cfg.sync_remote_from_project;
    let mut remote = remote::RemoteBackend::connect_with_ca(
        &url,
        cfg.graph(),
        token(cfg, &url, from_project)?,
        signer(cfg, &url, from_project)?,
        &cfg.allow_plain_http_hosts,
        cfg.ca_file.as_deref(),
        cfg.ca_sha256.as_deref(),
    )?
    .with_read_token(
        read_token(cfg, &url, from_project)?,
        &cfg.allow_plain_http_hosts,
    )?
    .with_max_write_bytes(cfg.max_write_bytes)
    .with_max_write_clauses(cfg.max_write_clauses);
    remote.set_lane_cap_config(cfg.lane_caps.clone());
    // A sync writes to its remote, which a read replica refuses: say so before
    // the local store is opened or hydrated, so nothing local changes either.
    if let Some(r) = remote.replica() {
        return Err(SdError::refused(format!(
            "the sync remote {url} is a Quipu read replica; nothing was read or written ({})",
            r.notice()
        )));
    }
    // Only now touch the local store: the replica refusal above opened,
    // hydrated and wrote nothing.
    let mut h = store::open_for_write(path, cfg.graph())?;
    h.backend.set_lane_cap_config(cfg.lane_caps.clone());
    refuse_old_vocabulary(&ledger_label(cfg), &h.backend)?;
    let mut notes = Vec::new();
    if let Some(dir) = &cfg.pendant {
        notes.extend(store::hydrate(&mut h.backend, path, dir, ctx)?);
    }
    refuse_old_vocabulary(
        &format!("the quipu server {url} (graph {})", cfg.graph()),
        &remote,
    )?;
    let base_path = store::sync_base_path(path, &url, cfg.graph());
    let base_existed = base_path.exists();
    let base = match std::fs::read_to_string(&base_path) {
        Ok(nt) => {
            let p = pendant::Pendant {
                files: [(pendant::EXPORT_NT.to_string(), nt)].into(),
            };
            pendant::read(&p)
                .map_err(|e| {
                    SdError::failed(format!(
                        "the sync base {} is unreadable ({}); nothing was written. Remove it \
                         only if you want the next sync to treat this remote as new.",
                        base_path.display(),
                        e.message
                    ))
                })?
                .snapshot
        }
        // Only a missing file means "never synced with this remote".
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => crate::model::Snapshot::default(),
        Err(e) => {
            return Err(SdError::failed(format!(
                "cannot read the sync base {}: {e}; nothing was written",
                base_path.display()
            )))
        }
    };
    let p = if a.push_only {
        sync::plan_push(&base, &h.backend, &remote)?
    } else {
        sync::plan_sync(&base, &h.backend, &remote)?
    };
    if a.dry_run || a.status {
        // Read-only: plan from the same merge a sync uses, then stop. Like
        // every command in mode 1, the pendant was reconciled above; nothing
        // else is written (no commit on either side, no sync base, no export).
        let o = if a.status {
            sync_status(
                cli.wants_json(),
                &url,
                base_existed,
                &p,
                a.allow_remote_deletes,
            )
        } else {
            if let Some(refused) = p.refusal(a.allow_remote_deletes) {
                return Err(refused);
            }
            let text = format!(
                "dry run, nothing written\n{}\n{}",
                report_text("local would get", &p.local.1),
                report_text(&format!("remote {url} would get"), &p.remote.1)
            );
            let json = serde_json::json!({
                "status": "ok",
                "dry_run": true,
                "local": report_json(&p.local.1),
                "remote": report_json(&p.remote.1),
            });
            ok(cli.wants_json(), json, text, vec![])
        };
        return Ok(with_notes(o, notes));
    }
    let quiet = cli.quiet;
    let (_, local_r, remote_r) = sync::apply_sync_plan(
        p,
        &mut h.backend,
        &mut remote,
        ctx,
        a.allow_remote_deletes,
        &mut |b| {
            if !quiet {
                eprintln!(
                    "sd: remote batch {}/{} landed: {} item(s), tx {}",
                    b.done, b.planned, b.items, b.tx
                );
            }
        },
    )?;
    // Full sync: both sides now hold this ledger. Push-only: the touched
    // items now agree, and untouched local items still equal the old base;
    // unread remote-only changes remain differences for the next full sync.
    let merged = pendant::export(&h.backend)?;
    store::write_sync_base(
        &base_path,
        &url,
        cfg.graph(),
        merged.export_nt().unwrap_or_default(),
    )?;
    if let Some(dir) = &cfg.pendant {
        store::export_to_pendant(&h.backend, path, dir)?;
    }
    let text = format!(
        "{}\n{}",
        report_text("local", &local_r),
        report_text(&format!("remote {url}"), &remote_r)
    );
    let json = serde_json::json!({
        "status": "ok",
        "local": report_json(&local_r),
        "remote": report_json(&remote_r),
    });
    Ok(with_notes(ok(cli.wants_json(), json, text, vec![]), notes))
}

/// `sd sync --status`: where the local store and the remote stand, from the
/// plan a sync would carry out.
fn sync_status(
    json: bool,
    url: &str,
    base_existed: bool,
    p: &sync::SyncPlan,
    allow_deletes: bool,
) -> Outcome {
    let (lr, rr) = (&p.local.1, &p.remote.1);
    let to_local = !p.local.0.is_empty();
    let to_remote = !p.remote.0.is_empty();
    let state = if !p.conflicts.is_empty() {
        "conflicted"
    } else {
        match (to_remote, to_local) {
            (false, false) => "in-sync",
            (true, false) => "local-ahead",
            (false, true) => "remote-ahead",
            (true, true) => "diverged",
        }
    };
    let removals = lr.removed.len() + rr.removed.len();
    let blocked = p.refusal(allow_deletes).is_some();
    let mut text = format!(
        "{state} with {url}{}\n{}\n{}",
        if base_existed {
            ""
        } else {
            " (never synced: no sync base yet)"
        },
        report_text("local would get", lr),
        report_text("remote would get", rr)
    );
    if !p.conflicts.is_empty() {
        text.push_str(&format!(
            "\n{} conflicting seed(s): {}",
            p.conflicts.len(),
            p.conflicts
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if removals > 0 && !allow_deletes {
        text.push_str(&format!(
            "\n{removals} removal(s) need --allow-remote-deletes"
        ));
    }
    if blocked {
        text.push_str("\na sync now would refuse and write nothing");
    }
    let json_v = serde_json::json!({
        "status": "ok",
        "sync": {
            "state": state,
            "remote_url": url,
            "synced_before": base_existed,
            "conflicts": p.conflicts.iter().map(|c| serde_json::json!({
                "id": c.id, "fields": c.fields,
            })).collect::<Vec<_>>(),
            "removals_need_allow": removals > 0 && !allow_deletes,
            "would_refuse": blocked,
            "local": report_json(lr),
            "remote": report_json(rr),
        },
    });
    ok(json, json_v, text, vec![])
}

/// `sd merge-driver %O %A %B`: merge three versions of a pendant's
/// `export.nt` with [`sync::merge3`] and write the result over `%A`.
///
/// On a conflict it exits 1 (so git marks the file conflicted) and writes a
/// first line that does not parse, followed by the conflicts and our side, so
/// the file cannot be committed and loaded by accident: sd refuses it until a
/// person resolves it.
fn merge_driver(a: &cli::MergeDriverArgs) -> Result<Outcome> {
    let read = |p: &str| {
        std::fs::read_to_string(p).map_err(|e| SdError::failed(format!("cannot read {p}: {e}")))
    };
    let snap = |text: &str| -> Result<crate::model::Snapshot> {
        Ok(crate::model::Snapshot::from_subjects(
            &pendant::parse_ntriples(text)?,
        ))
    };
    let (base_t, ours_t, theirs_t) = (read(&a.base)?, read(&a.ours)?, read(&a.theirs)?);
    let m = sync::merge3_named(
        &snap(&base_t)?,
        &snap(&ours_t)?,
        &snap(&theirs_t)?,
        sync::Sides {
            a: "ours",
            b: "theirs",
        },
    );
    if !m.conflicts.is_empty() {
        let mut out = format!(
            "<<<<<<< sd merge-driver: {} conflicting seed(s). Resolve with sd on either branch and merge again, or edit this file to one valid ledger.\n",
            m.conflicts.len()
        );
        for c in &m.conflicts {
            out.push_str(&format!("# {}: {}\n", c.id, c.fields.join("; ")));
        }
        out.push_str(&ours_t);
        std::fs::write(&a.ours, out)
            .map_err(|e| SdError::failed(format!("cannot write {}: {e}", a.ours)))?;
        return Err(sync::conflict_error(
            "merge",
            &m.conflicts,
            "The file is marked conflicted.",
        ));
    }
    let mut scratch = QuipuBackend::in_memory("https://seeds.local/project/scratch")?;
    let ctx = Ctx {
        now: now(),
        actor: "seeds".into(),
        prefix: String::new(),
        claims: Default::default(),
    };
    sync::import(&mut scratch, &ctx, &m.merged, None, true)?;
    let merged = pendant::export(&scratch)?;
    std::fs::write(&a.ours, merged.export_nt().unwrap_or_default())
        .map_err(|e| SdError::failed(format!("cannot write {}: {e}", a.ours)))?;
    Ok(Outcome::default())
}

/// " (tx N)" when the store reported a transaction (a quipu server does not).
/// `2026-09-30T14:00:00-04:00` -> `2026-09-30T18:00:00Z`, so a git date
/// compares correctly against the ledger's UTC instants.
fn to_utc(d: &str) -> Option<String> {
    let (base, sign, off) = if let Some(i) = d.rfind(['+', '-']).filter(|i| *i >= 19) {
        (&d[..19], if &d[i..=i] == "-" { 1 } else { -1 }, &d[i + 1..])
    } else {
        return d
            .ends_with('Z')
            .then(|| format!("{}Z", &d[..19.min(d.len())]));
    };
    let (h, m) = off.split_once(':')?;
    let shift = sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60);
    let t = engine::parse_until(&format!("{base}Z"), &format!("{base}Z")).ok()?;
    let secs = if shift >= 0 {
        format!("+{}m", shift / 60)
    } else {
        String::new()
    };
    if shift >= 0 {
        engine::parse_until(&secs, &t).ok()
    } else {
        engine::parse_since(&format!("+{}m", -shift / 60), &t).ok()
    }
}

fn tx_note(tx: u64) -> String {
    if tx > 0 {
        format!(" (tx {tx})")
    } else {
        String::new()
    }
}

fn read_text(path: &str) -> Result<String> {
    if path == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
            .map_err(|e| SdError::usage(format!("cannot read stdin: {e}")))?;
        return Ok(s);
    }
    std::fs::read_to_string(path).map_err(|e| {
        let missing = e.kind() == std::io::ErrorKind::NotFound;
        SdError::usage(format!("cannot read {path}: {e}")).with_details(
            json!({"phase":"INPUT", "category":if missing {"MISSING_INPUT"} else {"VALIDATION"}}),
        )
    })
}

fn split_csv(s: &Option<String>) -> Vec<String> {
    s.as_deref()
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The writer's self-asserted attribution: `--agent-name`/`--harness`/`--model`,
/// else `SEEDS_AGENT_NAME`/`SEEDS_HARNESS`/`SEEDS_MODEL`, else br's
/// `BR_AGENT_NAME`/`BR_HARNESS`/`BR_MODEL` (so a harness that already exports
/// them for br attributes sd writes too). A flag on a verb that writes nothing
/// would record nothing, so it is refused; the environment is ambient and is
/// simply unused by reads.
fn claims(cli: &Cli) -> Result<crate::backend::Claims> {
    let flags = [&cli.agent_name, &cli.harness, &cli.model, &cli.session];
    let planned_session = matches!(&cli.command, Command::Rescope { dry_run: true, .. })
        && [&cli.agent_name, &cli.harness, &cli.model]
            .iter()
            .all(|f| f.is_none());
    if !cli.command.writes() && flags.iter().any(|f| f.is_some()) && !planned_session {
        return Err(SdError::usage(
            "--agent-name/--harness/--model/--session attribute a write; this verb writes nothing",
        ));
    }
    let pick = |flag: &Option<String>, ours: &str, br: &str| {
        flag.clone()
            .or_else(|| std::env::var(ours).ok())
            .or_else(|| std::env::var(br).ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    Ok(crate::backend::Claims {
        agent_name: pick(&cli.agent_name, "SEEDS_AGENT_NAME", "BR_AGENT_NAME"),
        harness: pick(&cli.harness, "SEEDS_HARNESS", "BR_HARNESS"),
        model: pick(&cli.model, "SEEDS_MODEL", "BR_MODEL"),
        session: cli
            .session
            .clone()
            .or_else(|| std::env::var("SEEDS_SESSION").ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
    })
}

/// The keys one config file itself sets, flattened to `section.key`, sorted
/// by key. The file is validated first (the same parser resolution uses). A
/// token's value is never shown: `quipu.token` reads "(set)".
fn file_pairs(text: &str, origin: &str) -> Result<Vec<(String, Json)>> {
    config::parse_file(text, origin)?;
    let table: toml::Table =
        toml::from_str(text).map_err(|e| SdError::usage(format!("{origin}: {e}")))?;
    let mut out = Vec::new();
    for (section, v) in &table {
        match v {
            toml::Value::Table(t) => {
                for (k, v) in t {
                    let key = format!("{section}.{k}");
                    // Defence in depth: parse_file refuses a `token` key today
                    // (tokens come from the environment or token_file).
                    let value = if k == "token" {
                        Json::String("(set)".into())
                    } else {
                        serde_json::to_value(v).unwrap_or(Json::Null)
                    };
                    out.push((key, value));
                }
            }
            other => out.push((
                section.clone(),
                serde_json::to_value(other).unwrap_or(Json::Null),
            )),
        }
    }
    Ok(out)
}

/// `--format csv` is list's and search's, `--fields` shapes only it, and it
/// cannot also be `--json`: each would otherwise be ignored, so each is refused.
fn csv_usage(cli: &Cli) -> Result<()> {
    let csv = cli.format.as_deref() == Some("csv");
    let fields = match &cli.command {
        Command::List(a) => Some(&a.fields),
        Command::Search(a) => Some(&a.fields),
        _ => None,
    };
    match fields {
        None if csv => Err(SdError::usage(
            "--format csv is supported on list and search only",
        )),
        Some(Some(_)) if !csv => Err(SdError::usage(
            "--fields shapes --format csv output; add --format csv",
        )),
        _ if csv && cli.json => Err(SdError::usage("--json and --format csv conflict; pick one")),
        Some(Some(f)) => output::csv_fields(f).map(|_| ()),
        _ => Ok(()),
    }
}

/// The text layout `--long`/`--pretty`/`--tree` asked for. They shape text
/// only, so with `--json` or `--format csv` they would do nothing: refused.
fn layout_of(cli: &Cli, long: bool, pretty: bool, tree: bool) -> Result<output::Layout> {
    let layout = match (long, pretty, tree) {
        (true, _, _) => output::Layout::Long,
        (_, true, _) => output::Layout::Pretty,
        (_, _, true) => output::Layout::Tree,
        _ => return Ok(output::Layout::Line),
    };
    if cli.json || cli.format.as_deref() == Some("csv") {
        return Err(SdError::usage(
            "--long/--pretty/--tree lay out text output; they do nothing with --json or --format csv",
        ));
    }
    Ok(layout)
}

/// The CSV for a list or search page, when `--format csv` asked for it.
fn csv_of(
    cli: &Cli,
    seeds: &[crate::model::Seed],
    fields: &Option<String>,
) -> Result<Option<String>> {
    if cli.format.as_deref() != Some("csv") {
        return Ok(None);
    }
    let f = output::csv_fields(fields.as_deref().unwrap_or(output::CSV_DEFAULT))?;
    Ok(Some(output::seeds_csv(seeds, &f)))
}

fn ok(json: bool, value: Json, text: String, warnings: Vec<String>) -> Outcome {
    Outcome {
        code: 0,
        stdout: if json { value.to_string() } else { text },
        stderr: warnings
            .into_iter()
            .map(|w| format!("sd: {w}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// What a create says when other creates took ids it had read as free: which
/// ones, so nobody reads them as this seed, and the id that is stored.
fn lost_ids_note(lost: &[String], stored: &str) -> Option<String> {
    let (first, last) = (lost.first()?, lost.last()?);
    let taken = match lost.len() {
        1 => first.clone(),
        n => format!("{n} ids ({first} to {last})"),
    };
    Some(format!(
        "another create took {taken} at the same moment; this one is stored as {stored}"
    ))
}

/// Where the ledger lives, for a message: the remote and graph, or the
/// store file and graph.
fn ledger_label(cfg: &Resolved) -> String {
    match &cfg.location {
        Location::Store(p) => format!("the store {} (graph {})", p.display(), cfg.graph()),
        Location::Url(u) => format!("the quipu server {u} (graph {})", cfg.graph()),
    }
}

/// The refusal for a ledger holding seeds' old vocabulary (`aegis:WorkItem`,
/// `seeds:revision`), which this build does not read: without it the ledger
/// would read as empty, or a write would split it in two. `found` says what
/// was found: an exact count (doctor) or only that it is there.
fn old_vocabulary(label: &str, found: &str) -> SdError {
    SdError::refused(format!(
        "{label} holds {found} in seeds' OLD vocabulary (aegis:WorkItem / seeds:revision), \
         which sd {} does not read; nothing was read or written. `sd doctor --full` counts it. Migrate \
         it: with the old sd (0.0.x), `sd cutover export --file board.jsonl --store <old \
         store> --graph <graph>`; then with this sd, `sd cutover import --file board.jsonl \
         --store <a NEW store> --graph <graph>`. That export drops any seed already in the \
         new vocabulary in a mixed store; only a pre-0.1.0 sd writing beside 0.1.0 could \
         have made one",
        env!("CARGO_PKG_VERSION")
    ))
}

/// Refuse a ledger that holds old-vocabulary data (one bounded ASK per
/// graph). A check that cannot complete refuses too, keeping the error's
/// kind: it is never read as a clean ledger.
fn refuse_old_vocabulary(label: &str, b: &dyn Backend) -> Result<()> {
    vocabulary_check(label, &mut || b.legacy_present(), &mut std::thread::sleep)
}

/// How long the vocabulary check waits before its one retry after a timeout.
const VOCABULARY_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a failed vocabulary check timed out (quipu's HTTP 408, its own
/// query timeout, or the client's), rather than answering badly.
///
/// A busy read (quipu shed it before starting) is NOT a timeout,
/// whatever status or body it carries: the gate never asks a busy server again.
fn check_timed_out(e: &SdError) -> bool {
    if remote::is_query_busy(e) {
        return false;
    }
    let m = e.message.to_ascii_lowercase();
    m.contains("http 408") || m.contains("query timeout") || m.contains("timed out")
}

/// The old-vocabulary gate around `check` (true: old data present). A
/// timeout is retried ONCE after [`VOCABULARY_RETRY_BACKOFF`]: the first
/// query on a large graph right after a quipu restart can run past the
/// server's query budget while its caches warm. Everything else, and a second
/// timeout, refuses, and each refusal says which of the three it is: old
/// data present, the check timed out, or the check could not be completed
/// (an unreadable answer, or the server could not be asked).
fn vocabulary_check(
    label: &str,
    check: &mut dyn FnMut() -> Result<bool>,
    sleep: &mut dyn FnMut(std::time::Duration),
) -> Result<()> {
    let mut result = check();
    if matches!(&result, Err(e) if check_timed_out(e)) {
        sleep(VOCABULARY_RETRY_BACKOFF);
        result = check();
    }
    match result {
        Ok(false) => Ok(()),
        Ok(true) => Err(old_vocabulary(label, "old-vocabulary data")),
        Err(mut e) if check_timed_out(&e) => {
            e.message = format!(
                "{label}: the old-vocabulary check timed out twice, {}s apart: the store may \
                 be warming up after a restart. Nothing was read or written; retry the \
                 command. ({})",
                VOCABULARY_RETRY_BACKOFF.as_secs(),
                e.message
            );
            Err(e)
        }
        Err(mut e) if remote::is_query_busy(&e) => {
            e.message = format!(
                "{label}: quipu is busy and did not start the old-vocabulary check; nothing \
                 was read or written. Retry the command later. ({})",
                e.message
            );
            Err(e)
        }
        Err(mut e) if e.message.contains("could not be completed") => {
            e.message = format!(
                "{label}: the old-vocabulary check returned an unreadable answer, so the \
                 ledger cannot be shown to be readable; nothing was read or written: {}",
                e.message
            );
            Err(e)
        }
        Err(mut e) => {
            e.message = format!(
                "{label}: the old-vocabulary check could not be completed, so the ledger \
                 cannot be shown to be readable; nothing was read or written: {}",
                e.message
            );
            Err(e)
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DueBackfillPlan {
    schema: u32,
    graph: String,
    priority_days: [u32; 5],
    entries: Vec<engine::DueBackfillEntry>,
}

/// [`dispatch`] for a board read of the push reader, which has no writer.
#[cfg(unix)]
fn dispatch_board_read(cli: &Cli, cfg: &Resolved, ctx: &Ctx, b: &dyn Backend) -> Result<Outcome> {
    refuse_old_vocabulary(&ledger_label(cfg), b)?;
    board_read(cli, ctx, b, cli.legacy_tx())
}

/// The board reads: all a read needs is a shared backend, so the push reader
/// can also run them on a thread that could not write if it tried.
fn board_read(cli: &Cli, ctx: &Ctx, b: &dyn Backend, at: Option<u64>) -> Result<Outcome> {
    let json = cli.wants_json();
    match &cli.command {
        Command::Show(a) => show::run(a, b, at, json, &ctx.now),
        Command::List(a) => {
            let req = engine::ListReq {
                filter: Filter {
                    status: a.status.clone(),
                    issue_type: a.issue_type.clone(),
                    assignee: a.assignee.clone(),
                    unassigned: a.unassigned,
                    labels: a.label.clone(),
                    priority: a.priority.clone(),
                    parent: None,
                    lane: a.lane.clone(),
                    title_contains: a.title_contains.clone(),
                    desc_contains: a.desc_contains.clone(),
                    notes_contains: a.notes_contains.clone(),
                    labels_any: a.label_any.clone(),
                    priority_min: a.priority_min.clone(),
                    priority_max: a.priority_max.clone(),
                    ids: a.id.clone(),
                    overdue_at: a.overdue.then(|| ctx.now.clone()),
                },
                all: a.all,
                limit: a.limit,
                sort: a.sort.clone(),
                offset: a.offset,
                reverse: a.reverse,
                deferred: a.deferred,
                defer_until_present: a.defer_until_present,
                // Only the JSON envelope prints dependent counts.
                skip_dependent_counts: !json,
            };
            let span = list_spans::Span::new();
            let measured = span.backend(b);
            let p = engine::list(&measured, &req, at)?;
            let mut warnings = vec![];
            if p.has_more {
                warnings.push(format!(
                    "list: showing {} of {}; --limit 0 lists all",
                    p.issues.len(),
                    p.total
                ));
            }
            let layout = layout_of(cli, a.long, a.pretty, a.tree)?;
            let mut text = match csv_of(cli, &p.issues, &a.fields)? {
                Some(csv) => csv,
                None => output::page_text_layout(&p, "matching", layout),
            };
            if !json && cli.format.as_deref() != Some("csv") && req.filter.issue_type.is_none() {
                // The footer is advisory: a failed count warns and never fails the listing.
                match engine::hidden_kind_count(
                    &measured,
                    &engine::HiddenKindReq::List(req.clone()),
                    at,
                ) {
                    Ok(n) if n > 0 => {
                        text.push_str(&format!("\n{n} asks/ops hidden (-t ask to show)"))
                    }
                    Ok(_) => {}
                    Err(e) => warnings.push(format!("hidden asks/ops count unavailable: {e}")),
                }
            }
            let outcome = ok(json, output::list_json(&p), text, warnings);
            span.finish();
            Ok(outcome)
        }
        Command::Ready(a) => {
            let assignee = match a.assignee.as_deref() {
                Some("") => Some(ctx.actor.clone()),
                other => other.map(str::to_string),
            };
            let req = engine::ReadyReq {
                filter: Filter {
                    status: None,
                    issue_type: a.issue_type.clone(),
                    assignee,
                    unassigned: a.unassigned,
                    labels: a.label.clone(),
                    priority: a.priority.clone(),
                    parent: a.epic.clone().or_else(|| a.parent.clone()),
                    labels_any: a.label_any.clone(),
                    ..Filter::default()
                },
                limit: a.limit,
                sort: a.sort.clone(),
                include_deferred: a.include_deferred,
                recursive: a.recursive || a.epic.is_some(),
            };
            let (p, bound) = if a.hauls {
                engine::ready_hauls(b, ctx, &req, at)?
            } else {
                (engine::ready(b, ctx, &req, at)?, Default::default())
            };
            let mut warnings = vec![];
            if p.has_more {
                warnings.push(format!(
                    "ready: TRUNCATED to {} of {} ready seeds by --limit",
                    p.issues.len(),
                    p.total
                ));
            }
            let mut text = output::page_text(&p, "ready");
            if !json && !a.hauls && req.filter.issue_type.is_none() {
                // The footer is advisory: a failed count warns and never fails the listing.
                match engine::hidden_kind_count(
                    b,
                    &engine::HiddenKindReq::Ready(req.clone(), ctx.now.clone()),
                    at,
                ) {
                    Ok(n) if n > 0 => {
                        text.push_str(&format!("\n{n} asks/ops hidden (-t ask to show)"))
                    }
                    Ok(_) => {}
                    Err(e) => warnings.push(format!("hidden asks/ops count unavailable: {e}")),
                }
            }
            let mut rows = output::seeds_json(&p.issues);
            for (row, seed) in rows.as_array_mut().into_iter().flatten().zip(&p.issues) {
                if let Some(members) = bound.get(&seed.id) {
                    row["bound_members"] = output::seeds_json(members);
                }
            }
            let marker = if let Some(why) = &p.directive_unavailable {
                warnings.push(format!(
                    "ready: directive ordering is UNAVAILABLE ({why}): this page has the ordinary \
                     order, and work under an operator directive may stand lower than it should"
                ));
                Some("unavailable")
            } else if p.directive_partial {
                warnings.push(
                    "ready: directive ordering is PARTIAL: typed operator Directive links are \
                     UNKNOWN here, so only label evidence ordered this page"
                        .to_string(),
                );
                Some("partial")
            } else {
                None
            };
            if let Some(marker) = marker {
                for row in rows.as_array_mut().into_iter().flatten() {
                    row["directive_ordering"] = serde_json::json!(marker);
                }
            } else if let Some(age) = p.directive_typed_age_s {
                warnings.push(format!(
                    "ready: typed operator Directive links are from a cached side-read {age} s old"
                ));
            }
            Ok(ok(json, rows, text, warnings))
        }
        Command::Blocked(a) => {
            let req = engine::BlockedReq {
                types: a.issue_type.clone(),
                priorities: a.priority.clone(),
                labels: a.label.clone(),
                limit: a.limit,
                lapsed: a.lapsed,
                now: at.is_none().then(|| ctx.now.clone()),
            };
            if a.detailed && json {
                return Err(SdError::usage(
                    "--detailed lays out text output; it does nothing with --json",
                ));
            }
            let page = engine::blocked(b, &req, at)?;
            Ok(ok(
                json,
                output::blocked_json(&page),
                output::blocked_text(&page, a.detailed),
                vec![],
            ))
        }
        _ => Err(SdError::refused("not a board read")),
    }
}

fn dispatch(cli: &Cli, cfg: &Resolved, ctx: &Ctx, b: &mut dyn Backend) -> Result<Outcome> {
    let json = cli.wants_json();
    // Doctor reports an old-vocabulary ledger as a failed check instead.
    if !matches!(&cli.command, Command::Doctor(_)) {
        refuse_old_vocabulary(&ledger_label(cfg), b)?;
    }
    let at = if cli.owner_read() {
        Some(
            b.read_pin()
                .ok_or_else(|| SdError::refused("missing owner pin"))?,
        )
    } else {
        cli.legacy_tx()
    };
    if at.is_some()
        && matches!(
            &cli.command,
            Command::SpecEvents
                | Command::SpecChanges
                | Command::SpecReceipt { .. }
                | Command::SpecQueryDefinition
        )
    {
        return Err(SdError::usage("this spec command reads current delivery state; use show --at for historical item facts"));
    }
    match &cli.command {
        #[cfg(unix)]
        Command::ReadStream { .. } | Command::ReadStreamQuery | Command::AskSettle(_) => Err(SdError::refused("native port is not an ordinary board operation")),
        Command::Rescope { id, spec_file, quote, requester, summary, urgent, dry_run } => {
            use std::io::Read;
            let file = std::fs::File::open(spec_file).map_err(|e| SdError::usage(format!("cannot read spec file: {e}")))?;
            if !file.metadata().map_err(|e| SdError::usage(e.to_string()))?.is_file() {
                return Err(SdError::usage("spec file must be a regular file"));
            }
            let mut bytes = Vec::new();
            file.take(cfg.spec_byte_cap as u64 + 1).read_to_end(&mut bytes)
                .map_err(|e| SdError::usage(format!("cannot read spec file: {e}")))?;
            if bytes.len() > cfg.spec_byte_cap { return Err(SdError::usage("spec exceeds configured byte cap")); }
            let body = String::from_utf8(bytes).map_err(|_| SdError::usage("spec must be UTF-8"))?;
            let req = crate::spec::RescopeReq {
                spec: &body, quote, requester: requester.as_deref().unwrap_or(&ctx.actor),
                summary, urgent: *urgent, dry_run: *dry_run, byte_cap: cfg.spec_byte_cap,
            };
            let (seed, tx) = crate::spec::rescope(b, ctx, id, &req)?;
            let version = crate::spec::version(&seed)?;
            Ok(ok(json, serde_json::json!({"id":id,"version":version,"tx":(!dry_run).then_some(tx),"unacked":true}),
                format!("{id} replaced with SPEC v{version}{}", tx_note(tx)), vec![]))
        }
        Command::Ack { id, version } => {
            let (seed, tx) = crate::spec::ack(b, ctx, id, *version)?;
            Ok(ok(json, serde_json::json!({"id":id,"version":version,"tx":tx,"unacked":crate::spec::unacked(&seed)?}),
                format!("{id} SPEC v{version} acknowledged"), vec![]))
        }
        Command::SpecQueryDefinition => {
            let value: Json = serde_json::from_str(crate::spec::AWARENESS_DEFINITION)
                .map_err(|e| SdError::failed(format!("invalid compiled spec query definition: {e}")))?;
            Ok(ok(json, value, crate::spec::AWARENESS_DEFINITION.to_string(), vec![]))
        }
        Command::SpecState { id } => {
            let snap = if at.is_some() { b.snapshot(at)? } else { b.snapshot_items(std::slice::from_ref(id))? };
            let seed = snap.get(id)?;
            let version = crate::spec::version(seed)?;
            let value = serde_json::json!({"id":id,"version":version,"unacked":crate::spec::unacked(seed)?});
            Ok(ok(json, value.clone(), value.to_string(), vec![]))
        }
        Command::SpecChanges => {
            let value = serde_json::json!({"events":crate::spec::changes(b)?});
            Ok(ok(json, value.clone(), value.to_string(), vec![]))
        }
        Command::SpecEvents => {
            let events = crate::spec::events(b)?;
            let value = serde_json::json!({"events":events});
            Ok(ok(json, value.clone(), value.to_string(), vec![]))
        }
        Command::SpecReceipt { id, version } => {
            let value = serde_json::json!({"event":crate::spec::receipt(b, id, *version)?});
            Ok(ok(json, value.clone(), value.to_string(), vec![]))
        }
        Command::SpecReceiptAck { id, version, receipt } => {
            let tx = crate::spec::receipt_ack(b, ctx, id, *version, receipt)?;
            Ok(ok(json, serde_json::json!({"tx":tx}), format!("{id} spec delivery receipt confirmed"), vec![]))
        }
        Command::DueBackfill { plan_output, apply_plan } => {
            let days = cfg.due_priority_days.ok_or_else(|| SdError::usage("due-backfill requires configured [due_dates] priority_days"))?;
            let graph = cfg.graph.clone().ok_or_else(|| SdError::usage("due-backfill requires a resolved graph"))?;
            if let Some(path) = apply_plan {
                let plan: DueBackfillPlan = serde_json::from_str(&read_text(path)?)
                    .map_err(|e| SdError::usage(format!("invalid backfill plan: {e}")))?;
                if plan.schema != 1 || plan.graph != graph || plan.priority_days != days {
                    return Err(SdError::usage("backfill plan graph/schema/config differs; generate and review a new plan"));
                }
                let (count, tx) = engine::apply_due_backfill(b, ctx, days, &plan.entries)?;
                Ok(ok(json, serde_json::json!({"updated":count,"tx":tx}), format!("updated {count} due dates{}", tx_note(tx)), vec![]))
            } else {
                let plan = DueBackfillPlan { schema:1, graph, priority_days:days, entries:engine::plan_due_backfill(b,days)? };
                let text = serde_json::to_string_pretty(&plan).map_err(|e| SdError::failed(e.to_string()))?;
                if let Some(path) = plan_output {
                    // Never overwrite a previously reviewed packet.
                    use std::io::Write;
                    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)
                        .map_err(|e| SdError::failed(format!("cannot create backfill plan: {e}")))?;
                    file.write_all(text.as_bytes()).map_err(|e| SdError::failed(e.to_string()))?;
                }
                Ok(ok(json, serde_json::to_value(&plan).map_err(|e| SdError::failed(e.to_string()))?, text, vec![]))
            }
        }
        Command::Create(a) if a.file.is_some() => {
            let path = a.file.as_deref().unwrap_or_default();
            let mut items = engine::parse_bulk_markdown(&read_text(path)?)?;
            for item in &mut items { item.req.due_priority_days = cfg.due_priority_days; }
            // The same partial-check warning for every item is one line.
            let mut advice = vec![];
            for (index, item) in items.iter().enumerate() {
                let mut req = item.req.clone();
                for line in intake::check(b, &mut req, &[], None)? {
                    if !advice.contains(&line) { advice.push(line); }
                }
                // Bulk creation is atomic: compare with earlier proposals too,
                // before any seed is written.
                let previous = items[..index].iter().enumerate().map(|(i, p)| crate::model::Seed {
                    id: format!("bulk-{}", i+1), title:p.req.title.clone(), status:"open".into(),
                    ..Default::default()
                }).collect::<Vec<_>>();
                if !crate::intake::name_candidates(&previous, &req.title, req.description.as_deref())?.is_empty() {
                    return Err(SdError::refused(format!("bulk item {} duplicates an earlier proposal; no create sent", index+1)));
                }
            }
            let mut lost = Vec::new();
            let (seeds, tx) = engine::create_many_noting(b, ctx, &items, a.dry_run, &mut lost)?;
            let stored = seeds.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", ");
            advice.extend(lost_ids_note(&lost, &stored));
            let verb = if a.dry_run { "would create" } else { "created" };
            let text = if a.silent {
                seeds.iter().map(|s| s.id.clone()).collect::<Vec<_>>().join("\n")
            } else {
                seeds
                    .iter()
                    .map(|s| format!("{verb} {}{}", output::seed_line(s), tx_note(tx)))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            advice.extend(
                seeds
                    .iter()
                    .filter_map(|s| crate::repo_label::advisory(&s.id, &s.issue_type, &s.labels)),
            );
            Ok(ok(
                json,
                output::with_tx(output::seeds_json(&seeds), (!a.dry_run).then_some(tx)),
                text,
                advice,
            ))
        }
        Command::Create(a) => {
            let title = match (&a.title, &a.title_flag) {
                (Some(_), Some(_)) => {
                    return Err(SdError::usage("give the title once: positional or --title"))
                }
                (Some(t), None) | (None, Some(t)) => t.clone(),
                (None, None) => return Err(SdError::usage("a seed needs a title")),
            };
            let description = match (&a.description, &a.description_file) {
                (Some(_), Some(_)) => {
                    return Err(SdError::usage(
                        "give the description once: --description or --description-file",
                    ))
                }
                (Some(d), None) => Some(d.clone()),
                (None, Some(f)) => Some(read_text(f)?),
                (None, None) => None,
            };
            let mut req = engine::CreateReq {
                intake_comment: None,
                extra: vec![],
                due_priority_days: cfg.due_priority_days,
                title,
                description,
                issue_type: a.issue_type.clone(),
                unblocks: a.unblocks.clone(),
                default: a.default.clone(),
                expires_at: a.expires_at.clone(),
                priority: a.priority.clone(),
                assignee: a.assignee.clone(),
                owner: a.owner.clone(),
                acceptance_criteria: a.acceptance_criteria.clone(),
                external_ref: a.external_ref.clone(),
                due: resolve_due(&a.due, &ctx.now)?,
                estimate: a.estimate.clone(),
                labels: split_csv(&a.labels),
                parent: a.parent.clone(),
                slug: a.slug.clone(),
                agent_context: agent_context::resolve(&a.agent_context)?,
                ephemeral: a.ephemeral,
                deps: split_csv(&a.deps),
                workflow_run: a.workflow_run.clone(),
                step: a.step.clone(),
                visit: a.visit,
                status: a.status.clone(),
                reason: a.reason.clone(),
                defer: a.defer.clone(),
                dry_run: a.dry_run,
            };
            let mut preview = req.clone();
            preview.dry_run = true;
            // Phase wall times, printed when the create is slow or fails.
            let span = create_spans::Span::new(
                a.dry_run,
                std::env::var_os("SEEDS_CREATE_SPANS").is_some_and(|v| v == "1"),
            );
            let validated = create_spans::phase("validate", || engine::create_outcome(b, ctx, &preview))?;
            // Started before the duplicate gate so its /hybrid_search runs
            // alongside /resolve (aegis-n0wc); collected after the create.
            let directive = if validated.existed || a.silent {
                intake::DirectiveHint::Skip
            } else {
                intake::start_directive_hint(b, &req)
            };
            create_spans::directive_mode(directive.mode());
            let mut dupes = None;
            if !validated.existed {
                let mode = intake::HintMode {
                    now: &ctx.now,
                    strict: a.strict,
                    distinct_from: &a.distinct_from,
                    existing: None,
                };
                dupes = intake::admit(b, &mut req, &a.new_despite, a.because.as_deref(), Some(&mode))?;
            }
            let mut lost = Vec::new();
            let engine::Created { seed, tx, existed } = if validated.existed {
                validated
            } else {
                create_spans::phase("create", || {
                    engine::create_outcome_noting(b, ctx, &req, &mut lost)
                })?
            };
            let text = if a.silent {
                seed.id.clone()
            } else if a.dry_run {
                format!("would create {}", output::seed_line(&seed))
            } else if existed {
                format!(
                    "exists {} (this run and step already created it)",
                    output::seed_line(&seed)
                )
            } else {
                format!("created {}{}", output::seed_line(&seed), tx_note(tx))
            };
            // null when there is no transaction to pin with --at: a dry run, a
            // keyed create whose seed already existed, or a remote store (tx 0:
            // quipu's /update returns no transaction id, aegis-xajsgn).
            let tx = (!a.dry_run && !existed && tx != 0).then_some(tx);
            let mut hints = match (&dupes, existed) {
                (Some((found, unknown)), false) => crate::intake::hint_lines(found, unknown.as_deref(), crate::intake::HintContext::Create),
                _ => vec![],
            };
            hints.extend(lost_ids_note(&lost, &seed.id));
            let directive = create_spans::phase("directive_wait", || intake::finish_directive_hint(b, directive));
            if !(existed || a.silent) { hints.extend(directive); }
            if !existed {
                hints.extend(crate::repo_label::advisory(&seed.id, &seed.issue_type, &seed.labels));
            }
            span.finish(cli.quiet);
            Ok(ok(json, output::with_tx(seed.to_json(), tx), text, hints))
        }
        Command::Q(a) => {
            let mut req = engine::CreateReq {
                due_priority_days: cfg.due_priority_days,
                title: a.title.join(" "),
                description: a.description.clone(),
                issue_type: a.issue_type.clone(),
                priority: a.priority.clone(),
                labels: a.labels.iter().flat_map(|l| split_csv(&Some(l.clone()))).collect(),
                parent: a.parent.clone(),
                estimate: a.estimate.clone(),
                ..engine::CreateReq::default()
            };
            let mut preview = req.clone();
            preview.dry_run = true;
            engine::create_outcome(b, ctx, &preview)?;
            let directive = intake::start_directive_hint(b, &req);
            let mut hints = intake::check(b, &mut req, &[], None)?;
            let mut lost = Vec::new();
            let engine::Created { seed, tx, .. } =
                engine::create_outcome_noting(b, ctx, &req, &mut lost)?;
            hints.extend(lost_ids_note(&lost, &seed.id));
            let value = serde_json::json!({"id": seed.id, "title": seed.title, "tx": tx});
            hints.extend(intake::finish_directive_hint(b, directive));
            Ok(ok(json, value, seed.id.clone(), hints))
        }
        Command::Show(_) | Command::List(_) | Command::Ready(_) | Command::Blocked(_) => {
            board_read(cli, ctx, b, at)
        }
        Command::Search(a) => {
            let req = engine::SearchReq {
                query: a.query.clone(),
                any: a.any,
                full: a.full,
                filter: Filter {
                    status: a.status.clone(),
                    issue_type: a.issue_type.clone(),
                    assignee: a.assignee.clone(),
                    unassigned: a.unassigned,
                    labels: a.label.clone(),
                    priority: a.priority.clone(),
                    parent: None,
                    lane: a.lane.clone(),
                    title_contains: a.title_contains.clone(),
                    desc_contains: a.desc_contains.clone(),
                    notes_contains: a.notes_contains.clone(),
                    labels_any: a.label_any.clone(),
                    priority_min: a.priority_min.clone(),
                    priority_max: a.priority_max.clone(),
                    ids: a.id.clone(),
                    overdue_at: a.overdue.then(|| ctx.now.clone()),
                },
                all: a.all,
                limit: a.limit,
                sort: a.sort.clone(),
                offset: a.offset,
                reverse: a.reverse,
                deferred: a.deferred,
            };
            let r = engine::search(b, &req, at)?;
            let layout = layout_of(cli, a.long, a.pretty, a.tree)?;
            let text = match csv_of(cli, &r.page.issues, &a.fields)? {
                Some(csv) => {
                    eprintln!("{}", output::search_scope(&r));
                    if !r.full { eprintln!("dependency/dependent counts: not computed (--full for exact counts)"); }
                    csv
                }
                None => output::search_text(&r, &a.query, layout),
            };
            Ok(ok(json, output::search_json(&r), text, vec![]))
        }
        Command::Stats(a) => {
            let req = engine::StatsReq {
                by_type: a.by_type,
                by_priority: a.by_priority,
                by_assignee: a.by_assignee,
                by_label: a.by_label,
                // br: activity is on unless --no-activity.
                activity_hours: (!a.no_activity).then(|| a.activity_hours.unwrap_or(24)),
            };
            let st = engine::stats(b, ctx, req, at)?;
            Ok(ok(
                json,
                output::stats_json(&st),
                output::stats_text(&st),
                vec![],
            ))
        }
        Command::Graph(a) => {
            let graphs = match &a.issue {
                Some(id) if !a.all => vec![engine::graph(b, id, a.dependencies, at)?],
                _ => engine::graph_all(b, at)?,
            };
            let node = |n: &engine::GraphNode| {
                serde_json::json!({"id": n.seed.id, "title": n.seed.title, "status": n.seed.status,
                                   "priority": n.seed.priority, "depth": n.depth,
                                   "external_blockers":crate::blockers::display(b, &n.seed, at)})
            };
            let one = |g: &engine::Graph| {
                serde_json::json!({"nodes": g.nodes.iter().map(node).collect::<Vec<_>>(),
                                   "edges": g.edges.iter().map(|(f, t)| [f, t]).collect::<Vec<_>>()})
            };
            let value = if a.all {
                serde_json::json!({"total_components": graphs.len(),
                                   "total_nodes": graphs.iter().map(|g| g.nodes.len()).sum::<usize>(),
                                   "components": graphs.iter().map(|g| {
                    let mut o = one(g);
                    o["roots"] = serde_json::json!(g.roots);
                    o
                }).collect::<Vec<_>>()})
            } else {
                let g = &graphs[0];
                let mut o = one(g);
                o["root"] = serde_json::json!(g.roots[0]);
                o["count"] = serde_json::json!(g.nodes.len());
                o
            };
            if a.dot {
                let mut lines = vec!["digraph dependencies {".to_string(),
                    "    node [shape=box, style=\"rounded,filled\", fontname=\"sans-serif\"];".into()];
                for g in &graphs {
                    for n in &g.nodes {
                        lines.push(format!(
                            "    {:?} [label={:?}];",
                            n.seed.id,
                            format!("{}\n{} [P{}]", n.seed.id, n.seed.title, n.seed.priority)
                        ));
                    }
                    for n in &g.nodes {
                        if let Ok(ledger) = crate::blockers::load(&n.seed) {
                            for blocker in ledger.blockers.values() {
                                let state = crate::blockers::condition::observe(b, blocker, at);
                                lines.push(format!("    {:?} [shape=ellipse,label={:?}];", blocker.iri, format!("{} {:?}", blocker.iri, state)));
                                lines.push(format!("    {:?} -> {:?};", n.seed.id, blocker.iri));
                            }
                        }
                    }
                    for (f, t) in &g.edges {
                        lines.push(format!("    {f:?} -> {t:?};"));
                    }
                }
                lines.push("}".into());
                return Ok(ok(false, Json::Null, lines.join("\n"), vec![]));
            }
            let mut lines = Vec::new();
            for g in &graphs {
                if !a.all && g.nodes.len() <= 1 && !g.nodes.iter().any(|n| crate::blockers::has_metadata(&n.seed)) {
                    let what = if a.dependencies { "dependencies" } else { "dependents" };
                    lines.push(format!("no {what} for {}", g.roots[0]));
                    continue;
                }
                for n in &g.nodes {
                    lines.push(if a.compact {
                        format!("{} {} [{}] depth {}", n.seed.id, n.seed.title, n.seed.status, n.depth)
                    } else {
                        format!("{}{}", "  ".repeat(n.depth), output::seed_line(&n.seed))
                    });
                    if crate::blockers::has_metadata(&n.seed) {
                        lines.push(format!("  external blockers: {}", crate::blockers::display(b, &n.seed, at)));
                    }
                }
                if a.all {
                    lines.push(String::new());
                }
            }
            Ok(ok(json, value, lines.join("\n").trim_end().to_string(), vec![]))
        }
        Command::History { id, .. } => {
            if at.is_some() {
                return Err(SdError::usage("history lists every version; it takes no --at"));
            }
            // A routed project's transactions are local to its owner.
            let owner = b.routed_history_owner()?;
            let entries = match engine::history(b, id) {
                Err(e) if owner.is_some() => return Err(routed_precutover_refusal(id, e)),
                other => other?,
            };
            // wu's triage ruling: history NAMES its meaning, because br's verb of
            // the same name manages local backup files.
            let meaning = "transaction history: every version of the seed in quipu, \
                           with the tx that wrote it (read any one with --at <tx>); \
                           not br's local backup files";
            let mut value = serde_json::json!({
                "meaning": meaning,
                "id": id,
                "versions": entries.iter().map(|e| {
                    let mut o = e.seed.to_json();
                    o["tx"] = serde_json::json!(e.tx);
                    o["changes"] = serde_json::json!(e.changes);
                    if let Some(c) = &e.claims {
                        o["claimed"] = serde_json::json!({
                            "agent_name": c.agent_name,
                            "harness": c.harness,
                            "model": c.model,
                            "session": c.session,
                            "source_kind": "declared",
                        });
                    }
                    o
                }).collect::<Vec<_>>(),
            });
            if let Some(owner) = owner {
                // Each version's tx is this owner's local_tx.
                value["owner"] = owner;
            }
            let mut lines = vec![format!("{id}: {meaning}")];
            for e in &entries {
                lines.push(format!(
                    "tx {}  revision {}  {}  {}",
                    e.tx, e.seed.revision, e.seed.updated_at, e.seed.status
                ));
                if e.changes.is_empty() && e.seed.revision == 1 {
                    lines.push("  created".into());
                }
                lines.extend(e.changes.iter().map(|c| format!("  {c}")));
                if let Some(c) = &e.claims {
                    let parts: Vec<String> = [
                        ("agent", &c.agent_name),
                        ("harness", &c.harness),
                        ("model", &c.model),
                        ("session", &c.session),
                    ]
                    .iter()
                    .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}")))
                    .collect();
                    lines.push(format!("  claimed (self-asserted, unverified): {}", parts.join(" ")));
                }
            }
            Ok(ok(json, value, lines.join("\n"), vec![]))
        }
        Command::Changelog(a) => {
            let git_date = |rev: &str| -> Result<String> {
                let o = std::process::Command::new("git")
                    .args(["log", "-1", "--format=%cI", rev, "--"])
                    .output()
                    .map_err(|e| SdError::failed(format!("cannot run git: {e}")))?;
                let d = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if !o.status.success() || d.is_empty() {
                    return Err(SdError::usage(format!("git does not know {rev:?}")));
                }
                // git gives a local offset; the ledger's instants are UTC.
                Ok(to_utc(&d).unwrap_or(d))
            };
            let since = match (&a.since, &a.since_tag, &a.since_commit) {
                (Some(s), _, _) => Some(engine::parse_since(s, &ctx.now)?),
                (_, Some(t), _) => Some(git_date(&format!("refs/tags/{t}"))?),
                (_, _, Some(c)) => Some(git_date(c)?),
                _ => None,
            };
            let groups = engine::changelog(b, since.as_deref(), at)?;
            let total: usize = groups.iter().map(|g| g.issues.len()).sum();
            let value = serde_json::json!({
                "since": since.clone().unwrap_or_else(|| "all".into()),
                "until": ctx.now,
                "total_closed": total,
                "groups": groups.iter().map(|g| serde_json::json!({
                    "issue_type": g.issue_type, "label": g.label,
                    "issues": g.issues.iter().map(|s| serde_json::json!({
                        "id": s.id, "title": s.title, "priority": format!("P{}", s.priority),
                        "closed_at": s.closed_at,
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            });
            let mut lines = vec![format!(
                "Changelog since {} ({total} closed seed{}):",
                since.as_deref().unwrap_or("all"),
                if total == 1 { "" } else { "s" }
            )];
            for g in &groups {
                lines.push(String::new());
                lines.push(format!("{}:", g.label));
                lines.extend(
                    g.issues
                        .iter()
                        .map(|s| format!("- [P{}] {} {}", s.priority, s.id, s.title)),
                );
            }
            Ok(ok(json, value, lines.join("\n"), vec![]))
        }
        Command::Lint(a) => {
            let results = engine::lint(b, &a.ids, a.issue_type.as_deref(), a.status.as_deref(), at)?;
            let warnings: usize = results.iter().map(|r| r.missing.len()).sum();
            let value = serde_json::json!({
                "total": warnings,
                "issues": results.len(),
                "results": results.iter().map(|r| serde_json::json!({
                    "id": r.seed.id, "title": r.seed.title, "type": r.seed.issue_type,
                    "missing": r.missing.iter().map(|(s, _)| s).collect::<Vec<_>>(),
                    "warnings": r.missing.len(),
                    "suggestions": r.missing.iter()
                        .map(|(s, h)| serde_json::json!({"section": s, "hint": h}))
                        .collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            });
            let text = if results.is_empty() {
                "no template warnings".to_string()
            } else {
                let mut lines = vec![format!(
                    "Template warnings ({} seed{}, {warnings} warning{}):",
                    results.len(),
                    if results.len() == 1 { "" } else { "s" },
                    if warnings == 1 { "" } else { "s" }
                )];
                for r in &results {
                    lines.push(String::new());
                    lines.push(format!("{} [{}]: {}", r.seed.id, r.seed.issue_type, r.seed.title));
                    lines.extend(r.missing.iter().map(|(s, h)| format!("  missing: {s} - {h}")));
                }
                lines.join("\n")
            };
            Ok(ok(json, value, text, vec![]))
        }
        Command::Orphans { details, fix } => {
            let out = std::process::Command::new("git")
                .args(["log", "--format=%h%x1f%H%x1f%s%x1f%b%x1e"])
                .output()
                .map_err(|e| SdError::failed(format!("cannot run git: {e}")))?;
            let in_repo = std::process::Command::new("git")
                .args(["rev-parse", "--is-inside-work-tree"])
                .output()
                .is_ok_and(|o| o.status.success());
            if !in_repo {
                return Err(SdError::usage(
                    "orphans reads git history; run it inside a git repository",
                ));
            }
            // A repository with no commits yet has an empty history, not an
            // error: `git log` fails there, and the answer is [].
            let log = if out.status.success() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                String::new()
            };
            let mut full: std::collections::BTreeMap<String, String> = Default::default();
            let commits: Vec<engine::CommitText> = log
                .split('\x1e')
                .filter_map(|r| {
                    let mut f = r.trim_start_matches('\n').splitn(4, '\x1f');
                    let (h, hh, s, b) = (f.next()?, f.next()?, f.next()?, f.next().unwrap_or(""));
                    full.insert(h.to_string(), hh.to_string());
                    Some((h.to_string(), s.to_string(), b.trim().to_string()))
                })
                .filter(|c| !c.0.is_empty())
                .collect();
            let found = engine::orphans(b, &commits, at)?;
            // --fix: br's interactive close, one seed at a time. Only an
            // explicit yes closes; EOF and anything else skip, so a script
            // with no input changes nothing.
            let mut fixed: std::collections::BTreeMap<String, &'static str> = Default::default();
            let mut fix_lines = Vec::new();
            if *fix {
                use std::io::{BufRead, Write};
                let stdin = std::io::stdin();
                let mut input = stdin.lock();
                for (s, _) in &found {
                    eprint!("Close {} ({})? [y/N] ", s.id, s.title);
                    let _ = std::io::stderr().flush();
                    let mut answer = String::new();
                    let yes = input.read_line(&mut answer).is_ok_and(|n| n > 0)
                        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
                    if !yes {
                        eprintln!();
                        fixed.insert(s.id.clone(), "skipped");
                        fix_lines.push(format!("skipped {}", s.id));
                        continue;
                    }
                    let (closed, tx, _) = engine::close_as(
                        b,
                        ctx,
                        std::slice::from_ref(&s.id),
                        Some("Implemented (detected by orphans scan)"),
                        None,
                        false,
                        None,
                    )?;
                    fixed.insert(s.id.clone(), "closed");
                    for c in &closed {
                        fix_lines.push(format!("closed {}{}", output::seed_line(c), tx_note(tx)));
                    }
                }
            }
            let value = serde_json::Value::Array(
                found
                    .iter()
                    .map(|(s, c)| {
                        let mut o = serde_json::json!({"issue_id": s.id, "title": s.title,
                            "status": s.status, "latest_commit": c.0,
                            "latest_commit_message": c.1});
                        if *details {
                            o["commit_hash"] = serde_json::json!(full.get(&c.0));
                            o["commit_body"] = serde_json::json!(c.2);
                        }
                        if let Some(f) = fixed.get(&s.id) {
                            o["fix"] = serde_json::json!(f);
                        }
                        o
                    })
                    .collect(),
            );
            let text = if found.is_empty() {
                "no open seeds are mentioned in commits".to_string()
            } else {
                let mut lines = vec![format!(
                    "Orphan seeds ({} open/in_progress mentioned in commits):",
                    found.len()
                )];
                for (i, (s, c)) in found.iter().enumerate() {
                    lines.push(format!("{}. [{}] {} {}", i + 1, s.status, s.id, s.title));
                    if *details {
                        lines.push(format!("   {} {}", c.0, c.1));
                    }
                }
                lines.join("\n")
            };
            let text = if fix_lines.is_empty() {
                text
            } else {
                format!("{text}\n{}", fix_lines.join("\n"))
            };
            Ok(ok(json, value, text, vec![]))
        }
        Command::Stale(a) => {
            let seeds = engine::stale(b, ctx, a.days, &a.status, at)?;
            let text = if seeds.is_empty() {
                format!("no seeds untouched for {} days", a.days)
            } else {
                seeds
                    .iter()
                    .map(|s| format!("{}  (updated {})", output::seed_line(s), s.updated_at))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(ok(json, output::seeds_json(&seeds), text, vec![]))
        }
        Command::Count(a) => {
            let shorthands: Vec<&str> = [
                (a.by_status, "status"),
                (a.by_priority, "priority"),
                (a.by_type, "type"),
                (a.by_assignee, "assignee"),
                (a.by_label, "label"),
            ]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, by)| *by)
            .collect();
            let by = match (a.by.clone(), shorthands.as_slice()) {
                (by, []) => by,
                (None, [one]) => Some((*one).to_string()),
                _ => {
                    return Err(SdError::usage(
                        "group by one thing: --by X or a single --by-X flag",
                    ))
                }
            };
            let req = engine::CountReq {
                filter: Filter {
                    status: a.status.clone(),
                    issue_type: a.issue_type.clone(),
                    assignee: a.assignee.clone(),
                    unassigned: a.unassigned,
                    priority: a.priority.clone(),
                    title_contains: a.title_contains.clone(),
                    ..Filter::default()
                },
                by,
                include_closed: a.include_closed,
            };
            let c = engine::count(b, &req, at)?;
            Ok(ok(
                json,
                output::count_json(&c),
                output::count_text(&c),
                vec![],
            ))
        }
        Command::Dupes { command } => intake::dupes(b, ctx, command.as_ref(), json),
        Command::Update(a) => {
            let req = engine::UpdateReq {
                title: a.title.clone(),
                description: match &a.description_file {
                    Some(f) => Some(read_text(f)?),
                    None => a.description.clone(),
                },
                notes: a.notes.clone(),
                design: a.design.clone(),
                agent_context: agent_context::resolve(&a.agent_context)?,
                acceptance_criteria: a.acceptance_criteria.clone(),
                external_ref: a.external_ref.clone(),
                check_acceptance: a.check_acceptance.clone(),
                uncheck_acceptance: a.uncheck_acceptance.clone(),
                add_acceptance: a.add_acceptance.clone(),
                due: resolve_due(&a.due, &ctx.now)?,
                if_revision: a.if_revision,
                if_closed_children: a.if_closed_children.as_deref().map(|raw| {
                    serde_json::from_str(raw).map_err(|_| SdError::usage("--if-closed-children requires a JSON array of child IDs"))
                }).transpose()?,
                rank: a.rank.clone(),
                lane: a.lane.clone(),
                icebox_reason: a.icebox_reason.clone(),
                icebox_review: a.icebox_review.clone(),
                before: a.before.clone(),
                after: a.after.clone(),
                estimate: a.estimate.clone(),
                owner: a.owner.clone(),
                status: a.status.clone(),
                priority: a.priority.clone(),
                assignee: a.assignee.clone(),
                claim: a.claim,
                add_labels: a.add_label.clone(),
                remove_labels: a.remove_label.clone(),
                defer: a.defer.clone(),
                workflow_run: a.workflow_run.clone(),
                issue_type: a.issue_type.clone(),
                unblocks: a.unblocks.clone(),
                default: a.default.clone(),
                expires_at: a.expires_at.clone(),
                set_labels: (!a.set_labels.is_empty()).then(|| a.set_labels.clone()),
                parent: a.parent.clone(),
                transition_comment: a.transition_comment.clone(),
                force: a.force,
            };
            let (seeds, tx) = engine::update(b, ctx, &a.ids, &req)?;
            let text = seeds
                .iter()
                .map(|s| format!("updated {}{}", output::seed_line(s), tx_note(tx)))
                .collect::<Vec<_>>()
                .join("\n");
            // A title or description edit re-runs duplicate hints (8dda.12);
            // the edit is already written, so a failure is only a warning.
            let mut warnings = vec![];
            if req.title.is_some() || req.description.is_some() {
                for s in &seeds {
                    match intake::rehint(b, ctx, s) {
                        Ok(lines) => warnings.extend(lines.into_iter().map(|l| format!("{}: {l}", s.id))),
                        Err(e) => warnings.push(format!("{}: duplicate hints UNKNOWN ({}); the update was not affected", s.id, e.message)),
                    }
                }
            }
            Ok(ok(
                json,
                output::with_tx(output::seeds_json(&seeds), Some(tx)),
                text,
                warnings,
            ))
        }
        Command::Close(a) => {
            if a.suggest_next && a.ids.len() != 1 {
                return Err(SdError::usage("--suggest-next works with a single seed id"));
            }
            let (seeds, tx, warnings) = engine::close_as(
                b,
                ctx,
                &a.ids,
                a.reason.as_deref(),
                a.outcome.as_deref(),
                a.force,
                a.transition_comment.as_deref(),
            )?;
            let mut text = seeds
                .iter()
                .map(|s| format!("closed {}{}", output::seed_line(s), tx_note(tx)))
                .collect::<Vec<_>>()
                .join("\n");
            if !a.suggest_next {
                return Ok(ok(
                    json,
                    output::with_tx(output::seeds_json(&seeds), Some(tx)),
                    text,
                    warnings,
                ));
            }
            let freed = engine::unblocked_by(b, &a.ids[0])?;
            if freed.is_empty() {
                text.push_str("\nunblocked nothing");
            } else {
                text.push_str(&format!("\nunblocked {}:", freed.len()));
                for s in &freed {
                    text.push_str(&format!("\n  {}", output::seed_line(s)));
                }
            }
            let value = serde_json::json!({
                "closed": output::seeds_json(&seeds),
                "unblocked": freed.iter().map(|s| serde_json::json!({
                    "id": s.id, "title": s.title, "priority": s.priority,
                })).collect::<Vec<_>>(),
                "tx": tx,
            });
            Ok(ok(json, value, text, warnings))
        }
        Command::Delete(a) => {
            let mut ids = a.ids.clone();
            if let Some(path) = &a.from_file {
                ids.extend(
                    read_text(path)?
                        .lines()
                        .map(|l| l.split('#').next().unwrap_or("").trim())
                        .filter(|l| !l.is_empty())
                        .map(str::to_string),
                );
            }
            if ids.is_empty() {
                return Err(SdError::usage("delete: no ids given (the --from-file file has none)"));
            }
            let r = engine::delete(b, ctx, &ids, &a.reason, a.cascade, a.force, a.dry_run)?;
            let value = if r.preview {
                serde_json::json!({"preview": true, "would_delete": r.deleted,
                                   "cascade_delete": r.cascade,
                                   "blocked_dependents": r.blocked_dependents,
                                   "orphaned_issues": r.orphaned})
            } else {
                serde_json::json!({"deleted": r.deleted, "deleted_count": r.deleted.len(),
                                   "dependencies_removed": 0, "labels_removed": 0,
                                   "events_removed": 0, "references_updated": 0,
                                   "orphaned_issues": r.orphaned, "tx": r.tx})
            };
            let mut warnings = vec![];
            let text = if r.preview {
                if !a.dry_run {
                    warnings.push(format!(
                        "nothing deleted: {} has dependents ({}); pass --cascade to delete them \
                         too or --force to leave them pointing at a tombstone",
                        r.deleted.join(", "),
                        r.blocked_dependents.join(", ")
                    ));
                }
                format!(
                    "would delete {}{}",
                    r.deleted.join(", "),
                    if r.cascade.is_empty() {
                        String::new()
                    } else {
                        format!(" (--cascade would also delete {})", r.cascade.join(", "))
                    }
                )
            } else {
                format!("deleted {}{}", r.deleted.join(", "), tx_note(r.tx))
            };
            Ok(ok(json, value, text, warnings))
        }
        Command::Reopen(a) => {
            let r = engine::reopen(b, ctx, &a.ids, a.reason.as_deref())?;
            Ok(transitions(json, "reopened", "reopened", r))
        }
        Command::Defer(a) => {
            let r = engine::defer_with(
                b,
                ctx,
                &a.ids,
                a.until.as_deref(),
                a.transition_comment.as_deref(),
            )?;
            Ok(transitions(json, "deferred", "deferred", r))
        }
        Command::Undefer(a) => {
            let r = engine::undefer_with(b, ctx, &a.ids, a.transition_comment.as_deref())?;
            Ok(transitions(json, "undeferred", "undeferred", r))
        }
        Command::Epic { command } => match command {
            EpicCommand::Status { eligible_only } => {
                let rows = engine::epic_status(b, *eligible_only, at)?;
                Ok(ok(
                    json,
                    epic_rows_json(&rows),
                    epic_rows_text(&rows),
                    vec![],
                ))
            }
            EpicCommand::CloseEligible { dry_run: true, .. } => {
                let rows = engine::epic_status(b, true, at)?;
                Ok(ok(
                    json,
                    epic_rows_json(&rows),
                    epic_rows_text(&rows),
                    vec![],
                ))
            }
            EpicCommand::CloseEligible {
                dry_run: false,
                transition_comment,
            } => {
                let (closed, skipped, tx) =
                    engine::epic_close_eligible_with(b, ctx, transition_comment.as_deref())?;
                let ids: Vec<&str> = closed.iter().map(|s| s.id.as_str()).collect();
                let mut value = serde_json::json!({"closed": ids, "count": ids.len(), "tx": tx});
                if !skipped.is_empty() {
                    value["skipped"] = skipped
                        .iter()
                        .map(|s| serde_json::json!({"id": s.id, "reason": s.reason}))
                        .collect();
                }
                let mut lines: Vec<String> = closed
                    .iter()
                    .map(|s| format!("closed {}{}", output::seed_line(s), tx_note(tx)))
                    .collect();
                lines.extend(
                    skipped
                        .iter()
                        .map(|s| format!("skipped {}: {}", s.id, s.reason)),
                );
                if lines.is_empty() {
                    lines.push("no epics are eligible to close".into());
                }
                Ok(ok(json, value, lines.join("\n"), vec![]))
            }
        },
        Command::Blockers { command } => {
            if at.is_some() { return Err(SdError::usage("blocker operations require current state; omit --at")); }
            let value = match command {
                BlockersCommand::Receipt { issue, event_id } => json!({"event":crate::blockers::engine::receipt(b, issue, event_id)?}),
                BlockersCommand::Migrate { execute, labels: true, .. } => crate::blockers::migration::migrate_labels(b, ctx, *execute)?,
                BlockersCommand::Migrate { execute, .. } => crate::blockers::migration::migrate(b, ctx, *execute)?,
                BlockersCommand::Gate { issue, who, reason, recheck_at } => {
                    json!({"tx": crate::blockers::engine::gate(b, ctx, issue, who, reason, recheck_at.as_deref())?})
                }
                BlockersCommand::Ungate { issue } => {
                    json!({"tx": crate::blockers::engine::ungate(b, ctx, issue)?})
                }
                BlockersCommand::Events { issue } => {
                    let events = crate::blockers::engine::events_for(b, issue.as_deref())?;
                    json!({"events": events})
                }
                BlockersCommand::Ack { issue, event_id, receipt } => {
                    json!({"tx": crate::blockers::engine::ack(b, ctx, issue, event_id, receipt)?})
                }
                BlockersCommand::Reconcile { issue } => {
                    let mut changed = Vec::new();
                    let ids = match issue {
                        Some(id) => vec![id.clone()],
                        None => b.blocker_snapshot(None)?.seeds.into_keys().collect(),
                    };
                    for id in &ids {
                        if let Some(tx) = crate::blockers::engine::reconcile(b, ctx, id)? {
                            changed.push(json!({"issue_id": id, "tx": tx}));
                        }
                    }
                    json!({"changed": changed})
                }
            };
            Ok(ok(json, value.clone(), value.to_string(), vec![]))
        }
        Command::Waits { command } => waits::run(command, ctx, b, json, at),
        Command::Haul { command } => haul::run(command, cfg, ctx, b, json, at),
        Command::Dep { command } => match command {
            DepCommand::Add {
                issue,
                depends_on,
                dep_type,
                blocker, blocker_graph, done_when, ask,
            } => {
                if let Some(name) = blocker {
                    if dep_type != "blocks" { return Err(SdError::usage("external blockers support only --type blocks")); }
                    if let Some(graph) = blocker_graph { crate::blockers::condition::validate_iri(graph)?; }
                    let iri = crate::blockers::condition::resolve_name(b, name, blocker_graph.as_deref())?;
                    let graph = match blocker_graph { Some(graph) => Some(graph.clone()), None => crate::blockers::condition::discover_graph(b, &iri)? };
                    let kind = match done_when { Some(kind) => kind.clone(), None if ask.is_some() => "ask".into(), None => crate::blockers::condition::default_kind(b, &iri, graph.as_deref())? };
                    let query = match ask { Some(query) => query.clone(), None => crate::blockers::condition::ask_for(&iri, &kind)? };
                    let tx = crate::blockers::engine::add(b, ctx, issue, crate::blockers::Blocker {
                        iri: iri.clone(), graph, ask: query, condition: kind,
                        state: crate::blockers::State::Unknown, observed_at: None, actor: ctx.actor.clone(), created_at: ctx.now.clone(),
                    })?;
                    return Ok(ok(json, json!({"issue_id": issue, "blocker": iri, "tx": tx}), format!("{issue} blocks on {iri}{}", tx_note(tx)), vec![]));
                }
                let changes = engine::dep_add_many(b, ctx, issue, depends_on, dep_type)?;
                let text = changes.iter().map(|d| format!("{} {} depends on {} ({}){}", d.action, d.issue_id, d.depends_on_id, d.dep_type, tx_note(d.tx))).collect::<Vec<_>>().join("\n");
                let value = if changes.len() == 1 { output::dep_change_json(&changes[0]) }
                    else { serde_json::Value::Array(changes.iter().map(output::dep_change_json).collect()) };
                Ok(ok(json, value, text, vec![]))
            }
            DepCommand::Remove {
                issue,
                depends_on,
                dep_type,
                blocker,
            } => {
                if let Some(iri) = blocker {
                    if dep_type != "blocks" { return Err(SdError::usage("external blockers support only --type blocks")); }
                    let tx = crate::blockers::engine::remove(b, ctx, issue, iri)?;
                    return Ok(ok(json, json!({"issue_id":issue,"blocker":iri,"tx":tx}), format!("removed external blocker {iri}; reconciliation observes readiness"), vec![]));
                }
                let target = depends_on.as_deref().ok_or_else(|| SdError::usage("dependency target required"))?;
                let d = engine::dep_remove(b, ctx, issue, target, dep_type)?;
                let text = format!(
                    "removed: {} no longer depends on {} ({}){}",
                    d.issue_id,
                    d.depends_on_id,
                    d.dep_type,
                    tx_note(d.tx)
                );
                Ok(ok(json, output::dep_change_json(&d), text, vec![]))
            }
            DepCommand::List {
                id,
                direction,
                dep_type,
            } => {
                let up = direction == "up";
                let only = dep_type
                    .as_deref()
                    .map(crate::model::parse_dep_type)
                    .transpose()?;
                let mut rows = engine::dep_list(b, id, up, at)?;
                if let Some(t) = &only {
                    rows.retain(|r| r.dep_type == t.as_str());
                }
                let text = if rows.is_empty() {
                    format!(
                        "{id} has no {}",
                        if up { "dependents" } else { "dependencies" }
                    )
                } else {
                    rows.iter()
                        .map(|r| {
                            let other = if up { &r.issue_id } else { &r.depends_on_id };
                            match &r.other {
                                Some(s) => {
                                    format!("{other} ({}) [{}] {}", r.dep_type, s.status, s.title)
                                }
                                None => format!("{other} ({})", r.dep_type),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(ok(json, output::dep_list_json(&rows), text, vec![]))
            }
        },
        Command::Info(a) => info_outcome(json, cfg, b, a.schema, a.exact_comments),
        Command::Doctor(a) => doctor(json, cfg, b, a),
        Command::Archive(_) | Command::Unarchive(_) => Err(SdError::refused(
            "the board archive is a remote-board operation; a local store has no archive graph",
        )),
        Command::Prime(_)
        | Command::Cutover(_)
        | Command::Export(_)
        | Command::Import(_)
        | Command::Sync(_)
        | Command::MergeDriver(_)
        | Command::Version(_)
        | Command::Completions(_)
        | Command::Init(_)
        | Command::MigrateProject
        | Command::Identity
        | Command::Where
        | Command::Schema { .. }
        | Command::Capabilities { .. }
        | Command::Config { .. }
        | Command::Key { .. }
        | Command::Query(_)
        | Command::Upgrade(_)
        | Command::Gate(_)
        | Command::Scheduler(_)
        | Command::Audit(_)
        | Command::RobotDocs(_) => Err(SdError::usage(
            "export, import, sync, merge-driver, completions, init, version, where and the mapped verbs are handled before dispatch",
        )),
        Command::Label { command } => label(json, at, ctx, b, command),
        Command::Msg { command } => msg(json, cfg, ctx, b, command),
        Command::Comments { command } => match command {
            CommentsCommand::Add {
                id,
                text,
                file,
                message,
                author,
                quiet_fence,
            } => {
                let given = [!text.is_empty(), file.is_some(), message.is_some()]
                    .iter()
                    .filter(|x| **x)
                    .count();
                if given > 1 {
                    return Err(SdError::usage(
                        "give the comment text one way: positional, --message or --file",
                    ));
                }
                let body = match (file, message) {
                    (Some(f), _) => read_text(f)?,
                    (None, Some(m)) => m.clone(),
                    (None, None) => text.join(" "),
                };
                if body.trim().is_empty() {
                    return Err(SdError::usage(
                        "a comment needs non-empty text; use: sd comments add <ID> --message <TEXT> (or --file <PATH>)",
                    ));
                }
                let warnings = if *quiet_fence {
                    vec![]
                } else {
                    match engine::comment_list(b, id, None) {
                        Ok(comments) => {
                            let count = comments.len();
                            let chars: usize = comments.iter().map(|c| c.text.chars().count()).sum();
                            if count >= cfg.comment_warn_count || chars >= cfg.comment_warn_chars {
                                vec![format!("warning: {id} already has {count} comments ({chars} chars); split and link: sd create --parent {id} <title> for a child, or sd dep add <sibling-id> {id} --type related for a sibling. Keep one summary on the parent; put run reports and long logs on the linked seed or an evidence record. Use --quiet-fence after splitting.")]
                            } else { vec![] }
                        }
                        Err(e) => vec![format!("comment fence unavailable: {}", e.message)],
                    }
                };
                let (c, tx) = engine::comment_add(b, ctx, id, &body, author.as_deref())?;
                let text = format!("added comment {} to {}{}", c.index, c.seed, tx_note(tx));
                Ok(ok(
                    json,
                    output::with_tx(c.to_json(), Some(tx)),
                    text,
                    warnings,
                ))
            }
            CommentsCommand::List { id } => {
                let cs = engine::comment_list(b, id, at)?;
                let text = if cs.is_empty() {
                    format!("{id} has no comments")
                } else {
                    cs.iter()
                        .map(|c| {
                            format!(
                                "[{}] {} ({}):\n  {}",
                                c.index,
                                c.author,
                                c.created_at,
                                c.text.replace('\n', "\n  ")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(ok(json, output::comments_json(&cs), text, vec![]))
            }
        },
    }
}

/// br's envelope for reopen/defer/undefer: `{"<key>": [...], "skipped": [...]}`
/// (`skipped` only when non-empty), plus the transaction.
fn transitions(json: bool, key: &str, verb: &str, r: engine::Transitions) -> Outcome {
    let (done, skipped, tx) = r;
    let rows: Vec<Json> = done
        .iter()
        .map(|t| {
            let mut o = serde_json::json!({"id": t.seed.id, "title": t.seed.title,
                                           "previous_status": t.previous_status,
                                           "status": t.seed.status});
            if let Some(d) = &t.seed.defer_until {
                o["defer_until"] = serde_json::json!(d);
            }
            o
        })
        .collect();
    let mut value = serde_json::json!({ key: rows, "tx": tx });
    if !skipped.is_empty() {
        value["skipped"] = skipped
            .iter()
            .map(|s| serde_json::json!({"id": s.id, "reason": s.reason}))
            .collect();
    }
    let mut lines: Vec<String> = done
        .iter()
        .map(|t| {
            let until = t
                .seed
                .defer_until
                .as_deref()
                .map(|d| format!(" until {d}"))
                .unwrap_or_default();
            format!(
                "{verb} {}{until}{}",
                output::seed_line(&t.seed),
                tx_note(tx)
            )
        })
        .collect();
    lines.extend(
        skipped
            .iter()
            .map(|s| format!("skipped {}: {}", s.id, s.reason)),
    );
    ok(json, value, lines.join("\n"), vec![])
}

/// `epic status --json`: br's array of `{epic, total_children,
/// closed_children, eligible_for_close}`.
fn epic_rows_json(rows: &[engine::EpicStatus]) -> Json {
    Json::Array(
        rows.iter()
            .map(|r| {
                serde_json::json!({"epic": r.epic.to_json(), "total_children": r.total_children,
                                   "closed_children": r.closed_children,
                                   "eligible_for_close": r.eligible_for_close})
            })
            .collect(),
    )
}

fn epic_rows_text(rows: &[engine::EpicStatus]) -> String {
    if rows.is_empty() {
        return "no open epics".to_string();
    }
    rows.iter()
        .map(|r| {
            format!(
                "{}  {}/{} children closed{}",
                output::seed_line(&r.epic),
                r.closed_children,
                r.total_children,
                if r.eligible_for_close {
                    " · eligible to close"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn label(
    json: bool,
    at: Option<u64>,
    ctx: &Ctx,
    b: &mut dyn Backend,
    command: &LabelCommand,
) -> Result<Outcome> {
    match command {
        LabelCommand::Add { issues, label } | LabelCommand::Remove { issues, label } => {
            let add = matches!(command, LabelCommand::Add { .. });
            let verb = if add { "add" } else { "remove" };
            let (ids, label) = LabelCommand::ids_and_label(issues, label).ok_or_else(|| {
                SdError::usage(format!(
                    "usage: label {verb} <id...> <label> or label {verb} <id...> -l <label>"
                ))
            })?;
            let (changes, tx) = engine::label_change(b, ctx, &ids, &label, add)?;
            let value = Json::Array(
                changes
                    .iter()
                    .map(|c| {
                        serde_json::json!({"status": c.status, "issue_id": c.issue_id,
                                           "label": c.label, "tx": tx})
                    })
                    .collect(),
            );
            let text = changes
                .iter()
                .map(|c| match c.status {
                    "added" => format!("added label {} to {}{}", c.label, c.issue_id, tx_note(tx)),
                    "removed" => format!(
                        "removed label {} from {}{}",
                        c.label,
                        c.issue_id,
                        tx_note(tx)
                    ),
                    "exists" => format!("{} already has label {}", c.issue_id, c.label),
                    _ => format!("{} has no label {}", c.issue_id, c.label),
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(ok(json, value, text, vec![]))
        }
        LabelCommand::List { issue } => {
            let labels = engine::labels(b, issue.as_deref(), at)?;
            let text = match (issue, labels.is_empty()) {
                (Some(id), true) => format!("{id} has no labels"),
                (None, true) => "no labels in use".to_string(),
                _ => labels.join("\n"),
            };
            Ok(ok(json, serde_json::json!(labels), text, vec![]))
        }
        LabelCommand::ListAll => {
            let counts = engine::label_counts(b, at)?;
            let value = Json::Array(
                counts
                    .iter()
                    .map(|(l, n)| serde_json::json!({"label": l, "count": n}))
                    .collect(),
            );
            let text = if counts.is_empty() {
                "no labels in use".to_string()
            } else {
                counts
                    .iter()
                    .map(|(l, n)| format!("{l} ({n} seed{})", if *n == 1 { "" } else { "s" }))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(ok(json, value, text, vec![]))
        }
        LabelCommand::Rename { old_name, new_name } => {
            let (n, tx) = engine::label_rename(b, ctx, old_name, new_name)?;
            let value = serde_json::json!({"old_name": old_name, "new_name": new_name,
                                           "affected_issues": n, "tx": tx});
            let text = format!(
                "renamed label {old_name} -> {new_name} on {n} seed{}{}",
                if n == 1 { "" } else { "s" },
                if n > 0 { tx_note(tx) } else { String::new() }
            );
            Ok(ok(json, value, text, vec![]))
        }
    }
}

/// The process entry point used by `src/main.rs`.
pub fn main_entry() -> i32 {
    use clap::Parser;
    let mut cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            if code != 0 && std::env::args_os().any(|arg| arg == "--result-json") {
                let outcome = result::usage_failure(code);
                println!("{}", outcome.stdout);
                eprintln!("{}", outcome.stderr);
                return code;
            }
            let _ = error.print();
            if let Some(hint) = cli::usage_hint(&error) {
                eprintln!("{hint}");
            }
            return code;
        }
    };
    // --format json is --json; normalise once so every verb sees one flag.
    cli.json = cli.wants_json();
    cli.json |= cli.result_json;
    let o = run(&cli);
    // br's -q: no output except errors. A failure still says why.
    if cli.quiet && o.code == 0 && !cli.result_json {
        return 0;
    }
    if !o.stdout.is_empty() {
        println!("{}", o.stdout);
    }
    if !o.stderr.is_empty() {
        eprintln!("{}", o.stderr);
    }
    o.code
}

#[cfg(test)]
mod remote_export_tests {
    use super::*;

    #[test]
    fn report_separates_unverified_remote_source_from_unchanged_artifact_origin() {
        let store = QuipuBackend::in_memory("https://seeds.local/project/scratch").unwrap();
        let pendant = pendant::export(&store).unwrap();
        let original = pendant.files.clone();
        let manifest: serde_json::Value =
            serde_json::from_str(&pendant.files[pendant::MANIFEST_JSON]).unwrap();
        let outcome = remote_export_outcome(
            true,
            std::path::Path::new("private-output"),
            &pendant,
            true,
            "https://example.org/project/authoritative",
        )
        .unwrap();
        let report: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(report["source"]["pin"], serde_json::Value::Null);
        assert_eq!(report["source"]["authority"], "unverified");
        assert_eq!(report["source"]["snapshot_consistency"], "unproven");
        assert_eq!(
            report["source"]["graph"],
            "https://example.org/project/authoritative"
        );
        for key in ["scope", "store_id", "tx_anchor"] {
            assert_eq!(report["artifact_origin"][key], manifest[key]);
        }
        assert_eq!(pendant.files, original); // No cosmetic relabel or reseal.
        assert!(outcome
            .stderr
            .contains("not an authoritative remote source receipt"));
        let local = export_outcome(true, std::path::Path::new("private-output"), &pendant, true);
        let local: serde_json::Value = serde_json::from_str(&local.stdout).unwrap();
        assert!(local.get("source").is_none());
    }

    #[test]
    fn text_report_also_discloses_unpinned_unproven_acquisition() {
        let store = QuipuBackend::in_memory("https://seeds.local/project/scratch").unwrap();
        let pendant = pendant::export(&store).unwrap();
        let outcome = remote_export_outcome(
            false,
            std::path::Path::new("private-output"),
            &pendant,
            false,
            "https://example.org/project/authoritative",
        )
        .unwrap();
        assert!(outcome.stdout.contains("unchanged:"));
        assert!(outcome.stderr.contains("unpinned"));
        assert!(outcome.stderr.contains("local artifact"));
    }
}

#[cfg(test)]
mod lost_ids_tests {
    use super::lost_ids_note;

    #[test]
    fn a_create_names_the_ids_it_lost_and_the_one_that_is_stored() {
        let lost = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(lost_ids_note(&[], "sd-a.1"), None);
        assert_eq!(
            lost_ids_note(&lost(&["sd-a.1"]), "sd-a.2").unwrap(),
            "another create took sd-a.1 at the same moment; this one is stored as sd-a.2"
        );
        assert_eq!(
            lost_ids_note(&lost(&["sd-a.1", "sd-a.2", "sd-a.3"]), "sd-a.4").unwrap(),
            "another create took 3 ids (sd-a.1 to sd-a.3) at the same moment; this one is stored \
             as sd-a.4"
        );
    }
}

#[cfg(test)]
mod changelog_tests {
    use super::{latest_changes, to_utc};

    #[test]
    fn latest_changes_skips_empty_sections() {
        let changelog = "# Changelog\n\n## [Unreleased]\n \t\n## [0.32.0] - 2026-12-02\n\n### Fixed\n\n- Release fix.\n\n## [0.31.18] - 2026-12-01\n\n- Older fix.\n";
        assert_eq!(
            latest_changes(changelog),
            Some((
                "[0.32.0] - 2026-12-02".into(),
                "### Fixed\n\n- Release fix.".into()
            ))
        );
        assert_eq!(latest_changes("# Changelog\n\n## [Unreleased]\n\n"), None);
        assert_eq!(latest_changes("# Changelog\n"), None);
        assert_eq!(
            latest_changes("# Changelog\n\n## [Unreleased]\n\n- Pending fix.\n"),
            Some(("[Unreleased]".into(), "- Pending fix.".into()))
        );
    }

    #[test]
    fn git_dates_convert_to_utc_both_sides_of_zero() {
        assert_eq!(
            to_utc("2026-09-30T14:00:00-04:00").as_deref(),
            Some("2026-09-30T18:00:00Z")
        );
        assert_eq!(
            to_utc("2026-09-30T01:30:00+02:30").as_deref(),
            Some("2026-09-29T23:00:00Z")
        );
        assert_eq!(
            to_utc("2026-12-31T23:00:00-02:00").as_deref(),
            Some("2027-01-01T01:00:00Z")
        );
        assert_eq!(
            to_utc("2026-09-30T14:00:00Z").as_deref(),
            Some("2026-09-30T14:00:00Z")
        );
        assert_eq!(
            to_utc("2026-09-30T14:00:00+00:00").as_deref(),
            Some("2026-09-30T14:00:00Z")
        );
    }
}

#[cfg(test)]
mod doctor_tests {
    use super::*;
    use crate::backend::{SeedWrite, WriteBatch};
    use crate::model::Seed;

    fn cfg() -> Resolved {
        let dir = std::env::temp_dir().join(format!("seeds-doctor-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        config::resolve(&config::Inputs {
            cwd: dir,
            ..config::Inputs::default()
        })
        .unwrap()
    }

    fn seed(id: &str, blocked_on: &[&str]) -> SeedWrite {
        SeedWrite {
            seed: Seed {
                id: id.into(),
                title: id.into(),
                status: "open".into(),
                priority: 2,
                issue_type: "task".into(),
                created_at: "2026-09-30T00:00:00Z".into(),
                updated_at: "2026-09-30T00:00:00Z".into(),
                revision: 1,
                blocked_on: blocked_on.iter().map(|s| s.to_string()).collect(),
                ..Seed::default()
            },
            expected_revision: None,
        }
    }

    fn run(b: &mut QuipuBackend) -> (i32, Json) {
        run_with(b, false)
    }

    fn run_with(b: &mut QuipuBackend, robot_triage: bool) -> (i32, Json) {
        let a = cli::DoctorArgs {
            quick: false,
            full: false,
            robot_triage,
        };
        let o = doctor(true, &cfg(), b, &a).unwrap();
        (o.code, serde_json::from_str(&o.stdout).unwrap())
    }

    fn status(v: &Json, name: &str) -> String {
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .map(|c| c["status"].as_str().unwrap().to_string())
            .unwrap_or_default()
    }

    #[test]
    fn a_healthy_ledger_passes_and_a_blocks_cycle_fails_with_exit_1() {
        let ctx = Ctx {
            now: "2026-09-30T00:00:00Z".into(),
            actor: "t".into(),
            prefix: "sd".into(),
            claims: Default::default(),
        };
        let mut b = QuipuBackend::in_memory("https://seeds.local/project/doctor").unwrap();
        b.commit(
            &WriteBatch {
                seeds: vec![seed("sd-a", &[]), seed("sd-b", &["sd-a"])],
                source: "test".into(),
                ..WriteBatch::default()
            },
            &ctx,
        )
        .unwrap();
        let (code, v) = run(&mut b);
        assert_eq!(
            (code, status(&v, "deps.no_cycles"), v["ok"].clone()),
            (0, "ok".into(), Json::Bool(true)),
            "{v}"
        );
        // A cycle cannot be made through the verbs (dep add refuses it), but a
        // raw write or a bad merge can: doctor must see it.
        let snap = b.snapshot(None).unwrap();
        let mut a = snap.get("sd-a").unwrap().clone();
        a.blocked_on.insert("sd-b".into());
        a.revision += 1;
        b.commit(
            &WriteBatch {
                seeds: vec![SeedWrite {
                    seed: a,
                    expected_revision: Some(1),
                }],
                source: "test".into(),
                ..WriteBatch::default()
            },
            &ctx,
        )
        .unwrap();
        let (code, v) = run(&mut b);
        assert_eq!(code, 1, "{v}");
        assert_eq!(status(&v, "deps.no_cycles"), "error");
        assert_eq!(v["ok"], false);

        // The triage names the cycle and an edge whose removal breaks it
        // (sd-a depends on sd-b), with the same exit code (aegis-w3k75d.13).
        let (code, t) = run_with(&mut b, true);
        assert_eq!(code, 1, "{t}");
        assert_eq!(t["schema_version"], "sd.doctor.triage.v1", "{t}");
        assert_eq!(t["quick_ref"]["error"], 1, "{t}");
        let f = t["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "deps.no_cycles")
            .unwrap();
        assert_eq!(f["recommended_command"], "sd dep remove sd-a sd-b", "{t}");
        assert_eq!(t["recommended_command"], "sd dep remove sd-a sd-b", "{t}");
        assert_eq!(t["actions_planned"], Json::Array(vec![]), "{t}");
    }

    #[test]
    fn release_versions_parse_from_versions_and_tags_and_nothing_else() {
        assert_eq!(release_version("0.0.3"), Some((0, 0, 3)));
        assert_eq!(release_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(release_version("seeds-ai-v0.10.0"), Some((0, 10, 0)));
        assert!(release_version("seeds-ai-v0.10.0") > release_version("0.9.9"));
        for bad in ["", "latest", "1.2", "1.2.3.4", "1.2.3-rc1", "seeds-ai-vX"] {
            assert_eq!(release_version(bad), None, "{bad}");
        }
    }
}

#[cfg(test)]
mod vocabulary_check_tests {
    use super::*;

    const LABEL: &str = "the quipu server http://127.0.0.1:1 (graph urn:g)";

    fn timeout() -> SdError {
        SdError::failed("quipu /query failed (HTTP 408): query timeout: exceeded 10000ms")
    }

    /// Run the check over scripted answers; returns the result, the calls
    /// made and the sleeps taken.
    fn run(mut answers: Vec<Result<bool>>) -> (Result<()>, usize, Vec<std::time::Duration>) {
        answers.reverse();
        let mut calls = 0;
        let mut slept = Vec::new();
        let r = vocabulary_check(
            LABEL,
            &mut || {
                calls += 1;
                answers.pop().expect("no more scripted answers")
            },
            &mut |d| slept.push(d),
        );
        (r, calls, slept)
    }

    #[test]
    fn a_timeout_then_an_answer_proceeds_after_one_backoff() {
        let (r, calls, slept) = run(vec![Err(timeout()), Ok(false)]);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!((calls, slept), (2, vec![VOCABULARY_RETRY_BACKOFF]));
        // And the retry's answer is still honoured when it finds old data.
        let (r, ..) = run(vec![Err(timeout()), Ok(true)]);
        assert!(r.unwrap_err().message.contains("holds old-vocabulary data"));
    }

    /// 0.39 retried an exhausted 429 here as a timeout, turning
    /// one logical read into six requests. Busy is surfaced on the first pass,
    /// even when its body or a background 408 mentions a timeout.
    #[test]
    fn a_busy_check_is_not_retried_as_a_timeout() {
        for message in [
            "quipu read not started (busy): quipu /query is busy (HTTP 429) after 1 retry; retry after 2s: {}",
            "quipu read not started (busy): quipu /query is busy (HTTP 408); retry after 2s (after 1 retries): query timed out",
        ] {
            let busy = SdError::new(crate::error::ErrorKind::Busy, message)
                .with_details(serde_json::json!({"code": "read_not_started", "retry_after_ms": 2000}));
            let (r, calls, slept) = run(vec![Err(busy)]);
            let e = r.unwrap_err();
            assert_eq!((calls, slept.len()), (1, 0), "{message}");
            assert!(e.message.contains("quipu is busy and did not start"), "{}", e.message);
            assert!(!e.message.contains("timed out twice"), "{}", e.message);
            // The gate rewords the message but keeps the class: exit 9.
            assert_eq!(e.kind, crate::error::ErrorKind::Busy);
            assert!(remote::is_query_busy(&e), "{e:?}");
        }
    }

    #[test]
    fn two_timeouts_refuse_with_the_warming_up_message() {
        let (r, calls, slept) = run(vec![Err(timeout()), Err(timeout())]);
        let e = r.unwrap_err();
        assert_eq!((calls, slept.len()), (2, 1), "one retry, not more");
        assert!(
            e.message.contains("timed out twice") && e.message.contains("warming up"),
            "{}",
            e.message
        );
        assert!(
            e.message.starts_with(LABEL),
            "names the store: {}",
            e.message
        );
    }

    #[test]
    fn the_three_refusals_are_told_apart_and_only_a_timeout_is_retried() {
        let (r, calls, slept) = run(vec![Ok(true)]);
        assert!(r.unwrap_err().message.contains("holds old-vocabulary data"));
        assert_eq!((calls, slept.len()), (1, 0));
        let unreadable = SdError::failed(
            "the old-vocabulary check on graph urn:g could not be completed: no boolean",
        );
        let (r, calls, slept) = run(vec![Err(unreadable)]);
        let m = r.unwrap_err().message;
        assert!(m.contains("returned an unreadable answer"), "{m}");
        assert!(!m.contains("warming up"), "{m}");
        assert_eq!((calls, slept.len()), (1, 0), "not retried");
        let (r, calls, _) = run(vec![Err(SdError::failed("connection refused"))]);
        let m = r.unwrap_err().message;
        assert!(
            m.contains("could not be completed") && !m.contains("unreadable"),
            "{m}"
        );
        assert_eq!(calls, 1);
        let (r, calls, _) = run(vec![Ok(false)]);
        assert!(r.is_ok());
        assert_eq!(calls, 1);
    }
}

#[cfg(test)]
mod selected_credential_tests {
    use super::*;

    fn config() -> Resolved {
        config::resolve(&config::Inputs {
            cwd: std::env::temp_dir(),
            env_credential_principal: Some("test-principal".into()),
            env_token_fd: Some("2147483647".into()),
            env_token: Some("foreign-inline-fixture".into()),
            env_token_file: Some("missing-foreign-file".into()),
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn read_token_is_redacted_and_untrusted_project_cannot_read_its_file() {
        let mut cfg = config();
        cfg.read_token_file = Some("missing-FAKE_READ-file".into());
        // A selected descriptor credential suppresses the ambient read bearer
        // before any file is read.
        assert!(cfg.selected_credential.is_some());
        assert_eq!(
            read_token(&cfg, "https://example.org", false).unwrap(),
            None
        );
        cfg.selected_credential = None;
        assert_eq!(
            read_token(&cfg, "https://evil.example.org", true).unwrap(),
            None
        );
        assert!(read_token(&cfg, "https://example.org", false).is_err());
        let rendered = serde_json::to_string(&config_pairs(&cfg)).unwrap();
        assert!(rendered.contains("(set: read_token_file)"));
        assert!(!rendered.contains("FAKE_READ"));
        cfg.read_token_file = None;
        let pairs = config_pairs(&cfg);
        assert_eq!(
            pairs
                .iter()
                .find(|(k, _)| *k == "quipu.read_token")
                .unwrap()
                .1,
            "(unset)"
        );
    }

    #[test]
    fn selected_failure_never_uses_inherited_token_or_file() {
        let mut cfg = config();
        let e = token(&cfg, "https://example.org", false).unwrap_err();
        assert!(e.to_string().contains("selected credential unavailable"));
        cfg.token = None;
        assert!(token(&cfg, "https://example.org", false).is_err());
        cfg.token_file = None;
        assert!(token(&cfg, "https://example.org", false).is_err());
        cfg.signing = Some(config::Signing {
            key_file: "unread-signing-key".into(),
            session: "fixture".into(),
            introducer: "fixture".into(),
            audience: attest::Audience::Store { pin: None },
        });
        assert!(token(&cfg, "https://example.org", false)
            .unwrap_err()
            .to_string()
            .contains("cannot be combined"));
        cfg.signing = None;
        cfg.selected_credential = None;
        cfg.token = Some("shared-next-command-fixture".into());
        assert_eq!(
            token(&cfg, "https://example.org", false)
                .unwrap()
                .as_deref(),
            Some("shared-next-command-fixture")
        );
    }

    #[test]
    fn destination_admission_precedes_descriptor_access() {
        let mut cfg = config();
        for (url, from_project) in [
            ("https://untrusted.example.org", true),
            ("http://remote.example.org", false),
        ] {
            let e = token(&cfg, url, from_project).unwrap_err();
            assert!(e.to_string().contains("destination is not admitted"));
        }
        cfg.trusted_hosts.push("untrusted.example.org".into());
        assert!(token(&cfg, "https://untrusted.example.org", true)
            .unwrap_err()
            .to_string()
            .contains("selected credential unavailable"));
    }
}

/// `sd msg ...`: crew mail in per-week window graphs.
fn msg(
    json: bool,
    cfg: &Resolved,
    ctx: &Ctx,
    b: &mut dyn Backend,
    command: &MsgCommand,
) -> Result<Outcome> {
    use crate::message::{message_id, recent_windows, window_graph, Message};
    let graph = b
        .project_graph()
        .ok_or_else(|| SdError::usage("sd msg needs a project graph (a quipu store or server)"))?
        .to_string();
    let windows = |weeks: u32| {
        recent_windows(&graph, &ctx.now, weeks).ok_or_else(|| {
            SdError::failed(format!("the clock {:?} is not a valid instant", ctx.now))
        })
    };
    let view = |m: &Message| {
        serde_json::json!({
            "id": m.id, "to": m.recipient, "from": m.sender, "sent_at": m.sent_at,
            "kind": m.kind, "key": m.delivery_key, "about": m.about, "text": m.text,
            "read_at": m.read_at,
        })
    };
    // aegis-9qx: the effective TTL for list/count. `--include-expired` turns
    // expiry off for this read; `--ttl` overrides config; `0` never expires.
    let ttl_of = |flag: &Option<String>, include_expired: bool| -> Result<Option<u64>> {
        if include_expired {
            return Ok(None);
        }
        match flag {
            Some(v) => crate::message::parse_ttl(v).ok_or_else(|| {
                SdError::usage(format!(
                    "--ttl must be a duration like 7d, 36h, 90m or 0 (never expire), not {v:?}"
                ))
            }),
            None => Ok(cfg.msg_ttl_secs),
        }
    };
    // The windows to read and the expiry cutoff. With a TTL only the ISO weeks
    // overlapping [now - ttl, now] are read, whatever --weeks/--all-windows
    // would otherwise select.
    let live =
        |mut selected: Vec<String>, ttl: Option<u64>| -> Result<(Vec<String>, Option<String>)> {
            let Some(ttl) = ttl else {
                return Ok((selected, None));
            };
            let bad_clock =
                || SdError::failed(format!("the clock {:?} is not a valid instant", ctx.now));
            let cutoff = crate::message::ttl_cutoff(&ctx.now, ttl).ok_or_else(bad_clock)?;
            let keep =
                crate::message::windows_since(&graph, &ctx.now, &cutoff).ok_or_else(bad_clock)?;
            selected.retain(|w| keep.contains(w));
            Ok((selected, Some(cutoff)))
        };
    match command {
        MsgCommand::Send {
            to,
            from,
            kind,
            key,
            about,
            text,
            message,
            file,
        } => {
            let given = [!text.is_empty(), file.is_some(), message.is_some()]
                .iter()
                .filter(|x| **x)
                .count();
            if given != 1 {
                return Err(SdError::usage(
                    "give the message text exactly one way: positional, --message or --file",
                ));
            }
            let body = match (file, message) {
                (Some(f), _) => read_text(f)?,
                (None, Some(m)) => m.clone(),
                (None, None) => text.join(" "),
            };
            let sent_at =
                crate::model::canonical_time(&ctx.now, false).unwrap_or_else(|| ctx.now.clone());
            let m = Message {
                id: message_id(key.as_deref(), to, &sent_at, &body),
                recipient: to.clone(),
                sender: Some(from.clone().unwrap_or_else(|| ctx.actor.clone())),
                sent_at: sent_at.clone(),
                text: body,
                kind: kind.clone(),
                delivery_key: key.clone(),
                about: about.clone(),
                read_at: None,
            };
            let window = window_graph(&graph, &sent_at).ok_or_else(|| {
                SdError::failed(format!("the clock {sent_at:?} is not a valid instant"))
            })?;
            let (written, tx, window, m) = b.message_deliver(ctx, &window, &m, "sd msg send")?;
            let text = format!(
                "{} {} to {} in {}{}",
                if written { "sent" } else { "already sent" },
                m.id,
                m.recipient,
                window,
                tx_note(tx)
            );
            let mut v = view(&m);
            v["window"] = serde_json::json!(window);
            v["written"] = serde_json::json!(written);
            Ok(ok(json, output::with_tx(v, Some(tx)), text, vec![]))
        }
        MsgCommand::List {
            to,
            unread,
            weeks,
            all_windows,
            ttl,
            include_expired,
        } => {
            let ttl = ttl_of(ttl, *include_expired)?;
            let base = if *all_windows {
                b.message_windows()?
            } else {
                windows(*weeks)?
            };
            let (selected, cutoff) = live(base, ttl)?;
            let listing = if *unread {
                b.message_unread_listing_since(&selected, to.as_deref(), cutoff.as_deref())?
            } else {
                b.message_listing_since(&selected, to.as_deref(), cutoff.as_deref())?
            };
            let mut ms = listing.messages;
            if *unread {
                ms.retain(|m| m.read_at.is_none());
            }
            let text = if ms.is_empty() {
                "no messages".to_string()
            } else {
                ms.iter()
                    .map(|m| {
                        format!(
                            "{} {} -> {} [{}] {}",
                            m.id,
                            m.sender.as_deref().unwrap_or("?"),
                            m.recipient,
                            m.sent_at,
                            crate::message::label_preview(&m.text)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let incomplete = !listing.warnings.is_empty();
            let ttl_for_view = ttl.or(cfg.msg_ttl_secs);
            let rows = ms
                .iter()
                .map(|m| {
                    let mut v = view(m);
                    v["expires_at"] = serde_json::json!(
                        ttl_for_view.and_then(|t| crate::message::expires_at(&m.sent_at, t))
                    );
                    v
                })
                .collect::<Vec<_>>();
            let mut outcome = ok(json, serde_json::json!(rows), text, listing.warnings);
            // Preserve readable messages, but callers must detect omitted records.
            outcome.code = i32::from(incomplete);
            Ok(outcome)
        }
        MsgCommand::Inbox { to, limit, ttl } => {
            let ttl =
                ttl_of(ttl, false)?.ok_or_else(|| SdError::usage("inbox needs a finite TTL"))?;
            let cutoff = crate::message::ttl_cutoff(&ctx.now, ttl)
                .ok_or_else(|| SdError::usage("invalid inbox time scope"))?;
            let selected = crate::message::windows_since(&graph, &ctx.now, &cutoff)
                .ok_or_else(|| SdError::usage("invalid inbox windows"))?;
            let inbox = b.message_inbox(&selected, to, Some(&cutoff), *limit)?;
            let rows: Vec<_> = inbox
                .messages
                .iter()
                .map(|(window, m)| {
                    let mut row = view(m);
                    row["window"] = serde_json::json!(window);
                    row
                })
                .collect();
            Ok(ok(
                json,
                serde_json::json!({"messages": rows, "total": inbox.total,
                "returned": rows.len(), "has_more": inbox.total > rows.len(),
                "windows": selected, "since": cutoff, "to": to}),
                format!("{} of {} unread messages", rows.len(), inbox.total),
                vec![],
            ))
        }
        MsgCommand::Ack { id, to, window } => {
            let marked = b.message_ack(ctx, window, id, to)?;
            Ok(ok(
                json,
                serde_json::json!({"id": id, "marked": marked}),
                format!("{id}: marked={marked}"),
                vec![],
            ))
        }
        MsgCommand::Count {
            to,
            unread,
            weeks,
            all_windows,
            ttl,
            include_expired,
        } => {
            let ttl = ttl_of(ttl, *include_expired)?;
            let base = if *all_windows {
                b.message_windows()?
            } else {
                windows(*weeks)?
            };
            let (selected, cutoff) = live(base, ttl)?;
            let listing = if *unread {
                b.message_unread_listing_since(&selected, to.as_deref(), cutoff.as_deref())?
            } else {
                b.message_listing_since(&selected, to.as_deref(), cutoff.as_deref())?
            };
            // Like `messages`: a count never silently skips a malformed record.
            if !listing.warnings.is_empty() {
                return Err(SdError::failed(listing.warnings.join("; ")));
            }
            let n = listing
                .messages
                .iter()
                .filter(|m| !*unread || m.read_at.is_none())
                .count();
            Ok(ok(
                json,
                serde_json::json!({ "count": n }),
                n.to_string(),
                vec![],
            ))
        }
        MsgCommand::Read {
            ids,
            weeks,
            all_windows,
        } => {
            // Resolve every exact target before marking any message.
            let mut found = Vec::new();
            let selected = if *all_windows {
                b.message_windows()?
            } else {
                windows(*weeks)?
            };
            for id in ids {
                if let Some(pair) = b.message_lookup(&selected, id)? {
                    found.push(pair);
                }
            }
            let missing: Vec<&String> = ids
                .iter()
                .filter(|i| !found.iter().any(|(_, m)| &m.id == *i))
                .collect();
            if !missing.is_empty() {
                return Err(SdError::new(
                    crate::error::ErrorKind::NotFound,
                    format!(
                        "no message {} in the requested message windows; nothing was marked",
                        missing
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
            let mut out = Vec::new();
            for (w, m) in &found {
                let marked = b.message_mark_read(ctx, w, &m.id)?;
                out.push(serde_json::json!({ "id": m.id, "marked": marked }));
            }
            let text = format!("marked {} read", out.len());
            Ok(ok(json, serde_json::json!(out), text, vec![]))
        }
        MsgCommand::Show {
            id,
            weeks,
            all_windows,
        } => {
            let selected = if *all_windows {
                b.message_windows()?
            } else {
                windows(*weeks)?
            };
            let ms: Vec<_> = b
                .message_lookup(&selected, id)?
                .map(|(_, m)| m)
                .into_iter()
                .collect();
            match ms.iter().find(|m| &m.id == id) {
                Some(m) => Ok(ok(
                    json,
                    view(m),
                    format!(
                        "{} from {} to {} at {} ({})\n{}",
                        m.id,
                        m.sender.as_deref().unwrap_or("?"),
                        m.recipient,
                        m.sent_at,
                        m.kind,
                        m.text
                    ),
                    vec![],
                )),
                None => Err(SdError::new(
                    crate::error::ErrorKind::NotFound,
                    format!("no message {id} in the requested message windows"),
                )),
            }
        }
    }
}

#[cfg(not(unix))]
fn run_connected(
    cli: &Cli,
    cfg: &Resolved,
    ctx: &Ctx,
    remote: &mut remote::RemoteBackend,
) -> Result<Outcome> {
    run_connected_inner(cli, cfg, ctx, remote)
}
