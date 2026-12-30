//! End-to-end: the built `sd` binary, its configuration, its store file, and
//! concurrent processes writing one store.
#![cfg(feature = "native")]
// These drive the native `sd` binary, so they use the process and the
// filesystem the core is barred from (clippy.toml).
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

#[path = "cli/list_deferral.rs"]
mod list_deferral;
#[path = "../src/native/test_tcp.rs"]
mod test_tcp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("seeds-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.config")).unwrap();
        std::fs::create_dir_all(root.join("work")).unwrap();
        Self { root }
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn cmd(&self, cwd: &Path, args: &[&str]) -> Command {
        self.cmd_with_binary(env!("CARGO_BIN_EXE_sd").as_ref(), cwd, args)
    }

    fn cmd_with_binary(&self, binary: &Path, cwd: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(binary);
        c.args(args)
            .current_dir(cwd)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("home/.config"))
            .env("SEEDS_ACTOR", "tester")
            // A bare --due date is 09:00 LOCAL; pin the zone so results do
            // not depend on the host.
            .env("TZ", "America/New_York")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for k in [
            "SEEDS_QUIPU_STORE",
            "SEEDS_QUIPU_URL",
            "SEEDS_GRAPH",
            "SEEDS_PREFIX",
            "SEEDS_AGENT_NAME",
            "SEEDS_HARNESS",
            "SEEDS_MODEL",
            "SEEDS_SESSION",
            "BR_AGENT_NAME",
            "BR_HARNESS",
            "BR_MODEL",
        ] {
            c.env_remove(k);
        }
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(&self.work(), args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let o = self.run(args);
        assert!(
            o.status.success(),
            "sd {args:?} failed ({:?}): {}",
            o.status.code(),
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        serde_json::from_str(&self.ok(&a)).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn ids(v: &Value) -> Vec<String> {
    let arr = v.as_array().or_else(|| v["issues"].as_array()).unwrap();
    arr.iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

#[test]
fn remote_export_at_refuses_before_http_or_artifact_creation() {
    use std::io::{Read, Write};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    use std::time::Duration;
    let s = Sandbox::new("remote-export-at");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let requests = Arc::new(AtomicUsize::new(0));
    let stop = stopped.clone();
    let count = requests.clone();
    let server = std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + Duration::from_secs(30),
                || stop.load(Ordering::SeqCst),
            ) {
                Ok(Some((mut stream, _))) => {
                    count.fetch_add(1, Ordering::SeqCst);
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut buffer = [0; 8192];
                    let _ = stream.read(&mut buffer);
                    let body = r#"{"boolean":false,"results":{"bindings":[{"n":{"type":"literal","value":"0"}}]}}"#;
                    let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = stream.write_all(reply.as_bytes());
                }
                Ok(None) => break,
                Err(e) => panic!("private listener: {e}"),
            }
        }
    });
    let destination = s.root.join("refused-pendant");
    let output = s
        .cmd(
            &s.work(),
            &[
                "--quipu",
                &url,
                "--graph",
                "https://example.org/project/test",
                "--at",
                "777",
                "export",
                "--to",
                destination.to_str().unwrap(),
                "--json",
            ],
        )
        .env_remove("SEEDS_QUIPU_TOKEN")
        .env_remove("QUIPU_AUTH_TOKEN")
        .output()
        .unwrap();
    std::fs::create_dir(&destination).unwrap();
    let retained = destination.join("export.nt");
    std::fs::write(&retained, "private existing artifact control").unwrap();
    let again = s
        .cmd(
            &s.work(),
            &[
                "--quipu",
                &url,
                "--graph",
                "https://example.org/project/test",
                "--at",
                "777",
                "export",
                "--to",
                destination.to_str().unwrap(),
            ],
        )
        .env_remove("SEEDS_QUIPU_TOKEN")
        .env_remove("QUIPU_AUTH_TOKEN")
        .output()
        .unwrap();
    stopped.store(true, Ordering::SeqCst);
    server.join().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not support --at"));
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "refuse before even a health/vocabulary probe"
    );
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("does not support --at"));
    assert_eq!(
        std::fs::read_to_string(retained).unwrap(),
        "private existing artifact control"
    );
    assert!(!destination.join("manifest.json").exists());
}

#[test]
fn key_init_derives_a_session_without_hostname_env() {
    let s = Sandbox::new("key-default-session");
    let o = s
        .cmd(
            &s.work(),
            &["key", "init", "--introducer", "reviewer", "--json"],
        )
        .env_remove("HOSTNAME")
        .env("USER", "tester")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let value: Value = serde_json::from_slice(&o.stdout).unwrap();
    let session = value["session"].as_str().unwrap();
    assert!(session.starts_with("seeds-") && session.ends_with("-tester"));
    assert!(seeds::native::attest::session_ok(session));
    let key = Path::new(value["key_file"].as_str().unwrap());
    assert!(key.starts_with(s.root.join("home/.config")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(key).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn key_init_explicit_session_does_not_need_host_or_user() {
    let s = Sandbox::new("key-explicit-session");
    let o = s
        .cmd(
            &s.work(),
            &[
                "key",
                "init",
                "--session",
                "explicit-session",
                "--introducer",
                "reviewer",
                "--json",
            ],
        )
        .env_remove("HOSTNAME")
        .env_remove("USER")
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let value: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(value["session"], "explicit-session");
}

#[test]
fn key_init_without_user_names_the_session_workaround() {
    let s = Sandbox::new("key-missing-user");
    let o = s
        .cmd(&s.work(), &["key", "init", "--introducer", "reviewer"])
        .env_remove("USER")
        .output()
        .unwrap();
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("pass --session"));
    assert!(String::from_utf8_lossy(&o.stderr)
        .contains("sd key init --session <SESSION> --introducer <LEAD>"));
    assert!(!s.root.join("home/.config/seeds/keys").exists());
}

#[test]
fn works_out_of_the_box_with_no_config_at_all() {
    let sb = Sandbox::new("oob");
    // Before anything is written: an empty answer that SAYS why it is empty.
    let o = sb.run(&["ready", "--json"]);
    assert_eq!(code(&o), 0);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "[]");
    assert!(String::from_utf8_lossy(&o.stderr).contains("created on first write"));

    let id = sb
        .ok(&["create", "first seed", "--silent"])
        .trim()
        .to_string();
    assert!(id.starts_with("sd-"), "{id}");
    assert!(sb.work().join(".seeds/seeds.db").is_file());
    assert_eq!(ids(&sb.json(&["ready"])), vec![id]);
}

#[test]
fn the_transcript_create_dep_ready_close_ready() {
    let sb = Sandbox::new("transcript");
    let a = sb
        .ok(&["create", "Write the parser", "-p", "1", "--silent"])
        .trim()
        .to_string();
    let b = sb
        .ok(&["create", "Design the grammar", "--silent"])
        .trim()
        .to_string();
    sb.ok(&["dep", "add", &a, &b]);
    assert_eq!(ids(&sb.json(&["ready"])), vec![b.clone()]);
    sb.ok(&["close", &b, "--reason", "grammar written"]);
    assert_eq!(ids(&sb.json(&["ready"])), vec![a.clone()]);
    let shown = sb.json(&["show", &a]);
    assert_eq!(shown[0]["dependencies"][0]["id"], b.as_str());
    assert_eq!(shown[0]["dependencies"][0]["status"], "closed");
}

#[test]
fn external_blocker_cli_is_persistent_and_has_live_show_and_graph() {
    let sb = Sandbox::new("external-blocker");
    let id = sb
        .ok(&["create", "external prerequisite", "--silent"])
        .trim()
        .to_string();
    sb.ok(&[
        "dep",
        "add",
        &id,
        "--blocker",
        "urn:test:gate",
        "--blocker-graph",
        "urn:test:foreign",
        "--ask",
        "ASK { FILTER(false) }",
    ]);
    assert!(!ids(&sb.json(&["ready"])).contains(&id));
    let shown = sb.json(&["show", &id]);
    assert_eq!(
        shown[0]["external_blockers"]["blockers"][0]["state"],
        "pending"
    );
    let graph = sb.json(&["graph", &id, "--dependencies"]);
    assert_eq!(
        graph["nodes"][0]["external_blockers"]["blockers"][0]["iri"],
        "urn:test:gate"
    );
    assert_eq!(
        sb.json(&["blockers", "events"])["events"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    sb.ok(&["dep", "remove", &id, "--blocker", "urn:test:gate"]);
    sb.ok(&["blockers", "reconcile"]);
    assert!(ids(&sb.json(&["ready"])).contains(&id));
    let first = sb.json(&["blockers", "events"]);
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first, sb.json(&["blockers", "events"]));
    let event = first["events"][0]["event_id"].as_str().unwrap();
    sb.ok(&["blockers", "ack", &id, event, "--receipt", "receipt-1"]);
    sb.ok(&["blockers", "ack", &id, event, "--receipt", "receipt-1"]);
    assert_eq!(
        sb.json(&["blockers", "events"])["events"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn targeted_blocker_reconcile_does_not_unlock_other_seeds() {
    let sb = Sandbox::new("targeted-blocker-reconcile");
    let first = sb.ok(&["create", "first", "--silent"]).trim().to_string();
    let second = sb.ok(&["create", "second", "--silent"]).trim().to_string();
    for id in [&first, &second] {
        sb.ok(&[
            "dep",
            "add",
            id,
            "--blocker",
            "urn:test:gate",
            "--blocker-graph",
            "urn:test:foreign",
            "--ask",
            "ASK { FILTER(false) }",
        ]);
    }
    // A matching reaction cannot certify a condition which is still pending.
    assert_eq!(
        sb.json(&["blockers", "reconcile", &first])["changed"],
        serde_json::json!([])
    );
    assert_eq!(sb.json(&["show", &first])[0]["status"], "blocked");
    for id in [&first, &second] {
        sb.ok(&["dep", "remove", id, "--blocker", "urn:test:gate"]);
    }
    let result = sb.json(&["blockers", "reconcile", &first]);
    assert_eq!(result["changed"].as_array().unwrap().len(), 1);
    assert_eq!(result["changed"][0]["issue_id"], first);
    assert_eq!(sb.json(&["show", &second])[0]["status"], "blocked");
    assert_eq!(
        sb.json(&["blockers", "reconcile", &first])["changed"],
        serde_json::json!([])
    );
    let events = sb.json(&["blockers", "events"]);
    assert_eq!(events["events"].as_array().unwrap().len(), 1);
    assert_eq!(events["events"][0]["issue_id"], first);
    // An unknown target must fail, never fall back to a project-wide sweep.
    assert!(!sb
        .run(&["blockers", "reconcile", "sd-does-not-exist"])
        .status
        .success());
    assert_eq!(sb.json(&["show", &second])[0]["status"], "blocked");
    // Existing unscoped invocation remains compatible.
    sb.ok(&["blockers", "reconcile"]);
    assert_eq!(sb.json(&["show", &second])[0]["status"], "open");
    assert_eq!(
        sb.json(&["blockers", "events"])["events"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let scoped = sb.json(&["blockers", "events", &first]);
    assert_eq!(scoped["events"].as_array().unwrap().len(), 1);
    assert_eq!(scoped["events"][0]["issue_id"], first);
    assert!(!sb
        .run(&["blockers", "events", "sd-does-not-exist"])
        .status
        .success());
}

#[test]
fn a_blocker_that_has_its_own_blocker_can_be_added() {
    // c -> b -> a. Adding the c -> b edge used to be refused by the shapes:
    // b was validated with its own blockedOn edge to a, and a was not in the
    // validated graph.
    let sb = Sandbox::new("chain");
    let a = sb.ok(&["create", "a", "--silent"]).trim().to_string();
    let b = sb
        .ok(&["create", "b", "--deps", &a, "--silent"])
        .trim()
        .to_string();
    let c = sb
        .ok(&["create", "c", "--deps", &b, "--silent"])
        .trim()
        .to_string();
    let d = sb.ok(&["create", "d", "--silent"]).trim().to_string();
    sb.ok(&["dep", "add", &d, &c]);
    assert_eq!(ids(&sb.json(&["ready"])), vec![a.clone()]);
    sb.ok(&["close", &a, "--reason", "done"]);
    assert_eq!(ids(&sb.json(&["ready"])), vec![b]);
    // The edges that were not written still hold: a dangling blocker is refused.
    let o = sb.run(&["create", "e", "--deps", "sd-nope"]);
    assert!(!o.status.success());
}

#[test]
fn a_workflow_step_creates_its_seed_once() {
    let sb = Sandbox::new("keyed");
    let args = [
        "create",
        "triage the report",
        "--workflow-run",
        "r1",
        "--step",
        "triage",
        "--silent",
    ];
    let a = sb.ok(&args).trim().to_string();
    assert!(a.starts_with("sd-w"), "{a}");
    // The retry names the same seed and writes nothing new.
    let again = sb.run(&[
        "create",
        "triage the report",
        "--workflow-run",
        "r1",
        "--step",
        "triage",
    ]);
    assert!(again.status.success());
    assert!(String::from_utf8_lossy(&again.stdout).contains("exists"));
    assert_eq!(sb.ok(&args).trim(), a);
    assert_eq!(ids(&sb.json(&["list"])), vec![a.clone()]);
    // The retry wrote nothing, so it names no transaction.
    let j = sb.json(&[
        "create",
        "triage the report",
        "--workflow-run",
        "r1",
        "--step",
        "triage",
    ]);
    assert_eq!(j["id"], a.as_str());
    assert_eq!(j["tx"], Value::Null);
    // A second visit to the same step is a new seed.
    let b = sb
        .ok(&[
            "create",
            "triage again",
            "--workflow-run",
            "r1",
            "--step",
            "triage",
            "--visit",
            "2",
            "--silent",
        ])
        .trim()
        .to_string();
    assert_ne!(a, b);
    // The run is recorded on the seed.
    assert_eq!(
        sb.json(&["show", &a])[0]["workflow_run"],
        "urn:shuttle:run:r1"
    );
    // Misuse is a usage error (exit 2), never a silent random id.
    for bad in [
        vec!["create", "x", "--step", "triage"],
        vec!["create", "x", "--workflow-run", "r1", "--visit", "2"],
        vec![
            "create",
            "x",
            "--workflow-run",
            "r1",
            "--step",
            "s",
            "--visit",
            "0",
        ],
    ] {
        assert_eq!(sb.run(&bad).status.code(), Some(2), "{bad:?}");
    }
}

#[test]
fn concurrent_creates_of_one_workflow_step_make_one_seed() {
    let sb = Sandbox::new("keyed-race");
    sb.ok(&["create", "warm the store", "--silent"]);
    const N: usize = 8;
    let children: Vec<_> = (0..N)
        .map(|_| {
            sb.cmd(
                &sb.work(),
                &[
                    "create",
                    "raced",
                    "--workflow-run",
                    "r9",
                    "--step",
                    "s",
                    "--silent",
                ],
            )
            .spawn()
            .unwrap()
        })
        .collect();
    let mut got = std::collections::BTreeSet::new();
    for c in children {
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        got.insert(String::from_utf8_lossy(&o.stdout).trim().to_string());
    }
    assert_eq!(got.len(), 1, "every caller must get the same seed: {got:?}");
    let listed = sb.json(&["list"]);
    let raced = listed["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["title"] == "raced")
        .count();
    assert_eq!(raced, 1, "exactly one seed for (run, step, visit)");
}

#[test]
fn close_refuses_an_open_deploy_admission_even_with_force() {
    let sb = Sandbox::new("open-deploy-admission");
    let id = sb
        .ok(&["create", "operation", "--silent"])
        .trim()
        .to_string();
    let context =
        r#"{"deploy_admission":{"schema":"aegis.deploy-admission/v1","phase":"planned"}}"#;
    sb.ok(&["update", &id, "--agent-context", context]);
    let before = sb.json(&["show", &id]);
    for args in [
        vec!["close", &id, "--force", "--reason", "done"],
        vec!["update", &id, "--status", "closed"],
    ] {
        let out = sb.run(&args);
        assert_eq!(code(&out), 5, "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("deploy admission"));
        let after = sb.json(&["show", &id]);
        assert_eq!(after[0]["status"], "open");
        assert_eq!(after[0]["agent_context"], before[0]["agent_context"]);
    }
    sb.ok(&[
        "update",
        &id,
        "--force",
        "--agent-context",
        r#"{"deploy_admission":{"schema":"aegis.deploy-admission/v1","phase":"cancelled"}}"#,
    ]);
    sb.ok(&["close", &id, "--reason", "admission cancelled"]);
    assert_eq!(sb.json(&["show", &id])[0]["status"], "closed");
}

#[test]
fn close_records_how_a_seed_ended() {
    let sb = Sandbox::new("outcome");
    let a = sb.ok(&["create", "a", "--silent"]).trim().to_string();
    let b = sb.ok(&["create", "b", "--silent"]).trim().to_string();
    assert_eq!(
        sb.json(&["show", &a])[0]["outcome"],
        Value::Null,
        "open: no outcome"
    );
    sb.ok(&["close", &a, "--reason", "shipped"]);
    assert_eq!(sb.json(&["show", &a])[0]["outcome"], "done", "the default");
    sb.ok(&[
        "close",
        &b,
        "--reason",
        "not needed",
        "--outcome",
        "abandoned",
    ]);
    assert_eq!(sb.json(&["show", &b])[0]["outcome"], "abandoned");
    // An unknown outcome is a usage error and writes nothing.
    let c = sb.ok(&["create", "c", "--silent"]).trim().to_string();
    let bad = sb.run(&["close", &c, "--outcome", "wontdo"]);
    assert_eq!(bad.status.code(), Some(2));
    assert_eq!(sb.json(&["show", &c])[0]["status"], "open");
    // Reopening clears it; closing again without --outcome is done again.
    sb.ok(&["update", &b, "--status", "open"]);
    assert_eq!(sb.json(&["show", &b])[0]["outcome"], Value::Null);
    sb.ok(&["close", &b, "--reason", "after all"]);
    assert_eq!(sb.json(&["show", &b])[0]["outcome"], "done");
}

#[test]
fn concurrent_label_writes_from_separate_processes_lose_nothing() {
    let sb = Sandbox::new("concurrent-labels");
    let id = sb
        .ok(&["create", "contended", "--silent"])
        .trim()
        .to_string();
    const N: usize = 8;
    let children: Vec<_> = (0..N)
        .map(|i| {
            sb.cmd(
                &sb.work(),
                &["update", &id, "--add-label", &format!("l{i}")],
            )
            .spawn()
            .unwrap()
        })
        .collect();
    for c in children {
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success());
    }
    let s = &sb.json(&["show", &id])[0];
    let labels: Vec<&str> = s["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert_eq!(labels.len(), N, "every concurrent write landed: {labels:?}");
    assert_eq!(s["revision"], 1 + N as u64);
}

#[test]
fn simultaneous_claims_on_a_fresh_seed_have_exactly_one_winner() {
    let sb = Sandbox::new("claim-race");
    let id = sb.ok(&["create", "race", "--silent"]).trim().to_string();
    let procs: Vec<_> = (0..6)
        .map(|i| {
            sb.cmd(
                &sb.work(),
                &["update", &id, "--claim", "--actor", &format!("racer{i}")],
            )
            .spawn()
            .unwrap()
        })
        .collect();
    let codes: Vec<i32> = procs
        .into_iter()
        .map(|p| code(&p.wait_with_output().unwrap()))
        .collect();
    assert_eq!(codes.iter().filter(|c| **c == 0).count(), 1, "{codes:?}");
    assert_eq!(codes.iter().filter(|c| **c == 4).count(), 5, "{codes:?}");
    let winner = sb.json(&["show", &id])[0]["assignee"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(winner.starts_with("racer"));
    // And a latecomer is refused too.
    assert_eq!(
        code(&sb.run(&["update", &id, "--claim", "--actor", "late"])),
        4
    );
    assert_eq!(sb.json(&["show", &id])[0]["assignee"], winner.as_str());
}

#[test]
fn project_toml_beats_user_toml_and_env_beats_both() {
    let sb = Sandbox::new("config-precedence");
    std::fs::create_dir_all(sb.root.join("home/.config/seeds")).unwrap();
    std::fs::write(
        sb.root.join("home/.config/seeds/config.toml"),
        "[quipu]\nstore = \"user.db\"\n[project]\nprefix = \"usr\"\n",
    )
    .unwrap();
    // Only the user file: it decides.
    let id = sb.ok(&["create", "u", "--silent"]).trim().to_string();
    assert!(id.starts_with("usr-"), "{id}");
    assert!(sb.root.join("home/.config/seeds/user.db").is_file());

    // A project file (found by walking up from a subdirectory) beats it.
    std::fs::create_dir_all(sb.work().join(".seeds")).unwrap();
    std::fs::write(
        sb.work().join(".seeds/config.toml"),
        "[quipu]\nstore = \"proj.db\"\n[project]\nprefix = \"prj\"\n",
    )
    .unwrap();
    let sub = sb.work().join("deep/er");
    std::fs::create_dir_all(&sub).unwrap();
    let o = sb.cmd(&sub, &["create", "p", "--silent"]).output().unwrap();
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("prj-"));
    assert!(sb.work().join("proj.db").is_file());

    // The environment beats both files.
    let env_db = sb.root.join("env.db");
    let o = sb
        .cmd(&sub, &["create", "e", "--silent"])
        .env("SEEDS_QUIPU_STORE", &env_db)
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(env_db.is_file());
}

#[test]
fn a_config_that_sets_both_store_and_url_is_refused() {
    let sb = Sandbox::new("config-both");
    std::fs::create_dir_all(sb.work().join(".seeds")).unwrap();
    std::fs::write(
        sb.work().join(".seeds/config.toml"),
        "[quipu]\nstore = \"a.db\"\nurl = \"https://quipu.example.org\"\n",
    )
    .unwrap();
    let o = sb.run(&["ready", "--json"]);
    assert_eq!(code(&o), 6);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["error"]["code"], "CONFIG");

    let o = sb
        .cmd(&sb.root, &["ready"])
        .env("SEEDS_QUIPU_STORE", "a.db")
        .env("SEEDS_QUIPU_URL", "https://quipu.example.org")
        .output()
        .unwrap();
    assert_eq!(code(&o), 6);
}

#[test]
fn an_unreachable_url_is_an_error_and_never_falls_back_to_local() {
    let sb = Sandbox::new("unreachable");
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }; // listener dropped: the port is now closed
    let url = format!("http://127.0.0.1:{port}");
    let o = sb
        .cmd(&sb.work(), &["create", "must not land", "--json"])
        .env("SEEDS_QUIPU_URL", &url)
        .output()
        .unwrap();
    assert_eq!(code(&o), 7, "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("does not fall back"));
    // The project id may be created (it names the remote graph), but no
    // local store is: nothing fell back to local.
    assert!(
        !sb.work().join(".seeds/seeds.db").exists(),
        "no local store was created"
    );
}

#[test]
fn at_on_a_write_is_a_usage_error() {
    let sb = Sandbox::new("at-write");
    let id = sb.ok(&["create", "x", "--silent"]).trim().to_string();
    assert_eq!(code(&sb.run(&["close", &id, "--at", "1"])), 2);
}

#[test]
fn errors_carry_their_exit_codes_and_a_json_body() {
    let sb = Sandbox::new("errors");
    sb.ok(&["create", "x", "--silent"]);
    let o = sb.run(&["show", "sd-nope", "--json"]);
    assert_eq!(code(&o), 3);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["error"]["code"], "NOT_FOUND");
    assert_eq!(code(&sb.run(&["create", "x", "-p", "9"])), 2);
    assert_eq!(code(&sb.run(&["frobnicate"])), 2);
}

#[test]
fn result_envelope_populated_missing_input_and_usage() {
    let sb = Sandbox::new("result-envelope");
    let id = sb
        .ok(&["create", "populated", "--silent"])
        .trim()
        .to_string();
    let good = sb.run(&["show", &id, "--result-json"]);
    let value: Value = serde_json::from_slice(&good.stdout).unwrap();
    assert_eq!(code(&good), 0);
    assert_eq!(value["data"][0]["title"], "populated");
    assert!(value["graph"]
        .as_str()
        .is_some_and(|g| g.starts_with("https://seeds.local/project/")));
    assert_eq!(value["mutation_outcome"], "NOT_APPLICABLE");
    let missing = sb.run(&[
        "comments",
        "add",
        &id,
        "--file",
        "absent-private-body",
        "--result-json",
    ]);
    let value: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(code(&missing), 2);
    assert_eq!(value["error"]["category"], "MISSING_INPUT");
    assert_eq!(value["mutation_outcome"], "NOT_WRITTEN");
    assert!(!String::from_utf8_lossy(&missing.stdout).contains("absent-private-body"));
    assert!(sb
        .json(&["comments", "list", &id])
        .as_array()
        .unwrap()
        .is_empty());
    let missing = sb.run(&["show", "missing", "--result-json"]);
    let value: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(code(&missing), 3);
    assert_eq!(value["error"]["category"], "NOT_FOUND");
    let usage = sb.run(&["--result-json", "frobnicate"]);
    let value: Value = serde_json::from_slice(&usage.stdout).unwrap();
    assert_eq!(value["error"]["category"], "VALIDATION");
    assert_eq!(value["mutation_outcome"], "NOT_WRITTEN");
}

#[test]
fn result_envelope_before_write_transport_failure_is_not_a_commit() {
    let sb = Sandbox::new("result-before-write");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let o = sb
        .cmd(
            &sb.work(),
            &[
                "--quipu",
                &url,
                "--graph",
                "https://example.org/project/fixture",
                "create",
                "not submitted",
                "--result-json",
            ],
        )
        .env_remove("SEEDS_QUIPU_TOKEN")
        .env_remove("QUIPU_AUTH_TOKEN")
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(code(&o), 7);
    assert_eq!(v["error"]["category"], "TRANSPORT");
    assert_eq!(v["mutation_outcome"], "NOT_WRITTEN");
    assert_eq!(v["phase"], "READ");
    assert!(!sb.work().join(".seeds/seeds.db").exists());
}

// A larger show query can span several reads. Closing with unread bytes
// can reset the connection and mask the response the test is exercising.
fn drain_http_request(stream: &std::net::TcpStream) {
    use std::io::{BufRead, BufReader, Read};
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut length = 0;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse::<usize>().unwrap();
        }
    }
    reader.read_exact(&mut vec![0; length]).unwrap();
}

#[test]
fn result_envelope_http_status_has_no_private_response_body() {
    use std::io::Write;
    use std::net::TcpListener;
    for (status, category) in [(401, "AUTH"), (403, "POLICY"), (408, "TIMEOUT")] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = test_tcp::accept_until(
                &listener,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                || false,
            )
            .unwrap()
            .unwrap();
            drain_http_request(&stream);
            let body = "Bearer private-response-body";
            write!(stream,"HTTP/1.1 {status} Failure\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let sb = Sandbox::new(&format!("envelope-http-{status}"));
        let verb = if status == 401 { "show" } else { "create" };
        let o = sb
            .cmd(
                &sb.work(),
                &[
                    "--quipu",
                    &url,
                    "--graph",
                    "https://example.org/project/fixture",
                    verb,
                    "missing",
                    "--result-json",
                ],
            )
            .env_remove("SEEDS_QUIPU_TOKEN")
            .env_remove("QUIPU_AUTH_TOKEN")
            .output()
            .unwrap();
        thread.join().unwrap();
        assert_ne!(code(&o), 0);
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["error"]["category"], category);
        assert_eq!(v["error"]["http_status"], status);
        assert_eq!(
            v["mutation_outcome"],
            if verb == "show" {
                "NOT_APPLICABLE"
            } else {
                "NOT_WRITTEN"
            }
        );
        assert!(!String::from_utf8_lossy(&o.stdout).contains("private-response-body"));
        assert!(!String::from_utf8_lossy(&o.stderr).contains("private-response-body"));
    }
}

// aegis-bqgdr3 / w3k75d.15 C1: `--defer` on update is stored as given, and a
// value that is not an xsd:date or xsd:dateTime is refused, never coerced.
#[test]
fn result_envelope_malformed_remote_read_stays_failed() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        // A simple `show` is one POST /query: no health or stats preflight.
        let reply = "private malformed response";
        let (mut stream, _) = test_tcp::accept_until(
            &listener,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            || false,
        )
        .unwrap()
        .unwrap();
        drain_http_request(&stream);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
    });
    let sb = Sandbox::new("envelope-malformed-read");
    let o = sb
        .cmd(
            &sb.work(),
            &[
                "--quipu",
                &url,
                "--graph",
                "https://example.org/project/fixture",
                "show",
                "missing",
                "--result-json",
            ],
        )
        .env_remove("SEEDS_QUIPU_TOKEN")
        .env_remove("QUIPU_AUTH_TOKEN")
        .output()
        .unwrap();
    thread.join().unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_ne!(code(&o), 0);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["category"], "MALFORMED_RESPONSE");
    assert!(v["data"].is_null());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("private malformed response"));
}

#[test]
fn a_defer_that_is_not_an_xsd_date_or_date_time_is_refused_by_name() {
    let sb = Sandbox::new("defer-lexical");
    let id = sb.ok(&["create", "x", "--silent"]).trim().to_string();
    let o = sb.run(&["update", &id, "--defer", "2026-10-03 14:00:00Z"]);
    assert_eq!(code(&o), 2, "{}", String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("defer_until \"2026-10-03 14:00:00Z\"") && err.contains("nothing was written"),
        "{err}"
    );
    let v = sb.json(&["show", &id]);
    assert!(v[0]["defer_until"].is_null(), "nothing landed: {v}");
    // The two forms that are valid land exactly as written.
    for d in ["2026-10-03", "2026-10-03T14:00:00.5+02:00"] {
        sb.ok(&["update", &id, "--defer", d]);
        assert_eq!(sb.json(&["show", &id])[0]["defer_until"], d);
    }
}

#[test]
fn close_without_a_reason_warns_but_closes() {
    let sb = Sandbox::new("close-warn");
    let id = sb.ok(&["create", "x", "--silent"]).trim().to_string();
    let o = sb.run(&["close", &id]);
    assert_eq!(code(&o), 0);
    assert!(String::from_utf8_lossy(&o.stderr).contains("--reason"));
}

#[test]
fn ready_says_when_limit_truncates_it() {
    let sb = Sandbox::new("ready-limit");
    for i in 0..3 {
        sb.ok(&["create", &format!("s{i}"), "--silent"]);
    }
    let o = sb.run(&["ready", "--limit", "2", "--json"]);
    assert_eq!(code(&o), 0);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("TRUNCATED to 2 of 3"));
    let o = sb.run(&["ready", "--json"]);
    assert!(!String::from_utf8_lossy(&o.stderr).contains("TRUNCATED"));
}

/// A configured push reader whose private socket is missing: the read is
/// refused in every output mode, never answered as an empty board, and neither
/// the primary nor the local store in the same directory is read instead.
#[cfg(unix)]
#[test]
fn ready_with_a_missing_reader_socket_is_refused_not_empty() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new("ready-missing-socket");
    let graph = "https://example.org/project/fixture";
    let primary = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    primary.set_nonblocking(true).unwrap();
    let url = format!("http://{}", primary.local_addr().unwrap());

    let private = sb.root.join("private");
    std::fs::create_dir(&private).unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
    let packet = private.join("consumer.json");
    let socket = private.join("absent.sock");
    // The client checks the shape of the pins, then the socket. It opens
    // neither the manifest nor the credential, so neither exists here.
    std::fs::write(
        &packet,
        serde_json::json!({
            "primary_url": url,
            "graph": graph,
            "principal": "fixture-principal",
            "replication_credential_file": private.join("absent-credential"),
            "store_id": "fixture-store",
            "log_epoch": "fixture-epoch",
            "scope_digest": "fixture-scope",
            "policy_digest": "fixture-policy",
            "stream_key": "0".repeat(64),
            "manifest": private.join("absent-manifest"),
            "manifest_sha256": "0".repeat(64),
            "bootstrap": private.join("absent-bootstrap"),
            "socket": socket,
            "max_freshness_ms": 5000,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&packet, std::fs::Permissions::from_mode(0o600)).unwrap();
    let user = sb.root.join("home/.config/seeds");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(
        user.join("config.toml"),
        format!("[quipu]\nread_stream_config = {packet:?}\n"),
    )
    .unwrap();

    // Healthy control: the same command and user file on a local ledger. An
    // empty board is a success with an empty array, which a refusal must not
    // resemble; then one ready seed is what a local fallback would return.
    let healthy = || -> Value {
        let o = sb.run(&["ready", "--limit", "0", "--result-json"]);
        assert_eq!(code(&o), 0, "{}", String::from_utf8_lossy(&o.stderr));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["error"].is_null());
        v["data"].clone()
    };
    sb.ok(&["init"]);
    assert_eq!(healthy(), serde_json::json!([]));
    let id = sb.ok(&["create", "local only", "--silent"]);
    assert_eq!(ids(&healthy()), [id.trim()]);

    let refused = |mode: &[&str]| {
        let mut args = vec!["--quipu", &url, "--graph", graph, "ready", "--limit", "0"];
        args.extend(mode);
        let o = sb
            .cmd(&sb.work(), &args)
            .env_remove("SEEDS_QUIPU_TOKEN")
            .env_remove("QUIPU_AUTH_TOKEN")
            .output()
            .unwrap();
        let stdout = String::from_utf8(o.stdout.clone()).unwrap();
        let stderr = String::from_utf8(o.stderr.clone()).unwrap();
        assert_eq!(code(&o), 5, "{mode:?}: {stdout}{stderr}");
        for leak in [private.to_str().unwrap(), "local only"] {
            assert!(!stdout.contains(leak) && !stderr.contains(leak), "{mode:?}");
        }
        (stdout, stderr)
    };

    let (stdout, _) = refused(&["--result-json"]);
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["schema"], "tracker-result/v1");
    assert_eq!(v["ok"], false);
    assert_eq!(v["operation"], "ready");
    assert_eq!(v["exit_code"], 5);
    assert_eq!(v["graph"], graph);
    assert_eq!(v["mutation_outcome"], "NOT_APPLICABLE");
    assert!(v["data"].is_null(), "no payload, not an empty one: {v}");
    assert_eq!(v["error"]["category"], "POLICY");
    assert_eq!(v["error"]["code"], "REFUSED");

    // The ordinary modes fail with the same exit code and no list.
    let (stdout, _) = refused(&["--json"]);
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert!(!v.is_array(), "{v}");
    assert_eq!(v["error"]["code"], "REFUSED");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("push read UNKNOWN"), "{message}");
    assert!(message.contains("no primary polling fallback"), "{message}");
    let (stdout, stderr) = refused(&[]);
    assert_eq!(stdout, "");
    assert!(stderr.contains("push read UNKNOWN"), "{stderr}");

    assert!(!socket.exists());
    assert_eq!(
        primary.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "the primary was contacted"
    );
}

#[test]
fn comments_from_a_file_and_pins_through_the_cli() {
    let sb = Sandbox::new("comments-pin");
    // Text-mode create reports its transaction: "created <line> (tx N)".
    let out = sb.ok(&["create", "Ship the parser", "-p", "1"]);
    let id = out.split_whitespace().nth(2).unwrap().to_string();
    let tx1 = out
        .rsplit("(tx ")
        .next()
        .unwrap()
        .trim_end()
        .trim_end_matches(')')
        .to_string();
    assert!(sb
        .json(&["dep", "list", &id])
        .as_array()
        .unwrap()
        .is_empty());
    let f = sb.root.join("body.md");
    std::fs::write(&f, "a `backtick` and $(not run)\nsecond line").unwrap();
    sb.ok(&["comments", "add", &id, "--file", f.to_str().unwrap()]);
    let cs = sb.json(&["comments", "list", &id]);
    assert_eq!(cs[0]["text"], "a `backtick` and $(not run)\nsecond line");

    sb.ok(&[
        "update",
        &id,
        "--title",
        "Ship the streaming parser",
        "-p",
        "0",
    ]);
    let now = &sb.json(&["show", &id])[0];
    assert_eq!(now["title"], "Ship the streaming parser");
    let then = &sb.json(&["show", &id, "--at", &tx1])[0];
    assert_eq!(then["title"], "Ship the parser");
    assert_eq!(then["priority"], 1);
}

#[test]
fn a_seed_records_the_shuttle_run_that_drives_it() {
    let sb = Sandbox::new("workflow-run");
    let v = sb.json(&["create", "stamped", "--workflow-run", "release-42"]);
    assert_eq!(v["workflow_run"], "urn:shuttle:run:release-42");
    let id = v["id"].as_str().unwrap().to_string();
    let v = sb.json(&["update", &id, "--workflow-run", "urn:shuttle:run:other"]);
    assert_eq!(v[0]["workflow_run"], "urn:shuttle:run:other");
    let v = sb.json(&["update", &id, "--workflow-run", ""]);
    assert!(v[0]["workflow_run"].is_null());
}

#[test]
fn label_verbs_take_br_argument_shapes_and_emit_br_json() {
    let sb = Sandbox::new("label");
    let a = sb.json(&["create", "a"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b = sb.json(&["create", "b"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Positional label (last argument) and -l both work, across several seeds.
    let added = sb.json(&["label", "add", &a, &b, "infra"]);
    assert_eq!(added[0]["status"], "added");
    assert_eq!(added[1]["issue_id"], b.as_str());
    assert!(added[0]["tx"].as_u64().unwrap() > 0);
    assert_eq!(
        sb.json(&["label", "add", &a, "-l", "infra"])[0]["status"],
        "exists"
    );
    assert_eq!(
        sb.json(&["label", "list", &a]),
        serde_json::json!(["infra"])
    );
    assert_eq!(
        sb.json(&["label", "list-all"]),
        serde_json::json!([{"label": "infra", "count": 2}])
    );
    let renamed = sb.json(&["label", "rename", "infra", "ops"]);
    assert_eq!(renamed["affected_issues"], 2);
    assert_eq!(
        sb.json(&["label", "remove", &b, "ops"])[0]["status"],
        "removed"
    );
    assert_eq!(sb.json(&["label", "list"]), serde_json::json!(["ops"]));
    // One positional and no -l is a usage error, as in br; nothing is written.
    let o = sb.run(&["label", "add", &a]);
    assert_eq!(code(&o), 2);
    let o = sb.run(&["label", "add", "sd-nope", "x"]);
    assert_eq!(code(&o), 3);
}

#[test]
fn every_write_reports_its_tx_and_at_reads_that_state_back() {
    // sd-non.2: the tx was only in the human line, so a script could not pin.
    let sb = Sandbox::new("write-tx");
    let created = sb.json(&["create", "first title"]);
    let id = created["id"].as_str().unwrap().to_string();
    let t0 = created["tx"].as_u64().unwrap();
    let up = sb.json(&["update", &id, "--title", "second title"]);
    let t1 = up[0]["tx"].as_u64().unwrap();
    assert!(t1 > t0);
    let c = sb.json(&["comments", "add", &id, "note"]);
    assert!(c["tx"].as_u64().unwrap() > t1);
    let closed = sb.json(&["close", &id, "--reason", "done"]);
    let t3 = closed[0]["tx"].as_u64().unwrap();
    let at = |tx: u64| sb.json(&["show", &id, "--at", &tx.to_string()])[0].clone();
    assert_eq!(at(t0)["title"], "first title");
    assert_eq!(at(t1)["title"], "second title");
    assert_eq!(at(t3)["status"], "closed");
    assert_eq!(at(t1)["status"], "open");
    // A dry run writes nothing, so it has no tx.
    assert!(sb.json(&["create", "x", "--dry-run"])["tx"].is_null());
}

#[test]
fn version_where_and_info_describe_the_ledger_without_creating_it() {
    let sb = Sandbox::new("about");
    let v = sb.json(&["version"]);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    // chmln/sd also prints "sd <ver>"; these tell seeds apart (aegis-1i5h1j).
    assert_eq!(v["tool"], "seeds");
    let ver = format!("sd {} (seeds)", env!("CARGO_PKG_VERSION"));
    assert_eq!(sb.ok(&["--version"]).trim(), ver);
    assert_eq!(sb.ok(&["version"]).trim(), ver);
    assert!(
        v["commit"].is_null(),
        "not embedded, so null rather than guessed"
    );
    assert_eq!(
        sb.ok(&["version", "--short"]).trim(),
        env!("CARGO_PKG_VERSION")
    );
    // where reads configuration only: no store and no project id appear.
    let w = sb.json(&["where"]);
    assert_eq!(w["mode"], "local");
    assert!(w["database_path"].as_str().unwrap().ends_with("seeds.db"));
    assert!(!sb.work().join(".seeds/project-id").exists());
    assert!(!sb.work().join(".seeds/seeds.db").exists());
    sb.json(&["create", "a"]);
    let i = sb.json(&["info"]);
    assert_eq!(i["issue_count"], 1);
    assert_eq!(i["mode"], "local");
    assert!(i["tx"].as_u64().unwrap() > 0);
    assert!(i["db_size"].as_u64().unwrap() > 0);
}

#[test]
fn completions_cover_every_verb_and_need_no_ledger() {
    let sb = Sandbox::new("completions");
    let bash = sb.ok(&["completions", "bash"]);
    for verb in ["create", "ready", "label", "comments", "completions"] {
        assert!(bash.contains(verb), "bash completions lack {verb}");
    }
    assert!(!sb.work().join(".seeds").exists(), "no ledger is created");
    let dir = sb.work().join("out");
    std::fs::create_dir_all(&dir).unwrap();
    sb.ok(&["completions", "zsh", "-o", dir.to_str().unwrap()]);
    assert!(std::fs::read_to_string(dir.join("_sd"))
        .unwrap()
        .contains("#compdef sd"));
    assert_eq!(code(&sb.run(&["completions", "tcsh"])), 2);
}

#[test]
fn init_makes_a_project_and_never_changes_its_id_or_prefix() {
    let sb = Sandbox::new("init");
    let first = sb.json(&["init", "--prefix", "ab"]);
    assert_eq!(first["prefix"], "ab");
    let id = first["project_id"].as_str().unwrap().to_string();
    let dir = sb.work().join(".seeds");
    assert!(dir.join("config.toml").exists() && dir.join(".gitignore").exists());
    // New seeds use the prefix and write to the project init named.
    let seed = sb.json(&["create", "x"]);
    assert!(seed["id"].as_str().unwrap().starts_with("ab-"));
    // A second init is refused and writes nothing.
    assert_eq!(code(&sb.run(&["init"])), 4);
    // --force restores a missing file but keeps the id...
    std::fs::remove_file(dir.join(".gitignore")).unwrap();
    let again = sb.json(&["init", "--force"]);
    assert_eq!(again["project_id"], id.as_str());
    assert_eq!(again["created"], serde_json::json!([".gitignore"]));
    // ...and refuses to change the prefix: that would move to another ledger.
    assert_eq!(code(&sb.run(&["init", "--force", "--prefix", "zz"])), 5);
    assert_eq!(
        std::fs::read_to_string(dir.join("project-id"))
            .unwrap()
            .trim(),
        id
    );
    assert_eq!(
        sb.json(&["show", seed["id"].as_str().unwrap()])[0]["title"],
        "x"
    );
}

#[test]
fn init_refuses_explicit_routing_before_writing_any_project_files() {
    for (name, flag, value) in [
        ("store", "--store", "requested.db"),
        ("remote", "--quipu", "https://example.invalid"),
        ("graph", "--graph", "https://example.org/project/requested"),
    ] {
        let sb = Sandbox::new(&format!("init-routing-{name}"));
        for json in [false, true] {
            let mut args = vec![flag, value, "init"];
            if json {
                args.push("--json");
            }
            let output = sb.run(&args);
            assert_eq!(code(&output), 2);
            assert!(String::from_utf8_lossy(&output.stderr).contains("not supported with init"));
            if json {
                let error: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert!(error.to_string().contains("not supported with init"));
            } else {
                assert!(output.stdout.is_empty());
            }
            assert!(!sb.work().join(".seeds").exists());
            assert!(!sb.work().join("requested.db").exists());
        }
    }
}

#[test]
fn owner_is_set_changed_cleared_and_survives_a_pendant_round_trip() {
    let sb = Sandbox::new("owner");
    let a = sb
        .ok(&["create", "a", "--owner", "ada@example.org", "--silent"])
        .trim()
        .to_string();
    assert_eq!(sb.json(&["show", &a])[0]["owner"], "ada@example.org");
    // br's update output carries owner: it is a real field now, not a null key.
    let up = sb.json(&["update", &a, "--owner", "bo@example.org"]);
    assert_eq!(up[0]["owner"], "bo@example.org");
    // The owner travels in the pendant: export here, import into a fresh store.
    let dir = sb.root.join("pendant");
    sb.ok(&["export", "--to", dir.to_str().unwrap()]);
    let other = Sandbox::new("owner-import");
    other.ok(&["import", dir.to_str().unwrap()]);
    assert_eq!(other.json(&["show", &a])[0]["owner"], "bo@example.org");
    // "" clears it.
    sb.ok(&["update", &a, "--owner", ""]);
    assert_eq!(sb.json(&["show", &a])[0]["owner"], Value::Null);
}

#[test]
fn q_captures_status_aliases_stats_and_mapped_verbs_point_elsewhere() {
    let sb = Sandbox::new("q-mapped");
    // q: title words joined, prints only the id.
    let id = sb
        .ok(&["q", "quick", "one", "-p", "1", "-l", "a,b"])
        .trim()
        .to_string();
    let shown = sb.json(&["show", &id]);
    assert_eq!(shown[0]["title"], "quick one");
    assert_eq!(shown[0]["priority"], 1);
    let q = sb.json(&["q", "second"]);
    assert!(q["id"].is_string() && q["tx"].as_u64().unwrap() > 0);
    // status is stats.
    assert_eq!(sb.json(&["status"]), sb.json(&["stats"]));
    // A mapped verb exits 21 with the pointer on stderr, whatever its args,
    // and touches nothing.
    for (verb, needle) in [
        ("query", "quipu"),
        ("upgrade", "tambo"),
        ("gate", "shuttle"),
    ] {
        let o = sb.run(&[verb, "anything", "--flag"]);
        assert_eq!(code(&o), 21, "{verb}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains(needle),
            "{verb}"
        );
    }
    let j: Value = serde_json::from_slice(&sb.run(&["audit", "--json"]).stdout).unwrap();
    assert_eq!(j["error"]["code"], "ELSEWHERE");
    assert_eq!(sb.json(&["count"])["count"], 2);
}

#[test]
fn a_mapped_verb_honours_a_trailing_json_flag() {
    let sb = Sandbox::new("mapped-json");
    let o = sb.run(&["query", "list", "--json"]);
    assert_eq!(code(&o), 21);
    let j: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["error"]["code"], "ELSEWHERE");
}

#[cfg(unix)]
#[test]
fn routed_history_refuses_unless_the_server_admits_it_in_text_and_json() {
    let sb = Sandbox::new("routed-history");
    let project = "urn:fixture:project";
    let profile = sb.root.join("owner-profile.json");
    std::fs::write(
        &profile,
        serde_json::to_vec(&serde_json::json!({
            "base": "http://127.0.0.1:1",
            "project": project,
            "store_id": "fixture-owner",
            "log_epoch": "fixture-epoch",
            "principal": "fixture-principal",
            "credential_id": "fixture-credential",
            "denied_control_graph": "urn:fixture:denied",
            "read_graphs": [project, "urn:fixture:project#seeds-ephemeral",
                "urn:fixture:project#seeds-archive", "urn:fixture:project#operations-log",
                "urn:fixture:project#operations-log-seeds-ephemeral",
                "urn:fixture:project#operations-log-seeds-archive",
                "urn:fixture:project#seeds-provenance"]
        }))
        .unwrap(),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Routed history needs a server that admits owner-qualified history. An
    // owner that cannot answer is not admitted: the explicit refusal stands,
    // and no failure falls back to legacy history (--retained-facts refuses
    // before any request).
    for flags in [vec![], vec!["--json"], vec!["--retained-facts", "--json"]] {
        let mut args = vec![
            "--quipu",
            "http://127.0.0.1:1",
            "--graph",
            "urn:fixture:project",
            "history",
            "one",
        ];
        args.extend(flags);
        let out = sb
            .cmd(&sb.work(), &args)
            .env("SEEDS_GRAPH_SET_PROFILE", &profile)
            .output()
            .unwrap();
        assert_eq!(code(&out), 2);
        assert!(String::from_utf8_lossy(&out.stderr)
            .contains("history is not available on routed projects yet"));
        assert!(String::from_utf8_lossy(&out.stderr)
            .contains("env -u SEEDS_GRAPH_SET_PROFILE sd --quipu"));
        assert!(String::from_utf8_lossy(&out.stderr).contains("history -- one"));
        if args.contains(&"--json") {
            let value: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(
                value["error"]["details"]["code"],
                "history_unsupported_routed"
            );
            assert!(value.get("versions").is_none());
            // An unreachable owner names why it was not admitted; the
            // pre-request --retained-facts refusal has nothing to name.
            assert_eq!(
                value["error"]["details"]["capability"].is_string(),
                !args.contains(&"--retained-facts")
            );
            assert!(value["error"]["details"]["legacy_command"]
                .as_str()
                .unwrap()
                .ends_with("history -- one"));
        } else {
            assert!(out.stdout.is_empty());
        }
        assert!(!sb.work().join(".seeds").exists());
    }
}

#[test]
fn history_names_its_meaning_in_text_and_json() {
    // wu's triage ruling: br's `history` manages backup files; sd's must say
    // that it means something else.
    let sb = Sandbox::new("history");
    let id = sb.ok(&["create", "x", "--silent"]).trim().to_string();
    sb.ok(&["update", &id, "--priority", "0"]);
    let text = sb.ok(&["history", &id]);
    assert!(text.contains("transaction history") && text.contains("not br's local backup files"));
    let j = sb.json(&["history", &id]);
    assert_eq!(j["versions"].as_array().unwrap().len(), 2);
    assert!(j["versions"][1]["changes"][0]
        .as_str()
        .unwrap()
        .starts_with("priority:"));
    assert_eq!(code(&sb.run(&["history", &id, "--at", "1"])), 2);
}

#[test]
fn config_lists_and_gets_resolved_values_and_never_prints_a_token() {
    let sb = Sandbox::new("config");
    sb.ok(&["init", "--prefix", "cf"]);
    let list = sb.json(&["config", "list"]);
    assert_eq!(list["project.prefix"], "cf");
    assert_eq!(list["quipu.token"], "(unset)");
    assert_eq!(sb.json(&["config", "get", "project.prefix"])["value"], "cf");
    assert_eq!(code(&sb.run(&["config", "get", "no.such.key"])), 2);
    let path = sb.json(&["config", "path"]);
    assert_eq!(path["project"]["exists"], true);
    // A token in the environment and in a token file: shown as set, never printed.
    let secret = "s3cr3t-token-value-7788";
    std::fs::write(sb.root.join("home/tok"), secret).unwrap();
    std::fs::create_dir_all(sb.root.join("home/.config/seeds")).unwrap();
    std::fs::write(
        sb.root.join("home/.config/seeds/config.toml"),
        "[quipu]\ntoken_file = \"~/tok\"\n",
    )
    .unwrap();
    let from_file = sb.ok(&["config", "list", "--json"]);
    assert!(from_file.contains("(set: token_file)") && !from_file.contains(secret));
    let o = sb
        .cmd(&sb.work(), &["config", "list"])
        .env("SEEDS_QUIPU_TOKEN", secret)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("(set: SEEDS_QUIPU_TOKEN)") && !text.contains(secret));
    // Writing is not built, and says which file to edit.
    let o = sb.run(&["config", "set", "project.prefix", "zz"]);
    assert_eq!(code(&o), 20);
    assert!(String::from_utf8_lossy(&o.stderr).contains("config.toml"));
}

#[test]
fn capabilities_are_derived_and_classify_every_verb() {
    let sb = Sandbox::new("capabilities");
    let c = sb.json(&["capabilities"]);
    let cmds = c["commands"].as_array().unwrap();
    let op = |name: &str| {
        cmds.iter()
            .find(|x| x["name"] == name)
            .map(|x| x["operation"].as_str().unwrap().to_string())
    };
    // Every leaf verb is classified; none is unknown.
    assert!(cmds.iter().all(|x| x["operation"] != "unknown"), "{c}");
    assert_eq!(op("create").as_deref(), Some("write"));
    assert_eq!(op("haul start").as_deref(), Some("write"));
    assert_eq!(op("haul finish").as_deref(), Some("write"));
    assert_eq!(op("comments add").as_deref(), Some("write"));
    assert_eq!(op("list").as_deref(), Some("read"));
    assert_eq!(op("graph").as_deref(), Some("read"));
    assert_eq!(op("query").as_deref(), Some("elsewhere"));
    assert_eq!(op("rescope").as_deref(), Some("write"));
    assert_eq!(op("ack").as_deref(), Some("write"));
    assert_eq!(op("spec-events").as_deref(), Some("read"));
    assert_eq!(op("spec-state").as_deref(), Some("read"));
    assert_eq!(op("spec-receipt-ack").as_deref(), Some("write"));
    assert_eq!(
        sb.json(&["capabilities", "--for", "spec-receipt"])["pins_with_at"],
        false
    );
    let codes: Vec<i64> = c["exit_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["code"].as_i64().unwrap())
        .collect();
    assert_eq!(codes, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 20, 21]);
    assert_eq!(
        sb.json(&["capabilities", "--for", "comments add"])["operation"],
        "write"
    );
    assert_eq!(code(&sb.run(&["capabilities", "--for", "no such verb"])), 2);
    // Visible, so a reader (and parity-diff.py) can find br's spelling.
    assert!(sb
        .ok(&["capabilities", "--help"])
        .contains("[alias: --for]"));
    // Reads nothing from a ledger, creates nothing.
    assert!(!sb.work().join(".seeds").exists());
}

#[test]
fn doctor_passes_a_fresh_ledger_with_exit_0() {
    let sb = Sandbox::new("doctor");
    sb.ok(&["create", "a"]);
    let v = sb.json(&["doctor"]);
    assert_eq!(v["ok"], true, "{v}");
    for c in v["checks"].as_array().unwrap() {
        assert_ne!(c["status"], "error", "{c}");
    }
}

#[test]
fn doctor_quick_skips_only_the_ledger_validation_and_triage_names_a_fix() {
    // aegis-w3k75d.13: br's --quick and --robot-triage.
    let sb = Sandbox::new("doctor-quick");
    sb.ok(&["create", "a"]);
    sb.ok(&["init", "--force"]); // the .gitignore an init writes
    let full = sb.json(&["doctor"]);
    let quick = sb.json(&["doctor", "--quick"]);
    let names = |v: &serde_json::Value| -> Vec<String> {
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&full), names(&quick), "the same checks are listed");
    for (f, q) in full["checks"]
        .as_array()
        .unwrap()
        .iter()
        .zip(quick["checks"].as_array().unwrap())
    {
        if q["name"] == "ledger.valid" {
            assert_eq!(f["status"], "ok", "control: full validation ran\n{f}");
            assert_eq!(q["status"], "skipped", "{q}");
        } else {
            assert_eq!(f, q, "every other check is the same");
        }
    }
    assert_eq!(quick["ok"], true);

    // Healthy: an empty triage that recommends nothing but doctor itself.
    let t: serde_json::Value = serde_json::from_str(&sb.ok(&["doctor", "--robot-triage"])).unwrap();
    assert_eq!(t["schema_version"], "sd.doctor.triage.v1", "{t}");
    assert_eq!(t["findings"], serde_json::json!([]), "{t}");
    assert_eq!(t["actions_planned"], serde_json::json!([]), "{t}");
    assert_eq!(t["recommended_command"], "sd doctor", "{t}");

    // A missing .gitignore: one warning, with the command that restores it,
    // and that command does.
    std::fs::remove_file(sb.work().join(".seeds/.gitignore")).unwrap();
    let t: serde_json::Value = serde_json::from_str(&sb.ok(&["doctor", "--robot-triage"])).unwrap();
    assert_eq!(t["quick_ref"]["warn"], 1, "{t}");
    assert_eq!(t["findings"][0]["name"], ".gitignore", "{t}");
    assert_eq!(t["recommended_command"], "sd init --force", "{t}");
    sb.ok(&["init", "--force"]);
    assert!(sb.work().join(".seeds/.gitignore").exists());
}

#[test]
fn info_schema_whats_new_and_thanks() {
    // aegis-w3k75d.13: br's info --schema, --whats-new and --thanks.
    use sha2::{Digest, Sha256};
    let sb = Sandbox::new("info-flags");

    // --whats-new and --thanks are about this build: no store, nothing created.
    let w = sb.json(&["info", "--whats-new"]);
    assert_eq!(w["version"], env!("CARGO_PKG_VERSION"), "{w}");
    let release = w["release"].as_str().unwrap();
    assert!(
        release.starts_with('[')
            && include_str!("../CHANGELOG.md").contains(&format!("## {release}")),
        "the latest section of the shipped changelog: {w}"
    );
    assert!(!w["changes"].as_str().unwrap().is_empty(), "{w}");
    let t = sb.json(&["info", "--thanks"]);
    assert_eq!(t["thanks"].as_array().unwrap().len(), 3, "{t}");
    assert!(!sb.work().join(".seeds").exists(), "nothing was created");
    assert_eq!(code(&sb.run(&["info", "--whats-new", "--thanks"])), 2);

    // --schema: the digest of the shapes sd validates against, and their classes.
    sb.ok(&["create", "a"]);
    let plain = sb.json(&["info"]);
    assert!(plain.get("schema").is_none(), "only on request: {plain}");
    let i = sb.json(&["info", "--schema"]);
    let want = format!(
        "{:x}",
        Sha256::digest(include_str!("../shapes/seeds.shapes.ttl").as_bytes())
    );
    assert_eq!(i["schema"]["shapes_sha256"], want.as_str(), "{i}");
    assert!(
        i["schema"]["target_classes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "https://schema.org/Action"),
        "{i}"
    );
    assert_eq!(i["issue_count"], 1, "the plain info fields stay: {i}");
}

/// A one-shot HTTP server answering `body` with `status`; returns its URL.
fn fake_release_server(status: &str, body: &str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
    let (status, body) = (status.to_string(), body.to_string());
    std::thread::spawn(move || {
        if let Ok(Some((mut s, _))) = test_tcp::accept_until(
            &listener,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            || false,
        ) {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
fn version_check_exits_0_current_1_update_7_cannot_tell() {
    // aegis-w3k75d.13: br's version --check contract (0 up to date, 1 update
    // available), plus 7 when sd cannot tell, so "offline" never reads as either.
    let sb = Sandbox::new("version-check");
    let mine = env!("CARGO_PKG_VERSION");
    let run = |url: &str| {
        let o = sb
            .cmd(&sb.work(), &["version", "--check", "--json"])
            .env("SEEDS_RELEASES_URL", url)
            .output()
            .unwrap();
        (code(&o), String::from_utf8_lossy(&o.stdout).to_string())
    };
    let (c, out) = run(&fake_release_server(
        "200 OK",
        &format!(r#"{{"tag_name":"seeds-ai-v{mine}"}}"#),
    ));
    assert_eq!(c, 0, "{out}");
    let (c, out) = run(&fake_release_server(
        "200 OK",
        r#"{"tag_name":"seeds-ai-v999.0.0"}"#,
    ));
    assert_eq!(c, 1, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (v["update_available"].clone(), v["latest_version"].clone()),
        (true.into(), "999.0.0".into())
    );
    let (c, _) = run(&fake_release_server("200 OK", r#"{"tag_name":"nightly"}"#));
    assert_eq!(c, 7, "an unreadable tag is not 'up to date'");
    let (c, _) = run(&fake_release_server(
        "404 Not Found",
        r#"{"message":"Not Found"}"#,
    ));
    assert_eq!(c, 7);
    let (c, _) = run("http://127.0.0.1:9/releases/latest");
    assert_eq!(c, 7, "offline");
    assert!(!sb.work().join(".seeds").exists(), "needs no store");
}

#[test]
fn orphans_fix_closes_only_on_an_explicit_yes() {
    // aegis-w3k75d.13: br's --fix. EOF and anything but yes skip.
    use std::io::Write;
    let sb = Sandbox::new("orphans-fix");
    let a = sb.ok(&["create", "one", "--silent"]).trim().to_string();
    let b = sb.ok(&["create", "two", "--silent"]).trim().to_string();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(sb.work())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.org")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.org")
            .output()
            .unwrap()
    };
    git(&["init", "-q"]);
    git(&[
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        &format!("work on {a} and {b}"),
    ]);
    let fix = |input: &str| -> serde_json::Value {
        let mut c = sb
            .cmd(&sb.work(), &["orphans", "--fix", "--json"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let status = |id: &str| sb.json(&["show", id])[0]["status"].clone();

    // No input at all: both skipped, nothing closed.
    let v = fix("");
    assert!(
        v.as_array().unwrap().iter().all(|o| o["fix"] == "skipped"),
        "{v}"
    );
    assert_eq!((status(&a), status(&b)), ("open".into(), "open".into()));

    // yes to the first, no to the second (orphans list in id order).
    let v = fix("y\nn\n");
    let first = v[0]["issue_id"].as_str().unwrap().to_string();
    let other = if first == a { &b } else { &a };
    assert_eq!(
        (v[0]["fix"].clone(), v[1]["fix"].clone()),
        ("closed".into(), "skipped".into()),
        "{v}"
    );
    let shown = sb.json(&["show", &first]);
    assert_eq!(shown[0]["status"], "closed");
    assert_eq!(
        shown[0]["close_reason"],
        "Implemented (detected by orphans scan)"
    );
    assert_eq!(status(other), "open");

    // Plain orphans stays read-only and carries no fix field.
    let v = sb.json(&["orphans"]);
    assert!(v[0].get("fix").is_none(), "{v}");
}

#[test]
fn create_file_imports_br_markdown_in_one_go() {
    // aegis-w3k75d.13: br's create --file.
    let sb = Sandbox::new("create-file");
    let f = sb.root.join("bulk.md");
    std::fs::write(&f, "## One\n### Priority\n1\n\n## Two\n").unwrap();
    let path = f.to_str().unwrap();
    let dry = sb.json(&["create", "--file", path, "--dry-run"]);
    assert_eq!(dry.as_array().unwrap().len(), 2, "{dry}");
    assert_eq!(
        code(&sb.run(&["show", dry[0]["id"].as_str().unwrap()])),
        3,
        "dry run wrote nothing"
    );
    let made = sb.json(&["create", "-f", path]);
    assert_eq!(made[0]["priority"], 1, "{made}");
    assert_eq!(sb.json(&["count"])["count"], 2);

    // A section seeds cannot store refuses the whole file.
    std::fs::write(&f, "## Three\n\n## Four\n### Nonsense\nx\n").unwrap();
    assert_eq!(code(&sb.run(&["create", "--file", path])), 2);
    assert_eq!(sb.json(&["count"])["count"], 2, "nothing written");
    assert_eq!(
        code(&sb.run(&["create", "--file", path, "--title", "x"])),
        2
    );
}

#[test]
fn design_acceptance_and_external_ref_round_trip() {
    // aegis-w3k75d.13 step 2: br's design, acceptance_criteria, external_ref.
    let sb = Sandbox::new("text-fields");
    let made = sb.json(&[
        "create",
        "x",
        "--acceptance",
        "- [ ] one",
        "--external-ref",
        "gh-7",
    ]);
    let id = made["id"].as_str().unwrap().to_string();
    assert_eq!(made["acceptance_criteria"], "- [ ] one", "{made}");
    assert_eq!(made["external_ref"], "gh-7", "{made}");
    assert!(made["design"].is_null(), "{made}");

    sb.ok(&[
        "update",
        &id,
        "--design",
        "G1",
        "--acceptance-criteria",
        "- [ ] one",
    ]);
    let shown = sb.json(&["show", &id]);
    assert_eq!(shown[0]["design"], "G1", "{shown}");
    assert_eq!(shown[0]["acceptance_criteria"], "- [ ] one");

    // Replacing non-empty text with different text needs --force, as notes do.
    assert_eq!(
        code(&sb.run(&["update", &id, "--design", "G2"])),
        5,
        "refused"
    );
    assert_eq!(
        sb.json(&["show", &id])[0]["design"],
        "G1",
        "nothing written"
    );
    sb.ok(&["update", &id, "--design", "G2", "--force"]);
    assert_eq!(sb.json(&["show", &id])[0]["design"], "G2");

    // external_ref is a plain value: replaced freely, "" clears it.
    sb.ok(&["update", &id, "--external-ref", "gh-8"]);
    let csv = sb.ok(&["list", "--format", "csv", "--fields", "id,external_ref"]);
    assert!(csv.contains(&format!("{id},gh-8")), "{csv}");
    sb.ok(&["update", &id, "--external-ref", ""]);
    assert!(sb.json(&["show", &id])[0]["external_ref"].is_null());

    let text = sb.ok(&["show", &id]);
    assert!(text.contains("  design:\n    G2"), "{text}");
    assert!(
        text.contains("  acceptance criteria:\n    - [ ] one"),
        "{text}"
    );
}

#[test]
fn due_estimate_and_overdue_round_trip() {
    // aegis-w3k75d.13 step 2: br's due_at, estimated_minutes and --overdue.
    let sb = Sandbox::new("due-estimate");
    let made = sb.json(&["create", "late", "--due", "2001-01-01", "-e", "90"]);
    let late = made["id"].as_str().unwrap().to_string();
    // A bare date is 09:00 local (br's rule): EST in January, so 14:00Z.
    assert_eq!(made["due_at"], "2001-01-01T14:00:00Z", "{made}");
    assert_eq!(made["estimated_minutes"], 90, "{made}");
    let soon = sb.json(&["create", "soon", "--due", "+1d"]);
    let soon = soon["id"].as_str().unwrap().to_string();
    let none = sb.ok(&["create", "undated", "--silent"]).trim().to_string();
    let q = sb.json(&["q", "quick", "-e", "15"]);
    let q = q["id"].as_str().unwrap().to_string();
    assert_eq!(sb.json(&["show", &q])[0]["estimated_minutes"], 15);

    let ids = |v: &serde_json::Value| -> Vec<String> {
        v["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };
    // Only the past-due seed is overdue; the future and undated ones are not.
    assert_eq!(
        ids(&sb.json(&["list", "--overdue"])),
        std::slice::from_ref(&late)
    );
    assert_eq!(
        ids(&sb.json(&["search", "late", "--overdue"])),
        std::slice::from_ref(&late)
    );
    // A closed seed is never overdue, even with --all (br: terminal is excluded).
    sb.ok(&["close", &late]);
    assert!(ids(&sb.json(&["list", "--overdue", "--all"])).is_empty());

    // update sets, clears and refuses out-of-range values like br.
    sb.ok(&[
        "update",
        &soon,
        "--due",
        "2001-01-02T03:04:05Z",
        "--transition-comment",
        "Reviewed revised deadline",
        "--estimate",
        "0",
    ]);
    let s = sb.json(&["show", &soon]);
    assert_eq!(s[0]["due_at"], "2001-01-02T03:04:05Z");
    assert_eq!(s[0]["estimated_minutes"], 0);
    assert_eq!(
        ids(&sb.json(&["list", "--overdue"])),
        std::slice::from_ref(&soon)
    );
    sb.ok(&[
        "update",
        &soon,
        "--due",
        "",
        "--transition-comment",
        "Deadline no longer applicable",
    ]);
    assert!(sb.json(&["show", &soon])[0]["due_at"].is_null());
    for bad in [
        vec!["update", none.as_str(), "--estimate", "-1"],
        vec!["update", none.as_str(), "--estimate", "525961"],
        vec!["update", none.as_str(), "--due", "someday"],
        vec!["create", "x", "--due", "nope"],
    ] {
        assert_eq!(code(&sb.run(&bad)), 2, "{bad:?}");
    }
    assert!(sb.json(&["show", &none])[0]["estimated_minutes"].is_null());

    let csv = sb.ok(&["list", "--all", "--format", "csv", "--fields", "id,due_at"]);
    assert!(
        csv.contains(&format!("{late},2001-01-01T14:00:00Z")),
        "{csv}"
    );
    let text = sb.ok(&["show", &late]);
    assert!(
        text.contains("  due 2001-01-01T14:00:00Z") && text.contains("  estimate 90m"),
        "{text}"
    );
}

#[test]
fn a_bare_due_date_is_nine_local_as_an_instant() {
    // Spec (aegis-w3k75d.13, wu's review of seeds#75): a date-only --due, or
    // `tomorrow`, is 09:00 in the local zone, stored as an RFC 3339 UTC
    // instant; other forms pass through. The zone is America/New_York here.
    let sb = Sandbox::new("due-local");
    let due = |args: &[&str]| sb.json(args)["due_at"].as_str().unwrap().to_string();
    // EDT (UTC-4) in October, EST (UTC-5) in December.
    assert_eq!(
        due(&["create", "a", "--due", "2026-10-01"]),
        "2026-10-01T13:00:00Z"
    );
    assert_eq!(
        due(&["create", "b", "--due", "2026-12-01"]),
        "2026-12-01T14:00:00Z"
    );
    // An instant is kept as given.
    assert_eq!(
        due(&["create", "c", "--due", "2026-10-01T00:00:00Z"]),
        "2026-10-01T00:00:00Z"
    );
    // `tomorrow` is an instant at 09:00 local too, never a bare date.
    let t = due(&["create", "d", "--due", "tomorrow"]);
    assert!(t.ends_with(":00:00Z") && t.len() == 20, "{t}");
    // The same date under another zone moves with it.
    let o = sb
        .cmd(
            &sb.work(),
            &["create", "e", "--due", "2026-10-01", "--json"],
        )
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["due_at"], "2026-10-01T09:00:00Z");
    // An impossible date is refused; nothing is written.
    let before = sb.json(&["count"])["count"].clone();
    assert_eq!(code(&sb.run(&["create", "f", "--due", "2026-02-30"])), 2);
    assert_eq!(sb.json(&["count"])["count"], before);
}

#[test]
fn acceptance_checklist_flags_edit_in_place() {
    // aegis-w3k75d.13: br's --check/--uncheck/--add-acceptance on update.
    let sb = Sandbox::new("checklist");
    let id = sb
        .ok(&[
            "create",
            "x",
            "--acceptance",
            "- [ ] one\n- [ ] two",
            "--silent",
        ])
        .trim()
        .to_string();
    let ac = || sb.json(&["show", &id])[0]["acceptance_criteria"].clone();

    // No --force needed: these edit the field in place.
    sb.ok(&[
        "update",
        &id,
        "--check-acceptance",
        "2",
        "--add-acceptance",
        "three",
    ]);
    assert_eq!(ac(), "- [ ] one\n- [x] two\n- [ ] three\n");
    sb.ok(&[
        "update",
        &id,
        "--check-acceptance",
        "ONE",
        "--uncheck-acceptance",
        "two",
    ]);
    assert_eq!(ac(), "- [x] one\n- [ ] two\n- [ ] three\n");

    // A bad selector refuses the whole update (exit 2); nothing is written.
    let before = ac();
    for bad in [
        vec!["update", id.as_str(), "--check-acceptance", "9"],
        vec!["update", id.as_str(), "--check-acceptance", "t"],
        vec![
            "update",
            id.as_str(),
            "--check-acceptance",
            "1",
            "--acceptance",
            "- [ ] new",
        ],
    ] {
        assert_eq!(code(&sb.run(&bad)), 2, "{bad:?}");
    }
    assert_eq!(ac(), before);
}

#[test]
fn orphans_reads_the_git_log_of_the_current_repo() {
    let sb = Sandbox::new("orphans");
    let id = sb.ok(&["create", "x", "--silent"]).trim().to_string();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(sb.work())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.org")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.org")
            .output()
            .unwrap()
    };
    assert_eq!(code(&sb.run(&["orphans"])), 2, "not a git repo yet");
    git(&["init", "-q"]);
    assert_eq!(
        sb.json(&["orphans"]),
        serde_json::json!([]),
        "no commits yet: empty, not an error"
    );
    git(&[
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        &format!("work on {id}"),
    ]);
    let v = sb.json(&["orphans"]);
    assert_eq!(v[0]["issue_id"], id.as_str());
    assert_eq!(
        v[0]["latest_commit_message"],
        format!("work on {id}").as_str()
    );
}

#[test]
fn count_by_shorthands_equal_by_and_conflicts_are_refused() {
    let sb = Sandbox::new("count-by");
    sb.ok(&["create", "a", "-p", "1"]);
    sb.ok(&["create", "b", "-p", "2"]);
    assert_eq!(
        sb.json(&["count", "--by-priority"]),
        sb.json(&["count", "--by", "priority"])
    );
    assert_eq!(sb.json(&["count", "--priority", "1"])["count"], 1);
    assert_eq!(code(&sb.run(&["count", "--by-status", "--by-type"])), 2);
    assert_eq!(code(&sb.run(&["count", "--by", "status", "--by-type"])), 2);
}

#[test]
fn update_changes_type_labels_parent_and_description_like_br() {
    let sb = Sandbox::new("update-flags");
    let a = sb
        .ok(&["create", "a", "-l", "x,y", "--silent"])
        .trim()
        .to_string();
    let p = sb.ok(&["create", "parent", "--silent"]).trim().to_string();
    // -t (sd-non.3), --set-labels replaces all, --parent reparents.
    let up = sb.json(&[
        "update",
        &a,
        "-t",
        "bug",
        "--set-labels",
        "z",
        "--parent",
        &p,
    ]);
    assert_eq!(up[0]["issue_type"], "bug");
    assert_eq!(up[0]["labels"], serde_json::json!(["z"]));
    assert_eq!(up[0]["parent"], p.as_str());
    // br's --labels is its alias for --set-labels: it also replaces all.
    let up = sb.json(&["update", &a, "--labels", "w,v"]);
    assert_eq!(up[0]["labels"], serde_json::json!(["v", "w"]));
    assert!(sb.ok(&["update", "--help"]).contains("[alias: --labels]"));
    // A seed cannot become its own ancestor.
    assert_eq!(code(&sb.run(&["update", &p, "--parent", &a])), 5);
    // "" detaches; --body is --description; --description-file reads a file.
    assert!(sb.json(&["update", &a, "--parent", ""])[0]["parent"].is_null());
    assert_eq!(
        sb.json(&["update", &a, "--body", "b1"])[0]["description"],
        "b1"
    );
    // Visible in --help, so a reader (and parity-diff.py) can find it.
    for verb in ["create", "update", "q"] {
        assert!(
            sb.ok(&[verb, "--help"]).contains("[alias: --body]"),
            "{verb}"
        );
    }
    let f = sb.root.join("desc.md");
    std::fs::write(&f, "## Acceptance Criteria\n- x\n").unwrap();
    // Replacing the existing "b1" is br's overwrite guard: --force says so.
    assert_eq!(
        code(&sb.run(&["update", &a, "--description-file", f.to_str().unwrap()])),
        5
    );
    let d = sb.json(&[
        "update",
        &a,
        "--description-file",
        f.to_str().unwrap(),
        "--force",
    ]);
    assert_eq!(d[0]["description"], "## Acceptance Criteria\n- x\n");
}

#[test]
fn update_refuses_replacing_text_without_force_like_br() {
    // aegis-w3k75d.13 (wu's spec): non-empty -> different refuses (5) and
    // writes nothing; --force passes; empty -> value and the same value pass;
    // notes behave the same. Clearing existing text is a replacement too.
    let sb = Sandbox::new("update-force");
    let a = sb.ok(&["create", "a", "--silent"]).trim().to_string();
    for field in ["--description", "--notes"] {
        let key = field.trim_start_matches("--");
        let get = || sb.json(&["show", &a])[0][key].clone();
        sb.ok(&["update", &a, field, "first"]); // empty -> value
        sb.ok(&["update", &a, field, "first"]); // same value: idempotent
        let o = sb.run(&["update", &a, field, "second"]);
        assert_eq!(code(&o), 5, "{field}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains(key) && err.contains("--force"), "{err}");
        assert_eq!(get(), "first", "{field}: nothing was written");
        assert_eq!(code(&sb.run(&["update", &a, field, ""])), 5, "clearing");
        sb.ok(&["update", &a, field, "second", "--force"]);
        assert_eq!(get(), "second");
    }
}

#[test]
fn create_takes_an_initial_status_or_a_defer_date() {
    let sb = Sandbox::new("create-status");
    let s = sb.json(&["create", "working", "--status", "in_progress"]);
    assert_eq!(s["status"], "in_progress");
    let d = sb.json(&["create", "later", "--defer", "2099-01-01"]);
    assert_eq!(
        (d["status"].as_str(), d["defer_until"].as_str()),
        (Some("deferred"), Some("2099-01-01"))
    );
    assert_eq!(code(&sb.run(&["create", "x", "--status", "closed"])), 2);
    let closed = sb.json(&[
        "create",
        "completed result",
        "--status",
        "closed",
        "--reason",
        "Recorded",
    ]);
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["closed_at"], closed["created_at"]);
    assert_eq!(closed["close_reason"], "Recorded");
    let ready = sb.json(&["ready"]);
    assert!(!ready
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == closed["id"]));
    assert_eq!(
        code(&sb.run(&["create", "invalid status", "--status", "unknown"])),
        2
    );
    assert!(sb.ok(&["create", "--help"]).contains("--reason"));

    assert_eq!(
        code(&sb.run(&["create", "x", "--status", "open", "--defer", "+1d"])),
        2
    );
}

#[test]
fn format_json_is_json_text_is_text_and_toon_is_refused() {
    let sb = Sandbox::new("format");
    let id = sb.ok(&["create", "a", "--silent"]).trim().to_string();
    let as_json: Value = serde_json::from_str(&sb.ok(&["show", &id, "--format", "json"])).unwrap();
    assert_eq!(as_json[0]["id"], id.as_str());
    assert!(sb.ok(&["show", &id, "--format", "text"]).contains(&id));
    let o = sb.run(&["show", &id, "--format", "toon"]);
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("toon"));
}

#[test]
fn ready_epic_is_parent_recursive_and_conflicts_with_parent() {
    let sb = Sandbox::new("ready-epic");
    let p = sb.ok(&["create", "epic", "--silent"]).trim().to_string();
    let c = sb
        .ok(&["create", "child", "--parent", &p, "--silent"])
        .trim()
        .to_string();
    let g = sb
        .ok(&["create", "grandchild", "--parent", &c, "--silent"])
        .trim()
        .to_string();
    let ids = |args: &[&str]| -> Vec<String> {
        sb.json(args)
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids(&["ready", "--epic", &p]), [c.clone(), g.clone()]);
    assert_eq!(ids(&["ready", "--parent", &p, "-r"]), [c.clone(), g]);
    assert_eq!(ids(&["ready", "--parent", &p]), [c]);
    assert_eq!(code(&sb.run(&["ready", "--epic", &p, "--parent", &p])), 2);
    assert_eq!(code(&sb.run(&["ready", "-r"])), 2);
    assert_eq!(code(&sb.run(&["ready", "--sort", "bogus"])), 2);
}

#[test]
fn quiet_prints_nothing_on_success_and_still_explains_a_failure() {
    let sb = Sandbox::new("quiet");
    let o = sb.run(&["-q", "create", "a"]);
    assert_eq!(code(&o), 0);
    assert!(o.stdout.is_empty() && o.stderr.is_empty(), "{o:?}");
    // The write happened: -q silences the report, not the work.
    assert_eq!(sb.json(&["ready"]).as_array().unwrap().len(), 1);
    let o = sb.run(&["show", "sd-nope", "--quiet"]);
    assert_ne!(code(&o), 0);
    assert!(!o.stderr.is_empty());
}

#[test]
fn format_csv_on_list_and_search_quotes_like_rfc4180_and_refuses_what_it_would_ignore() {
    let sb = Sandbox::new("csv");
    let id = sb
        .ok(&["create", "has, comma and \"quote\"", "-p", "1", "--silent"])
        .trim()
        .to_string();
    let out = sb.ok(&["list", "--format", "csv"]);
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap(),
        "id,title,status,priority,issue_type,assignee,created_at,updated_at"
    );
    let row = lines.next().unwrap();
    assert!(
        row.starts_with(&format!(
            "{id},\"has, comma and \"\"quote\"\"\",open,1,task,,"
        )),
        "{row}"
    );
    assert_eq!(
        sb.ok(&["list", "--format", "csv", "--fields", "id,priority"]),
        format!("id,priority\n{id},1\n")
    );
    assert_eq!(
        sb.ok(&["search", "comma", "--format", "csv", "--fields", "id"]),
        format!("id\n{id}\n")
    );
    for bad in [
        vec!["list", "--format", "csv", "--fields", "id,nonsense"],
        vec!["list", "--fields", "id"],
        vec!["list", "--format", "csv", "--json"],
        vec!["ready", "--format", "csv"],
    ] {
        assert_eq!(code(&sb.run(&bad)), 2, "{bad:?}");
    }
}

// br's --long/--pretty/--tree, measured on a br scratch store: --long adds the
// fields with dates, --pretty the same fields with connectors and no dates,
// --tree nests children and lifts one whose parent is filtered out. br lets
// --tree silently win over the others and --json ignore all three; sd refuses
// each combination instead of ignoring it.
#[test]
fn list_long_pretty_and_tree_layouts_and_refusals() {
    let sb = Sandbox::new("layouts");
    let p = sb
        .ok(&["create", "epic", "-p", "1", "--silent"])
        .trim()
        .to_string();
    let c = sb
        .ok(&["create", "child", "--parent", &p, "--silent"])
        .trim()
        .to_string();
    let g = sb
        .ok(&["create", "grand", "--parent", &c, "--silent"])
        .trim()
        .to_string();
    let tree = sb.ok(&["list", "--tree"]);
    let lines: Vec<&str> = tree.lines().collect();
    assert!(
        lines[0].contains(&p) && !lines[0].starts_with(['├', '└']),
        "{tree}"
    );
    assert!(
        lines[1].starts_with("└── ") && lines[1].contains(&c),
        "{tree}"
    );
    assert!(
        lines[2].starts_with("    └── ") && lines[2].contains(&g),
        "{tree}"
    );
    // The epic filtered out (P1): its child is a root again.
    let lifted = sb.ok(&["list", "--tree", "-p", "2"]);
    assert!(lifted.lines().next().unwrap().contains(&c), "{lifted}");
    assert!(
        !lifted.lines().next().unwrap().starts_with(['├', '└']),
        "{lifted}"
    );

    let long = sb.ok(&["list", "--long", "--id", &p]);
    assert!(
        long.contains("\n  Status: open\n  Priority: P1\n  Type: task\n  Created: "),
        "{long}"
    );
    let pretty = sb.ok(&["list", "--pretty", "--id", &p]);
    assert!(
        pretty.contains("\n├── Status: open\n├── Priority: P1\n└── Type: task"),
        "{pretty}"
    );
    assert!(!pretty.contains("Created"), "{pretty}");
    assert!(sb.ok(&["search", "grand", "--tree"]).contains(&g));

    for bad in [
        vec!["list", "--tree", "--long"],
        vec!["list", "--pretty", "--tree"],
        vec!["list", "--tree", "--json"],
        vec!["list", "--long", "--format", "csv"],
    ] {
        assert_eq!(code(&sb.run(&bad)), 2, "{bad:?}");
    }
}

#[test]
fn dep_list_type_filters_edges_and_comments_content_is_visible() {
    let sb = Sandbox::new("dep-type");
    let p = sb.ok(&["create", "epic", "--silent"]).trim().to_string();
    let b = sb.ok(&["create", "blocker", "--silent"]).trim().to_string();
    let c = sb
        .ok(&["create", "child", "--parent", &p, "--deps", &b, "--silent"])
        .trim()
        .to_string();
    let ids = |args: &[&str]| -> Vec<String> {
        sb.json(args)
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["depends_on_id"].as_str().unwrap().to_string())
            .collect()
    };
    // Control: unfiltered, the child has both edges.
    let mut all = ids(&["dep", "list", &c]);
    all.sort();
    let mut want = vec![p.clone(), b.clone()];
    want.sort();
    assert_eq!(all, want);
    assert_eq!(ids(&["dep", "list", &c, "--type", "blocks"]), [b]);
    assert_eq!(ids(&["dep", "list", &c, "-t", "parent-child"]), [p]);
    // br prints an error but exits 0 on an unknown type; sd exits 2.
    assert_eq!(code(&sb.run(&["dep", "list", &c, "--type", "bogus"])), 2);
    assert!(sb
        .ok(&["comments", "add", "--help"])
        .contains("[alias: --content]"));
    sb.ok(&["comments", "add", &c, "--content", "via content"]);
    assert!(sb.ok(&["comments", "list", &c]).contains("via content"));
}

// br's blocked --detailed, measured on a br scratch store: each blocker on its
// own line with title, priority and status.
#[test]
fn blocked_detailed_lists_each_blocker_with_title_priority_and_status() {
    let sb = Sandbox::new("blocked-detailed");
    let a = sb
        .ok(&["create", "blocked one", "--silent"])
        .trim()
        .to_string();
    let b = sb
        .ok(&["create", "the blocker", "-p", "1", "--silent"])
        .trim()
        .to_string();
    sb.ok(&["dep", "add", &a, &b]);
    // Control: the short form names the blocker only by id.
    let short = sb.ok(&["blocked"]);
    assert!(
        short.contains(&format!("blocked by 1 open: {b}")),
        "{short}"
    );
    assert!(!short.contains("the blocker"), "{short}");
    let detailed = sb.ok(&["blocked", "--detailed"]);
    assert!(
        detailed.contains(&format!(
            "  blocked by:\n    • {b}: the blocker [P1] [open]"
        )),
        "{detailed}"
    );
    assert_eq!(code(&sb.run(&["blocked", "--detailed", "--json"])), 2);
}

#[test]
fn delete_from_file_reads_ids_skipping_blanks_and_comments() {
    let sb = Sandbox::new("delete-from-file");
    let a = sb.ok(&["create", "a", "--silent"]).trim().to_string();
    let b = sb.ok(&["create", "b", "--silent"]).trim().to_string();
    let keep = sb.ok(&["create", "keep", "--silent"]).trim().to_string();
    let f = sb.root.join("ids.txt");
    std::fs::write(&f, format!("# to delete\n{a}\n\n{b}  # trailing note\n")).unwrap();
    sb.ok(&["delete", "--from-file", f.to_str().unwrap()]);
    let left: Vec<String> = sb
        .json(&["ready"])
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(left, [keep], "a and b deleted, keep untouched");
    // A file with no ids refuses instead of deleting nothing silently.
    let empty = sb.root.join("empty.txt");
    std::fs::write(&empty, "# nothing\n\n").unwrap();
    assert_eq!(
        code(&sb.run(&["delete", "--from-file", empty.to_str().unwrap()])),
        2
    );
    // No ids and no file at all is a usage error, as before.
    assert_eq!(code(&sb.run(&["delete"])), 2);
}

// br's close --suggest-next, measured on a br scratch store with this board:
// closing the gate frees the seed that waited only on it, not the one that
// also waits on something else; --json becomes {closed, unblocked}; more than
// one id is refused.
#[test]
fn close_suggest_next_lists_only_seeds_the_close_fully_unblocked() {
    let sb = Sandbox::new("suggest-next");
    let id = |t: &str| sb.ok(&["create", t, "--silent"]).trim().to_string();
    let (gate, other) = (id("gate"), id("other"));
    let y = sb
        .ok(&["create", "waits on gate", "--deps", &gate, "--silent"])
        .trim()
        .to_string();
    let z = sb
        .ok(&[
            "create",
            "waits on both",
            "--deps",
            &format!("{gate},{other}"),
            "--silent",
        ])
        .trim()
        .to_string();
    let v = sb.json(&["close", &gate, "--suggest-next"]);
    assert_eq!(v["closed"][0]["id"], gate.as_str());
    let freed: Vec<&str> = v["unblocked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(freed, [y.as_str()], "z still waits on other");
    assert!(!freed.contains(&z.as_str()));
    let text = sb.ok(&["close", &other, "--suggest-next"]);
    assert!(text.contains("unblocked 1:") && text.contains(&z), "{text}");
    let a = id("a");
    let b = id("b");
    assert_eq!(code(&sb.run(&["close", &a, &b, "--suggest-next"])), 2);
    // Without the flag the --json shape is unchanged: a bare array.
    assert!(sb.json(&["close", &a]).is_array());
}

#[test]
fn config_list_project_and_user_show_only_what_that_file_sets() {
    let sb = Sandbox::new("config-scope");
    std::fs::create_dir_all(sb.work().join(".seeds")).unwrap();
    std::fs::write(
        sb.work().join(".seeds/config.toml"),
        "[project]\nprefix = \"zz\"\n",
    )
    .unwrap();
    // Control: the resolved list shows both the file's key and defaults.
    let all = sb.ok(&["config", "list"]);
    assert!(
        all.contains("project.prefix = zz") && all.contains("quipu.url"),
        "{all}"
    );
    assert_eq!(
        sb.ok(&["config", "list", "--project"]).trim(),
        "project.prefix = zz"
    );
    // No user file yet: it sets nothing (not an error).
    assert!(sb
        .ok(&["config", "list", "--user"])
        .contains("sets nothing"));
    std::fs::create_dir_all(sb.root.join("home/.config/seeds")).unwrap();
    std::fs::write(
        sb.root.join("home/.config/seeds/config.toml"),
        "[quipu]\ntrusted_hosts = [\"h.example\"]\n",
    )
    .unwrap();
    let user = sb.json(&["config", "list", "--user"]);
    assert_eq!(
        user,
        serde_json::json!({"quipu.trusted_hosts": ["h.example"]})
    );
    assert_eq!(code(&sb.run(&["config", "list", "--project", "--user"])), 2);
}

#[test]
fn create_slug_embeds_a_normalized_slug_in_the_id() {
    // aegis-w3k75d.13: br's create --slug, from br's --help and observed
    // outputs only (aegis-fur6v8): <prefix>-<slug>-<hash>.
    let sb = Sandbox::new("slug");
    let id = sb
        .ok(&["create", "x", "--slug", "Survey My Thing!", "--silent"])
        .trim()
        .to_string();
    let (head, hash) = id.rsplit_once('-').unwrap();
    assert!(head.ends_with("-survey-my-thing"), "{id}");
    assert_eq!(hash.len(), 3, "{id}");
    // The id round-trips: show finds the seed under it.
    assert_eq!(sb.json(&["show", &id])[0]["id"], id.as_str());

    // A slug that normalizes to nothing mints a plain id, as br does.
    let plain = sb.ok(&["create", "y", "--slug", "!!!", "--silent"]);
    assert_eq!(plain.trim().matches('-').count(), 1, "{plain}");

    // Under --parent the child numbering wins and the slug is ignored, as br.
    let kid = sb.ok(&["create", "z", "--parent", &id, "--slug", "kid", "--silent"]);
    assert_eq!(kid.trim(), format!("{id}.1"));

    // --step derives the id itself, so a slug is a usage error, nothing written.
    let before = ids(&sb.json(&["list", "--all"])).len();
    assert_eq!(before, 3, "control: the three seeds above must be listed");
    let o = sb.run(&[
        "create",
        "w",
        "--workflow-run",
        "r1",
        "--step",
        "s",
        "--slug",
        "nope",
    ]);
    assert_eq!(code(&o), 2);
    assert_eq!(ids(&sb.json(&["list", "--all"])).len(), before);
}

#[test]
fn agent_context_round_trips_and_guards_replacement_like_br() {
    // aegis-w3k75d.13: br's --agent-context on create and update, from br's
    // --help and observed outputs only (aegis-fur6v8).
    let sb = Sandbox::new("agent-context");
    let ac = |id: &str| sb.json(&["show", id])[0]["agent_context"].clone();
    let id = sb
        .ok(&[
            "create",
            "x",
            "--agent-context",
            r#"{"b":2, "a":1}"#,
            "--silent",
        ])
        .trim()
        .to_string();
    // Stored compact, key order kept.
    assert_eq!(ac(&id), r#"{"b":2,"a":1}"#);

    // "" on create leaves it unset.
    let bare = sb
        .ok(&["create", "y", "--agent-context", "", "--silent"])
        .trim()
        .to_string();
    assert!(ac(&bare).is_null());
    // Filling an empty field needs no --force.
    sb.ok(&["update", &bare, "--agent-context", r#"{"z":0}"#]);
    assert_eq!(ac(&bare), r#"{"z":0}"#);

    // Replacing or clearing a non-empty one is refused without --force.
    for v in [r#"{"k":"v"}"#, ""] {
        let o = sb.run(&["update", &id, "--agent-context", v]);
        assert_eq!(code(&o), 5, "{v:?}");
        assert_eq!(ac(&id), r#"{"b":2,"a":1}"#, "{v:?}: nothing written");
    }
    // The same value is a no-op, not a refusal.
    sb.ok(&["update", &id, "--agent-context", r#"{"b":2,"a":1}"#]);
    sb.ok(&["update", &id, "--agent-context", r#"{"k":"v"}"#, "--force"]);
    assert_eq!(ac(&id), r#"{"k":"v"}"#);
    sb.ok(&["update", &id, "--agent-context", "", "--force"]);
    assert!(ac(&id).is_null());

    // Invalid JSON is a usage error and nothing is created.
    let before = ids(&sb.json(&["list", "--all"])).len();
    assert_eq!(before, 2, "control: both seeds above are listed");
    let o = sb.run(&["create", "z", "--agent-context", "{bad"]);
    assert_eq!(code(&o), 2);
    assert_eq!(ids(&sb.json(&["list", "--all"])).len(), before);
}

#[test]
fn ephemeral_seeds_are_read_everywhere_never_ready_never_shared() {
    // aegis-w3k75d.13: br's create --ephemeral, from br's --help and observed
    // outputs only (aegis-fur6v8); lead ruling: a sibling ephemeral graph.
    let sb = Sandbox::new("ephemeral");
    let n = sb
        .ok(&["create", "shared zebra", "--silent"])
        .trim()
        .to_string();
    let e = sb
        .ok(&["create", "ephemeral zebra", "--ephemeral", "--silent"])
        .trim()
        .to_string();
    let ids_of = |v: &Value| ids(v);

    // Every read path sees it: show, list, search, count.
    assert_eq!(sb.json(&["show", &e])[0]["ephemeral"], true);
    assert_eq!(sb.json(&["show", &n])[0]["ephemeral"], false);
    let listed = ids_of(&sb.json(&["list"]));
    assert!(listed.contains(&e) && listed.contains(&n), "{listed:?}");
    let found = ids_of(&sb.json(&["search", "zebra", "--full"]));
    assert!(found.contains(&e) && found.contains(&n), "{found:?}");
    assert_eq!(sb.json(&["count"])["count"], 2);

    // Never ready; the shared seed is (control).
    let ready = ids_of(&sb.json(&["ready"]));
    assert!(ready.contains(&n), "control: {ready:?}");
    assert!(!ready.contains(&e), "{ready:?}");

    // Writes to it stay in its graph.
    sb.ok(&["update", &e, "--title", "ephemeral zebra 2"]);
    sb.ok(&["comments", "add", &e, "a note"]);
    sb.ok(&["close", &e, "--reason", "done"]);
    let shown = sb.json(&["show", &e]);
    assert_eq!(shown[0]["ephemeral"], true);
    assert_eq!(shown[0]["status"], "closed");

    // A shared seed may NOT depend on an ephemeral one, by any edge: usage
    // error, nothing written.
    let before = sb.json(&["show", &n]);
    for args in [
        vec!["dep", "add", n.as_str(), e.as_str()],
        vec!["dep", "add", n.as_str(), e.as_str(), "--type", "related"],
    ] {
        let o = sb.run(&args);
        assert_eq!(code(&o), 2, "{args:?}");
    }
    assert_eq!(
        sb.json(&["show", &n])[0]["dependencies"],
        before[0]["dependencies"]
    );
    let count = || ids_of(&sb.json(&["list", "--all"])).len();
    let total = count();
    assert_eq!(total, 2, "control: both seeds are listed");
    for args in [
        vec!["create", "x", "--deps", e.as_str()],
        vec!["create", "x", "--parent", e.as_str()],
    ] {
        let o = sb.run(&args);
        assert_eq!(code(&o), 2, "{args:?}");
    }
    assert_eq!(count(), total, "nothing created");

    // (After the refusals: N -> E checked above, so E -> N is no cycle.)
    // An ephemeral seed may depend on a shared one, and be its child.
    sb.ok(&["dep", "add", &e, &n]);
    let kid = sb
        .ok(&[
            "create",
            "eph kid",
            "--ephemeral",
            "--parent",
            &n,
            "--silent",
        ])
        .trim()
        .to_string();
    assert_eq!(sb.json(&["show", &kid])[0]["ephemeral"], true);

    // The pendant carries the shared seed and not the ephemeral ones, and a
    // fresh store importing it gets only the shared seed.
    let dir = sb.root.join("pendant");
    sb.ok(&["export", "--to", dir.to_str().unwrap()]);
    let nt = std::fs::read_to_string(dir.join("export.nt")).unwrap();
    assert!(
        nt.contains(&format!("/item/{n}>")),
        "control: shared seed exported"
    );
    assert!(!nt.contains(&format!("/item/{e}")), "ephemeral seed leaked");
    assert!(
        !nt.contains(&format!("/item/{kid}")),
        "ephemeral child leaked"
    );
    let other = Sandbox::new("ephemeral-import");
    other.ok(&["import", dir.to_str().unwrap()]);
    assert_eq!(ids_of(&other.json(&["list", "--all"])), vec![n.clone()]);
    // Importing back does not touch the local ephemerals.
    sb.ok(&["import", dir.to_str().unwrap()]);
    assert_eq!(sb.json(&["show", &e])[0]["ephemeral"], true);
}

#[test]
fn cutover_roundtrip_sync_dry_run_and_conflict_are_observable() {
    let sb = Sandbox::new("cutover");
    let input = serde_json::json!({"id":"br-one","title":"one","status":"open","priority":2,"issue_type":"task","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z","future":{"n":1}});
    std::fs::write(sb.work().join("board.jsonl"), format!("{input}\n")).unwrap();
    let common = [
        "--store",
        "local.db",
        "--graph",
        "https://seeds.local/project/cutover",
    ];
    let call = |args: &[&str]| {
        let mut a = common.to_vec();
        a.extend_from_slice(args);
        sb.run(&a)
    };
    let ok = |args: &[&str]| {
        let o = call(args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    let dry = ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
        "--dry-run",
    ]);
    assert_eq!(dry["created"], serde_json::json!(["br-one"]));
    assert!(!sb.work().join("local.db").exists());
    assert!(!sb.work().join("cursor.json").exists());
    let verify = ok(&["cutover", "verify", "--file", "board.jsonl"]);
    assert_eq!(verify["losses"], 0);
    ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]);
    let second = ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]);
    assert_eq!(second["wrote"], false);
    assert_eq!(second["store_differences"], serde_json::json!([]));
    ok(&["cutover", "export", "--file", "out.jsonl"]);
    assert_eq!(
        std::fs::read_to_string(sb.work().join("out.jsonl")).unwrap(),
        format!("{input}\n")
    );
    let changed = call(&["update", "br-one", "--title", "from seed"]);
    assert!(changed.status.success());
    ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]);
    let peer: Value =
        serde_json::from_str(&std::fs::read_to_string(sb.work().join("board.jsonl")).unwrap())
            .unwrap();
    assert_eq!(peer["title"], "from seed");
    assert_eq!(peer["future"], input["future"]);
    let mut peer = peer;
    peer["priority"] = serde_json::json!(0);
    std::fs::write(sb.work().join("board.jsonl"), format!("{peer}\n")).unwrap();
    assert!(call(&["update", "br-one", "--priority", "1"])
        .status
        .success());
    let before = std::fs::read(sb.work().join("cursor.json")).unwrap();
    let conflict = call(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]);
    assert_eq!(code(&conflict), 4);
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("priority"));
    assert_eq!(
        std::fs::read(sb.work().join("cursor.json")).unwrap(),
        before
    );
}

/// A board exported by upstream bd 1.0.5 (Dolt backend, `bd export`) imports
/// with its ids, fields, labels, dependencies, comments and close reasons;
/// dry-run writes nothing, a re-run writes nothing, verify reports no loss,
/// and `bd export --all` records that are not issues are refused, not dropped.
#[test]
fn bd_dolt_export_imports_losslessly_and_idempotently() {
    let sb = Sandbox::new("bd-dolt-import");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bd-1.0.5-export.jsonl");
    let text = std::fs::read_to_string(&fixture).unwrap();
    std::fs::write(sb.work().join("issues.jsonl"), &text).unwrap();
    let g = [
        "--store",
        "local.db",
        "--graph",
        "https://example.org/bd-import",
    ];
    let call = |args: &[&str]| {
        let mut a = g.to_vec();
        a.extend_from_slice(args);
        a.push("--json");
        sb.run(&a)
    };
    let ok = |args: &[&str]| {
        let o = call(args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    let all = serde_json::json!(["fx-431", "fx-bwi", "fx-d83", "fx-r08"]);
    let dry = ok(&["cutover", "import", "--file", "issues.jsonl", "--dry-run"]);
    assert_eq!(dry["created"], all);
    assert!(!sb.work().join("local.db").exists());
    assert_eq!(
        ok(&["cutover", "verify", "--file", "issues.jsonl"])["losses"],
        0
    );
    assert_eq!(
        ok(&["cutover", "import", "--file", "issues.jsonl"])["created"],
        all
    );
    let again = ok(&["cutover", "import", "--file", "issues.jsonl"]);
    assert_eq!(again["wrote"], false);
    assert_eq!(again["created"], serde_json::json!([]));
    assert_eq!(again["updated"], serde_json::json!([]));

    let parser = &ok(&["show", "fx-431"])[0];
    assert_eq!(parser["issue_type"], "feature");
    assert_eq!(parser["priority"], 1);
    assert_eq!(parser["assignee"], "alice");
    assert_eq!(parser["labels"], serde_json::json!(["core", "parser"]));
    assert_eq!(parser["created_at"], "2026-11-27T03:03:16Z");
    assert_eq!(parser["dependencies"][0]["id"], "fx-bwi");
    assert_eq!(parser["dependencies"][0]["dependency_type"], "parent-child");
    let texts: Vec<_> = parser["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(texts, ["First note", "Second note"]);
    let blocked = &ok(&["show", "fx-d83"])[0];
    assert_eq!(blocked["status"], "in_progress");
    assert_eq!(blocked["dependencies"][0]["dependency_type"], "blocks");
    let closed = &ok(&["show", "fx-r08"])[0];
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["close_reason"], "Superseded");
    assert_eq!(closed["closed_at"], "2026-11-27T03:03:32Z");
    assert_eq!(ids(&ok(&["ready"])), ["fx-bwi", "fx-431"]);

    // Export gives back the same records, value for value.
    ok(&["cutover", "export", "--file", "out.jsonl"]);
    let parse = |t: &str| -> std::collections::BTreeMap<String, Value> {
        t.lines()
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                (v["id"].as_str().unwrap().to_string(), v)
            })
            .collect()
    };
    let out = std::fs::read_to_string(sb.work().join("out.jsonl")).unwrap();
    assert_eq!(parse(&out), parse(&text));

    let with_memory = format!("{text}{}\n", r#"{"_type":"memory","key":"k","value":"v"}"#);
    std::fs::write(sb.work().join("all.jsonl"), with_memory).unwrap();
    let refused = call(&["cutover", "import", "--file", "all.jsonl"]);
    assert_eq!(code(&refused), 2);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("_type \"memory\""));
}

#[test]
fn cutover_repeated_peer_edits_replace_only_the_owned_json_shadow() {
    let sb = Sandbox::new("cutover-shadow-replacement");
    let common = [
        "--store",
        "local.db",
        "--graph",
        "https://example.org/cutover",
        "--actor",
        "peer-editor",
    ];
    let ok = |args: &[&str]| {
        let mut a = common.to_vec();
        a.extend_from_slice(args);
        sb.ok(&a)
    };
    let sync = [
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ];
    let foreign = serde_json::json!([[
        "https://example.org/future",
        seeds::model::Obj::Str("preserve".into())
    ]]);
    let mut row = serde_json::json!({"id":"br-one","title":"before","status":"open","priority":2,"issue_type":"task","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z","future":{"n":1},"_seeds":{"format":"seeds-facts-v1","revision":1,"facts":foreign}});
    std::fs::write(sb.work().join("board.jsonl"), format!("{row}\n")).unwrap();
    ok(&sync);
    for title in [
        "first peer change",
        "second peer change",
        "third peer change",
    ] {
        row["title"] = serde_json::json!(title);
        std::fs::write(sb.work().join("board.jsonl"), format!("{row}\n")).unwrap();
        ok(&sync);
        // Fresh process reads the committed graph, not the planned candidate.
        ok(&["cutover", "export", "--file", "actual.jsonl"]);
        let actual: Value =
            serde_json::from_str(&std::fs::read_to_string(sb.work().join("actual.jsonl")).unwrap())
                .unwrap();
        let peer: Value =
            serde_json::from_str(&std::fs::read_to_string(sb.work().join("board.jsonl")).unwrap())
                .unwrap();
        assert_eq!(actual, peer);
        assert_eq!(actual["title"], title);
        assert_eq!(actual["future"], serde_json::json!({"n":1}));
        assert_eq!(actual["_seeds"]["facts"], foreign);
        row = actual;
        let second: Value = serde_json::from_str(&ok(&sync)).unwrap();
        assert_eq!(second["wrote"], false);
        assert_eq!(second["store_difference_count"], 0);
    }
}

#[test]
fn cutover_recovers_a_store_commit_before_peer_publication() {
    let sb = Sandbox::new("cutover-recovery");
    let common = [
        "--store",
        "local.db",
        "--graph",
        "https://seeds.local/project/recovery",
    ];
    let ok = |args: &[&str]| {
        let mut a = common.to_vec();
        a.extend_from_slice(args);
        sb.ok(&a)
    };
    let item = serde_json::json!({"id":"br-one","title":"old","status":"open","priority":2,"issue_type":"task","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"});
    std::fs::write(sb.work().join("board.jsonl"), format!("{item}\n")).unwrap();
    ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]);
    let base: Value =
        serde_json::from_slice(&std::fs::read(sb.work().join("cursor.json")).unwrap()).unwrap();
    ok(&["update", "br-one", "--title", "after crash"]);
    ok(&["cutover", "export", "--file", "desired.jsonl"]);
    let desired: Value =
        serde_json::from_str(&std::fs::read_to_string(sb.work().join("desired.jsonl")).unwrap())
            .unwrap();
    let journal = serde_json::json!({"binding":base["binding"],"local":base["records"],"peer":base["records"],"desired":{"br-one":desired}});
    std::fs::write(sb.work().join("cursor.json.pending"), journal.to_string()).unwrap();
    ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]);
    assert!(!sb.work().join("cursor.json.pending").exists());
    let peer: Value =
        serde_json::from_str(&std::fs::read_to_string(sb.work().join("board.jsonl")).unwrap())
            .unwrap();
    assert_eq!(peer["title"], "after crash");
    let second: Value = serde_json::from_str(&ok(&[
        "cutover",
        "sync",
        "--file",
        "board.jsonl",
        "--base",
        "cursor.json",
    ]))
    .unwrap();
    assert_eq!(second["wrote"], false);
    let mut args = common.to_vec();
    args.extend_from_slice(&["cutover", "export", "--file", "local.db"]);
    assert_eq!(code(&sb.run(&args)), 2);
}

#[test]
fn cutover_refuses_sidecar_aliases_and_missing_dependency_in_dry_run() {
    let sb = Sandbox::new("cutover-invalid");
    let common = [
        "--store",
        "local.db",
        "--graph",
        "https://seeds.local/project/invalid",
    ];
    let call = |args: &[&str]| {
        let mut a = common.to_vec();
        a.extend_from_slice(args);
        sb.run(&a)
    };
    let alias = call(&[
        "cutover",
        "sync",
        "--file",
        "cursor.json.pending",
        "--base",
        "cursor.json",
    ]);
    assert_eq!(code(&alias), 2);
    assert!(!sb.work().join("local.db").exists());
    let item = serde_json::json!({"id":"br-one","title":"one","status":"open","priority":2,"issue_type":"task","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z","dependencies":[{"depends_on_id":"br-missing","type":"blocks"}]});
    std::fs::write(sb.work().join("board.jsonl"), format!("{item}\n")).unwrap();
    let dry = call(&["cutover", "import", "--file", "board.jsonl", "--dry-run"]);
    assert!(!dry.status.success());
    assert!(String::from_utf8_lossy(&dry.stderr).contains("br-missing"));
    assert!(!sb.work().join("local.db").exists());
}

#[test]
fn cutover_comment_ids_survive_processes_and_dry_run_never_reserves() {
    let sb = Sandbox::new("cutover-comment-map");
    let common = [
        "--store",
        "local.db",
        "--graph",
        "https://seeds.local/project/comments",
    ];
    let call = |args: &[&str]| {
        let mut a = common.to_vec();
        a.extend_from_slice(args);
        sb.run(&a)
    };
    let ok = |args: &[&str]| {
        let out = call(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let first = ok(&["create", "first", "--silent"]).trim().to_string();
    ok(&["comments", "add", &first, "first comment"]);
    ok(&["cutover", "export", "--file", "dry.jsonl", "--dry-run"]);
    let maps = || {
        std::fs::read_dir(sb.work())
            .unwrap()
            .filter_map(|e| {
                let p = e.unwrap().path();
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with(".comments.json")
                    .then_some(p)
            })
            .collect::<Vec<_>>()
    };
    assert!(maps().is_empty());
    assert!(!sb.work().join("dry.jsonl").exists());
    ok(&["cutover", "export", "--file", "first.jsonl"]);
    let read = |name: &str| {
        seeds::beads::parse(&std::fs::read_to_string(sb.work().join(name)).unwrap()).unwrap()
    };
    let before = read("first.jsonl");
    let second = ok(&["create", "second", "--silent"]).trim().to_string();
    ok(&["comments", "add", &second, "second comment"]);
    ok(&["cutover", "export", "--file", "second.jsonl"]);
    let after = read("second.jsonl");
    assert_eq!(before[&first], after[&first]);
    assert_ne!(
        after[&first]["comments"][0]["id"],
        after[&second]["comments"][0]["id"]
    );
    let paths = maps();
    assert_eq!(paths.len(), 1);
    std::fs::write(&paths[0], "invalid").unwrap();
    assert!(!call(&["cutover", "export", "--file", "refused.jsonl"])
        .status
        .success());
    assert!(!sb.work().join("refused.jsonl").exists());
}

#[test]
fn search_scope_is_explicit_for_hits_zeros_json_and_csv() {
    let sb = Sandbox::new("search-scope");
    sb.ok(&["init", "--prefix", "scope"]);
    let seed = sb.json(&[
        "create",
        "visible-title",
        "--description",
        "body-only-needle",
    ]);
    let id = seed["id"].as_str().unwrap();
    let scope = "searched: title+description";
    for query in ["visible-title", "body-only-needle", "absent-needle"] {
        let text = sb.ok(&["search", query]);
        assert!(text.contains(scope), "scope footer missing: {text}");
        assert!(text.contains("IDs/comments NOT searched"), "{text}");
        if query == "absent-needle" {
            assert!(text.contains("0 title+description matches"), "{text}");
            assert!(!text.contains("No issues found"), "{text}");
        }
        let json = sb.json(&["search", query]);
        assert!(json["search_scope"].as_str().unwrap().contains(scope));
        assert_eq!(json["total"], if query == "absent-needle" { 0 } else { 1 });
        assert_eq!(json["counts"], "not_computed");
        for row in json["issues"].as_array().unwrap() {
            assert!(row.get("dependency_count").is_some_and(Value::is_null));
            assert!(row.get("dependent_count").is_some_and(Value::is_null));
        }
        assert!(text.contains("dependency/dependent counts: not computed"));
        let csv = sb.run(&["search", query, "--format", "csv", "--fields", "id"]);
        assert!(csv.status.success());
        assert!(String::from_utf8_lossy(&csv.stderr).contains(scope));
        assert!(String::from_utf8_lossy(&csv.stdout).starts_with("id\n"));
    }
    let full = sb.json(&["search", "body-only-needle", "--full"]);
    assert_eq!(ids(&full), vec![id]);
    assert!(full.get("counts").is_none());
    assert!(full.get("search_scope").is_none());
    assert!(full["issues"][0]["dependency_count"].is_number());
    assert!(full["issues"][0]["dependent_count"].is_number());
}

#[test]
fn full_search_lock_spans_projects_but_does_not_block_titles() {
    let sb = Sandbox::new("search-lock");
    sb.ok(&["init", "--prefix", "lock"]);
    sb.ok(&["create", "lock-title"]);
    let path = sb.root.join("home/.config/seeds/full-search.lock");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    lock.lock().unwrap();
    let blocked = sb.run(&["search", "lock-title", "--full"]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("already running on this host"));
    assert!(sb.run(&["search", "lock-title"]).status.success());
    // Another project uses the same HOME and must meet the same host lock.
    let other = sb.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    assert!(sb
        .cmd(&other, &["init", "--prefix", "other"])
        .output()
        .unwrap()
        .status
        .success());
    let blocked = sb
        .cmd(&other, &["search", "lock-title", "--full"])
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    let blocked_info = sb.run(&["info", "--exact-comments"]);
    assert!(!blocked_info.status.success());
    drop(lock);
    assert!(sb.run(&["info", "--exact-comments"]).status.success());
    assert!(sb.run(&["search", "lock-title", "--full"]).status.success());
}

/// Slow provenance replies keep real CLI processes inside admission while a
/// third tries to enter. No query reaches an external service or a real board.
struct SlowSearchServer {
    url: String,
    health: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SlowSearchServer {
    fn new() -> Self {
        use std::io::{Read, Write};
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let health = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, halt) = (health.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !halt.load(Ordering::SeqCst) {
                let Some((mut stream, _)) = test_tcp::accept_until(
                    &listener,
                    std::time::Instant::now() + std::time::Duration::from_secs(30),
                    || halt.load(Ordering::SeqCst),
                )
                .unwrap() else {
                    break;
                };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let header_end = loop {
                        let mut byte = [0];
                        if stream.read(&mut byte).unwrap() == 0 {
                            return;
                        }
                        bytes.push(byte[0]);
                        if bytes.ends_with(b"\r\n\r\n") {
                            break bytes.len();
                        }
                    };
                    let header = String::from_utf8_lossy(&bytes);
                    let size = header
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    let health_request = header.starts_with("GET /health ");
                    let projection_request = header.starts_with("POST /projections ");
                    let substring_contract = header.lines().any(|line| {
                        line.split_once(':').is_some_and(|(name, value)| {
                            name.eq_ignore_ascii_case("x-quipu-require-substring")
                                && value.trim() == "v6"
                        })
                    });
                    bytes.resize(header_end + size, 0);
                    stream.read_exact(&mut bytes[header_end..]).unwrap();
                    let response = if health_request {
                        seen.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_secs(19));
                        serde_json::json!({"status":"ok"})
                    } else if projection_request {
                        // No projections are configured in this slow-query
                        // fixture. Info must retain its normalized fallback.
                        serde_json::json!({"declared":[]})
                    } else {
                        let request: Value = serde_json::from_slice(&bytes[header_end..]).unwrap();
                        let query = request["query"].as_str().unwrap();
                        if query.starts_with("SELECT ?probe WHERE") {
                            // Health and provenance together hold admission past
                            // the 30s fence. Keep each request below its transport
                            // timeout and search itself within its total deadline.
                            std::thread::sleep(std::time::Duration::from_secs(19));
                            serde_json::json!({"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}}]}})
                        } else if substring_contract && query.trim() == "ASK {}" {
                            serde_json::json!({"boolean":true})
                        } else if query.starts_with("ASK") {
                            serde_json::json!({"boolean":false})
                        } else if query.contains("COUNT") {
                            serde_json::json!({"results":{"bindings":[{"n":{"type":"literal","datatype":"http://www.w3.org/2001/XMLSchema#integer","value":"0"}}]}})
                        } else {
                            serde_json::json!({"results":{"bindings":[]}})
                        }
                    };
                    let body = response.to_string();
                    // This fixture models a prepared empty index; advertise it
                    // only when the caller requires that exact protocol.
                    let index_header = if substring_contract {
                        "X-Quipu-Substring-Index: v6\r\n"
                    } else {
                        ""
                    };
                    let reply = format!("HTTP/1.1 200 OK\r\n{index_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                    let _ = stream.write_all(reply.as_bytes());
                });
            }
        });
        Self {
            url,
            health,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for SlowSearchServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
    }
}

#[test]
fn search_fence_runs_two_titles_and_refuses_the_third_after_bounded_wait() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let sb = Sandbox::new("search-fence");
    let server = SlowSearchServer::new();
    let args = [
        "--quipu",
        server.url.as_str(),
        "--graph",
        "https://example.test/project/fence",
        "search",
        "needle",
    ];
    let spawn = || {
        sb.cmd(&sb.work(), &args)
            .env_remove("SEEDS_QUIPU_TOKEN")
            .spawn()
            .unwrap()
    };
    let mut one = spawn();
    let mut two = spawn();
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.health.load(Ordering::SeqCst) < 2 {
        assert!(
            Instant::now() < deadline,
            "two admitted searches did not reach the mock server"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let started = Instant::now();
    let other = sb.root.join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let third = sb
        .cmd(&other, &args)
        .env_remove("SEEDS_QUIPU_TOKEN")
        .output()
        .unwrap();
    assert!(
        !third.status.success(),
        "third search escaped the host fence"
    );
    assert!(String::from_utf8_lossy(&third.stderr).contains("board search busy"));
    assert!(started.elapsed() >= Duration::from_secs(29));
    assert!(started.elapsed() < Duration::from_secs(38));
    assert_eq!(
        server.health.load(Ordering::SeqCst),
        2,
        "third search touched the backend"
    );
    assert!(one.try_wait().unwrap().is_none() && two.try_wait().unwrap().is_none());
    for child in [one, two] {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let events =
        std::fs::read_to_string(sb.root.join("home/.config/seeds/search-admission.jsonl")).unwrap();
    assert_eq!(
        events
            .lines()
            .filter(|line| line.contains("\"event\":\"refuse\""))
            .count(),
        1
    );
}

#[test]
fn full_search_uses_both_shared_host_slots() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let sb = Sandbox::new("full-shared-budget");
    let server = SlowSearchServer::new();
    let common = [
        "--quipu",
        server.url.as_str(),
        "--graph",
        "https://example.test/project/full-budget",
        "search",
        "needle",
    ];
    let mut full_args = common.to_vec();
    full_args.push("--full");
    let mut full = sb
        .cmd(&sb.work(), &full_args)
        .env_remove("SEEDS_QUIPU_TOKEN")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.health.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let started = Instant::now();
    let title = sb
        .cmd(&sb.work(), &common)
        .env_remove("SEEDS_QUIPU_TOKEN")
        .output()
        .unwrap();
    assert!(
        !title.status.success(),
        "a title search overlapped a two-slot full search"
    );
    assert!(String::from_utf8_lossy(&title.stderr).contains("board search busy"));
    assert!(started.elapsed() >= Duration::from_secs(29));
    assert_eq!(server.health.load(Ordering::SeqCst), 1);
    assert!(full.try_wait().unwrap().is_none());
    let result = full.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn info_omits_comment_counts_explicitly_and_exact_admin_counts_positive_comments() {
    let sb = Sandbox::new("info-null-contract");
    let id = sb.json(&["create", "with comments"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    sb.json(&["comments", "add", &id, "positive comment control"]);
    let routine = sb.json(&["info"]);
    assert_eq!(routine["issue_count"], 1);
    assert!(routine.get("comment_count").is_some_and(Value::is_null));
    assert_eq!(routine["comment_count_status"], "not_computed");
    assert!(sb.ok(&["info"]).contains("not computed (--exact-comments"));
    let exact = sb.json(&["info", "--exact-comments"]);
    assert_eq!(exact["issue_count"], 1);
    assert_eq!(exact["comment_count"], 1);
    assert_eq!(exact["comment_count_status"], "exact");
    let output = sb.run(&["info", "--exact-comments"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("measured cold memory exceeds 400 MB"));
    assert_eq!(
        code(&sb.run(&["info", "--exact-comments", "--whats-new"])),
        2
    );
}

#[test]
fn exact_info_excludes_title_and_full_peers_and_releases_slots_after_failure() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let sb = Sandbox::new("exact-info-budget");
    let server = SlowSearchServer::new();
    let connection = [
        "--quipu",
        server.url.as_str(),
        "--graph",
        "https://example.test/project/admin-budget",
    ];
    let mut admin_args = connection.to_vec();
    admin_args.extend(["info", "--exact-comments"]);
    let mut admin = sb
        .cmd(&sb.work(), &admin_args)
        .env_remove("SEEDS_QUIPU_TOKEN")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.health.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut title_args = connection.to_vec();
    title_args.extend(["search", "needle"]);
    let title = sb
        .cmd(&sb.work(), &title_args)
        .env_remove("SEEDS_QUIPU_TOKEN")
        .spawn()
        .unwrap();
    let mut full_args = title_args.clone();
    full_args.push("--full");
    let full = sb
        .cmd(&sb.work(), &full_args)
        .env_remove("SEEDS_QUIPU_TOKEN")
        .output()
        .unwrap();
    assert!(
        !full.status.success(),
        "full search escaped exact-info admission"
    );
    let result = title.wait_with_output().unwrap();
    assert!(
        !result.status.success(),
        "title search escaped exact-info admission"
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("board search busy"));
    assert_eq!(server.health.load(Ordering::SeqCst), 1);
    assert!(admin.try_wait().unwrap().is_none());
    assert!(admin.wait_with_output().unwrap().status.success());
    // Backend connection failure happens after admission: all files must release.
    assert!(!sb
        .run(&["--quipu", "http://127.0.0.1:1", "info", "--exact-comments"])
        .status
        .success());
    let dir = sb.root.join("home/.config/seeds");
    for file in [
        "search-slot-0.lock",
        "search-slot-1.lock",
        "full-search.lock",
    ] {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join(file))
            .unwrap();
        lock.try_lock().unwrap();
    }
}

#[test]
fn due_policy_configuration_and_reviewed_plan_round_trip() {
    let s = Sandbox::new("due-policy");
    std::fs::create_dir_all(s.work().join(".seeds")).unwrap();
    let config = s.work().join(".seeds/config.toml");
    std::fs::write(&config, "[due_dates]\npriority_days=[1,3,14,30,90]\n").unwrap();
    let first = s.json(&["create", "configured", "--priority", "1"]);
    assert!(first["due_at"].as_str().is_some());
    let blank = s.json(&["create", "empty input", "--priority", "1", "--due", ""]);
    assert!(blank["due_at"].as_str().is_some());
    let old_due = first["due_at"].as_str().unwrap();
    let id = first["id"].as_str().unwrap();
    assert!(!s.run(&["update", id, "--due", "+10d"]).status.success());
    assert_eq!(s.json(&["show", id])[0]["due_at"], old_due);
    s.ok(&[
        "update",
        id,
        "--due",
        "+10d",
        "--transition-comment",
        "New delivery estimate",
    ]);
    std::fs::write(&config, "").unwrap();
    let missing = s.json(&["create", "legacy missing"]);
    s.ok(&["create", "inbox: ignored"]);
    std::fs::write(&config, "[due_dates]\npriority_days=[1,3,14,30,90]\n").unwrap();
    let path = s.root.join("reviewed.json");
    let plan = s.json(&["due-backfill", "--plan-output", path.to_str().unwrap()]);
    assert_eq!(plan["entries"].as_array().unwrap().len(), 1);
    assert_eq!(plan["entries"][0]["id"], missing["id"]);
    let result = s.json(&["due-backfill", "--apply-plan", path.to_str().unwrap()]);
    assert_eq!(result["updated"], 1);
    assert!(s.json(&["due-backfill"])["entries"]
        .as_array()
        .unwrap()
        .is_empty());
    // Existing reviewed packet is never overwritten, and a foreign graph refuses.
    assert!(!s
        .run(&["due-backfill", "--plan-output", path.to_str().unwrap()])
        .status
        .success());
    let mut foreign = plan;
    foreign["graph"] = serde_json::json!("https://example.org/other");
    std::fs::write(&path, serde_json::to_string(&foreign).unwrap()).unwrap();
    assert!(!s
        .run(&["due-backfill", "--apply-plan", path.to_str().unwrap()])
        .status
        .success());
}

#[test]
fn rescope_cli_replaces_lints_and_acknowledges_exact_generation() {
    let sb = Sandbox::new("rescope");
    let seed = sb.json(&[
        "create",
        "scoped work",
        "--description",
        "old spec",
        "--assignee",
        "tester",
    ]);
    let id = seed["id"].as_str().unwrap();
    let path = sb.work().join("spec.md");
    std::fs::write(&path, "New consolidated requirement.").unwrap();
    let file = path.to_str().unwrap();
    let changed = sb.json(&[
        "rescope",
        id,
        "--spec-file",
        file,
        "--quote",
        "change scope",
        "--summary",
        "consolidate",
        "--session",
        "fixture",
    ]);
    assert_eq!(changed["version"], 1);
    assert_eq!(changed["unacked"], true);
    let shown = sb.json(&["show", id]);
    let item = shown.as_array().unwrap().first().unwrap();
    assert_eq!(
        item["description"],
        "SPEC v1\nNew consolidated requirement."
    );
    assert_eq!(
        sb.json(&["spec-events"])["events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(code(&sb.run(&["ack", id, "--version", "2"])), 2);
    assert_eq!(sb.json(&["ack", id, "--version", "1"])["unacked"], false);
    assert!(sb.json(&["ack", id, "--version", "1"])["tx"].is_null());
    std::fs::write(&path, "ADDITION: layered spec").unwrap();
    assert_eq!(
        code(&sb.run(&[
            "rescope",
            id,
            "--spec-file",
            file,
            "--quote",
            "change",
            "--summary",
            "layered",
            "--session",
            "fixture"
        ])),
        2
    );
    let again = sb.json(&["show", id]);
    assert_eq!(
        again.as_array().unwrap()[0]["description"],
        item["description"]
    );
}

#[test]
fn bulk_epic_children_and_multi_id_edits_need_one_call_each() {
    let sb = Sandbox::new("bulk-epic-children");
    let mut markdown = String::from("## Epic\n### Type\nepic\n");
    for index in 1..=9 {
        markdown.push_str(&format!(
            "## Task {index}\n### Parent\n@1\n### Assignee\nowner\n### Labels\nrelease\n"
        ));
    }
    let file = sb.work().join("tasks.md");
    std::fs::write(&file, markdown).unwrap();
    let seeds = sb.json(&["create", "-f", file.to_str().unwrap()]);
    let seeds = seeds.as_array().unwrap();
    assert_eq!(seeds.len(), 10);
    let epic = seeds[0]["id"].as_str().unwrap();
    for child in &seeds[1..] {
        assert_eq!(child["parent"], epic);
        assert_eq!(child["assignee"], "owner");
        assert_eq!(child["labels"], serde_json::json!(["release"]));
    }
    let a = seeds[1]["id"].as_str().unwrap();
    let b = seeds[2]["id"].as_str().unwrap();
    let c = seeds[3]["id"].as_str().unwrap();
    let changes = sb.json(&["dep", "add", a, b, c]);
    assert_eq!(changes.as_array().unwrap().len(), 2);
    assert_eq!(changes[0]["tx"], changes[1]["tx"]);
    sb.ok(&["label", "add", a, b, c, "shared"]);
    for id in [a, b, c] {
        assert!(sb
            .json(&["label", "list", id])
            .as_array()
            .unwrap()
            .iter()
            .any(|label| label == "shared"));
    }
    let help = sb.ok(&["create", "--help"]);
    assert!(help.starts_with("Common:"));
    assert!(help.lines().take(5).any(|line| line.contains("--parent")));
}

#[test]
fn desire_path_usage_traps_name_commands_that_actually_work() {
    let sb = Sandbox::new("desire-usage");
    let body = sb.root.join("body.md");
    std::fs::write(&body, "Body from file.\n").unwrap();
    let path = body.to_str().unwrap();
    for args in [
        vec!["create", "Named title", "--file", path],
        vec!["create", "--title", "Named title", "--file", path],
    ] {
        let refused = sb.run(&args);
        assert_eq!(code(&refused), 2);
        assert!(String::from_utf8_lossy(&refused.stderr)
            .contains("sd create <TITLE> --description-file <FILE>"));
        assert!(!sb.work().join(".seeds/seeds.db").exists());
    }
    let seed = sb.json(&["create", "Named title", "--description-file", path]);
    assert_eq!(seed["description"], "Body from file.\n");
    let id = seed["id"].as_str().unwrap();
    let guessed = sb.run(&["comment", id, "-m", "Message control"]);
    assert_eq!(code(&guessed), 2);
    assert!(
        String::from_utf8_lossy(&guessed.stderr).contains("sd comments add <ID> --message <TEXT>")
    );
    assert!(sb
        .json(&["comments", "list", id])
        .as_array()
        .unwrap()
        .is_empty());
    sb.ok(&["comments", "add", id, "-m", "Message control"]);
    sb.ok(&["update", id, "-a", "owner"]);
    assert_eq!(sb.json(&["show", id])[0]["assignee"], "owner");
    std::fs::write(&body, "  \n").unwrap();
    for args in [
        vec!["comments", "add", id],
        vec!["comments", "add", id, "-m", ""],
        vec!["comments", "add", id, "--file", path],
    ] {
        let refused = sb.run(&args);
        assert_eq!(code(&refused), 2);
        assert!(String::from_utf8_lossy(&refused.stderr)
            .contains("sd comments add <ID> --message <TEXT>"));
    }
    let comments = sb.json(&["comments", "list", id]);
    assert_eq!(comments.as_array().unwrap().len(), 1);
    assert_eq!(comments[0]["text"], "Message control");
}

#[test]
fn decimal_rank_cli_roundtrip_and_single_item_move() {
    let s = Sandbox::new("decimal-rank");
    s.ok(&["init", "--prefix", "rk"]);
    let ids: Vec<String> = ["left", "right", "move"]
        .iter()
        .map(|title| {
            s.json(&["create", title, "--priority", "1"])["id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let (left_id, right_id, moved_id) = (&ids[0], &ids[1], &ids[2]);
    s.ok(&["update", left_id, "--rank", "-2"]);
    s.ok(&["update", right_id, "--rank", "0"]);
    let left = s.json(&["show", left_id]);
    let right = s.json(&["show", right_id]);
    s.ok(&["update", moved_id, "--after", left_id]);
    let ready = s.json(&["ready", "--sort", "priority,rank"]);
    let rows = ready.as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [left_id.as_str(), moved_id.as_str(), right_id.as_str()]
    );
    assert_eq!(rows[1]["rank"], "-1");
    assert_eq!(s.json(&["show", left_id]), left);
    assert_eq!(s.json(&["show", right_id]), right);
    assert_eq!(
        s.run(&["update", moved_id, "--rank", "1", "--before", left_id])
            .status
            .code(),
        Some(2)
    );
    let listed = s.json(&["list", "--sort", "priority,rank", "--format", "json"]);
    let listed = listed
        .as_array()
        .or_else(|| listed["issues"].as_array())
        .unwrap();
    assert_eq!(listed[0]["rank"], "-2");
    let revision = rows[1]["revision"].as_u64().unwrap();
    assert_eq!(
        s.run(&[
            "update",
            moved_id,
            "--rank",
            "7",
            "--if-revision",
            &(revision - 1).to_string()
        ])
        .status
        .code(),
        Some(4)
    );
    assert_eq!(s.json(&["show", moved_id])[0]["rank"], "-1");
}

#[test]
fn ask_deferral_refuses_all_cli_spellings_and_keeps_the_current_revision() {
    let s = Sandbox::new("ask-no-defer");
    let mut controls: Vec<String> = Vec::new();
    for label in [
        "needs-stiwi",
        "blocked:human",
        "desk",
        "decision-needed",
        "decision-stiwi",
        "title",
    ] {
        let mut args = vec![
            "create",
            if label == "title" {
                "ASK Stiwi: choose"
            } else {
                "Technical control"
            },
        ];
        if label != "title" {
            args.extend(["--labels", label]);
        }
        if label != "title" && !controls.is_empty() {
            for id in &controls {
                args.extend(["--new-despite", id]);
            }
            args.extend(["--because", "separate policy-label control"]);
        }
        let item = s.json(&args);
        if label != "title" {
            controls.push(item["id"].as_str().unwrap().to_string());
        }
        let id = item["id"].as_str().unwrap();
        let before = s.json(&["show", id]);
        for args in [
            vec!["defer", id, "--until", "2027-01-01"],
            vec!["update", id, "--status", "deferred"],
            vec!["update", id, "--defer", "2027-01-01"],
        ] {
            let result = s.run(&args);
            assert_eq!(code(&result), 5);
            assert!(String::from_utf8_lossy(&result.stderr).contains("Brief's Later"));
            assert_eq!(s.json(&["show", id]), before);
        }
    }
    let normal = s.json(&[
        "create",
        "Unrelated engineering task",
        "--labels",
        "security",
    ]);
    let id = normal["id"].as_str().unwrap();
    s.ok(&["defer", id, "--until", "2027-01-01"]);
    assert_eq!(s.json(&["show", id])[0]["status"], "deferred");
}

#[test]
fn strict_identity_refuses_unkeyed_local_write_before_opening_a_store() {
    for (name, setting) in [
        ("strict-key-identity", "require_identity = true"),
        ("enforce-key-identity", "actor_principal_mode = \"enforce\""),
    ] {
        let s = Sandbox::new(name);
        std::fs::create_dir_all(s.root.join("home/.config/seeds")).unwrap();
        std::fs::write(
            s.root.join("home/.config/seeds/config.toml"),
            format!("[quipu]\n{setting}\n"),
        )
        .unwrap();
        let output = s.run(&["create", "Synthetic unsigned write"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("enrolled remote session key"));
        assert!(!s.work().join(".seeds/seeds.db").exists());
    }
}

#[test]
fn concurrent_keyed_message_sends_have_one_original_receipt() {
    let sb = Sandbox::new("message-keyed-race");
    sb.ok(&["create", "warm store", "--silent"]);
    let children: Vec<_> = (0..4)
        .map(|_| {
            sb.cmd(
                &sb.work(),
                &[
                    "msg",
                    "send",
                    "--to",
                    "reader",
                    "--key",
                    "one-native-message",
                    "-m",
                    "same message",
                    "--json",
                ],
            )
            .spawn()
            .unwrap()
        })
        .collect();
    let mut wrote = 0;
    let mut receipts = std::collections::BTreeSet::new();
    for c in children {
        let out = c.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        wrote += usize::from(v["written"] == true);
        receipts.insert((
            v["id"].to_string(),
            v["sent_at"].to_string(),
            v["window"].to_string(),
        ));
    }
    assert_eq!(wrote, 1);
    assert_eq!(receipts.len(), 1);
    assert_eq!(
        sb.json(&["msg", "list", "--to", "reader"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn expected_revision_reports_bounded_conflict_and_requires_explicit_rebase() {
    let s = Sandbox::new("revision-conflict-diff");
    let created = s.json(&["create", "concurrent notes"]);
    let id = created["id"].as_str().unwrap();
    let first = s.json(&["show", id]);
    let second = s.json(&["show", id]);
    assert_eq!(first[0]["revision"], second[0]["revision"]);
    let revision = first[0]["revision"].to_string();
    let long = "🦀".repeat(300);
    s.ok(&["update", id, "--notes", &long, "--if-revision", &revision]);
    let failed = s.run(&[
        "update",
        id,
        "--notes",
        "second",
        "--force",
        "--if-revision",
        &revision,
        "--json",
    ]);
    assert_eq!(code(&failed), 4);
    let error: Value = serde_json::from_slice(&failed.stdout).unwrap();
    let details = &error["error"]["details"];
    assert_eq!(details["schema"], "seed-update-conflict/v1");
    assert_eq!(details["item_id"], id);
    assert_eq!(details["expected_revision"], first[0]["revision"]);
    assert_eq!(details["current_revision"], 2);
    assert_eq!(details["field_differences"][0]["field"], "notes");
    assert_eq!(
        details["field_differences"][0]["current"]["text"],
        "🦀".repeat(256)
    );
    assert_eq!(
        details["field_differences"][0]["current"]["truncated"],
        true
    );
    let now = s.json(&["show", id]);
    assert_eq!(now[0]["notes"], long);
    assert_eq!(now[0]["revision"], 2);
    s.ok(&[
        "update",
        id,
        "--notes",
        "explicitly merged",
        "--force",
        "--if-revision",
        "2",
    ]);
    assert_eq!(s.json(&["show", id])[0]["notes"], "explicitly merged");
}

#[test]
fn expected_revision_is_item_wide_even_for_nonoverlapping_fields() {
    let s = Sandbox::new("revision-independent-fields");
    let created = s.json(&["create", "two fields"]);
    let id = created["id"].as_str().unwrap();
    s.ok(&["update", id, "--notes", "first", "--if-revision", "1"]);
    let failed = s.run(&[
        "update",
        id,
        "--priority",
        "1",
        "--if-revision",
        "1",
        "--json",
    ]);
    assert_eq!(code(&failed), 4);
    let unchanged = s.json(&["show", id]);
    assert_eq!(unchanged[0]["notes"], "first");
    assert_eq!(unchanged[0]["priority"], 2);
    s.ok(&["update", id, "--priority", "1", "--if-revision", "2"]);
    let merged = s.json(&["show", id]);
    assert_eq!(merged[0]["notes"], "first");
    assert_eq!(merged[0]["priority"], 1);
}

#[test]
fn show_folds_old_comments_but_explicit_history_and_snapshot_remain_complete() {
    let s = Sandbox::new("comment-fold");
    s.ok(&["init"]);
    let created = s.json(&["create", "Current task", "--description", "Current scope"]);
    let id = created["id"].as_str().unwrap();
    let mut fifth_tx = 0;
    for n in 1..=7 {
        let written = s.json(&["comments", "add", id, &format!("evidence-{n}")]);
        if n == 5 {
            fifth_tx = written["tx"].as_u64().unwrap();
        }
    }
    let recent = s.json(&["show", id]);
    assert_eq!(recent[0]["comments_total"], 7);
    assert_eq!(recent[0]["comments_folded"], 2);
    assert_eq!(
        recent[0]["comments_omitted"],
        serde_json::json!({"count": 2, "chars": 20})
    );
    assert_eq!(recent[0]["comments"].as_array().unwrap().len(), 5);
    assert_eq!(recent[0]["comments"][0]["id"], 3);
    assert_eq!(recent[0]["comments"][4]["text"], "evidence-7");
    let text = s.ok(&["show", id]);
    assert!(text.contains("CURRENT STATE:"));
    assert!(!text.contains("evidence-1"));
    assert!(text.contains("2 earlier comments (20 chars) omitted; use --all-comments"));
    let all = s.json(&["show", id, "--all-comments"]);
    assert_eq!(all[0]["comments_folded"], 0);
    assert!(all[0].get("comments_omitted").is_none());
    assert_eq!(all[0]["comments"].as_array().unwrap().len(), 7);
    assert_eq!(s.json(&["comments", "list", id]), all[0]["comments"]);
    let two = s.json(&["show", id, "--comments-limit", "2"]);
    assert_eq!(two[0]["comments_folded"], 5);
    assert_eq!(two[0]["comments"][0]["id"], 6);
    let none = s.json(&["show", id, "--comments-limit", "0"]);
    assert_eq!(none[0]["comments_folded"], 7);
    assert!(none[0]["comments"].as_array().unwrap().is_empty());
    let pinned = s.json(&["show", id, "--at", &fifth_tx.to_string()]);
    assert_eq!(pinned[0]["comments_total"], 5);
    assert_eq!(pinned[0]["comments"][4]["text"], "evidence-5");
    assert_eq!(
        s.run(&["show", id, "--all-comments", "--comments-limit", "2"])
            .status
            .code(),
        Some(2)
    );
    let empty_id = s.json(&["create", "Empty"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let both = s.json(&["show", id, &empty_id]);
    assert_eq!(both[1]["comments_total"], 0);
    assert_eq!(both[1]["comments_folded"], 0);
    assert!(both[1]["comments"].as_array().unwrap().is_empty());
}

#[test]
fn all_window_cli_lists_counts_shows_and_marks_an_old_live_message() {
    use seeds::backend::{Backend, Claims, Ctx};
    use seeds::message::{message_id, window_graph, Message};
    use seeds::quipu_backend::QuipuBackend;
    let sb = Sandbox::new("all-live-message-windows");
    let db = sb.work().join("mail.db");
    let path = db.to_str().unwrap();
    let graph = "https://example.invalid/messages-test";
    let at = "2000-01-03T10:00:00Z";
    let message = Message {
        id: message_id(Some("old-live-mail"), "reader", at, "old unread"),
        recipient: "reader".into(),
        sender: Some("sender".into()),
        sent_at: at.into(),
        text: "old unread".into(),
        kind: "note".into(),
        delivery_key: Some("old-live-mail".into()),
        about: vec![],
        read_at: None,
    };
    let mut b = QuipuBackend::writable(quipu::Store::open(path).unwrap(), graph).unwrap();
    let ctx = Ctx {
        now: at.into(),
        actor: "sender".into(),
        prefix: "test".into(),
        claims: Claims::default(),
    };
    b.message_send(&ctx, &window_graph(graph, at).unwrap(), &message, "test")
        .unwrap();
    drop(b);
    let invoke = |args: &[&str]| {
        let mut argv = vec!["--store", path, "--graph", graph];
        argv.extend_from_slice(args);
        sb.json(&argv)
    };
    assert!(invoke(&["msg", "list", "--to", "reader"])
        .as_array()
        .unwrap()
        .is_empty());
    // aegis-9qx: a message older than the TTL (default 7 days) is expired.
    // --all-windows alone no longer shows or counts it; nothing was deleted.
    assert!(
        invoke(&["msg", "list", "--to", "reader", "--all-windows", "--unread"])
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        invoke(&[
            "msg",
            "count",
            "--to",
            "reader",
            "--all-windows",
            "--unread"
        ])["count"],
        0
    );
    let listed = invoke(&[
        "msg",
        "list",
        "--to",
        "reader",
        "--all-windows",
        "--unread",
        "--include-expired",
    ]);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], message.id);
    assert_eq!(listed[0]["expires_at"], "2000-01-10T10:00:00Z");
    assert_eq!(
        invoke(&[
            "msg",
            "count",
            "--to",
            "reader",
            "--all-windows",
            "--unread",
            "--include-expired"
        ])["count"],
        1
    );
    // --ttl 0 means never expire.
    assert_eq!(
        invoke(&[
            "msg",
            "count",
            "--to",
            "reader",
            "--all-windows",
            "--unread",
            "--ttl",
            "0"
        ])["count"],
        1
    );
    assert_eq!(
        invoke(&["msg", "show", &message.id, "--all-windows"])["text"],
        "old unread"
    );
    assert_eq!(
        invoke(&["msg", "read", &message.id, "--all-windows"])[0]["marked"],
        true
    );
    assert_eq!(
        invoke(&[
            "msg",
            "count",
            "--to",
            "reader",
            "--all-windows",
            "--unread",
            "--include-expired"
        ])["count"],
        0
    );
    let conflict = sb.run(&["msg", "list", "--all-windows", "--weeks", "2"]);
    assert_eq!(code(&conflict), 2);
}

#[test]
fn retained_history_invalid_selection_refuses_before_http_or_store_creation() {
    let s = Sandbox::new("retained-history-refusal");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for extra in [
        vec!["history", "one", "--retained-facts", "--json"],
        vec![
            "history",
            "one",
            "--retained-facts",
            "--source-store-id",
            "trusted",
        ],
        vec![
            "--at",
            "1",
            "history",
            "one",
            "--retained-facts",
            "--source-store-id",
            "trusted",
            "--json",
        ],
        vec!["history", "one", "--comment", "1", "--json"],
        vec![
            "history",
            "one",
            "--retained-facts",
            "--comment",
            "0",
            "--source-store-id",
            "trusted",
            "--json",
        ],
    ] {
        let mut args = vec![
            "--quipu",
            &url,
            "--graph",
            "https://example.org/project/board",
        ];
        args.extend(extra);
        assert!(
            !s.run(&args).status.success(),
            "invalid selection accepted: {args:?}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    assert!(!s
        .run(&[
            "history",
            "one",
            "--retained-facts",
            "--source-store-id",
            "trusted",
            "--json"
        ])
        .status
        .success());
    for graph in [None, Some("urn:quipu:graph:root")] {
        let mut args = vec![
            "--quipu",
            &url,
            "history",
            "one",
            "--retained-facts",
            "--source-store-id",
            "trusted",
            "--json",
        ];
        if let Some(graph) = graph {
            args.extend(["--graph", graph]);
        }
        assert!(!s.run(&args).status.success());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    assert!(!s.work().join(".seeds").exists());
}

#[test]
fn retained_history_cli_preserves_wire_and_known_comment_selection() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::time::{Duration, Instant};
    for (comment, empty) in [(false, false), (true, false), (false, true)] {
        let s = Sandbox::new(if comment {
            "retained-comment"
        } else {
            "retained-parent"
        });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let subject = if comment {
            "https://seeds.local/item/one/comment/1"
        } else {
            "https://seeds.local/item/one"
        };
        let mut fixture: Value =
            serde_json::from_str(include_str!("fixtures/retained-main-history.json")).unwrap();
        fixture["iri"] = subject.into();
        if empty {
            fixture["count"] = 0.into();
            fixture["history"] = serde_json::json!([]);
        }
        let wire = serde_json::to_string_pretty(&fixture).unwrap();
        let expected_wire = wire.clone();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut paths = Vec::new();
            while paths.len() < 3 {
                let (mut stream, _) = test_tcp::accept_until(&listener, deadline, || false)
                    .unwrap()
                    .unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let reply = match path.as_str() {
                    "/health" => r#"{"status":"ok"}"#.to_owned(),
                    "/version" => {
                        r#"{"read_contracts":["quipu-entity-history/main-v1"]}"#.to_owned()
                    }
                    "/entity_history" => {
                        let request: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(request["iri"], subject);
                        assert_eq!(request["graph"], "https://example.org/project/board");
                        assert_eq!(
                            request["source_store_id"],
                            "urn:uuid:e13a398a-54d1-454d-82ec-a7fa7cb14ef8"
                        );
                        assert_eq!(request["max_entries"], 10_000);
                        wire.clone()
                    }
                    _ => panic!("unexpected endpoint or fallback: {path}"),
                };
                paths.push(path);
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            }
            paths
        });
        let mut args = vec![
            "--quipu",
            &url,
            "--graph",
            "https://example.org/project/board",
            "history",
            "one",
            "--retained-facts",
            "--source-store-id",
            "urn:uuid:e13a398a-54d1-454d-82ec-a7fa7cb14ef8",
            "--json",
        ];
        if comment {
            args.extend(["--comment", "1"]);
        }
        let output = s.run(&args);
        if empty {
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("no retained facts"));
            assert_eq!(
                server.join().unwrap(),
                ["/health", "/version", "/entity_history"]
            );
            continue;
        }
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["mode"], "retained-main-facts");
        assert_eq!(value["source_response_utf8"], expected_wire);
        assert_eq!(
            value["source_response"]["source_receipt"]["continuous_history"],
            false
        );
        assert!(value.get("versions").is_none());
        assert_eq!(
            server.join().unwrap(),
            ["/health", "/version", "/entity_history"]
        );
        assert!(!s.work().join(".seeds").exists());
    }
}

#[test]
fn hidden_kind_footer_matches_other_filters_and_stays_out_of_machine_output() {
    let sb = Sandbox::new("hidden-kind-footer");
    sb.ok(&["init", "--prefix", "hf"]);
    for verb in ["list", "ready"] {
        assert!(!sb.ok(&[verb]).contains("asks/ops hidden"));
    }
    sb.ok(&[
        "create",
        "Decision",
        "-t",
        "ask",
        "--default",
        "Continue",
        "--expires-at",
        "2027-01-01T00:00:00Z",
        "--labels",
        "selected",
    ]);
    sb.ok(&["create", "Operation", "-t", "ops", "--labels", "selected"]);
    sb.ok(&[
        "create",
        "Other decision",
        "-t",
        "ask",
        "--default",
        "Continue",
        "--expires-at",
        "2027-01-01T00:00:00Z",
        "--labels",
        "other",
    ]);
    sb.ok(&["create", "Visible work", "--labels", "selected"]);
    for verb in ["list", "ready"] {
        let plain = sb.ok(&[verb, "--label", "selected"]);
        assert!(
            plain.ends_with("2 asks/ops hidden (-t ask to show)\n"),
            "{plain}"
        );
        assert!(!sb
            .ok(&[verb, "--label", "absent"])
            .contains("asks/ops hidden"));
        assert!(!sb.ok(&[verb, "-t", "ask"]).contains("asks/ops hidden"));
        assert!(!sb.ok(&[verb, "--json"]).contains("asks/ops hidden"));
    }
    assert!(!sb
        .ok(&["list", "--format", "csv"])
        .contains("asks/ops hidden"));
    assert!(sb
        .ok(&["list", "--limit", "1"])
        .contains("3 asks/ops hidden"));
}

#[test]
fn comment_fence_warns_at_existing_count_and_can_be_silenced() {
    let s = Sandbox::new("comment-fence-count");
    s.ok(&["init"]);
    let created = s.json(&["create", "Small seed"]);
    let id = created["id"].as_str().unwrap();
    for _ in 0..19 {
        s.ok(&["comments", "add", id, "a"]);
    }
    let at_19 = s.run(&["comments", "add", id, "twentieth", "--json"]);
    assert!(at_19.status.success());
    assert!(at_19.stderr.is_empty());
    let at_20 = s.run(&["comments", "add", id, "twenty-first", "--json"]);
    assert!(at_20.status.success());
    let warning = String::from_utf8(at_20.stderr).unwrap();
    assert!(warning.contains("20 comments (28 chars)"), "{warning}");
    assert!(
        warning.contains(&format!("sd create --parent {id}")),
        "{warning}"
    );
    assert!(warning.contains("sd dep add"));
    let added: Value = serde_json::from_slice(&at_20.stdout).unwrap();
    assert_eq!(added["text"], "twenty-first");
    let quiet = s.run(&["comments", "add", id, "after split", "--quiet-fence"]);
    assert!(quiet.status.success());
    assert!(quiet.stderr.is_empty());
    assert_eq!(
        s.json(&["comments", "list", id]).as_array().unwrap().len(),
        22
    );
}

#[test]
fn comment_fence_counts_unicode_characters_and_honors_config() {
    let s = Sandbox::new("comment-fence-chars");
    s.ok(&["init"]);
    let created = s.json(&["create", "Character threshold"]);
    let id = created["id"].as_str().unwrap();
    // 39,998 UTF-8 bytes, but just under the 20,000-character default.
    s.ok(&["comments", "add", id, &"é".repeat(19_999)]);
    let under = s.run(&["comments", "add", id, "x"]);
    assert!(under.status.success());
    assert!(under.stderr.is_empty());
    let at = s.run(&["comments", "add", id, "y"]);
    assert!(at.status.success());
    assert!(String::from_utf8_lossy(&at.stderr).contains("2 comments (20000 chars)"));
    std::fs::write(
        s.work().join(".seeds/config.toml"),
        "[comments]\nwarn_count = 50\nwarn_chars = 30000\n",
    )
    .unwrap();
    let raised = s.run(&["comments", "add", id, "z"]);
    assert!(raised.status.success());
    assert!(raised.stderr.is_empty());
    std::fs::write(
        s.work().join(".seeds/config.toml"),
        "[comments]\nwarn_count = 4\nwarn_chars = 30000\n",
    )
    .unwrap();
    let lowered = s.run(&["comments", "add", id, "again"]);
    assert!(lowered.status.success());
    assert!(String::from_utf8_lossy(&lowered.stderr).contains("4 comments (20002 chars)"));
}

#[test]
fn search_terms_any_order_phrases_and_any() {
    let sb = Sandbox::new("search-terms");
    sb.ok(&["init", "--prefix", "terms"]);
    let seed = sb.json(&[
        "create",
        "Ephemeral agent name pool: Jurassic dinosaur names lists",
        "--description",
        "shared roster",
    ]);
    let id = seed["id"].as_str().unwrap();
    for query in [
        "ephemeral name jurassic",
        "name pool dinosaur",
        "lists name agent",
        "JURASSIC EPHEMERAL",
        "roster dinosaur",
        "\"dinosaur names\"",
        "\"dinosaur names\" ephemeral",
    ] {
        assert_eq!(ids(&sb.json(&["search", query])), vec![id], "{query}");
    }
    assert_eq!(sb.json(&["search", "\"names dinosaur\""])["total"], 0);
    assert_eq!(sb.json(&["search", "jurassic missing"])["total"], 0);
    assert_eq!(
        ids(&sb.json(&["search", "jurassic missing", "--any"])),
        vec![id]
    );
    let store = sb.json(&["create", "retired beads store"]);
    assert_eq!(
        ids(&sb.json(&["search", "beads retired"])),
        vec![store["id"].as_str().unwrap()]
    );
    assert_eq!(sb.json(&["search", "beads missing"])["total"], 0);
    assert_eq!(sb.json(&["search", "\"beads retired\""])["total"], 0);
    let zero = sb.ok(&["search", "absent missing"]);
    assert!(
        zero.contains("terms tried: [\"absent\", \"missing\"]"),
        "{zero}"
    );
    assert!(zero.contains("searched: title+description"), "{zero}");
    let zero = sb.ok(&["search", "absent missing", "--full"]);
    assert!(zero.contains("terms tried:"), "{zero}");
    assert!(
        zero.contains("IDs, titles, descriptions and comments"),
        "{zero}"
    );
    assert!(!sb.run(&["search", "\"unfinished"]).status.success());
    assert!(!sb.run(&["search", "\"\""]).status.success());
}

#[test]
fn a_repo_label_is_checked_and_a_work_seed_without_one_is_advised() {
    let sb = Sandbox::new("repo-label");
    let err = |o: &Output| String::from_utf8_lossy(&o.stderr).into_owned();

    // A task with no repo label is written, with one advisory line.
    let o = sb.run(&["create", "Fix the parser", "-t", "task", "--silent"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let advice = err(&o);
    assert_eq!(advice.matches("names no repository").count(), 1, "{advice}");
    assert!(
        advice.contains(&format!("sd label add {id} repo:<owner>/<name>")),
        "{advice}"
    );

    // --json is unchanged: the advisory goes to stderr only.
    let o = sb.run(&["create", "Add a flag", "-t", "feature", "--json"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    serde_json::from_slice::<Value>(&o.stdout).expect("stdout stays JSON");
    assert!(err(&o).contains("names no repository"), "{}", err(&o));

    // A well-formed repo label, or a type that is not work, gets no advisory.
    let o = sb.run(&[
        "create",
        "Fix the lexer",
        "-t",
        "bug",
        "-l",
        "repo:scbrown/seeds",
        "--silent",
    ]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(!err(&o).contains("names no repository"), "{}", err(&o));
    let o = sb.run(&["create", "Plan the quarter", "-t", "epic", "--silent"]);
    assert!(!err(&o).contains("names no repository"), "{}", err(&o));

    // A malformed repo label is refused on create, add and rename; nothing is written.
    let before = ids(&sb.json(&["list"])).len();
    let o = sb.run(&["create", "Bad repo", "-l", "repo:seeds"]);
    assert_eq!(code(&o), 5, "{}", err(&o));
    assert!(err(&o).contains("repo:<owner>/<name>"), "{}", err(&o));
    assert_eq!(ids(&sb.json(&["list"])).len(), before);
    let o = sb.run(&["label", "add", &id, "repo:scbrown/seeds/extra"]);
    assert_eq!(code(&o), 5, "{}", err(&o));
    assert!(err(&o).contains("repo:<owner>/<name>"), "{}", err(&o));
    sb.ok(&["label", "add", &id, "infra"]);
    let o = sb.run(&["label", "rename", "infra", "repo:infra"]);
    assert_eq!(code(&o), 5, "{}", err(&o));
    sb.ok(&["label", "add", &id, "repo:scbrown/seeds"]);
}

#[test]
fn simple_show_uses_one_query_and_reports_replica_lag() {
    use std::io::{BufRead, BufReader, Read, Write};
    let sb = Sandbox::new("simple-show");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (stream, _) = test_tcp::accept_until(
            &listener,
            std::time::Instant::now() + std::time::Duration::from_secs(10),
            || false,
        )
        .unwrap()
        .unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        assert!(headers.starts_with("POST /query "), "{headers}");
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")?
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .unwrap();
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let query = serde_json::from_slice::<Value>(&bytes).unwrap();
        let query = query["query"].as_str().unwrap();
        assert!(query.contains("main_legacy") && query.contains("eph_legacy"));
        assert!(query.contains("https://seeds.local/item/test-1"));
        let fact = |p: &str, kind: &str, value: &str| {
            serde_json::json!({
                "g":{"type":"literal","value":"0"},
                "s":{"type":"uri","value":"https://seeds.local/item/test-1"},
                "p":{"type":"uri","value":p},
                "o":{"type":kind,"value":value}
            })
        };
        let body = serde_json::json!({"results":{"bindings":[
            {"probe":{"type":"literal","value":"complete"}},
            fact(seeds::vocab::RDF_TYPE, "uri", "https://schema.org/Action"),
            fact("https://schema.org/identifier", "literal", "test-1"),
            fact("https://schema.org/name", "literal", "fixture")
        ]}})
        .to_string();
        write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nX-Quipu-Replica-Lag-Tx: 7\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });
    let out = sb.run(&[
        "--quipu",
        &url,
        "--graph",
        "urn:test:board",
        "show",
        "test-1",
        "--json",
    ]);
    worker.join().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()[0]["title"],
        "fixture"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr).unwrap()["replica"]["lag_tx"],
        7
    );
}

#[test]
fn closed_children_guard_is_opt_in_and_refuses_unsupported_storage() {
    let s = Sandbox::new("closed-children");
    let parent = s.json(&["create", "parent"]);
    let id = parent["id"].as_str().unwrap();
    let child = s.json(&["create", "child", "--parent", id]);
    let before = s.json(&["show", id]);
    assert_eq!(before[0]["revision"], 1);
    for evidence in ["null", "{}", "[", "[\"\"]", "[\"a\",\"a\"]", "[]"] {
        let result = s.run(&[
            "update",
            id,
            "--status",
            "closed",
            "--if-revision",
            "1",
            "--if-closed-children",
            evidence,
            "--transition-comment",
            "done",
        ]);
        assert!(!result.status.success());
        if evidence == "[]" {
            assert!(String::from_utf8_lossy(&result.stderr).contains("cannot atomically guard"));
        }
    }
    assert!(!s
        .run(&[
            "update",
            id,
            "--status",
            "closed",
            "--if-closed-children",
            "[]"
        ])
        .status
        .success());
    assert_eq!(s.json(&["show", id]), before);
    s.ok(&["update", id, "--status", "closed", "--if-revision", "1"]);
    assert_eq!(s.json(&["show", id])[0]["status"], "closed");
    assert_eq!(
        s.json(&["show", child["id"].as_str().unwrap()])[0]["status"],
        "open"
    );
}

#[test]
fn review_status_transitions_and_ready_visibility() {
    let sb = Sandbox::new("review-status");
    let created = sb.ok(&["create", "review example", "--silent"]);
    let id = created.trim();
    let update = |state: &str| sb.ok(&["update", id, "--status", state]);
    let transition = |state: &str, evidence: &str| {
        let revision = sb.json(&["show", id])[0]["revision"].to_string();
        sb.ok(&[
            "update",
            id,
            "--if-revision",
            &revision,
            "--status",
            state,
            "--transition-comment",
            evidence,
        ]);
        let comments = sb.json(&["comments", "list", id]);
        assert!(comments
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["text"] == evidence));
    };
    let refuse = |state: &str| {
        let before = sb.json(&["show", id]);
        assert!(!sb.run(&["update", id, "--status", state]).status.success());
        assert_eq!(sb.json(&["show", id]), before);
    };
    assert_eq!(ids(&sb.json(&["ready"])), [id]);
    refuse("awaiting_acceptance");
    update("in_review");
    assert!(ids(&sb.json(&["ready"])).is_empty());
    transition("open", "Pull request closed unmerged");
    assert_eq!(ids(&sb.json(&["ready"])), [id]);
    update("in_progress");
    refuse("awaiting_acceptance");
    for (state, glyph) in [("in_review", "◉"), ("awaiting_acceptance", "◷")] {
        update(state);
        assert!(ids(&sb.json(&["ready"])).is_empty());
        assert_eq!(sb.json(&["show", id])[0]["status"], state);
        assert_eq!(ids(&sb.json(&["list", "--status", state])), [id]);
        assert!(sb.ok(&["list"]).contains(glyph));
        assert!(!sb.run(&["update", id, "--claim"]).status.success());
        for invalid in ["in_progress", "blocked", "deferred", "hooked"] {
            refuse(invalid);
        }
    }
    refuse("in_review");
    update("open");
    assert_eq!(ids(&sb.json(&["ready"])), [id]);
    update("in_review");
    transition(
        "closed",
        "Merged at 0123456789abcdef0123456789abcdef01234567",
    );
    assert!(ids(&sb.json(&["ready"])).is_empty());
    refuse("in_review");
    refuse("awaiting_acceptance");
    update("open");
    update("in_review");
    update("awaiting_acceptance");
    sb.ok(&["close", id, "--reason", "proof verified"]);
    assert_eq!(sb.json(&["show", id])[0]["status"], "closed");
}

/// Run with SEEDS_TEST_SD_039 pointing to the tagged 0.39.0 executable.
#[test]
#[ignore = "requires the sd 0.39.0 binary"]
fn review_status_legacy_reader() {
    let sb = Sandbox::new("legacy-review");
    let old = std::env::var_os("SEEDS_TEST_SD_039").unwrap();
    let reader = |args: &[&str]| {
        let output = sb
            .cmd_with_binary(Path::new(&old), &sb.work(), args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(reader(&["--version"]).contains("0.39.0"));
    let open = sb.ok(&["create", "unclaimed work", "--silent"]);
    for (title, state) in [
        ("pending review", "in_review"),
        ("verification", "awaiting_acceptance"),
    ] {
        let created = sb.ok(&["create", title, "--silent"]);
        let id = created.trim();
        sb.ok(&["update", id, "--status", "in_review"]);
        if state == "awaiting_acceptance" {
            sb.ok(&["update", id, "--status", state]);
        }
        let shown: Value = serde_json::from_str(&reader(&["show", id, "--json"])).unwrap();
        assert_eq!(shown[0]["status"], state);
    }
    let listed: Value = serde_json::from_str(&reader(&["list", "--json"])).unwrap();
    assert_eq!(ids(&listed).len(), 3);
    let ready: Value = serde_json::from_str(&reader(&["ready", "--json"])).unwrap();
    assert_eq!(ids(&ready), [open.trim()]);
}

#[test]
fn haul_commands_share_plan_and_preserve_order() {
    let sb = Sandbox::new("haul");
    let make = |title: &str, p: &str| {
        sb.json(&["create", title, "-l", "repo:example/project", "-p", p])["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(!sb.run(&["create", "empty", "-t", "haul"]).status.success());
    let a = make("first", "1");
    assert!(!sb.run(&["update", &a, "-t", "haul"]).status.success());
    let b = make("second", "2");
    let c = make("third", "3");
    std::fs::write(
        sb.work().join(".seeds/config.toml"),
        "[haul]\nestimate_k = 17\n",
    )
    .unwrap();
    let group = sb.json(&["haul", "create", "Title", &a, &b, "--estimate-k", "42"]);
    let id = group["id"].as_str().unwrap();
    assert_eq!(group["members"][1]["estimate_k"], 17);
    assert_eq!(group["members"][1]["rider"], true);
    assert_eq!(group, sb.json(&["haul", "show", id]));
    let added = sb.json(&["haul", "add", id, &c]);
    assert_eq!(added["members"][2]["id"], c);
    let removed = sb.json(&["haul", "remove", id, &b]);
    assert_eq!(removed["members"][1]["id"], c);
    assert_eq!(removed["members"][1]["position"], 2);
    assert_eq!(removed, sb.json(&["haul", "show", id]));
    assert!(sb.ok(&["haul", "show", id]).contains("(default)"));
    sb.ok(&["close", &b]); // Keep the removed task out of the ready list.
    let running = sb.json(&["haul", "start", id, "--job", "runner"]);
    assert_eq!(running["state"], "running");
    assert_eq!(running["job"], "runner");
    assert!(running["started_at"].is_string());
    sb.ok(&["close", &a]);
    let file = sb.work().join("actuals.json");
    let actuals = serde_json::json!({"members":[{"id":a,"outcome":"done","context_before":0,"context_after":42000},{"id":c,"outcome":"not-started"}],"wall_seconds":90,"pr_urls":["https://example.org/project/changes/2"]});
    let finish = [
        "haul",
        "finish",
        id,
        "--job",
        "runner",
        "--state",
        "handed-off",
        "--reason",
        "yield",
        "--actuals-file",
        file.to_str().unwrap(),
    ];
    for bad in ["{".to_owned(), " ".repeat(65537), "{}".to_owned()] {
        std::fs::write(&file, bad).unwrap();
        assert!(!sb.run(&finish).status.success());
        assert_eq!(running, sb.json(&["haul", "show", id]));
    }
    std::fs::write(&file, actuals.to_string()).unwrap();
    let ended = sb.json(&finish);
    assert_eq!(ended["state"], "handed-off");
    assert_eq!(ended["reason"], "yield");
    assert_eq!(ended["actuals"], actuals);
    assert_eq!(ended, sb.json(&finish));

    let remainder = sb.json(&["ready", "--hauls"]);
    assert_eq!(remainder.as_array().unwrap().len(), 1);
    assert_eq!(remainder[0]["id"], c);
    assert_eq!(remainder[0]["status"], "open");
    assert_eq!(remainder, sb.json(&["ready"]));
    assert_eq!(ended, sb.json(&["haul", "show", id]));
    let text = sb.ok(&["haul", "show", id]);
    for part in [
        "runner",
        "handed-off",
        "yield",
        "42000",
        "not-started",
        "90",
        "https://example.org/project/changes/2",
    ] {
        assert!(text.contains(part), "{text}");
    }

    let peer = make("peer", "1");
    let successor = sb.json(&["haul", "create", "Successor", &c, &peer]);
    let next_id = successor["id"].as_str().unwrap();
    assert_eq!(ended, sb.json(&["haul", "show", id]));
    let ready = sb.json(&["ready", "--hauls"]);
    assert_eq!(ready.as_array().unwrap().len(), 1);
    assert_eq!(ready[0]["id"], next_id);
    assert_eq!(ready[0]["issue_type"], "haul");
    let members = ready[0]["bound_members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0]["id"], c);
    assert_eq!(members[1]["id"], peer);

    let refused = sb.run(&["haul", "create", "Duplicate", &c, &peer]);
    assert_eq!(code(&refused), 5);
    assert!(String::from_utf8_lossy(&refused.stderr)
        .contains(&format!("{c} already belongs to open haul {next_id}")));
    assert_eq!(ended, sb.json(&["haul", "show", id]));
    assert_eq!(successor, sb.json(&["haul", "show", next_id]));
    assert_eq!(ready, sb.json(&["ready", "--hauls"]));
}

#[test]
fn ready_hauls_bind_before_filtering_and_paging() {
    let sb = Sandbox::new("ready-hauls");
    let make = |title: &str, p: &str| {
        sb.json(&["create", title, "-l", "repo:example/project", "-p", p])["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let loose = make("loose", "1");
    let a = make("head", "1");
    let b = make("tail", "2");
    sb.ok(&["update", &a, "--rank", "-2"]);
    sb.ok(&["update", &b, "--add-label", "tail"]);
    let group = sb.json(&["haul", "create", "Group", &a, &b]);
    let id = group["id"].as_str().unwrap();
    let ordinary = sb.json(&["ready"]);
    assert_eq!(ordinary.as_array().unwrap().len(), 3);
    assert_eq!(sb.json(&["ready", "-t", "haul"]), serde_json::json!([]));
    let rows = sb.json(&["ready", "--hauls"]);
    assert_eq!(rows, sb.json(&["ready", "--hauls"]));
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[1]["id"], loose);
    assert_eq!(rows[1], ordinary[1]);
    let row = &rows[0];
    assert_eq!(row["id"], id);
    assert_eq!(row["revision"], 1);
    assert_eq!(row["issue_type"], "haul");
    assert_eq!(row["priority"], 1);
    assert_eq!(row["rank"], "-2");
    assert_eq!(row["labels"], serde_json::json!(["repo:example/project"]));
    assert_eq!(
        row["bound_members"],
        serde_json::json!([ordinary[0], ordinary[2]])
    );
    for args in [["--limit", "1"], ["-t", "haul"]] {
        assert_eq!(
            sb.json(&["ready", "--hauls", args[0], args[1]]),
            serde_json::json!([row])
        );
    }
    assert_eq!(
        sb.json(&["ready", "--hauls", "-l", "tail"]),
        serde_json::json!([])
    );
    assert_eq!(
        sb.json(&["ready", "--hauls", "-t", "task", "--limit", "1"]),
        serde_json::json!([ordinary[1]])
    );
    sb.ok(&["update", &b, "--title", "updated"]);
    let replay = sb.json(&["ready", "--hauls"]);
    assert_eq!(replay[0]["revision"], row["revision"]);
    assert_ne!(
        replay[0]["bound_members"][1]["revision"],
        row["bound_members"][1]["revision"]
    );
}

#[test]
fn ready_hauls_reserve_members_without_a_repository_until_closed() {
    let sb = Sandbox::new("ready-hauls-close");
    let loose = sb.json(&["create", "Loose"]);
    let a = sb.json(&["create", "Head", "-l", "repo:example/project"]);
    let b = sb.json(&["create", "Tail", "-l", "repo:example/project"]);
    let group = sb.json(&[
        "haul",
        "create",
        "Group",
        a["id"].as_str().unwrap(),
        b["id"].as_str().unwrap(),
    ]);
    let id = group["id"].as_str().unwrap();
    sb.ok(&["label", "remove", id, "repo:example/project"]);
    let rows = sb.json(&["ready", "--hauls"]);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], loose["id"]);

    sb.ok(&["close", id]);
    let ordinary = sb.json(&["ready"]);
    assert_eq!(ordinary.as_array().unwrap().len(), 3);
    assert_eq!(sb.json(&["ready", "--hauls"]), ordinary);
}

#[test]
fn haul_explicit_claude_plan_round_trips_and_over_budget_pair_stays_loose() {
    let sb = Sandbox::new("haul-claude-plan");
    // Descending ids, so member order cannot come from sorting them.
    let pair = |title: &str| {
        let mut pair = [1, 2].map(|n| {
            let title = format!("{title} {n}");
            sb.json(&["create", &title, "-l", "repo:example/project"])["id"]
                .as_str()
                .unwrap()
                .to_owned()
        });
        pair.sort_by(|a, b| b.cmp(a));
        pair
    };
    let create = |title: &str, [a, b]: &[String; 2], estimates: &str| {
        sb.run(&[
            "haul",
            "create",
            title,
            a,
            b,
            "--for-harness",
            "claude",
            "--window-k",
            "300",
            "--estimate-k",
            estimates,
            "--json",
        ])
    };

    let fits = pair("fits");
    // A Codex default and a smaller Claude window: neither result below is
    // reachable unless both flags override the configuration.
    std::fs::write(
        sb.work().join(".seeds/config.toml"),
        "[haul]\nharness = \"codex\"\nclaude_window_k = 200\n",
    )
    .unwrap();
    let made = create("Fits", &fits, "40,28");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let made: Value = serde_json::from_slice(&made.stdout).unwrap();
    let id = made["id"].as_str().unwrap();
    let shown = sb.json(&["haul", "show", id]);
    assert_eq!(shown, made);
    assert_eq!(shown["state"], "ready");
    assert_eq!(shown["plan"]["harness"], "claude");
    assert_eq!(shown["plan"]["window_k"], 300);
    // 113k start + 68k members + 15k reserve, inside 70% of the window.
    assert_eq!(shown["planned_tokens"], 196_000);
    assert_eq!(shown["limit_tokens"], 210_000);
    let members = shown["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    for (i, k) in [40, 28].into_iter().enumerate() {
        assert_eq!(members[i]["id"], fits[i]);
        assert_eq!(members[i]["position"], i + 1);
        assert_eq!(members[i]["estimate_k"], k);
        assert_eq!(members[i]["defaulted"], false);
    }

    // One thousand tokens too many: refused whole, with nothing written.
    let over = pair("over");
    let show = || over.each_ref().map(|id| sb.json(&["show", id]));
    let before = (show(), sb.json(&["ready", "--hauls"]));
    let refused = create("Over", &over, "55,28");
    assert_eq!(code(&refused), 5);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("plan exceeds window budget by 1000 tokens"),
        "{stderr}"
    );
    let ready = sb.json(&["ready", "--hauls"]);
    assert_eq!((show(), ready.clone()), before);
    assert_eq!(ids(&sb.json(&["list", "-t", "haul"])), [id]);
    let rows = ready.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for member in &over {
        let row = rows.iter().find(|r| r["id"] == *member).unwrap();
        assert_eq!(row["issue_type"], "task");
        assert_eq!(row["status"], "open");
    }
}
