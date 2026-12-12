//! Push-reader bootstrap (replay_load) cost on a synthetic board cut.
//! `SEEDS_BOOTSTRAP_FACTS=200000 cargo test --release --test bootstrap_bench -- --ignored --nocapture`
#![cfg(feature = "native")]
#![allow(clippy::unwrap_used)]
#![allow(clippy::disallowed_methods)]

use quipu::applier::Outcome;
use quipu::asof_share::{self, Limits, Request};
use quipu::signing::SigningIdentity;
use quipu::store::Datum;
use quipu::types::{Op, Value};
use ring::signature::Ed25519KeyPair;
use seeds::native::stream_projection::StreamBoard;
use seeds::projection::SourceBinding;
use seeds::quipu_backend::QuipuBackend;
use seeds::vocab;
use std::sync::Arc;
use std::time::Instant;

const GRAPH: &str = "urn:test:push-board";

#[test]
#[ignore = "benchmark: run explicitly"]
fn bootstrap_cost() {
    let n: usize = std::env::var("SEEDS_BOOTSTRAP_FACTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let mut source = QuipuBackend::in_memory(GRAPH).unwrap();
    source
        .store()
        .graph_create(&vocab::ephemeral_graph(GRAPH))
        .unwrap();
    let g = source.store().graph_create(GRAPH).unwrap();
    // Real seed facts: one created seed's current facts, cloned per entity.
    let ctx = seeds::backend::Ctx {
        now: "2026-10-25T00:00:00Z".into(),
        actor: "fixture".into(),
        prefix: "sd".into(),
        claims: Default::default(),
    };
    let template = seeds::engine::create(
        &mut source,
        &ctx,
        &seeds::engine::CreateReq {
            title: "template seed with a realistic title".into(),
            description: Some("A description of the work. ".repeat(8)),
            assignee: Some("worker".into()),
            labels: vec!["repo:example/one".into(), "area:reader".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .0
    .id;
    let facts = source.store().current_facts_in_graph(g).unwrap();
    let mut entities: Vec<i64> = facts.iter().map(|f| f.entity).collect();
    entities.sort_unstable();
    entities.dedup();
    let names: Vec<String> = entities
        .iter()
        .map(|e| source.store().resolve(*e).unwrap())
        .collect();
    eprintln!(
        "template {template}: {} facts on {} entities",
        facts.len(),
        entities.len()
    );
    let started = Instant::now();
    let mut written = facts.len();
    let mut copy = 0usize;
    while written < n {
        let mut batch = Vec::new();
        while batch.len() < 10_000 && written + batch.len() < n {
            copy += 1;
            let ids: Vec<i64> = names
                .iter()
                .map(|iri| source.store().intern(&format!("{iri}-c{copy}")).unwrap())
                .collect();
            let map = |e: i64| entities.binary_search(&e).map_or(e, |i| ids[i]);
            for f in &facts {
                let value = match &f.value {
                    Value::Ref(r) => Value::Ref(map(*r)),
                    Value::Str(s) if s.contains(&template) => {
                        Value::Str(s.replace(&template, &format!("{template}-c{copy}")))
                    }
                    v => v.clone(),
                };
                batch.push(Datum {
                    entity: map(f.entity),
                    attribute: f.attribute,
                    value,
                    valid_from: f.valid_from.clone(),
                    valid_to: f.valid_to.clone(),
                    op: Op::Assert,
                });
            }
        }
        written += batch.len();
        source
            .store_mut()
            .transact_to_graph(&batch, "2026-10-25T00:00:00Z", None, None, g)
            .unwrap();
    }
    eprintln!("source {n} facts in {:?}", started.elapsed());
    let spool = tempfile::tempdir().unwrap();
    let mut graphs = vec![GRAPH.into(), vocab::ephemeral_graph(GRAPH)];
    graphs.sort();
    let request = Request {
        destination: quipu::share_scrub::ShareDestination::Outward,
        graphs,
        context_graphs: vec![],
        tx: None,
        expected_store_id: source.store().store_id().unwrap(),
    };
    let cut = asof_share::cut(source.store(), &request, spool.path(), &Limits::default()).unwrap();
    let parts = std::fs::read_to_string(&cut.spool).unwrap();
    eprintln!("cut: {} parts, {} bytes", cut.parts.parts, parts.len());
    let binding = SourceBinding {
        store_id: cut.manifest.source.store_id.clone(),
        log_epoch: cut.manifest.source.log_epoch.clone(),
        scope_digest: cut.manifest.scope_digest.clone(),
        policy_digest: cut.manifest.policy_digest.clone(),
    };
    let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let kp = Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
    let public = quipu::signing::public_key_hex(&kp);
    let key = Arc::new(SigningIdentity::new(kp, "fixture"));
    let signature = quipu::replica_manifest::sign_manifest(&cut.manifest, &key).unwrap();
    let begin = serde_json::json!({
        "source_tx": cut.manifest.watermark_tx, "parts": cut.parts.parts,
        "records": cut.parts.records, "bytes": cut.parts.bytes, "digest": cut.parts.digest,
        "source": cut.manifest.source, "manifest": cut.manifest,
        "manifest_sha256": cut.manifest_sha256, "manifest_signature": signature,
    })
    .to_string();
    let commit = serde_json::json!({
        "source_tx": cut.manifest.watermark_tx, "parts": cut.parts.parts,
        "records": cut.parts.records, "digest": cut.parts.digest,
        "source": cut.manifest.source, "manifest_sha256": cut.manifest_sha256,
    })
    .to_string();

    let started = Instant::now();
    let mut replica = StreamBoard::empty(GRAPH, cut.manifest.clone(), &binding, &public).unwrap();
    replica.apply_frame("quipu.asof.begin", &begin, 0).unwrap();
    let mut lap = Instant::now();
    for (i, line) in parts.lines().enumerate() {
        let o = replica.apply_frame("quipu.asof.part", line, 0).unwrap();
        assert!(matches!(o, Outcome::Buffered { .. }), "{o:?}");
        if (i + 1) % 20 == 0 {
            eprintln!("  part {} +{:?}", i + 1, lap.elapsed());
            lap = Instant::now();
        }
    }
    let o = replica
        .apply_frame("quipu.asof.commit", &commit, 0)
        .unwrap();
    assert!(matches!(o, Outcome::Bootstrapped { .. }), "{o:?}");
    eprintln!("bootstrap {n} facts in {:?}", started.elapsed());

    // Restart path: snapshot the replica to a file, then resume from it.
    let file = spool.path().join("replica.snapshot");
    let started = Instant::now();
    replica
        .snapshot(|image| std::fs::write(&file, image))
        .unwrap()
        .unwrap();
    let size = std::fs::metadata(&file).unwrap().len();
    eprintln!("snapshot {size} bytes written in {:?}", started.elapsed());
    let tx = replica.applied_source_tx();
    drop(replica);
    let started = Instant::now();
    let image = std::fs::read(&file).unwrap();
    let resumed =
        StreamBoard::resume(GRAPH, cut.manifest.clone(), &binding, &public, &image).unwrap();
    drop(image);
    eprintln!("resume from snapshot in {:?}", started.elapsed());
    assert_eq!(resumed.applied_source_tx(), tx);
    assert!(resumed.stream_request().is_ok());
}
