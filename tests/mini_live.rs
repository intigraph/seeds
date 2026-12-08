//! Live mini mode through the sd binary, with real minis materialized on a
//! disposable home and a scripted stand-in for the `quipu mini` merge path.
//! The released-binary merge itself is covered by tests/e2e_mini_two_agents.rs.
#![cfg(all(unix, feature = "native"))]
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
use quipu::{
    graph_catalog::{Budget, GraphSetCatalog, Route},
    store::graph_owner::mini_fork::{
        local::{materialize_on_legacy, MaterializeSpec, MiniQuipu},
        MemberRole, MiniForkMember, DEFAULT_BASE_ROW_BUDGET,
    },
    Store,
};
use seeds::{
    backend::{Backend, Ctx},
    engine::{self, CreateReq},
    mini_backend::MiniBackend,
    model::Seed,
    quipu_backend::QuipuBackend,
    vocab,
};
use serde_json::{json, Value};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const G: &str = "urn:live:project";
const NOW: &str = "2026-12-01T00:00:00Z";

struct Fixture {
    dir: tempfile::TempDir,
    home: PathBuf,
    id: String,
}

impl Fixture {
    fn new(names: &[&str]) -> Self {
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let home = dir.path().join("home.db");
        let pg = vocab::provenance_graph(G);
        let eph = vocab::ephemeral_graph(G);
        let graphs = [G, pg.as_str(), eph.as_str()];
        let id;
        {
            let store = Store::open(home.to_str().unwrap()).unwrap();
            let mut b = QuipuBackend::writable(store, G).unwrap();
            let ctx = Ctx {
                now: NOW.into(),
                actor: "fixture".into(),
                prefix: "live".into(),
                claims: Default::default(),
            };
            id = engine::create(
                &mut b,
                &ctx,
                &CreateReq {
                    title: "Z".into(),
                    ..Default::default()
                },
            )
            .unwrap()
            .0
            .id;
            for graph in graphs {
                b.store().graph_create(graph).unwrap();
            }
        }
        Store::adopt(home.to_str().unwrap()).unwrap();
        let mut store = Store::open(home.to_str().unwrap()).unwrap();
        let store_id = store.store_id().unwrap();
        let catalog = GraphSetCatalog::new(
            1,
            &store_id,
            vec![],
            Budget {
                max_owners: 1,
                queued_per_owner: 1,
                readers_per_owner: 1,
                max_queued: 1,
                max_connections: 8,
            },
            8,
        )
        .unwrap()
        .with_legacy_graphs(
            Route {
                graph: quipu::schema::ROOT_GRAPH_IRI.into(),
                file_id: "home".into(),
                store_id,
                log_epoch: store.log_epoch().unwrap(),
                generation: 1,
                policy: "fixture".into(),
            },
            std::iter::once(quipu::schema::ROOT_GRAPH_IRI.to_owned())
                .chain(graphs.iter().map(|g| (*g).into()))
                .collect(),
        )
        .unwrap();
        for name in names {
            let spec = MaterializeSpec {
                name: (*name).into(),
                created_at: NOW.into(),
                members: graphs
                    .iter()
                    .map(|g| MiniForkMember {
                        iri: (*g).into(),
                        role: MemberRole::Writable,
                    })
                    .collect(),
                base_row_budget: DEFAULT_BASE_ROW_BUDGET,
            };
            let path = dir.path().join(format!("{name}.db"));
            drop(materialize_on_legacy(&catalog, &mut store, &spec, &path).unwrap());
            let mini = MiniQuipu::open_recorded(&path).unwrap();
            let e = mini.entry();
            // The released v1 registration descriptor, as `quipu mini register` emits it.
            let descriptor = json!({
                "schema": "quipu-mini-descriptor/v1", "owner": "local", "fork_name": e.name,
                "home": {"store_id":e.base.store_id,"log_epoch":e.base.log_epoch},
                "mini": {"store_id":e.store_id,"log_epoch":e.log_epoch},
                "base": {"local_tx":e.base.local_tx,"catalog_revision":e.base.catalog_revision,
                    "owner_generation":e.base.owner_generation,"policy_revision":e.base.policy_revision,
                    "digest":e.base_digest,"shapes_hash":e.shapes_hash},
                "writable": e.writable.iter().map(|iri| json!({"iri":iri,"pinned_tx":e.base.local_tx})).collect::<Vec<_>>(),
                "references": e.references.iter().map(|r| json!({"iri":r.iri,"owner_store_id":r.owner_store_id,"pinned_tx":e.base.local_tx})).collect::<Vec<_>>()
            });
            std::fs::write(
                dir.path().join(format!("{name}.json")),
                descriptor.to_string(),
            )
            .unwrap();
        }
        drop(store);
        Self { dir, home, id }
    }
    fn mini(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.db"))
    }
    /// Run sd in live mode as `name`, with `quipu` as the merge executable.
    fn sd(&self, name: &str, quipu: Option<&Path>, args: &[&str]) -> (i32, Value, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sd"));
        cmd.arg("--mini")
            .arg(self.mini(name))
            .arg("--mini-descriptor")
            .arg(self.dir.path().join(format!("{name}.json")))
            .arg("--mini-home")
            .arg(&self.home);
        if let Some(q) = quipu {
            cmd.arg("--mini-quipu").arg(q);
        }
        let out = cmd
            .args(["--graph", G, "--actor", name, "--json"])
            .args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path())
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_QUIPU_STORE")
            .env_remove("SEEDS_GRAPH")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        (out.status.code().unwrap_or(-1), value, stderr)
    }
    fn home_head(&self) -> i64 {
        Store::open_read_only(self.home.to_str().unwrap())
            .unwrap()
            .latest_tx_id()
            .unwrap()
    }
    fn home_seed(&self) -> Seed {
        QuipuBackend::read_only(
            Store::open_read_only(self.home.to_str().unwrap()).unwrap(),
            G,
        )
        .snapshot(None)
        .unwrap()
        .get(&self.id)
        .unwrap()
        .clone()
    }
    fn mini_snapshot(&self, name: &str) -> seeds::model::Snapshot {
        MiniBackend::new(MiniQuipu::open_recorded(&self.mini(name)).unwrap(), G)
            .snapshot(None)
            .unwrap()
    }
    fn mini_head(&self, name: &str) -> i64 {
        MiniBackend::new(MiniQuipu::open_recorded(&self.mini(name)).unwrap(), G)
            .store()
            .latest_tx_id()
            .unwrap()
    }
    /// A stand-in `quipu` executable: `status` reports a head, `receipt`
    /// knows nothing, and `merge` runs `merge_body`.
    fn quipu_script(&self, merge_body: &str) -> PathBuf {
        let path = self.dir.path().join("quipu-stand-in");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\ncase \"$2\" in\n\
                 status) echo '{{\"outcome\":\"OK\",\"mini_head\":{{\"store_id\":\"urn:x:mini\",\"log_epoch\":\"urn:x:epoch\",\"tx\":9}}}}' ;;\n\
                 receipt) echo '{{\"outcome\":\"ERROR\",\"error\":{{\"code\":\"receipt-unknown\"}}}}'; exit 75 ;;\n\
                 merge) {merge_body} ;;\n\
                 *) exit 2 ;;\nesac\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
}

/// Provenance sources of every home write of `id`.
fn home_sources(home: &Path, id: &str) -> Vec<String> {
    let store = Store::open_read_only(home.to_str().unwrap()).unwrap();
    let pg = store
        .committed_graph_id(&vocab::provenance_graph(G))
        .unwrap()
        .unwrap();
    let facts = store
        .facts_as_of_in_graph(
            &quipu::store::AsOf {
                tx: None,
                valid_at: None,
            },
            pg,
        )
        .unwrap();
    let item = quipu::types::Value::Ref(store.lookup(&vocab::item_iri(id)).unwrap().unwrap());
    let writers: Vec<i64> = facts
        .iter()
        .filter(|f| store.resolve(f.attribute).unwrap() == vocab::seeds("wrote") && f.value == item)
        .map(|f| f.entity)
        .collect();
    facts
        .iter()
        .filter(|f| {
            writers.contains(&f.entity)
                && store.resolve(f.attribute).unwrap() == vocab::seeds("source")
        })
        .filter_map(|f| match &f.value {
            quipu::types::Value::Str(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn two_agents_cannot_both_hold_a_claim() {
    let f = Fixture::new(&["a", "b"]);
    let (code, v, err) = f.sd("a", None, &["update", &f.id, "--claim"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["mode"], "mini-live");
    assert_eq!(v["live"]["applied"], "home");
    let home = f.home_seed();
    assert_eq!(
        (home.assignee.as_deref(), home.status.as_str()),
        (Some("a"), "in_progress")
    );
    // The claimant's mini follows home exactly.
    assert_eq!(f.mini_snapshot("a").get(&f.id).unwrap(), &home);
    assert!(home_sources(&f.home, &f.id)
        .iter()
        .any(|s| s.contains(";live-mini=a@")));
    // b's mini still shows it unclaimed; home refuses, and b writes nothing.
    assert_eq!(f.mini_snapshot("b").get(&f.id).unwrap().assignee, None);
    let (home_before, mini_before) = (f.home_head(), f.mini_head("b"));
    let (code, v, _) = f.sd("b", None, &["update", &f.id, "--claim"]);
    assert_eq!(code, 4, "conflict exit expected: {v}");
    assert_eq!(f.home_head(), home_before, "the loser wrote at home");
    assert_eq!(f.mini_head("b"), mini_before, "the loser's mini changed");
    assert_eq!(f.home_seed().assignee.as_deref(), Some("a"));
}

#[test]
fn narrative_stays_a_local_proposal_and_actionable_fields_go_home() {
    let f = Fixture::new(&["a"]);
    let before = f.home_head();
    let (code, v, err) = f.sd("a", None, &["update", &f.id, "--notes", "halfway"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["live"], "mini-proposal");
    assert_eq!(f.home_head(), before);
    assert_eq!(f.home_seed().notes, None);
    assert_eq!(
        f.mini_snapshot("a").get(&f.id).unwrap().notes.as_deref(),
        Some("halfway")
    );
    let (code, v, _) = f.sd("a", None, &["comments", "add", &f.id, "plain progress"]);
    assert_eq!((code, v["live"].clone()), (0, json!("mini-proposal")));
    assert_eq!(f.home_head(), before);
    // A comment that asks, and a priority change, go home.
    let (code, v, _) = f.sd("a", None, &["comments", "add", &f.id, "who reviews this?"]);
    assert_eq!(
        (code, v["live"]["applied"].clone()),
        (0, json!("home")),
        "{v}"
    );
    let (code, v, _) = f.sd("a", None, &["update", &f.id, "--priority", "0"]);
    assert_eq!(code, 0, "{v}");
    let home = f.home_seed();
    assert_eq!(home.priority, 0);
    // The mini kept its pending narrative while following home.
    let local = f.mini_snapshot("a");
    let ls = local.get(&f.id).unwrap();
    assert_eq!((ls.priority, ls.revision), (0, home.revision));
    assert_eq!(ls.notes.as_deref(), Some("halfway"));
    assert_eq!(home.notes, None);
}

#[test]
fn live_flags_refuse_without_descriptor_or_with_a_foreign_home() {
    let f = Fixture::new(&["a"]);
    let out = Command::new(env!("CARGO_BIN_EXE_sd"))
        .arg("--mini")
        .arg(f.mini("a"))
        .arg("--mini-home")
        .arg(&f.home)
        .args(["--graph", G, "count"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let other = Fixture::new(&[]);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sd"));
    let out = cmd
        .arg("--mini")
        .arg(f.mini("a"))
        .arg("--mini-descriptor")
        .arg(f.dir.path().join("a.json"))
        .arg("--mini-home")
        .arg(&other.home)
        .args([
            "--graph", G, "--actor", "a", "--json", "update", &f.id, "--claim",
        ])
        .env("HOME", f.dir.path())
        .env("XDG_CONFIG_HOME", f.dir.path())
        .env_remove("SEEDS_QUIPU_URL")
        .env_remove("SEEDS_QUIPU_STORE")
        .env_remove("SEEDS_GRAPH")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(f.home_seed().assignee, None);
}

#[test]
fn held_merge_keeps_the_item_in_progress() {
    let f = Fixture::new(&["a"]);
    assert_eq!(f.sd("a", None, &["update", &f.id, "--claim"]).0, 0);
    let quipu = f.quipu_script("echo '{\"outcome\":\"HELD\",\"holds\":[{\"slot\":1}]}'; exit 38");
    let before = f.home_head();
    let (code, v, _) = f.sd("a", Some(&quipu), &["close", &f.id, "--reason", "done"]);
    assert_eq!(code, 4, "{v}");
    assert!(v.to_string().contains("held"), "{v}");
    assert_eq!(f.home_head(), before);
    let home = f.home_seed();
    assert_eq!(
        (home.status.as_str(), home.assignee.as_deref()),
        ("in_progress", Some("a"))
    );
}

#[test]
fn crash_between_local_close_and_merge_leaves_proposal_and_a_home_claim_naming_the_mini() {
    let f = Fixture::new(&["a"]);
    assert_eq!(f.sd("a", None, &["update", &f.id, "--claim"]).0, 0);
    assert_eq!(
        f.sd("a", None, &["update", &f.id, "--notes", "halfway"]).0,
        0
    );
    // The merge step kills sd itself: a real crash, not an error return.
    let quipu = f.quipu_script("kill -9 $PPID; sleep 5");
    let before = f.home_head();
    let (code, _, _) = f.sd("a", Some(&quipu), &["close", &f.id, "--reason", "shipped"]);
    assert_eq!(code, -1, "sd must have died by signal");
    let local = f.mini_snapshot("a");
    assert_eq!(local.get(&f.id).unwrap().notes.as_deref(), Some("halfway"));
    assert_eq!(f.home_head(), before);
    let home = f.home_seed();
    assert_eq!(home.notes, None);
    assert_eq!(
        (home.status.as_str(), home.assignee.as_deref()),
        ("in_progress", Some("a"))
    );
    assert!(home_sources(&f.home, &f.id)
        .iter()
        .any(|s| s.contains(";live-mini=a@")));
}

#[test]
fn reads_use_the_mini_view() {
    let f = Fixture::new(&["a"]);
    let before = f.home_head();
    let (code, v, _) = f.sd("a", None, &["show", &f.id]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["mode"], "mini-live");
    assert_eq!(v["live"], "mini");
    assert_eq!(f.home_head(), before);
}

#[test]
fn a_live_create_lands_at_home_and_in_the_mini() {
    let f = Fixture::new(&["a"]);
    let (code, v, err) = f.sd("a", None, &["create", "new work"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["live"]["applied"], "home", "{v}");
    let home = QuipuBackend::read_only(Store::open_read_only(f.home.to_str().unwrap()).unwrap(), G)
        .snapshot(None)
        .unwrap();
    let created = home.seeds.values().find(|s| s.title == "new work").unwrap();
    assert_eq!(f.mini_snapshot("a").get(&created.id).unwrap(), created);
}
