//! Crew mail is written to window graphs and never seen by the board.
#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::unwrap_used)]

use seeds::backend::{Backend, Claims, Ctx};
use seeds::engine::{self, CreateReq};
use seeds::message::{message_id, window_graph, Message};
use seeds::quipu_backend::QuipuBackend;

const GRAPH: &str = "https://seeds.local/project/sd";

fn ctx(now: &str) -> Ctx {
    Ctx {
        now: now.into(),
        actor: "grant".into(),
        prefix: "sd".into(),
        claims: Claims::default(),
    }
}

fn msg(key: &str, to: &str, at: &str, text: &str) -> Message {
    Message {
        id: message_id(Some(key), to, at, text),
        recipient: to.into(),
        sender: Some("grant".into()),
        sent_at: at.into(),
        text: text.into(),
        kind: "note".into(),
        delivery_key: Some(key.into()),
        about: vec![],
        read_at: None,
    }
}

#[test]
fn messages_land_in_their_week_window_and_never_on_the_board() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let c = ctx("2026-11-02T04:00:00Z");
    engine::create(
        &mut b,
        &c,
        &CreateReq {
            title: "real work".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let before = b.snapshot(None).unwrap();

    let at = "2026-11-02T04:00:00Z";
    let w = window_graph(GRAPH, at).unwrap();
    assert_eq!(w, format!("{GRAPH}/messages/2026-W45"));
    let m1 = msg("k1", "wu", at, "hello wu");
    let m2 = msg("k2", "tim", at, "hello tim");
    assert!(b.message_send(&c, &w, &m1, "st inbox").unwrap().0);
    assert!(b.message_send(&c, &w, &m2, "st inbox").unwrap().0);

    // Idempotent on the id (same delivery key): nothing is rewritten.
    assert!(!b.message_send(&c, &w, &m1, "st inbox").unwrap().0);

    let wu = b.messages(std::slice::from_ref(&w), Some("wu")).unwrap();
    assert_eq!(wu, vec![m1.clone()]);
    assert_eq!(b.messages(std::slice::from_ref(&w), None).unwrap().len(), 2);
    // A window that does not exist holds nothing.
    let empty = window_graph(GRAPH, "2026-10-01T00:00:00Z").unwrap();
    assert!(b.messages(&[empty], None).unwrap().is_empty());

    // The board snapshot is unchanged: no seed, no comment from the mail.
    let after = b.snapshot(None).unwrap();
    assert_eq!(before.seeds.len(), after.seeds.len());
    assert_eq!(before.comments.len(), after.comments.len());
    assert!(after.seeds.values().all(|s| !s.title.contains("hello")));
}

#[test]
fn a_message_outside_a_window_or_malformed_is_refused_and_nothing_written() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let c = ctx("2026-11-02T04:00:00Z");
    let at = "2026-11-02T04:00:00Z";
    let m = msg("k1", "wu", at, "hello");
    for bad in [
        GRAPH.to_string(),
        format!("{GRAPH}#seeds-ephemeral"),
        "https://seeds.local/project/other/messages/2026-W45".to_string(),
    ] {
        assert!(b.message_send(&c, &bad, &m, "st inbox").is_err(), "{bad}");
    }
    let w = window_graph(GRAPH, at).unwrap();
    let mut empty = m.clone();
    empty.text = String::new();
    assert!(b.message_send(&c, &w, &empty, "st inbox").is_err());
    assert!(b.messages(&[w], None).unwrap().is_empty());
}

#[test]
fn a_read_mark_is_written_once_and_listing_reports_it() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let at = "2026-11-02T04:00:00Z";
    let w = window_graph(GRAPH, at).unwrap();
    let m = msg("k1", "wu", at, "hello");
    b.message_send(&ctx(at), &w, &m, "st inbox").unwrap();
    assert!(b.messages(std::slice::from_ref(&w), Some("wu")).unwrap()[0]
        .read_at
        .is_none());
    assert!(b
        .message_mark_read(&ctx("2026-11-02T05:00:00Z"), &w, &m.id)
        .unwrap());
    assert!(!b
        .message_mark_read(&ctx("2026-11-02T06:00:00Z"), &w, &m.id)
        .unwrap());
    let got = b.messages(std::slice::from_ref(&w), Some("wu")).unwrap();
    assert_eq!(got[0].read_at.as_deref(), Some("2026-11-02T05:00:00Z"));
    assert!(b.message_mark_read(&ctx(at), &w, "msg-nope").is_err());
}

#[test]
fn same_key_retry_across_iso_week_keeps_one_original_message() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let first_at = "2026-11-01T23:59:59Z";
    let retry_at = "2026-11-02T00:00:01Z";
    let first_window = window_graph(GRAPH, first_at).unwrap();
    let retry_window = window_graph(GRAPH, retry_at).unwrap();
    assert_ne!(first_window, retry_window);
    let first = msg("week-boundary", "wu", first_at, "one delivery");
    let retry = msg("week-boundary", "wu", retry_at, "one delivery");
    assert_eq!(first.id, retry.id);
    assert!(
        b.message_send(&ctx(first_at), &first_window, &first, "test")
            .unwrap()
            .0
    );
    assert!(
        !b.message_send(&ctx(retry_at), &retry_window, &retry, "test")
            .unwrap()
            .0
    );
    assert_eq!(
        b.messages(&[first_window, retry_window], Some("wu"))
            .unwrap(),
        vec![first]
    );
    assert!(b.snapshot(None).unwrap().seeds.is_empty());
}

#[test]
fn binding_keeps_original_receipt_after_read_and_beyond_recent_windows() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let at = "2026-11-01T23:59:59Z";
    let window = window_graph(GRAPH, at).unwrap();
    let first = msg("retained", "wu", at, "original");
    b.message_send(&ctx(at), &window, &first, "test").unwrap();
    b.message_mark_read(&ctx("2026-11-02T01:00:00Z"), &window, &first.id)
        .unwrap();
    let retry_at = "2027-01-04T00:00:01Z";
    let retry_window = window_graph(GRAPH, retry_at).unwrap();
    let retry = msg("retained", "wu", retry_at, "original");
    assert!(
        !b.message_send(&ctx(retry_at), &retry_window, &retry, "test")
            .unwrap()
            .0
    );
    let (bound, receipt) = b.message_receipt(&first.id).unwrap().unwrap();
    assert_eq!(bound, window);
    assert_eq!(receipt.sent_at, at);
    assert!(receipt.read_at.is_some());
    for changed in [
        msg("retained", "tim", retry_at, "original"),
        msg("retained", "wu", retry_at, "changed"),
    ] {
        assert!(b
            .message_send(&ctx(retry_at), &retry_window, &changed, "test")
            .is_err());
    }
    assert!(b.messages(&[retry_window], None).unwrap().is_empty());
}

#[test]
fn unavailable_original_payload_never_releases_a_delivery_key() {
    use quipu::store::Datum;
    use quipu::types::Op;
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let at = "2026-11-01T23:59:59Z";
    let w = window_graph(GRAPH, at).unwrap();
    let m = msg("unavailable", "wu", at, "retain binding");
    b.message_send(&ctx(at), &w, &m, "test").unwrap();
    let store = b.store_mut();
    let e = store
        .lookup(&seeds::message::message_iri(&m.id))
        .unwrap()
        .unwrap();
    let g = store.lookup(&w).unwrap().unwrap();
    let datums: Vec<_> = store
        .entity_facts_in_graph(e, g)
        .unwrap()
        .into_iter()
        .map(|f| Datum {
            entity: e,
            attribute: f.attribute,
            value: f.value,
            valid_from: at.into(),
            valid_to: None,
            op: Op::Retract,
        })
        .collect();
    store
        .transact_graph_batches(
            &[(g, datums)],
            at,
            Some("test"),
            Some("unavailable payload fixture"),
        )
        .unwrap();
    assert!(b.message_receipt(&m.id).is_err());
    let later = "2027-01-04T00:00:01Z";
    let retry = msg("unavailable", "wu", later, "retain binding");
    let new = window_graph(GRAPH, later).unwrap();
    assert!(b.message_send(&ctx(later), &new, &retry, "test").is_err());
    assert!(b.messages(&[new], None).unwrap().is_empty());
}

#[test]
fn all_live_windows_include_old_unread_and_exclude_other_projects() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = msg("old", "wu", "2025-12-22T10:00:00Z", "old unread");
    let new = msg("new", "wu", "2026-11-02T10:00:00Z", "new unread");
    for m in [&old, &new] {
        let w = window_graph(GRAPH, &m.sent_at).unwrap();
        b.message_send(&ctx(&m.sent_at), &w, m, "test").unwrap();
    }
    b.store_mut()
        .graph_create("https://example.org/other/messages/2025-W52")
        .unwrap();
    let recent = seeds::message::recent_windows(GRAPH, &new.sent_at, 2).unwrap();
    assert_eq!(b.messages(&recent, Some("wu")).unwrap(), vec![new.clone()]);
    let live = b.message_windows().unwrap();
    assert_eq!(live.len(), 2);
    assert_eq!(
        b.messages(&live, Some("wu")).unwrap(),
        vec![old.clone(), new]
    );
    let w = window_graph(GRAPH, &old.sent_at).unwrap();
    assert!(b
        .message_mark_read(&ctx("2026-11-02T10:00:00Z"), &w, &old.id)
        .unwrap());
    assert!(b.messages(&live, Some("wu")).unwrap()[0].read_at.is_some());
}

// Model legacy mail by removing only the binding in a private in-memory store.
fn retract_fixture_facts(b: &mut QuipuBackend, graph: &str, iri: &str, predicate: Option<&str>) {
    use quipu::store::Datum;
    use quipu::types::Op;
    let store = b.store_mut();
    let e = store.lookup(iri).unwrap().unwrap();
    let g = store.lookup(graph).unwrap().unwrap();
    let facts = store.entity_facts_in_graph(e, g).unwrap();
    let datums: Vec<_> = facts
        .into_iter()
        .filter(|f| predicate.is_none_or(|p| store.resolve(f.attribute).unwrap() == p))
        .map(|f| Datum {
            entity: e,
            attribute: f.attribute,
            value: f.value,
            valid_from: "2026-11-13T01:00:00Z".into(),
            valid_to: None,
            op: Op::Retract,
        })
        .collect();
    store
        .transact_graph_batches(
            &[(g, datums)],
            "2026-11-13T01:00:00Z",
            Some("fixture"),
            Some("legacy mail fixture"),
        )
        .unwrap();
}

#[test]
fn exact_legacy_lookup_ignores_bad_neighbour_and_preserves_window_scope() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let at = "2026-11-13T00:00:00Z";
    let w = window_graph(GRAPH, at).unwrap();
    let good = msg("legacy-good", "wu", at, "good");
    let bad = msg("legacy-bad", "wu", at, "bad");
    for m in [&good, &bad] {
        b.message_send(&ctx(at), &w, m, "test").unwrap();
        retract_fixture_facts(
            &mut b,
            &seeds::message::binding_graph(GRAPH),
            &seeds::message::message_iri(&m.id),
            None,
        );
    }
    retract_fixture_facts(
        &mut b,
        &w,
        &seeds::message::message_iri(&bad.id),
        Some("https://schema.org/recipient"),
    );
    assert!(b.messages(std::slice::from_ref(&w), None).is_err());
    assert_eq!(
        b.message_lookup(std::slice::from_ref(&w), &good.id)
            .unwrap(),
        Some((w.clone(), good.clone()))
    );
    let error = b
        .message_lookup(std::slice::from_ref(&w), &bad.id)
        .unwrap_err();
    assert!(error.message.contains(&bad.id));
    let other = window_graph(GRAPH, "2026-11-01T00:00:00Z").unwrap();
    assert!(b.message_lookup(&[other], &good.id).unwrap().is_none());
    assert!(b
        .message_lookup(std::slice::from_ref(&w), "msg-x> ?p ?o")
        .is_err());
    // Reading still marks just the resolved target, never the bad neighbour.
    assert!(b.message_mark_read(&ctx(at), &w, &good.id).unwrap());
    assert!(b
        .message_lookup(&[w], &good.id)
        .unwrap()
        .unwrap()
        .1
        .read_at
        .is_some());
}

#[test]
fn exact_lookup_retains_binding_scope_and_dangling_binding_errors() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let at = "2026-11-13T00:00:00Z";
    let w = window_graph(GRAPH, at).unwrap();
    let m = msg("bound-lookup", "wu", at, "bound");
    b.message_send(&ctx(at), &w, &m, "test").unwrap();
    assert_eq!(
        b.message_lookup(std::slice::from_ref(&w), &m.id).unwrap(),
        Some((w.clone(), m.clone()))
    );
    let other = window_graph(GRAPH, "2026-11-01T00:00:00Z").unwrap();
    assert!(b.message_lookup(&[other], &m.id).unwrap().is_none());
    retract_fixture_facts(&mut b, &w, &seeds::message::message_iri(&m.id), None);
    assert!(b.message_lookup(&[w], &m.id).is_err());
}

#[test]
fn messages_older_than_the_ttl_drop_out_of_live_reads_but_stay_stored() {
    // aegis-9qx: expiry is derived from the send time at read time. Nothing is
    // written or deleted; an audit read still sees the old message.
    use seeds::message::{ttl_cutoff, windows_since, DEFAULT_TTL_SECS};
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old_at = "2026-11-12T09:00:00Z";
    let new_at = "2026-11-19T09:00:00Z";
    let old = msg("ttl-old", "wu", old_at, "old news");
    let new = msg("ttl-new", "wu", new_at, "fresh");
    let old_w = window_graph(GRAPH, old_at).unwrap();
    let new_w = window_graph(GRAPH, new_at).unwrap();
    b.message_send(&ctx(old_at), &old_w, &old, "st inbox")
        .unwrap();
    b.message_send(&ctx(new_at), &new_w, &new, "st inbox")
        .unwrap();

    let now = "2026-11-20T06:00:00Z";
    let cutoff = ttl_cutoff(now, DEFAULT_TTL_SECS).unwrap();
    let live = windows_since(GRAPH, now, &cutoff).unwrap();
    assert_eq!(live, vec![new_w.clone(), old_w.clone()]);

    let ids = |l: seeds::message::Listing| l.messages.into_iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(
        ids(b
            .message_listing_since(&live, Some("wu"), Some(&cutoff))
            .unwrap()),
        vec![new.id.clone()]
    );
    // No cutoff: the same windows still hold both, unchanged.
    assert_eq!(
        ids(b.message_listing_since(&live, Some("wu"), None).unwrap()),
        vec![old.id.clone(), new.id.clone()]
    );
    // The expired message is still reachable by exact id.
    assert!(b.message_lookup(&[old_w], &old.id).unwrap().is_some());
}

#[test]
fn bounded_inbox_counts_all_unread_and_ack_guards_the_recipient() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let c = ctx("2026-11-02T04:00:00Z");
    let w = window_graph(GRAPH, &c.now).unwrap();
    let a = msg("page-a", "reader", &c.now, "first");
    let z = msg("page-z", "reader", "2026-11-02T04:01:00Z", "second");
    for m in [&a, &z, &msg("other", "elsewhere", &c.now, "private")] {
        b.message_send(&c, &w, m, "test").unwrap();
    }
    let page = b
        .message_inbox(std::slice::from_ref(&w), "reader", None, 1)
        .unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.messages, vec![(w.clone(), a.clone())]);
    assert!(!b.message_ack(&c, &w, &a.id, "elsewhere").unwrap());
    assert_eq!(
        b.message_inbox(std::slice::from_ref(&w), "reader", None, 1)
            .unwrap()
            .total,
        2
    );
    assert!(b.message_ack(&c, &w, &a.id, "reader").unwrap());
    assert!(!b
        .message_ack(&ctx("2026-11-03T00:00:00Z"), &w, &a.id, "reader")
        .unwrap());
    let page = b
        .message_inbox(std::slice::from_ref(&w), "reader", None, 1)
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.messages[0].1, z);
    assert!(b.message_inbox(&[w], "reader", None, 0).is_err());
}
