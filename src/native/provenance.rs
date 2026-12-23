//! Structured write provenance for every request seeds sends to quipu.
//!
//! Who wrote a fact must be machine-readable. Beside the bounded `X-Quipu-Client: seeds/<command>` metric label,
//! each request carries up to six headers from the environment. The task
//! label is diagnostic metadata: an explicit declaration takes precedence over
//! a bounded parsed-command fallback:
//!
//! | header            | first of                                                        |
//! |-------------------|-----------------------------------------------------------------|
//! | `X-Quipu-Agent`   | `QUIPU_AGENT`; `SHANTY_AGENT` inside an agent session; `seeds`  |
//! | `X-Quipu-Harness` | `QUIPU_HARNESS`; `claude` (`CLAUDECODE=1`); `codex` (`CODEX_HOME`); `cli` |
//! | `X-Quipu-Model`   | `QUIPU_MODEL`; `SHANTY_MODEL`                                   |
//! | `X-Quipu-Session` | `QUIPU_SESSION`; the harness's own: `CODEX_SESSION_ID` then `CODEX_THREAD_ID` in a Codex session, else `CLAUDE_CODE_SESSION_ID` |
//! | `X-Quipu-Host`    | `QUIPU_HOST`; the machine's hostname                            |
//! | `X-Quipu-Task`    | explicit valid `QUIPU_TASK`; absent only: finite CLI verb       |
//!
//! An agent session is `CLAUDECODE=1` or a non-empty `CODEX_HOME`. Outside one,
//! an inherited `SHANTY_AGENT` is ignored, so a cron or service that merely
//! inherited it is never credited to an agent. A cron or service running `sd`
//! names itself with the overrides, e.g. `QUIPU_AGENT=nightly-sync
//! QUIPU_HARNESS=cron`.
//!
//! An empty variable counts as unset except `QUIPU_TASK`: its presence suppresses
//! the command fallback even when its value is invalid. A field that cannot be filled is
//! OMITTED, never guessed. Values keep only printable ASCII (`0x21..=0x7e`
//! and space), are trimmed of surrounding spaces and cut to 128 characters, so
//! a header can never carry a CR/LF; a value left empty by that is omitted.
//!
//! This is the same contract as the stack's other quipu writers. The header
//! set is computed once per process ([`headers`]).

use std::sync::OnceLock;

/// The agent seeds names itself when no override or agent session does.
pub const PRODUCER: &str = "seeds";
/// The harness seeds names itself when no override or agent session does.
pub const PRODUCER_HARNESS: &str = "cli";
/// The longest value a provenance header may carry.
pub const MAX_LEN: usize = 128;

/// The provenance fields, in header order.
pub const FIELDS: [(&str, &str); 6] = [
    ("agent", "X-Quipu-Agent"),
    ("harness", "X-Quipu-Harness"),
    ("model", "X-Quipu-Model"),
    ("session", "X-Quipu-Session"),
    ("host", "X-Quipu-Host"),
    ("task", "X-Quipu-Task"),
];

/// Keep printable ASCII and space only, trim spaces, cut to [`MAX_LEN`].
/// `None` when nothing is left.
pub fn clean(value: &str) -> Option<String> {
    let kept: String = value
        .chars()
        .filter(|c| matches!(c, '\x21'..='\x7e' | ' '))
        .collect();
    let text: String = kept.trim_matches(' ').chars().take(MAX_LEN).collect();
    (!text.is_empty()).then_some(text)
}

/// A declared task id compatible with the server's bounded task label.
/// Invalid values are omitted rather than cleaned into another task's id.
/// This is diagnostic metadata, never a principal or a write authorization.
pub fn task_header(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')))
    .then(|| value.to_ascii_lowercase())
}

/// The provenance headers `(name, value)` for the environment `env` (a lookup
/// by variable name) on a machine named `hostname`, by the precedence in the
/// module doc. Pure: tests pass a map, the process passes its environment.
pub fn headers_from(
    env: impl Fn(&str) -> Option<String>,
    hostname: impl FnOnce() -> Option<String>,
) -> Vec<(&'static str, String)> {
    // An empty variable is unset, as in the other writers.
    let get = |k: &str| env(k).filter(|v| !v.is_empty());
    let claude = get("CLAUDECODE").as_deref() == Some("1");
    let codex = get("CODEX_HOME").is_some();
    let in_session = claude || codex;
    let session_harness = if claude {
        Some("claude".to_string())
    } else if codex {
        Some("codex".to_string())
    } else {
        None
    };
    let raw = [
        get("QUIPU_AGENT")
            .or_else(|| in_session.then(|| get("SHANTY_AGENT")).flatten())
            .or_else(|| Some(PRODUCER.to_string())),
        get("QUIPU_HARNESS")
            .or(session_harness)
            .or_else(|| Some(PRODUCER_HARNESS.to_string())),
        get("QUIPU_MODEL").or_else(|| get("SHANTY_MODEL")),
        // The session id of the harness this IS. Codex exports its own to tool
        // shells; reading only Claude's left every Codex write sessionless, and
        // an inherited Claude id inside Codex would credit the wrong session.
        get("QUIPU_SESSION").or_else(|| {
            if codex && !claude {
                get("CODEX_SESSION_ID").or_else(|| get("CODEX_THREAD_ID"))
            } else {
                get("CLAUDE_CODE_SESSION_ID")
            }
        }),
        get("QUIPU_HOST").or_else(|| hostname().filter(|h| !h.is_empty())),
        // Presence, including an empty declaration, suppresses the fallback.
        match env("QUIPU_TASK") {
            Some(value) => task_header(&value),
            None => super::command_context::task().map(str::to_string),
        },
    ];
    FIELDS
        .iter()
        .zip(raw)
        .filter_map(|((_, header), value)| Some((*header, clean(&value?)?)))
        .collect()
}

/// This process's provenance headers, computed on first use.
pub fn headers() -> &'static [(&'static str, String)] {
    static HEADERS: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();
    HEADERS.get_or_init(|| {
        headers_from(
            |k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()),
            hostname,
        )
    })
}

/// Wrapper verbs are a closed vocabulary. A syntactically valid token can
/// still be an item ID, so never forward the supplied string itself.
fn operation(env: impl Fn(&str) -> Option<String>, fallback: &str) -> String {
    const WRAPPER_VERBS: &[&str] = &[
        "create", "update", "comment", "comments", "close", "reopen", "anchor", "inbox",
    ];
    let declared = env("QUIPU_OPERATION").and_then(|v| task_header(&v));
    quipu::metrics::operations::OPERATIONS
        .iter()
        .chain(WRAPPER_VERBS)
        .copied()
        .find(|verb| Some(*verb) == declared.as_deref())
        .or_else(super::command_context::command)
        .unwrap_or(fallback)
        .to_owned()
}

fn write_operation(req: ureq::Request) -> ureq::Request {
    req.set(
        "X-Quipu-Operation",
        &operation(|key| std::env::var(key).ok(), "other"),
    )
}

/// Keep the metric label outside the provenance snapshot. Match Quipu's
/// clean_agent, omitting empty results so the server falls back to the agent.
fn with_agent_class(req: ureq::Request) -> ureq::Request {
    if req.header("X-Quipu-Agent").is_none() {
        return req;
    }
    let Ok(value) = std::env::var("QUIPU_AGENT_CLASS") else {
        return req;
    };
    let class: String = value
        .split(['/', ' ', '\t', '\n', '\r'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(32)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if class.is_empty() {
        req
    } else {
        req.set("X-Quipu-Agent-Class", &class)
    }
}

/// Set this process's provenance headers on a request.
pub fn apply(req: ureq::Request) -> ureq::Request {
    let mut req = write_operation(req);
    req = req.set("X-Quipu-Client", &super::command_context::client());
    for (name, value) in headers() {
        req = req.set(name, value);
    }
    with_agent_class(req)
}

/// Read attribution is separate from writer provenance. An absent caller is
/// omitted rather than naming the executable as a crew member. Source and
/// operation are diagnostic declarations and grant no authority.
pub fn read_headers_from(
    env: impl Fn(&str) -> Option<String>,
    hostname: impl FnOnce() -> Option<String>,
    operation: &str,
) -> Vec<(&'static str, String)> {
    let declared = declared_agent_from(&env);
    let mut result = headers_from(&env, hostname);
    if declared.is_none() {
        result.retain(|(name, _)| *name != "X-Quipu-Agent");
    }
    result.extend(read_declarations_from(&env, operation));
    result
}

/// The agent a caller DECLARED: `QUIPU_AGENT`, else `SHANTY_AGENT` inside an
/// agent session. Never the [`PRODUCER`] fallback, never an inherited
/// `SHANTY_AGENT` outside a session. Cleaned like every header value.
pub fn declared_agent_from(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let in_session = env("CLAUDECODE").as_deref() == Some("1")
        || env("CODEX_HOME").is_some_and(|v| !v.is_empty());
    env("QUIPU_AGENT")
        .filter(|v| !v.is_empty())
        .or_else(|| in_session.then(|| env("SHANTY_AGENT")).flatten())
        .as_deref()
        .and_then(clean)
}

/// Headers added to an already signed READ: the two read declarations plus the
/// declared agent, when there is one (aegis-3a99.3). On a signed request the
/// verified key, never this header, is the actor; quipu logs the header only as
/// declared attribution, so reads from a shared host key can still be told
/// apart by crew member. Session stays withheld; writes keep [`apply_signed`].
pub fn signed_read_headers_from(
    env: impl Fn(&str) -> Option<String>,
    operation: &str,
) -> Vec<(&'static str, String)> {
    let mut result: Vec<(&'static str, String)> = read_declarations_from(&env, operation)
        .into_iter()
        .collect();
    if let Some(agent) = declared_agent_from(&env) {
        result.push(("X-Quipu-Agent", agent));
    }
    result
}

/// The two bounded read declarations alone: source and operation. They name
/// what is reading, not who, so they are safe on a signed request too, where
/// the verified key (never these headers) supplies the actor (aegis-dnw).
pub fn read_declarations_from(
    env: impl Fn(&str) -> Option<String>,
    endpoint: &str,
) -> [(&'static str, String); 2] {
    // Reserve create for mutation requests. Only a receipt proves success.
    let mut declared = operation(&env, endpoint);
    if declared == "create" {
        declared = endpoint.to_owned();
    }
    [
        (
            "X-Quipu-Source",
            env("QUIPU_SOURCE")
                .and_then(|v| task_header(&v))
                .unwrap_or_else(|| super::command_context::source().to_string()),
        ),
        ("X-Quipu-Operation", declared),
    ]
}

fn read_priority(req: ureq::Request) -> ureq::Request {
    if super::config::background_reads() {
        req.set("X-Quipu-Priority", "background")
    } else {
        req
    }
}

/// Apply read metadata only. Writer provenance/signatures use `apply` unchanged.
pub fn apply_read(mut req: ureq::Request, operation: &str) -> ureq::Request {
    req = read_priority(req);
    req = req.set("X-Quipu-Client", &super::command_context::client());
    // Preserve the writer's legacy first-request snapshot, even when that
    // request is a read. Read declarations remain separate from that snapshot.
    let _ = headers();
    for (name, value) in read_headers_from(
        |k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()),
        hostname,
        operation,
    ) {
        req = req.set(name, &value);
    }
    with_agent_class(req)
}

/// Add the read declarations and the declared agent to an already signed read
/// ([`signed_read_headers_from`]). Session stays withheld (see
/// [`apply_signed`]); the signature covers method, path, content type and
/// body, so these diagnostic headers do not alter it.
pub fn apply_signed_read(mut req: ureq::Request, operation: &str) -> ureq::Request {
    req = read_priority(signed_metadata(req));
    for (name, value) in signed_read_headers_from(
        |k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()),
        operation,
    ) {
        req = req.set(name, &value);
    }
    with_agent_class(req)
}

/// The machine's hostname: the kernel's on Linux, else `hostname(1)`.
pub(super) fn hostname() -> Option<String> {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    read("/proc/sys/kernel/hostname")
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        })
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
}

/// Diagnostic metadata cannot assert the agent/session on a signed request.
/// The receiving protected registry supplies both fields from the verified key.
pub fn apply_signed(req: ureq::Request) -> ureq::Request {
    write_operation(signed_metadata(req))
}

fn signed_metadata(mut req: ureq::Request) -> ureq::Request {
    req = req.set("X-Quipu-Client", &super::command_context::client());
    for (name, value) in headers() {
        if !matches!(*name, "X-Quipu-Agent" | "X-Quipu-Session") {
            req = req.set(name, value);
        }
    }
    req
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn parsed_command_task_is_absent_only_fallback() {
        use clap::Parser;
        let cli = super::super::cli::Cli::try_parse_from(["sd", "show", "private-item"]).unwrap();
        let _scope = super::super::command_context::Scope::new(&cli.command);
        assert_eq!(run(&[], None)["X-Quipu-Task"], "sd-show");
        assert_eq!(
            run(&[("QUIPU_TASK", "Exact-Work")], None)["X-Quipu-Task"],
            "exact-work"
        );
        for invalid in ["", "bad task", "private/item"] {
            assert!(!run(&[("QUIPU_TASK", invalid)], None).contains_key("X-Quipu-Task"));
        }
        let read: BTreeMap<_, _> = read_headers_from(|_| None, || None, "query")
            .into_iter()
            .collect();
        assert_eq!(read["X-Quipu-Task"], "sd-show");
        assert!(!read.contains_key("X-Quipu-Agent"));
        assert!(!read.contains_key("X-Quipu-Session"));
    }

    fn run(vars: &[(&str, &str)], host: Option<&str>) -> BTreeMap<&'static str, String> {
        let env: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        headers_from(|k| env.get(k).cloned(), || host.map(str::to_string))
            .into_iter()
            .collect()
    }

    fn expect(pairs: &[(&'static str, &str)]) -> BTreeMap<&'static str, String> {
        pairs.iter().map(|(k, v)| (*k, v.to_string())).collect()
    }

    fn signed_read(vars: &[(&str, &str)]) -> BTreeMap<&'static str, String> {
        let env: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        signed_read_headers_from(|k| env.get(k).cloned(), "query")
            .into_iter()
            .collect()
    }

    #[test]
    fn signed_read_carries_the_declared_agent_from_an_agent_session() {
        // aegis-3a99.3: crew reads on a shared host key were logged agent=None.
        let h = signed_read(&[("CLAUDECODE", "1"), ("SHANTY_AGENT", "ian")]);
        assert_eq!(h.get("X-Quipu-Agent").map(String::as_str), Some("ian"));
        assert_eq!(
            h.get("X-Quipu-Operation").map(String::as_str),
            Some("query")
        );
        let h = signed_read(&[("CODEX_HOME", "/c"), ("SHANTY_AGENT", "wu")]);
        assert_eq!(h.get("X-Quipu-Agent").map(String::as_str), Some("wu"));
    }

    #[test]
    fn signed_read_explicit_quipu_agent_wins() {
        let h = signed_read(&[
            ("QUIPU_AGENT", "cron-nightly"),
            ("CLAUDECODE", "1"),
            ("SHANTY_AGENT", "ian"),
        ]);
        assert_eq!(
            h.get("X-Quipu-Agent").map(String::as_str),
            Some("cron-nightly")
        );
    }

    #[test]
    fn signed_read_never_invents_or_inherits_an_agent() {
        // No declaration: omitted, never the "seeds" producer fallback.
        assert!(!signed_read(&[]).contains_key("X-Quipu-Agent"));
        // An inherited SHANTY_AGENT outside a session is not a declaration.
        assert!(!signed_read(&[("SHANTY_AGENT", "ian")]).contains_key("X-Quipu-Agent"));
        // Empty and unprintable-only values are omitted.
        assert!(!signed_read(&[("QUIPU_AGENT", "")]).contains_key("X-Quipu-Agent"));
        assert!(!signed_read(&[("QUIPU_AGENT", "\r\n")]).contains_key("X-Quipu-Agent"));
    }

    #[test]
    fn signed_read_withholds_session_and_signed_writes_withhold_agent() {
        let h = signed_read(&[
            ("CLAUDECODE", "1"),
            ("SHANTY_AGENT", "ian"),
            ("CLAUDE_CODE_SESSION_ID", "s-1"),
            ("QUIPU_SESSION", "s-2"),
        ]);
        assert!(!h.contains_key("X-Quipu-Session"), "{h:?}");
        let keys: Vec<_> = h.keys().copied().collect();
        assert_eq!(
            keys,
            vec!["X-Quipu-Agent", "X-Quipu-Operation", "X-Quipu-Source"]
        );
    }

    #[test]
    fn signed_read_agent_value_is_cleaned_and_bounded() {
        let long = "a".repeat(300);
        let h = signed_read(&[("QUIPU_AGENT", &long)]);
        assert_eq!(h["X-Quipu-Agent"].len(), MAX_LEN);
        let h = signed_read(&[("QUIPU_AGENT", "  ian\u{7f}  ")]);
        assert_eq!(h["X-Quipu-Agent"], "ian");
    }

    #[test]
    fn agent_class_is_only_a_metric_label() {
        const CHILD: &str = "SEEDS_EXPECTED_CLASS";
        if let Ok(expected) = std::env::var(CHILD) {
            let expected = (!expected.is_empty()).then_some(expected.as_str());
            let read = || ureq::get("http://example.test/query");
            let write = || ureq::post("http://example.test/update");
            for request in [
                apply_read(read(), "query"),
                apply_signed_read(read(), "query"),
                apply(write()),
            ] {
                assert_eq!(request.header("X-Quipu-Agent"), Some("worker-42"));
                assert_eq!(request.header("X-Quipu-Agent-Class"), expected);
            }
            assert_eq!(apply_signed(write()).header("X-Quipu-Agent-Class"), None);
            assert!(!headers()
                .iter()
                .any(|(name, _)| *name == "X-Quipu-Agent-Class"));
            return;
        }

        for (value, expected) in [
            (None, ""),
            (Some("  \t"), ""),
            (Some("!!!/ignored"), ""),
            (Some("Worker-Re!view_2.0/version"), "worker-review_2.0"),
            (
                Some("ABCDEFGHIJKLMNOPQRSTUVWXYZ123456789"),
                "abcdefghijklmnopqrstuvwxyz123456",
            ),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "native::provenance::tests::agent_class_is_only_a_metric_label",
                ])
                .env_clear()
                .env(CHILD, expected)
                .env("QUIPU_AGENT", "worker-42");
            if let Some(value) = value {
                child.env("QUIPU_AGENT_CLASS", value);
            }
            assert!(child.status().unwrap().success(), "{value:?}");
        }
    }

    #[test]
    fn read_initializes_existing_write_snapshot() {
        const CHILD: &str = "SEEDS_WRITE_SNAPSHOT_CONTROL";
        if std::env::var(CHILD).as_deref() == Ok("1") {
            // The isolated child owns its environment; no supervisor or other
            // parallel test process is changed. Builders send no network traffic.
            let read = apply_read(ureq::get("http://example.test/health"), "health");
            assert_eq!(read.header("X-Quipu-Agent"), Some("before"));
            std::env::set_var("QUIPU_AGENT", "after");
            let write = apply(ureq::post("http://example.test/update"));
            assert_eq!(write.header("X-Quipu-Agent"), Some("before"));
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "native::provenance::tests::read_initializes_existing_write_snapshot",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, "1")
            .env("QUIPU_AGENT", "before")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn reads_keep_unknown_distinct_from_producer_and_preserve_writer_contract() {
        let read: BTreeMap<_, _> = read_headers_from(|_| None, || Some("host".into()), "query")
            .into_iter()
            .collect();
        assert!(!read.contains_key("X-Quipu-Agent"));
        assert_eq!(read["X-Quipu-Source"], "seeds");
        assert_eq!(read["X-Quipu-Operation"], "query");
        assert_eq!(run(&[], Some("host"))["X-Quipu-Agent"], "seeds");
    }

    #[test]
    fn read_context_preserves_explicit_declarations_and_ignores_stale_crew() {
        let vars = BTreeMap::from([
            ("QUIPU_AGENT", "reader"),
            ("SHANTY_AGENT", "stale"),
            ("QUIPU_TASK", "test-work"),
            ("QUIPU_SESSION", "session"),
            ("QUIPU_SOURCE", "supervisor"),
            ("QUIPU_OPERATION", "ready"),
        ]);
        let result: BTreeMap<_, _> =
            read_headers_from(|k| vars.get(k).map(|v| v.to_string()), || None, "query")
                .into_iter()
                .collect();
        for (key, expected) in [
            ("X-Quipu-Agent", "reader"),
            ("X-Quipu-Task", "test-work"),
            ("X-Quipu-Session", "session"),
            ("X-Quipu-Source", "supervisor"),
            ("X-Quipu-Operation", "ready"),
        ] {
            assert_eq!(result[key], expected);
        }
        let stale = read_headers_from(
            |k| (k == "SHANTY_AGENT").then(|| "stale".into()),
            || None,
            "health",
        );
        assert!(!stale.iter().any(|(k, _)| *k == "X-Quipu-Agent"));
        let known = read_headers_from(
            |k| match k {
                "SHANTY_AGENT" => Some("crew".into()),
                "CODEX_HOME" => Some("declared".into()),
                _ => None,
            },
            || None,
            "query",
        );
        assert!(known
            .iter()
            .any(|(k, v)| *k == "X-Quipu-Agent" && v == "crew"));
    }

    #[test]
    fn explicit_task_metadata_is_bounded_and_never_inferred() {
        assert_eq!(
            task_header("  TASK-1.Child_2  "),
            Some("task-1.child_2".into())
        );
        assert!(task_header(&"a".repeat(64)).is_some());
        for bad in [
            "".into(),
            "a".repeat(65),
            "task/1".into(),
            "task\r\n1".into(),
            "tâsk".into(),
        ] {
            assert!(task_header(&bad).is_none(), "invalid task {bad:?}");
        }
        assert_eq!(
            run(&[("QUIPU_TASK", "Task-1")], None)["X-Quipu-Task"],
            "task-1"
        );
        assert!(!run(&[("QUIPU_TASK", "task/1")], None).contains_key("X-Quipu-Task"));
        assert!(
            !run(&[("SHANTY_AGENT", "task-1"), ("CODEX_HOME", "/c")], None)
                .contains_key("X-Quipu-Task")
        );
    }

    #[test]
    fn a_plain_shell_names_the_producer() {
        assert_eq!(
            run(&[], Some("box")),
            expect(&[
                ("X-Quipu-Agent", "seeds"),
                ("X-Quipu-Harness", "cli"),
                ("X-Quipu-Host", "box"),
            ])
        );
    }

    #[test]
    fn an_inherited_shanty_agent_outside_a_session_is_ignored() {
        let h = run(&[("SHANTY_AGENT", "x"), ("CLAUDECODE", "0")], Some("box"));
        assert_eq!(h["X-Quipu-Agent"], "seeds");
        assert_eq!(h["X-Quipu-Harness"], "cli");
    }

    #[test]
    fn a_claude_session_names_its_agent_model_and_session() {
        assert_eq!(
            run(
                &[
                    ("CLAUDECODE", "1"),
                    ("SHANTY_AGENT", "x"),
                    ("SHANTY_MODEL", "m-1"),
                    ("CLAUDE_CODE_SESSION_ID", "s-1"),
                ],
                Some("box"),
            ),
            expect(&[
                ("X-Quipu-Agent", "x"),
                ("X-Quipu-Harness", "claude"),
                ("X-Quipu-Model", "m-1"),
                ("X-Quipu-Session", "s-1"),
                ("X-Quipu-Host", "box"),
            ])
        );
    }

    #[test]
    fn a_codex_session_is_a_session_too() {
        let h = run(&[("CODEX_HOME", "/c"), ("SHANTY_AGENT", "x")], Some("box"));
        assert_eq!(h["X-Quipu-Agent"], "x");
        assert_eq!(h["X-Quipu-Harness"], "codex");
        // An empty CODEX_HOME is no session.
        let h = run(&[("CODEX_HOME", ""), ("SHANTY_AGENT", "x")], Some("box"));
        assert_eq!(h["X-Quipu-Agent"], "seeds");
        assert_eq!(h["X-Quipu-Harness"], "cli");
    }

    #[test]
    fn a_codex_session_names_its_own_session() {
        let h = run(
            &[
                ("CODEX_HOME", "/c"),
                ("SHANTY_AGENT", "x"),
                ("CODEX_SESSION_ID", "cs-1"),
                ("CODEX_THREAD_ID", "ct-1"),
                // Inherited from a Claude shell that launched Codex: not ours.
                ("CLAUDE_CODE_SESSION_ID", "s-1"),
            ],
            Some("box"),
        );
        assert_eq!(h["X-Quipu-Session"], "cs-1");
        // The thread id is the fallback when only it is exported.
        let h = run(
            &[("CODEX_HOME", "/c"), ("CODEX_THREAD_ID", "ct-1")],
            Some("box"),
        );
        assert_eq!(h["X-Quipu-Session"], "ct-1");
        // Outside a Codex session its ids are ignored, like SHANTY_AGENT.
        let h = run(&[("CODEX_SESSION_ID", "cs-1")], Some("box"));
        assert!(!h.contains_key("X-Quipu-Session"));
    }

    #[test]
    fn a_session_without_shanty_agent_falls_back_to_the_producer() {
        let h = run(&[("CLAUDECODE", "1")], Some("box"));
        assert_eq!(h["X-Quipu-Agent"], "seeds");
        assert_eq!(h["X-Quipu-Harness"], "claude");
    }

    #[test]
    fn explicit_overrides_win_over_everything() {
        assert_eq!(
            run(
                &[
                    ("CLAUDECODE", "1"),
                    ("SHANTY_AGENT", "x"),
                    ("SHANTY_MODEL", "m-1"),
                    ("CLAUDE_CODE_SESSION_ID", "s-1"),
                    ("QUIPU_AGENT", "nightly"),
                    ("QUIPU_HARNESS", "cron"),
                    ("QUIPU_MODEL", "m-2"),
                    ("QUIPU_SESSION", "s-2"),
                    ("QUIPU_HOST", "named"),
                ],
                Some("box"),
            ),
            expect(&[
                ("X-Quipu-Agent", "nightly"),
                ("X-Quipu-Harness", "cron"),
                ("X-Quipu-Model", "m-2"),
                ("X-Quipu-Session", "s-2"),
                ("X-Quipu-Host", "named"),
            ])
        );
    }

    #[test]
    fn an_empty_override_counts_as_unset() {
        let h = run(
            &[
                ("QUIPU_AGENT", ""),
                ("QUIPU_HARNESS", ""),
                ("QUIPU_HOST", ""),
            ],
            Some("box"),
        );
        assert_eq!(h["X-Quipu-Agent"], "seeds");
        assert_eq!(h["X-Quipu-Harness"], "cli");
        assert_eq!(h["X-Quipu-Host"], "box");
    }

    #[test]
    fn a_field_that_cannot_be_filled_is_omitted() {
        let h = run(&[], None);
        assert!(!h.contains_key("X-Quipu-Host"), "{h:?}");
        assert!(!h.contains_key("X-Quipu-Model"), "{h:?}");
        assert!(!h.contains_key("X-Quipu-Session"), "{h:?}");
        assert!(!run(&[], Some("")).contains_key("X-Quipu-Host"));
    }

    #[test]
    fn a_value_sanitized_to_nothing_is_omitted_not_replaced() {
        // As in the other writers: the override was chosen, then cleaned.
        let h = run(
            &[("QUIPU_AGENT", "\r\n\t"), ("QUIPU_MODEL", "  ")],
            Some("box"),
        );
        assert!(!h.contains_key("X-Quipu-Agent"), "{h:?}");
        assert!(!h.contains_key("X-Quipu-Model"), "{h:?}");
    }

    #[test]
    fn the_sanitizer_drops_control_and_non_ascii_and_caps_length() {
        assert_eq!(clean("a\r\nX-Evil: 1").as_deref(), Some("aX-Evil: 1"));
        assert_eq!(clean("\x00t\x7fa\tb\x1b").as_deref(), Some("tab"));
        assert_eq!(clean("caf\u{e9} \u{2603}x").as_deref(), Some("caf x"));
        assert_eq!(clean("  padded  ").as_deref(), Some("padded"));
        assert_eq!(clean("\u{e9}\n"), None);
        assert_eq!(clean(""), None);
        let long = "z".repeat(300);
        assert_eq!(clean(&long).unwrap().len(), MAX_LEN);
        // Trimmed before the cut, as in the other writers.
        let padded = format!("   {}", "y".repeat(200));
        assert_eq!(clean(&padded).unwrap(), "y".repeat(MAX_LEN));
        // Every character that survives is header-safe.
        let all: String = (0u32..0x3000).filter_map(char::from_u32).collect();
        let kept = clean(&all).unwrap();
        assert!(kept.bytes().all(|b| (0x20..=0x7e).contains(&b)), "{kept:?}");
    }

    #[test]
    fn injection_through_the_environment_cannot_reach_a_header() {
        let h = run(
            &[("QUIPU_SESSION", "s\r\nAuthorization: Bearer x")],
            Some("box\n"),
        );
        assert_eq!(h["X-Quipu-Session"], "sAuthorization: Bearer x");
        assert_eq!(h["X-Quipu-Host"], "box");
    }

    #[test]
    fn the_process_set_is_computed_once_and_names_the_producer_or_agent() {
        let a = headers();
        let b = headers();
        assert!(std::ptr::eq(a, b));
        let names: Vec<&str> = a.iter().map(|(n, _)| *n).collect();
        assert!(names.iter().all(|n| FIELDS.iter().any(|(_, h)| h == n)));
    }
}
