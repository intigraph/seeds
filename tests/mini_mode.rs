#![cfg(feature = "native")]
// Native integration fixture opens disposable files and drives the sd binary.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
use quipu::{
    graph_catalog::{Budget, GraphSetCatalog, Route},
    store::graph_owner::mini_fork::{
        local::{materialize_on_legacy, MaterializeSpec, MiniQuipu, StoreCursor},
        MemberRole, MiniForkMember, DEFAULT_BASE_ROW_BUDGET,
    },
    Store,
};
use seeds::{
    backend::{Backend, Ctx, SeedWrite, WriteBatch},
    engine::{self, CreateReq},
    mini_backend::MiniBackend,
    quipu_backend::QuipuBackend,
    vocab,
};
use std::{path::PathBuf, process::Command};
const G: &str = "urn:mini:project";
const REF: &str = "urn:mini:reference";
const NOW: &str = "2026-12-01T00:00:00Z";
fn ctx() -> Ctx {
    Ctx {
        now: NOW.into(),
        actor: "local-writer".into(),
        prefix: "mini".into(),
        claims: Default::default(),
    }
}
struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    mini: PathBuf,
}
impl Fixture {
    fn new(provenance: MemberRole) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let home = dir.path().join("home.db");
        let mini = dir.path().join("mini.db");
        let pg = vocab::provenance_graph(G);
        let eph = vocab::ephemeral_graph(G);
        let graphs = [G, pg.as_str(), eph.as_str(), REF];
        {
            let store = Store::open(home.to_str().unwrap()).unwrap();
            let mut b = QuipuBackend::writable(store, G).unwrap();
            engine::create(
                &mut b,
                &ctx(),
                &CreateReq {
                    title: "home item".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            for graph in graphs {
                b.store().graph_create(graph).unwrap();
            }
        }
        Store::adopt(home.to_str().unwrap()).unwrap();
        let mut store = Store::open(home.to_str().unwrap()).unwrap();
        let id = store.store_id().unwrap();
        let catalog = GraphSetCatalog::new(
            1,
            &id,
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
                store_id: id,
                log_epoch: store.log_epoch().unwrap(),
                generation: 1,
                policy: "fixture".into(),
            },
            std::iter::once(quipu::schema::ROOT_GRAPH_IRI.to_owned())
                .chain(graphs.iter().map(|g| (*g).into()))
                .collect(),
        )
        .unwrap();
        let spec = MaterializeSpec {
            base_row_budget: DEFAULT_BASE_ROW_BUDGET,
            name: "agent".into(),
            created_at: NOW.into(),
            members: graphs
                .iter()
                .map(|g| MiniForkMember {
                    iri: (*g).into(),
                    role: if *g == REF {
                        MemberRole::Reference
                    } else if *g == pg {
                        provenance
                    } else {
                        MemberRole::Writable
                    },
                })
                .collect(),
        };
        drop(materialize_on_legacy(&catalog, &mut store, &spec, &mini).unwrap());
        drop(store);
        Self {
            _dir: dir,
            home,
            mini,
        }
    }
    fn backend(&self, graph: &str) -> MiniBackend {
        MiniBackend::new(MiniQuipu::open_recorded(&self.mini).unwrap(), graph)
    }
    fn cli(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_sd"))
            .args([
                "--mini",
                self.mini.to_str().unwrap(),
                "--graph",
                G,
                "--actor",
                "local-writer",
                "--json",
            ])
            .args(args)
            .current_dir(self._dir.path())
            .env("HOME", self._dir.path())
            .env("XDG_CONFIG_HOME", self._dir.path())
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_QUIPU_STORE")
            .env_remove("SEEDS_GRAPH")
            .output()
            .unwrap()
    }
}
#[test]
fn cli_proposals_preserve_home_and_share_one_transaction_with_provenance() {
    let f = Fixture::new(MemberRole::Writable);
    let before = std::fs::read(&f.home).unwrap();
    let initial_head = f.backend(G).store().latest_tx_id().unwrap();
    let create = f.cli(&["create", "local proposal"]);
    assert!(
        create.status.success(),
        "{}",
        String::from_utf8_lossy(&create.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&create.stdout).unwrap();
    assert_eq!(value["mode"], "mini-proposal");
    assert!(value["store_id"].is_string());
    assert!(value["base_cut"].is_object());
    let b = f.backend(G);
    let snap = b.snapshot(None).unwrap();
    let seed = snap
        .seeds
        .values()
        .find(|s| s.title == "local proposal")
        .unwrap()
        .clone();
    let tx = b.store().latest_tx_id().unwrap();
    assert_eq!(tx, initial_head + 1);
    for graph in [G.to_owned(), vocab::provenance_graph(G)] {
        let g = b.store().committed_graph_id(&graph).unwrap().unwrap();
        assert!(b
            .store()
            .facts_as_of_in_graph(
                &quipu::store::AsOf {
                    tx: None,
                    valid_at: None
                },
                g
            )
            .unwrap()
            .iter()
            .any(|fact| fact.tx == tx));
    }
    let pg = b
        .store()
        .committed_graph_id(&vocab::provenance_graph(G))
        .unwrap()
        .unwrap();
    let facts = b
        .store()
        .facts_as_of_in_graph(
            &quipu::store::AsOf {
                tx: None,
                valid_at: None,
            },
            pg,
        )
        .unwrap();
    assert!(facts
        .iter()
        .any(|fact| fact.value == quipu::types::Value::Str("local-writer".into())));
    drop(b);
    for args in [
        vec!["update", seed.id.as_str(), "--title", "updated"],
        vec!["comments", "add", seed.id.as_str(), "local comment"],
        vec!["update", seed.id.as_str(), "--claim"],
    ] {
        let before = f.backend(G).store().latest_tx_id().unwrap();
        let o = f.cli(&args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let b = f.backend(G);
        let tx = b.store().latest_tx_id().unwrap();
        assert_eq!(tx, before + 1, "one local transaction per command");
        for graph in [G.to_owned(), vocab::provenance_graph(G)] {
            let g = b.store().committed_graph_id(&graph).unwrap().unwrap();
            assert!(b
                .store()
                .facts_as_of_in_graph(
                    &quipu::store::AsOf {
                        tx: None,
                        valid_at: None
                    },
                    g,
                )
                .unwrap()
                .iter()
                .any(|fact| fact.tx == tx));
        }
    }
    let b = f.backend(G);
    let head = b.store().latest_tx_id().unwrap();
    let mut stale = seed;
    stale.title = "stale".into();
    let rev = stale.revision;
    let mut b = b;
    assert!(b
        .commit(
            &WriteBatch {
                seeds: vec![SeedWrite {
                    seed: stale,
                    expected_revision: Some(rev)
                }],
                ..Default::default()
            },
            &ctx()
        )
        .is_err());
    assert_eq!(b.store().latest_tx_id().unwrap(), head);
    drop(b);
    for args in [vec!["sync"], vec!["sync", "--push-only"]] {
        let o = f.cli(&args);
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stdout).contains("quipu mini merge"));
        assert_eq!(f.backend(G).store().latest_tx_id().unwrap(), head);
    }
    assert_eq!(std::fs::read(&f.home).unwrap(), before);
}
#[test]
fn provenance_reference_refusal_is_atomic_and_foreign_cursor_refuses() {
    let f = Fixture::new(MemberRole::Reference);
    let mut b = f.backend(G);
    let head = b.store().latest_tx_id().unwrap();
    assert!(engine::create(
        &mut b,
        &ctx(),
        &CreateReq {
            title: "must not appear".into(),
            ..Default::default()
        }
    )
    .is_err());
    assert_eq!(b.store().latest_tx_id().unwrap(), head);
    assert!(!b
        .snapshot(None)
        .unwrap()
        .seeds
        .values()
        .any(|s| s.title == "must not appear"));
    let mut cursor = StoreCursor::head(b.store()).unwrap();
    cursor.store_id = "foreign".into();
    assert!(b.admit_cursor(&cursor).is_err());
    assert_eq!(b.store().latest_tx_id().unwrap(), head);
}
#[test]
fn reference_nonmember_shape_drift_and_identity_collision_refuse() {
    let f = Fixture::new(MemberRole::Writable);
    for graph in [REF, "urn:nonmember"] {
        let mut b = f.backend(graph);
        let head = b.store().latest_tx_id().unwrap();
        assert!(engine::create(
            &mut b,
            &ctx(),
            &CreateReq {
                title: "refused".into(),
                ..Default::default()
            }
        )
        .is_err());
        assert_eq!(b.store().latest_tx_id().unwrap(), head);
    }
    let mut b = f.backend(G);
    let seed = b
        .snapshot(None)
        .unwrap()
        .seeds
        .values()
        .next()
        .unwrap()
        .clone();
    let head = b.store().latest_tx_id().unwrap();
    assert!(b
        .commit(
            &WriteBatch {
                seeds: vec![SeedWrite {
                    seed,
                    expected_revision: None
                }],
                ..Default::default()
            },
            &ctx()
        )
        .is_err());
    assert_eq!(b.store().latest_tx_id().unwrap(), head);
    drop(b);
    let mut store = Store::open(f.mini.to_str().unwrap()).unwrap();
    store.load_shapes("changed","@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:new-shape> a sh:NodeShape ; sh:targetClass <urn:new> .",NOW).unwrap();
    drop(store);
    let mut b = f.backend(G);
    let head = b.store().latest_tx_id().unwrap();
    assert!(engine::create(
        &mut b,
        &ctx(),
        &CreateReq {
            title: "drift refused".into(),
            ..Default::default()
        }
    )
    .is_err());
    assert_eq!(b.store().latest_tx_id().unwrap(), head);
}
