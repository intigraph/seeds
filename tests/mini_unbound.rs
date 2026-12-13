#![cfg(feature = "native")]
// Standalone (UNBOUND) proposal minis: sd writes land in the mini, never at home.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
use quipu::{store::graph_owner::mini_fork::local::unbound::UnboundMini, Store};
use seeds::{
    backend::{Backend, Ctx},
    engine::{self, CreateReq},
    mini_backend::UnboundBackend,
    quipu_backend::QuipuBackend,
    vocab,
};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Command};

const G: &str = "urn:mini:project";
const NOW: &str = "2026-12-01T00:00:00Z";

struct Fixture {
    dir: tempfile::TempDir,
    home: PathBuf,
    mini: PathBuf,
    descriptor: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_writable(vec![G.to_string(), vocab::provenance_graph(G)])
    }

    fn with_writable(writable: Vec<String>) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        // A real home store holding the same project graph: a write that
        // escaped the mini would change these bytes.
        let home = dir.path().join("home.db");
        {
            let store = Store::open(home.to_str().unwrap()).unwrap();
            let mut b = QuipuBackend::writable(store, G).unwrap();
            engine::create(
                &mut b,
                &Ctx {
                    now: NOW.into(),
                    actor: "home-writer".into(),
                    prefix: "mini".into(),
                    claims: Default::default(),
                },
                &CreateReq {
                    title: "home item".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let minis = dir.path().join("minis");
        std::fs::create_dir(&minis).unwrap();
        std::fs::set_permissions(&minis, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mini =
            UnboundMini::create(&minis, "seat.db", "proposal", "seat", &writable, NOW).unwrap();
        let entry = mini.entry().clone();
        drop(mini);
        // The native standalone descriptor shape (quipu mini register/status).
        let descriptor = dir.path().join("descriptor.json");
        let value = json!({
            "schema": "quipu-mini-descriptor/v1", "outcome": "OK", "error": null,
            "fork_name": entry.name, "owner": entry.owner, "base": "UNBOUND",
            "state": "unbound", "home": null, "references": [], "writable": entry.writable,
            "mini": {"store_id": entry.store_id, "log_epoch": entry.log_epoch},
            "mini_head": {"store_id": entry.store_id, "log_epoch": entry.log_epoch, "tx": 0},
            "holds": null, "merge_id": null, "merged_head": null, "receipt": null,
            "remainder": null
        });
        std::fs::write(&descriptor, serde_json::to_vec(&value).unwrap()).unwrap();
        Self {
            home,
            mini: minis.join("seat.db"),
            descriptor,
            dir,
        }
    }

    fn descriptor(&self) -> Value {
        serde_json::from_slice(&std::fs::read(&self.descriptor).unwrap()).unwrap()
    }

    fn sd(&self, extra: &[&str], args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_sd"))
            .args(["--mini", self.mini.to_str().unwrap()])
            .args(extra)
            .args(["--graph", G, "--actor", "local-writer", "--json"])
            .args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path())
            .env("SEEDS_QUIPU_STORE", &self.home)
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_GRAPH")
            .output()
            .unwrap()
    }

    fn with_descriptor(&self, args: &[&str]) -> std::process::Output {
        self.sd(
            &["--mini-descriptor", self.descriptor.to_str().unwrap()],
            args,
        )
    }

    fn open(&self) -> UnboundBackend {
        UnboundBackend::new(
            UnboundMini::open(&self.mini, "proposal", "seat").unwrap(),
            G,
        )
    }

    fn head(&self) -> i64 {
        self.open().store().latest_tx_id().unwrap()
    }
}

#[test]
fn proposal_lands_in_the_unbound_mini_and_not_at_home() {
    let f = Fixture::new();
    let home_before = std::fs::read(&f.home).unwrap();
    let head = f.head();
    let create = f.with_descriptor(&["create", "held proposal"]);
    assert!(
        create.status.success(),
        "{}",
        String::from_utf8_lossy(&create.stderr)
    );
    let value: Value = serde_json::from_slice(&create.stdout).unwrap();
    assert_eq!(value["mode"], "mini-proposal");
    assert_eq!(value["base_cut"], "UNBOUND");

    let b = f.open();
    let tx = b.store().latest_tx_id().unwrap();
    assert_eq!(tx, head + 1, "one local transaction");
    let id = b
        .snapshot(None)
        .unwrap()
        .seeds
        .values()
        .find(|s| s.title == "held proposal")
        .unwrap()
        .id
        .clone();
    let store = b.store();
    let item = store.lookup(&vocab::item_iri(&id)).unwrap().unwrap();
    let wrote = store.lookup(&vocab::seeds("wrote")).unwrap().unwrap();
    let facts = |graph: &str| {
        let g = store.committed_graph_id(graph).unwrap().unwrap();
        store.current_facts_in_graph(g).unwrap()
    };
    let project = facts(G);
    let provenance = facts(&vocab::provenance_graph(G));
    assert!(project.iter().any(|f| f.entity == item && f.tx == tx));
    assert!(project.iter().all(|f| f.attribute != wrote));
    assert!(provenance
        .iter()
        .any(|f| f.attribute == wrote && f.tx == tx));
    assert!(provenance.iter().all(|f| f.entity != item));
    drop(b);
    for args in [
        vec!["update", id.as_str(), "--title", "updated proposal"],
        vec!["comments", "add", id.as_str(), "local comment"],
        vec!["close", id.as_str(), "--reason", "draft close"],
    ] {
        let before = f.head();
        let o = f.with_descriptor(&args);
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stdout)
        );
        assert_eq!(f.head(), before + 1, "{args:?}: one local transaction");
    }
    let list = f.with_descriptor(&["list", "--all"]);
    assert!(list.status.success());
    assert!(String::from_utf8_lossy(&list.stdout).contains("updated proposal"));
    assert_eq!(
        std::fs::read(&f.home).unwrap(),
        home_before,
        "home untouched"
    );
}

#[test]
fn unbound_mini_refuses_merge_live_mode_and_mismatched_descriptors() {
    let f = Fixture::new();
    let home_before = std::fs::read(&f.home).unwrap();
    let head = f.head();
    let sync = f.with_descriptor(&["sync"]);
    assert!(!sync.status.success());
    assert!(String::from_utf8_lossy(&sync.stdout).contains("held for a lead decision"));

    let live = f.sd(
        &[
            "--mini-descriptor",
            f.descriptor.to_str().unwrap(),
            "--mini-home",
            f.home.to_str().unwrap(),
        ],
        &["create", "live"],
    );
    assert!(!live.status.success());
    assert!(String::from_utf8_lossy(&live.stdout).contains("live mode is unavailable"));

    for (key, bad) in [
        ("fork_name", json!("someone-else")),
        ("owner", json!("another-owner")),
        ("home", json!("urn:other")),
        ("writable", json!([G])),
        ("references", json!(["urn:ref"])),
        ("state", json!("retired")),
        (
            "mini",
            json!({"store_id": "urn:other", "log_epoch": "urn:other"}),
        ),
    ] {
        let mut d = f.descriptor();
        d[key] = bad;
        let path = f.dir.path().join(format!("bad-{key}.json"));
        std::fs::write(&path, serde_json::to_vec(&d).unwrap()).unwrap();
        let o = f.sd(
            &["--mini-descriptor", path.to_str().unwrap()],
            &["create", "x"],
        );
        assert_eq!(o.status.code(), Some(5), "{key} mismatch must refuse");
    }

    // Without its descriptor the file is read as a bound mini: refused, never misread.
    let bare = f.sd(&[], &["create", "x"]);
    assert!(!bare.status.success());

    assert_eq!(f.head(), head, "writes NONE");
    assert_eq!(
        std::fs::read(&f.home).unwrap(),
        home_before,
        "home untouched"
    );
}

#[test]
fn a_graph_outside_the_unbound_members_refuses() {
    let f = Fixture::new();
    let head = f.head();
    let home_before = std::fs::read(&f.home).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_sd"))
        .args(["--mini", f.mini.to_str().unwrap()])
        .args(["--mini-descriptor", f.descriptor.to_str().unwrap()])
        .args([
            "--graph",
            "urn:mini:other",
            "--actor",
            "local-writer",
            "--json",
        ])
        .args(["create", "elsewhere"])
        .current_dir(f.dir.path())
        .env("HOME", f.dir.path())
        .env("XDG_CONFIG_HOME", f.dir.path())
        .env("SEEDS_QUIPU_STORE", &f.home)
        .env_remove("SEEDS_QUIPU_URL")
        .env_remove("SEEDS_GRAPH")
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert_eq!(f.head(), head, "writes NONE");
    assert_eq!(
        std::fs::read(&f.home).unwrap(),
        home_before,
        "home untouched"
    );
}

#[test]
fn project_only_registration_refuses_before_writing() {
    let f = Fixture::with_writable(vec![G.to_string()]);
    let home_before = std::fs::read(&f.home).unwrap();
    let head = f.head();
    let o = f.with_descriptor(&["create", "missing companion"]);
    assert_eq!(o.status.code(), Some(5));
    let message = String::from_utf8_lossy(&o.stdout);
    assert!(
        message.contains("lacks writable provenance graph"),
        "{message}"
    );
    assert!(message.contains(&vocab::provenance_graph(G)));
    assert_eq!(f.head(), head);
    assert!(f.open().snapshot(None).unwrap().seeds.is_empty());
    assert_eq!(std::fs::read(&f.home).unwrap(), home_before);
}
