//! Disposable process-level adapter acceptance; no configured service access.
#![cfg(all(unix, feature = "native"))]
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
use quipu::{
    store::Datum,
    types::{Op, Value as TermValue},
    Store,
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const TIME: &str = "2026-01-01T00:00:00Z";

struct Fixture {
    root: tempfile::TempDir,
    graph: String,
}
impl Fixture {
    fn new(graph: &str) -> Self {
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let home = root.path().join("home.db");
        let mut store = Store::open(home.to_str().unwrap()).unwrap();
        store.graph_create(graph).unwrap();
        let seed = Datum {
            entity: store.intern("urn:seed").unwrap(),
            attribute: store.intern("urn:value").unwrap(),
            value: TermValue::Str("base".into()),
            valid_from: TIME.into(),
            valid_to: None,
            op: Op::Assert,
        };
        let g = store.committed_graph_id(graph).unwrap().unwrap();
        store
            .transact_to_graph(&[seed], TIME, None, None, g)
            .unwrap();
        {
            use seeds::{
                backend::Ctx,
                engine::{self, CreateReq},
                quipu_backend::QuipuBackend,
            };
            let mut backend = QuipuBackend::writable(store, graph).unwrap();
            let ctx = Ctx {
                now: TIME.into(),
                actor: "fixture".into(),
                prefix: "mini".into(),
                claims: Default::default(),
            };
            let titles: Vec<String> =
                serde_json::from_str(include_str!("fixtures/mini/items.json")).unwrap();
            for title in titles {
                engine::create(
                    &mut backend,
                    &ctx,
                    &CreateReq {
                        title,
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            for g in [
                seeds::vocab::ephemeral_graph(graph),
                seeds::vocab::provenance_graph(graph),
                "urn:fixture:reference".into(),
            ] {
                backend.store().graph_create(&g).unwrap();
            }
        }
        Store::adopt(home.to_str().unwrap()).unwrap();
        // Adoption rotates the epoch. Publish the catalog only afterward.
        let store = Store::open_cold_read_only(&home).unwrap();
        let pin = json!({"graph":quipu::schema::ROOT_GRAPH_IRI,"file_id":"home",
            "store_id":store.store_id().unwrap(),"log_epoch":store.log_epoch().unwrap(),
            "generation":1,"policy":"local-v1"});
        drop(store);
        let minis = root.path().join("minis");
        fs::create_dir(&minis).unwrap();
        fs::set_permissions(&minis, fs::Permissions::from_mode(0o700)).unwrap();
        let catalog = root.path().join("catalog.json");
        private_json(
            &catalog,
            &json!({"version":1,"revision":1,"legacy_store_id":pin["store_id"],
            "max_graphs":8,"sets":[],"legacy":{"participant":pin,"graphs":[quipu::schema::ROOT_GRAPH_IRI,graph,seeds::vocab::ephemeral_graph(graph),seeds::vocab::provenance_graph(graph),"urn:fixture:reference"]},
            "budget":{"max_owners":1,"queued_per_owner":1,"readers_per_owner":1,"max_queued":1,"max_connections":8}}),
        );
        private_json(
            &root.path().join("owners.json"),
            &json!({"version":1,"owners":{"local":{
            "kind":"legacy","catalog_file":catalog,"root":root.path(),"graph":quipu::schema::ROOT_GRAPH_IRI,
            "mini_directory":minis,"installed_policy":"local-v1","catalog_revision":1,"owner_generation":1,
            "policy":{},"actor":"fixture-owner","enrolled":null}}}),
        );
        Self {
            root,
            graph: graph.into(),
        }
    }
    fn call_named(&self, args: &[&str], name: &str) -> (i32, Value) {
        let result = Command::new(binary())
            .arg("mini")
            .args(args)
            .args(["--owner", "local", "--name", name])
            .env("QUIPU_MINI_OWNERS", self.root.path().join("owners.json"))
            .current_dir(self.root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert_eq!(
            stdout.lines().count(),
            1,
            "stdout={stdout:?}, stderr={:?}",
            result.stderr
        );
        let value: Value = serde_json::from_str(&stdout).unwrap();
        assert!(!stdout.contains(self.root.path().to_str().unwrap()));
        (result.status.code().unwrap(), value)
    }
}
fn private_json(path: &Path, value: &Value) {
    fs::write(path, value.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn binary() -> std::path::PathBuf {
    let path = std::path::PathBuf::from(
        std::env::var_os("SEEDS_TEST_QUIPU_MINI").expect("run bash tests/run-mini-two-agents.sh"),
    );
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(fs::read(&path).expect("pinned quipu binary"))
        ),
        "98442e4e09f83f945d4d5223fda83486d679672594b3352ab9b22604bbd4cd14"
    );
    path
}
#[test]
#[ignore = "requires checksum-pinned released binary; run tests/run-mini-two-agents.sh"]
fn released_registration_prerequisite() {
    let f = Fixture::new("urn:fixture:project");
    let (code, value) = f.call_named(
        &["register", "--writable", &f.graph, "--timestamp", TIME],
        "agent-a",
    );
    assert_eq!(code, 0, "{value}");
}

impl Fixture {
    fn home(&self) -> std::path::PathBuf {
        self.root.path().join("home.db")
    }
    fn mini(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join(format!("minis/{name}.db"))
    }
    fn hash(&self) -> String {
        format!("{:x}", Sha256::digest(fs::read(self.home()).unwrap()))
    }
    // Hash every logical SQL record, including receipts and scheduler metadata.
    // SQLite header change counters are deliberately outside this digest.
    fn content_hash(&self) -> String {
        let output = Command::new("python3")
            .args(["-c", "import sqlite3,sys; c=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro&immutable=1',uri=True); print('\\n'.join(sorted(c.iterdump())))"])
            .arg(self.home())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        format!("{:x}", Sha256::digest(output.stdout))
    }
    fn register(&self, name: &str) -> Value {
        let (exit, value) = self.call_named(
            &[
                "register",
                "--writable",
                &self.graph,
                "--writable",
                &seeds::vocab::ephemeral_graph(&self.graph),
                "--writable",
                &seeds::vocab::provenance_graph(&self.graph),
                "--reference",
                "urn:fixture:reference",
                "--timestamp",
                TIME,
            ],
            name,
        );
        assert_eq!(exit, 0, "{value}");
        private_json(&self.root.path().join(format!("{name}.json")), &value);
        value
    }
    fn sd(&self, name: &str, args: &[&str]) -> (i32, Value) {
        let output = Command::new(env!("CARGO_BIN_EXE_sd"))
            .args(["--mini"])
            .arg(self.mini(name))
            .arg("--mini-descriptor")
            .arg(self.root.path().join(format!("{name}.json")))
            .args(["--graph", &self.graph, "--actor", name, "--json"])
            .args(args)
            .current_dir(self.root.path())
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path())
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_QUIPU_STORE")
            .env_remove("SEEDS_GRAPH")
            .output()
            .unwrap();
        let value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| json!({"stderr":String::from_utf8_lossy(&output.stderr)}));
        (output.status.code().unwrap(), value)
    }
    fn edit(&self, name: &str, title: &str, flag: &str, value: &str) {
        let id = self.seed(title).id;
        let (exit, v) = self.sd(name, &["update", &id, flag, value]);
        assert_eq!(exit, 0, "{v}");
        assert_eq!(v["descriptor_owner_verified"], false);
    }
    fn seed(&self, title: &str) -> seeds::model::Seed {
        use seeds::backend::Backend;
        let b = seeds::quipu_backend::QuipuBackend::read_only(
            Store::open_cold_read_only(&self.home()).unwrap(),
            &self.graph,
        );
        b.snapshot(None)
            .unwrap()
            .seeds
            .into_values()
            .find(|s| s.title == title)
            .unwrap()
    }
    fn merge(&self, name: &str) -> Value {
        let (exit, v) = self.call_named(&["merge", "--timestamp", TIME], name);
        assert_eq!(exit, 0, "{v}");
        assert_eq!(v["outcome"], "OK", "{v}");
        v
    }
}
fn graphs() -> [&'static str; 2] {
    [
        "urn:fixture:project",
        "https://example.invalid/renamed/project",
    ]
}
#[test]
#[ignore = "pinned release"]
fn disjoint_edits_and_no_home_effects_before_admission() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.register("b");
        let home = f.hash();
        f.edit("a", "X", "--description", "A proposal");
        f.edit("b", "Y", "--description", "B proposal");
        assert_eq!(
            f.hash(),
            home,
            "all home tables, scheduler, claims and notifications remain unchanged"
        );
        for name in ["a", "b"] {
            let merged = f.merge(name);
            let receipt = &merged["receipt"];
            assert!(receipt["receive_tx"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tx| tx.as_i64().unwrap() > 0));
            assert!(receipt["decide_tx"].is_array());
            assert!(receipt["carried"]["transactions"]
                .as_object()
                .unwrap()
                .values()
                .any(|tx| tx["actor"] == name));
            let store = Store::open_cold_read_only(&f.home()).unwrap();
            for tx in receipt["receive_tx"].as_array().unwrap() {
                let tx = tx.as_i64().unwrap();
                if tx > 0 {
                    assert_eq!(
                        store.get_transaction(tx).unwrap().unwrap().actor.as_deref(),
                        Some("fixture-owner")
                    );
                }
            }
        }
        assert_eq!(f.seed("X").description.as_deref(), Some("A proposal"));
        assert_eq!(f.seed("Y").description.as_deref(), Some("B proposal"));
    }
}
#[test]
#[ignore = "pinned release"]
fn competing_claim_refuses_atomically_and_decisions_resolve() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.register("b");
        // dateModified is single-valued; use distinct wall-clock seconds.
        f.edit("a", "Z", "--assignee", "a");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        f.edit("b", "Z", "--assignee", "b");
        f.merge("a");
        let home = f.content_hash();
        let before_tx = Store::open_cold_read_only(&f.home())
            .unwrap()
            .latest_tx_id()
            .unwrap();
        let (exit, conflict) = f.call_named(&["merge", "--timestamp", TIME], "b");
        assert_ne!(exit, 0, "{conflict}");
        assert_eq!(conflict["outcome"], "HELD", "{conflict}");
        let after_tx = Store::open_cold_read_only(&f.home())
            .unwrap()
            .latest_tx_id()
            .unwrap();
        assert_eq!(after_tx, before_tx, "HELD wrote a home transaction");
        assert_eq!(f.content_hash(), home, "HELD changed logical home content");
        let mini_before = fs::read(f.mini("b")).unwrap();
        let (exit, preview) = f.call_named(&["plan", "--timestamp", TIME], "b");
        assert_eq!(exit, 0, "{preview}");
        assert_eq!(f.content_hash(), home, "preview changed home content");
        assert_eq!(fs::read(f.mini("b")).unwrap(), mini_before);
        let conflicts = preview["plan"]["conflicts"].as_array().unwrap();
        assert!(!conflicts.is_empty(), "{preview}");
        let subject = format!("<{}>", seeds::vocab::item_iri(&f.seed("Z").id));
        let assignee = conflicts
            .iter()
            .find(|slot| {
                slot["graph"] == graph
                    && slot["subject"] == subject
                    && slot["predicate"] == seeds::vocab::term::assigned_to()
            })
            .expect("competing assignees must be a decision slot");
        assert_eq!(assignee["max_count"], 1);
        assert_eq!(
            assignee["ours"],
            json!([format!("<{}>", seeds::vocab::principal_iri("a"))])
        );
        assert_eq!(
            assignee["theirs"],
            json!([format!("<{}>", seeds::vocab::principal_iri("b"))])
        );
        let decisions: Vec<Value> = conflicts
            .iter()
            .map(|slot| {
                assert_eq!(slot["graph"], graph);
                let subject = slot["subject"].as_str().unwrap();
                let subject = subject
                    .strip_prefix('<')
                    .and_then(|s| s.strip_suffix('>'))
                    .expect("portable decisions require a named subject IRI");
                assert!(slot["predicate"].is_string(), "{slot}");
                json!({"graph":slot["graph"], "subject":subject,
                    "predicate":slot["predicate"], "choice":"theirs"})
            })
            .collect();
        let path = f.root.path().join("decisions.json");
        private_json(
            &path,
            &json!({"version":1,"plan_digest":preview["plan"]["plan_digest"],
                "reviewer":"fixture-reviewer","decisions":decisions}),
        );
        let (exit, merged) = f.call_named(
            &[
                "merge",
                "--timestamp",
                TIME,
                "--decisions",
                path.to_str().unwrap(),
            ],
            "b",
        );
        assert_eq!(exit, 0, "{merged}");
        assert_eq!(merged["outcome"], "OK", "{merged}");
        for phase in ["receive_tx", "decide_tx"] {
            assert!(
                merged["receipt"][phase]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tx| tx.as_i64().unwrap() > 0),
                "{merged}"
            );
        }
        assert_eq!(f.seed("Z").assignee.as_deref(), Some("b"));
        let store = Store::open_cold_read_only(&f.home()).unwrap();
        let g = store.committed_graph_id(graph).unwrap().unwrap();
        let values: Vec<_> = store
            .entity_facts_in_graph(
                store
                    .lookup(&seeds::vocab::item_iri(&f.seed("Z").id))
                    .unwrap()
                    .unwrap(),
                g,
            )
            .unwrap()
            .into_iter()
            .filter(|fact| {
                format!("<{}>", store.resolve(fact.entity).unwrap()) == subject
                    && store.resolve(fact.attribute).unwrap() == seeds::vocab::term::assigned_to()
            })
            .map(|fact| match fact.value {
                TermValue::Ref(id) => store.resolve(id).unwrap(),
                value => panic!("assignee must be an IRI: {value:?}"),
            })
            .collect();
        assert_eq!(values, vec![seeds::vocab::principal_iri("b")]);
    }
}
#[test]
#[ignore = "pinned release"]
fn lost_reply_and_retirement_preserve_home_history() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.register("b");
        for name in ["a", "b"] {
            f.edit(
                name,
                if name == "a" { "X" } else { "Y" },
                "--description",
                name,
            );
            let (exit, status) = f.call_named(&["status"], name);
            assert_eq!(exit, 0, "{status}");
            let head = &status["mini_head"];
            let incoming = format!(
                "{}@{}#{}",
                head["store_id"].as_str().unwrap(),
                head["log_epoch"].as_str().unwrap(),
                head["tx"]
            );
            let original = f.merge(name); // response discarded by the client; lookup uses only frozen incoming
            let home = f.hash();
            let (exit, recovered) = f.call_named(&["receipt", "--incoming", &incoming], name);
            assert_eq!(exit, 0, "{recovered}");
            assert_eq!(original["receipt"], recovered["receipt"]);
            let (exit, repeat) = f.call_named(&["merge", "--timestamp", TIME], name);
            assert_eq!(exit, 0, "{repeat}");
            assert_eq!(repeat["outcome"], "ALREADY_APPLIED");
            assert_eq!(f.hash(), home);
            let (exit, retired) = f.call_named(
                &["retire", "--reason", "final-merge", "--timestamp", TIME],
                name,
            );
            assert_eq!(exit, 0, "{retired}");
            assert_eq!(retired["state"]["registry"], "retired");
            let home = f.hash();
            assert_ne!(f.sd(name, &["create", "fenced"]).0, 0);
            fs::remove_file(f.mini(name)).unwrap();
            let (exit, receipt) = f.call_named(&["receipt", "--incoming", &incoming], name);
            assert_eq!(exit, 0, "{receipt}");
            assert_eq!(receipt["receipt"], original["receipt"]);
            assert_eq!(f.hash(), home);
        }
    }
}
#[test]
#[ignore = "pinned release"]
fn later_head_uses_witnessed_merged_base() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.edit("a", "X", "--description", "first");
        let first = f.merge("a");
        f.edit("a", "Y", "--description", "second");
        let second = f.merge("a");
        assert_ne!(first["merge_id"], second["merge_id"]);
        let store = Store::open_cold_read_only(&f.home()).unwrap();
        let tx = second["receipt"]["receive_tx"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|tx| tx.as_i64().filter(|tx| *tx > 0))
            .unwrap();
        assert!(store
            .get_transaction(tx)
            .unwrap()
            .unwrap()
            .source
            .unwrap()
            .contains(&format!(";after={}", first["merge_id"].as_str().unwrap())));
        assert_eq!(f.seed("X").description.as_deref(), Some("first"));
        assert_eq!(f.seed("Y").description.as_deref(), Some("second"));
    }
}
#[test]
#[ignore = "pinned release"]
fn descriptor_mismatches_refuse_without_writes() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        let original = f.register("a");
        for field in [
            "schema",
            "fork_name",
            "home",
            "mini",
            "base",
            "base.local_tx",
            "writable",
            "references",
        ] {
            let mut wrong = original.clone();
            if field == "base.local_tx" {
                let tx = original["base"]["local_tx"].as_i64().unwrap();
                wrong["base"]["local_tx"] = json!(tx + 1);
            } else {
                wrong[field] = json!("wrong");
            }
            private_json(&f.root.path().join("a.json"), &wrong);
            let home = f.hash();
            let mini = fs::read(f.mini("a")).unwrap();
            let (exit, v) = f.sd("a", &["create", "refused"]);
            assert_eq!(exit, 5, "{field}: {v}");
            assert_eq!(f.hash(), home);
            assert!(
                fs::read(f.mini("a")).unwrap() == mini,
                "mini changed after refusing {field}"
            );
        }
        let mut label = original;
        label["owner"] = json!("another-label");
        private_json(&f.root.path().join("a.json"), &label);
        assert_eq!(f.sd("a", &["count"]).0, 0);
    }
}

#[test]
#[ignore = "pinned release"]
fn edited_carried_declaration_must_refuse_admission() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.edit("a", "X", "--description", "proposal");
        let output = Command::new("python3").arg("-c").arg(r#"
import sqlite3,sys
c=sqlite3.connect(sys.argv[1])
c.execute('CREATE TABLE IF NOT EXISTS transaction_declarations (tx INTEGER PRIMARY KEY, declarations TEXT NOT NULL)')
c.execute("INSERT OR REPLACE INTO transaction_declarations(tx,declarations) SELECT id, ? FROM transactions WHERE actor='a'", ('{"agent":"forged-writer","session":"edited-declaration"}',))
c.commit()
"#).arg(f.mini("a")).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let before = f.hash();
        let (exit, value) = f.call_named(&["merge", "--timestamp", TIME], "a");
        eprintln!("forged probe home before={before} after={}", f.hash());
        assert_eq!(exit, 43, "{value}");
        assert_eq!(
            value["error"]["code"], "declaration-binding-mismatch",
            "{value}"
        );
        assert_eq!(f.hash(), before);
    }
}

#[test]
#[ignore = "pinned release"]
fn nonmember_and_reference_writes_refuse_without_home_effects() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        for target in ["urn:fixture:reference", "urn:fixture:nonmember"] {
            let home = f.hash();
            let mini = fs::read(f.mini("a")).unwrap();
            assert_ne!(f.sd("a", &["--graph", target, "create", "refused"]).0, 0);
            assert_eq!(f.hash(), home);
            assert_eq!(fs::read(f.mini("a")).unwrap(), mini);
        }
    }
}
fn check_shape_drift_or_stale_owner(drift: bool) {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.edit("a", "X", "--description", "proposal");
        if drift {
            let mut store = Store::open(f.mini("a").to_str().unwrap()).unwrap();
            store
                    .load_shapes(
                        "new-pin",
                        "<urn:fixture:shape> a <http://www.w3.org/ns/shacl#NodeShape> ; <http://www.w3.org/ns/shacl#targetClass> <urn:fixture:Type> .",
                        TIME,
                    )
                    .unwrap();
        } else {
            let path = f.root.path().join("owners.json");
            let mut owners: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            owners["owners"]["local"]["catalog_revision"] = json!(2);
            private_json(&path, &owners);
        }
        let before = f.hash();
        let (exit, value) = f.call_named(&["merge", "--timestamp", TIME], "a");
        assert_ne!(exit, 0, "{value}");
        if drift {
            assert_eq!(value["error"]["code"], "shape-pin-drift", "{value}");
        }
        assert_eq!(f.hash(), before);
    }
}

#[test]
#[ignore = "pinned release"]
fn stale_owner_refuses_atomically() {
    check_shape_drift_or_stale_owner(false);
}

#[test]
#[ignore = "pinned release"]
fn shape_drift_refuses_atomically() {
    check_shape_drift_or_stale_owner(true);
}

#[test]
#[ignore = "pinned release"]
fn pending_remainder_fences_a_new_incoming_head() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.register("b");
        f.edit("a", "Z", "--assignee", "a");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        f.edit("b", "Z", "--assignee", "b");
        f.edit("b", "Y", "--description", "clean slot");
        f.merge("a");
        let (exit, partial) = f.call_named(
            &["merge", "--mode", "partial-slot", "--timestamp", TIME],
            "b",
        );
        assert_eq!(exit, 0, "{partial}");
        assert!(
            partial["receipt"]["held"].as_u64().unwrap() > 0,
            "{partial}"
        );
        f.edit("b", "X", "--description", "new incoming");
        let before = f.hash();
        let (exit, held) = f.call_named(&["merge", "--timestamp", TIME], "b");
        assert_ne!(exit, 0, "{held}");
        assert_eq!(f.hash(), before);
    }
}

// ---------------------------------------------------------------- live mode

impl Fixture {
    /// sd in live mode: actionable writes go to the registered home first.
    fn live(&self, name: &str, quipu: &Path, args: &[&str]) -> (i32, Value) {
        let output = Command::new(env!("CARGO_BIN_EXE_sd"))
            .arg("--mini")
            .arg(self.mini(name))
            .arg("--mini-descriptor")
            .arg(self.root.path().join(format!("{name}.json")))
            .arg("--mini-home")
            .arg(self.home())
            .arg("--mini-quipu")
            .arg(quipu)
            .args(["--graph", &self.graph, "--actor", name, "--json"])
            .args(args)
            .current_dir(self.root.path())
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path())
            .env("QUIPU_MINI_OWNERS", self.root.path().join("owners.json"))
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_QUIPU_STORE")
            .env_remove("SEEDS_GRAPH")
            .output()
            .unwrap();
        let value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| json!({"stderr":String::from_utf8_lossy(&output.stderr)}));
        (output.status.code().unwrap_or(-1), value)
    }
    fn latest_tx(&self) -> i64 {
        Store::open_cold_read_only(&self.home())
            .unwrap()
            .latest_tx_id()
            .unwrap()
    }
}

#[test]
#[ignore = "pinned release"]
fn live_second_claim_refuses_at_home_with_zero_home_writes() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        f.register("b");
        let quipu = binary();
        let id = f.seed("Z").id;
        let (exit, v) = f.live("a", &quipu, &["update", &id, "--claim"]);
        assert_eq!(exit, 0, "{v}");
        assert_eq!(v["live"]["applied"], "home", "{v}");
        assert_eq!(f.seed("Z").assignee.as_deref(), Some("a"));
        let (home, tx) = (f.content_hash(), f.latest_tx());
        let (exit, v) = f.live("b", &quipu, &["update", &id, "--claim"]);
        assert_eq!(exit, 4, "{v}");
        assert_eq!(f.latest_tx(), tx, "the loser wrote a home transaction");
        assert_eq!(f.content_hash(), home, "the loser changed home content");
        assert_eq!(f.seed("Z").assignee.as_deref(), Some("a"));
    }
}

#[test]
#[ignore = "pinned release"]
fn live_close_merges_narrative_then_closes_at_home_after_the_receipt() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        let quipu = binary();
        let id = f.seed("X").id;
        assert_eq!(f.live("a", &quipu, &["update", &id, "--claim"]).0, 0);
        let (exit, v) = f.live("a", &quipu, &["update", &id, "--notes", "halfway"]);
        assert_eq!(
            (exit, v["live"].clone()),
            (0, json!("mini-proposal")),
            "{v}"
        );
        assert_eq!(
            f.seed("X").notes,
            None,
            "narrative reached home before close"
        );
        let (exit, closed) = f.live("a", &quipu, &["close", &id, "--reason", "shipped"]);
        assert_eq!(exit, 0, "{closed}");
        let merge = &closed["live"]["merge"];
        let home = f.seed("X");
        assert_eq!(home.status, "closed");
        assert_eq!(home.notes.as_deref(), Some("halfway"));
        let reason = home.close_reason.unwrap();
        assert!(
            reason.contains(merge["merge_id"].as_str().unwrap())
                && reason.contains(merge["incoming"].as_str().unwrap()),
            "{reason}"
        );
        // The cited receipt exists at home, and every merge transaction
        // precedes the home close.
        let (exit, receipt) = f.call_named(
            &["receipt", "--incoming", merge["incoming"].as_str().unwrap()],
            "a",
        );
        assert_eq!(exit, 0, "{receipt}");
        assert_eq!(receipt["merge_id"], merge["merge_id"]);
        let close_tx = closed["live"]["home_tx"].as_i64().unwrap();
        for tx in receipt["receipt"]["receive_tx"].as_array().unwrap() {
            assert!(
                tx.as_i64().unwrap() < close_tx,
                "{receipt} vs close {close_tx}"
            );
        }
        // The mini follows home after the close.
        let (exit, shown) = f.sd("a", &["show", &id]);
        assert_eq!(exit, 0, "{shown}");
        assert!(shown.to_string().contains("\"closed\""), "{shown}");
    }
}

#[test]
#[ignore = "pinned release"]
fn live_crash_before_merge_leaves_proposal_and_named_home_claim() {
    for graph in graphs() {
        let f = Fixture::new(graph);
        f.register("a");
        let quipu = binary();
        // Delegates to the pinned binary, except that merge kills sd.
        let crash = f.root.path().join("quipu-crash");
        fs::write(
            &crash,
            format!(
                "#!/bin/sh\nif [ \"$2\" = merge ]; then kill -9 $PPID; sleep 5; exit 1; fi\nexec '{}' \"$@\"\n",
                quipu.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&crash, fs::Permissions::from_mode(0o700)).unwrap();
        let id = f.seed("Y").id;
        assert_eq!(f.live("a", &quipu, &["update", &id, "--claim"]).0, 0);
        assert_eq!(
            f.live("a", &quipu, &["update", &id, "--notes", "halfway"])
                .0,
            0
        );
        let tx = f.latest_tx();
        let (exit, _) = f.live("a", &crash, &["close", &id, "--reason", "shipped"]);
        assert_eq!(exit, -1, "sd must have died by signal");
        assert_eq!(f.latest_tx(), tx, "home changed after the crash");
        let home = f.seed("Y");
        assert_eq!(
            (home.status.as_str(), home.assignee.as_deref()),
            ("in_progress", Some("a"))
        );
        assert_eq!(home.notes, None);
        // The proposal is still in the mini file.
        let (exit, shown) = f.sd("a", &["show", &id]);
        assert_eq!(exit, 0, "{shown}");
        assert!(shown.to_string().contains("halfway"), "{shown}");
        // The home claim names the mini (fork name and mini store id).
        let mini_store = f.register_value("a")["mini"]["store_id"]
            .as_str()
            .unwrap()
            .to_string();
        let store = Store::open_cold_read_only(&f.home()).unwrap();
        let pg = store
            .committed_graph_id(&seeds::vocab::provenance_graph(graph))
            .unwrap()
            .unwrap();
        let named = store
            .facts_as_of_in_graph(&quipu::store::AsOf { tx: None, valid_at: None }, pg)
            .unwrap()
            .into_iter()
            .any(|fact| matches!(&fact.value, TermValue::Str(s) if s.ends_with(&format!(";live-mini=a@{mini_store}"))));
        assert!(named, "no home write names the mini");
        // Rerunning with the real merge path finishes the close.
        let (exit, closed) = f.live("a", &quipu, &["close", &id, "--reason", "shipped"]);
        assert_eq!(exit, 0, "{closed}");
        assert_eq!(f.seed("Y").status, "closed");
        assert_eq!(f.seed("Y").notes.as_deref(), Some("halfway"));
    }
}

impl Fixture {
    fn register_value(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.root.path().join(format!("{name}.json"))).unwrap())
            .unwrap()
    }
}

#[test]
#[ignore = "pinned release"]
fn live_close_with_a_refused_merge_keeps_the_item_in_progress() {
    // The pinned release's current-home shape gate refuses merged Seeds
    // comments, so a pending narrative comment makes the merge refuse.
    let graph = "urn:fixture:project";
    let f = Fixture::new(graph);
    f.register("a");
    let quipu = binary();
    let id = f.seed("X").id;
    assert_eq!(f.live("a", &quipu, &["update", &id, "--claim"]).0, 0);
    let (exit, v) = f.live("a", &quipu, &["comments", "add", &id, "parser landed"]);
    assert_eq!(
        (exit, v["live"].clone()),
        (0, json!("mini-proposal")),
        "{v}"
    );
    let (home, tx) = (f.content_hash(), f.latest_tx());
    let (exit, v) = f.live("a", &quipu, &["close", &id, "--reason", "shipped"]);
    assert_ne!(exit, 0, "{v}");
    assert!(v.to_string().contains("was not closed"), "{v}");
    assert_eq!(f.latest_tx(), tx);
    assert_eq!(f.content_hash(), home);
    let seed = f.seed("X");
    assert_eq!(
        (seed.status.as_str(), seed.assignee.as_deref()),
        ("in_progress", Some("a"))
    );
}
