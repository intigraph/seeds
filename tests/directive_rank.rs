//! Directive ranking before pagination, using the actual embedded query engine.
#![allow(clippy::unwrap_used)]
use seeds::backend::{Backend, Ctx, WriteBatch};
use seeds::directive_rank::{links_of, links_query, Evidence, Links};
use seeds::engine::{self, CreateReq, ReadyReq};
use seeds::quipu_backend::QuipuBackend;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_test::wasm_bindgen_test as test;

const GRAPH: &str = "https://seeds.local/project/test";
fn ctx(n: u32) -> Ctx {
    Ctx {
        now: format!("2026-12-01T00:00:{n:02}Z"),
        actor: "tester".into(),
        prefix: "test".into(),
        claims: Default::default(),
    }
}
fn create(b: &mut QuipuBackend, n: u32, directive: bool, epic: bool) -> String {
    engine::create(
        b,
        &ctx(n),
        &CreateReq {
            title: format!("work {n}"),
            labels: if directive {
                vec!["stiwi-directive".into()]
            } else {
                vec![]
            },
            issue_type: Some(if epic { "epic".into() } else { "task".into() }),
            ..Default::default()
        },
    )
    .unwrap()
    .0
    .id
}
#[test]
fn directive_label_wins_before_limit_but_alternate_sort_keeps_age() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut b, 1, false, false);
    let linked = create(&mut b, 2, true, false);
    let req = ReadyReq {
        limit: Some(1),
        ..Default::default()
    };
    assert_eq!(
        engine::ready(&b, &ctx(3), &req, None).unwrap().issues[0].id,
        linked
    );
    let req = ReadyReq {
        sort: Some("oldest".into()),
        ..req
    };
    assert_eq!(
        engine::ready(&b, &ctx(3), &req, None).unwrap().issues[0].id,
        old
    );
}
#[test]
fn label_on_explicit_parent_outside_candidate_filter_is_inherited() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let _old = create(&mut b, 1, false, false);
    let parent = create(&mut b, 2, true, true);
    let child = create(&mut b, 3, false, false);
    engine::dep_add(&mut b, &ctx(4), &child, &parent, "parent-child").unwrap();
    let mut req = ReadyReq {
        limit: Some(1),
        ..Default::default()
    };
    req.filter.issue_type = Some("task".into());
    assert_eq!(
        engine::ready(&b, &ctx(5), &req, None).unwrap().issues[0].id,
        child
    );
}
struct Unavailable {
    inner: QuipuBackend,
    reads: std::cell::Cell<usize>,
}
impl Backend for Unavailable {
    fn snapshot(&self, at: Option<u64>) -> seeds::error::Result<seeds::model::Snapshot> {
        self.inner.snapshot(at)
    }
    fn ready_ids(&self, at: Option<u64>) -> seeds::error::Result<Vec<String>> {
        self.inner.ready_ids(at)
    }
    fn claims_of(&self, id: &str) -> seeds::error::Result<Vec<(u64, seeds::backend::Claims)>> {
        self.inner.claims_of(id)
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> seeds::error::Result<u64> {
        self.inner.commit(batch, ctx)
    }
    fn directive_rank_evidence(
        &self,
        _candidates: &[seeds::model::Seed],
    ) -> seeds::error::Result<Option<seeds::directive_rank::Evidence>> {
        self.reads.set(self.reads.get() + 1);
        Err(seeds::error::SdError::failed("unavailable"))
    }
}
#[test]
fn evidence_error_keeps_ready_successful_and_ordinary_order() {
    let mut inner = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut inner, 1, false, false);
    let _new = create(&mut inner, 2, true, false);
    let b = Unavailable {
        inner,
        reads: std::cell::Cell::new(0),
    };
    let page = engine::ready(&b, &ctx(3), &ReadyReq::default(), None).unwrap();
    assert_eq!(page.issues[0].id, old);
    assert_eq!(b.reads.get(), 1);
    // Never silent: the page names the failure.
    assert_eq!(page.directive_unavailable.as_deref(), Some("unavailable"));
    assert!(!page.directive_partial);
}
#[test]
fn alternate_sort_does_not_request_current_directive_evidence() {
    let b = Unavailable {
        inner: QuipuBackend::in_memory(GRAPH).unwrap(),
        reads: std::cell::Cell::new(0),
    };
    engine::ready(
        &b,
        &ctx(3),
        &ReadyReq {
            sort: Some("oldest".into()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(b.reads.get(), 0);
}

/// A typed operator Directive tracking `id`, written outside the board graph
/// (the root graph here; a camayoc plane in production).
fn typed_directive(b: &mut QuipuBackend, id: &str) {
    let aegis = seeds::vocab::AEGIS;
    typed_link(
        b,
        "stiwi-directive-test-typed",
        &format!("{aegis}Directive"),
        &format!("{aegis}trackedBy"),
        id,
    );
}

/// One node `name` of `class` linked to `id` by `relation`, in the root graph.
fn typed_link(b: &mut QuipuBackend, name: &str, class: &str, relation: &str, id: &str) {
    use quipu::{Datum, Op, Value};
    let aegis = seeds::vocab::AEGIS;
    let store = b.store_mut();
    let term = |iri: String| store.intern(&iri).unwrap();
    let directive = term(format!("{aegis}{name}"));
    let rdf_type = term("http://www.w3.org/1999/02/22-rdf-syntax-ns#type".into());
    let class = term(class.into());
    let relation = term(relation.into());
    let target = term(format!("{aegis}{id}"));
    let fact = |attribute, value| Datum {
        entity: directive,
        attribute,
        value: Value::Ref(value),
        valid_from: "2026-12-01T00:00:00Z".into(),
        valid_to: None,
        op: Op::Assert,
    };
    store
        .transact_to_graph(
            &[fact(rdf_type, class), fact(relation, target)],
            "2026-12-01T00:00:00Z",
            None,
            None,
            0,
        )
        .unwrap();
}

#[test]
fn typed_links_cover_every_class_and_relation_and_nothing_else() {
    const QUECHUA: &str = "https://w3id.org/intigraph/quechua/ns#";
    let aegis = seeds::vocab::AEGIS;
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let classes = [
        format!("{aegis}Directive"),
        format!("{QUECHUA}Directive"),
        format!("{}Directive", seeds::vocab::QUECHUA),
    ];
    let relations = [
        format!("{aegis}trackedBy"),
        format!("{QUECHUA}trackedBy"),
        format!("{QUECHUA}aboutWorkItem"),
    ];
    let mut expected = std::collections::BTreeSet::new();
    for (c, class) in classes.iter().enumerate() {
        for (r, relation) in relations.iter().enumerate() {
            // Both operator name forms are admitted.
            let form = ["stiwi-directive", "om"][(c + r) % 2];
            let id = format!("test-c{c}r{r}");
            typed_link(&mut b, &format!("{form}-c{c}r{r}"), class, relation, &id);
            expected.insert(id);
        }
    }
    // Not evidence: another name, another class, another relation.
    let (class, relation) = (&classes[0], &relations[0]);
    typed_link(&mut b, "crew-note", class, relation, "test-name");
    let other = format!("{aegis}Observation");
    typed_link(&mut b, "om-class", &other, relation, "test-class");
    let other = format!("{aegis}mentions");
    typed_link(&mut b, "om-relation", class, &other, "test-relation");

    let evidence = b.directive_rank_evidence(&[]).unwrap().unwrap();
    assert!(!evidence.typed_unknown);
    assert_eq!(evidence.targets, expected);
}

/// The Directives are selected once and their links followed from there. A
/// branch per class and relation is a join each, and took longer on a large
/// store than the client waits, so the ordering stayed partial.
#[test]
fn the_typed_query_names_each_class_and_relation_once() {
    let query = seeds::directive_rank::typed_query();
    assert_eq!(query.matches("Directive>").count(), 3, "{query}");
    assert_eq!(query.matches("trackedBy>").count(), 2, "{query}");
    assert_eq!(query.matches("aboutWorkItem>").count(), 1, "{query}");
}

fn ids(page: &engine::Page) -> Vec<String> {
    page.issues.iter().map(|s| s.id.clone()).collect()
}

#[test]
fn typed_links_rank_on_a_full_store_and_are_unknown_on_a_board_projection() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut b, 1, false, false);
    let labelled = create(&mut b, 2, true, false);
    let typed = create(&mut b, 3, false, false);
    typed_directive(&mut b, &typed);

    // Positive control: a store holding every graph sees the typed link.
    let evidence = b.directive_rank_evidence(&[]).unwrap().unwrap();
    assert!(!evidence.typed_unknown);
    assert!(evidence.targets.contains(&typed));
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(
        ids(&page),
        vec![labelled.clone(), typed.clone(), old.clone()]
    );
    assert!(!page.directive_partial);

    // A board-only projection cannot see typed links: UNKNOWN, never empty.
    // Known label evidence still orders; the typed-only seed falls back.
    b.set_board_scope_only(true);
    let evidence = b.directive_rank_evidence(&[]).unwrap().unwrap();
    assert!(evidence.typed_unknown);
    assert!(!evidence.targets.contains(&typed));
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(ids(&page), vec![labelled, old, typed]);
    assert!(page.directive_partial);
}

#[test]
fn an_alternate_sort_is_never_marked_partial() {
    let mut inner = QuipuBackend::in_memory(GRAPH).unwrap();
    let _ = create(&mut inner, 1, true, false);
    inner.set_board_scope_only(true);
    // An alternate sort never reads directive evidence, so it is not partial.
    let req = ReadyReq {
        sort: Some("oldest".into()),
        ..Default::default()
    };
    assert!(
        !engine::ready(&inner, &ctx(2), &req, None)
            .unwrap()
            .directive_partial
    );
}

#[test]
fn a_board_projection_ranks_typed_links_a_client_hands_it() {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    let old = create(&mut b, 1, false, false);
    let labelled = create(&mut b, 2, true, false);
    let typed = create(&mut b, 3, false, false);
    b.set_board_scope_only(true);
    b.set_typed_directive(Some(([typed.clone()].into_iter().collect(), 42)));
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(
        ids(&page),
        vec![labelled.clone(), typed.clone(), old.clone()]
    );
    assert!(!page.directive_partial);
    assert_eq!(page.directive_typed_age_s, Some(42));
    // Cleared again, typed is UNKNOWN: label-only and partial.
    b.set_typed_directive(None);
    let page = engine::ready(&b, &ctx(4), &ReadyReq::default(), None).unwrap();
    assert_eq!(ids(&page), vec![labelled, old, typed]);
    assert!(page.directive_partial);
    assert_eq!(page.directive_typed_age_s, None);
}

#[test]
fn packed_rows_decode_exact_items_only() {
    let mut e = seeds::directive_rank::Evidence::default();
    e.add_label("l sd-1").unwrap();
    e.add_label("l a%20b").unwrap();
    e.add_label("l ").unwrap(); // a target outside the item namespace
    assert_eq!(e.targets, set(&["a b", "sd-1"]));
    for bad in ["", "l", "x sd-1", "l a b", "p a b"] {
        assert!(e.add_label(bad).is_err(), "{bad:?}");
    }
    e.add_typed("http://aegis.gastown.local/ontology/aegis-7vw8");
    e.add_typed("http://example.org/not-an-item");
    assert!(e.targets.contains("aegis-7vw8"));
    assert_eq!(e.targets.len(), 3);

    let rows = |rows: &[&str]| links_of(&rows.iter().map(|r| (*r).to_string()).collect::<Vec<_>>());
    // `sd-2` is shadowed by an ephemeral item: only its ephemeral link counts.
    let links = rows(&[
        "p sd-1.2 sd-1",
        "p  sd-1",
        "p sd-2 shared",
        "e sd-2 own",
        "s sd-2",
        "p sd-3 shared",
        "e sd-3 own",
    ])
    .unwrap();
    assert_eq!(links.len(), 3);
    assert_eq!(links["sd-1.2"], set(&["sd-1"]));
    assert_eq!(links["sd-2"], set(&["own"]));
    assert_eq!(links["sd-3"], set(&["own", "shared"]));
    for bad in ["", "x sd-1", "l a", "p a", "p a b c", "s", "s a b"] {
        assert!(rows(&["p a b", bad]).is_err(), "{bad:?}");
    }
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| (*s).to_string()).collect()
}

// ---- the narrow read against the rule it replaced -------------------------

const EPHEMERAL: &str = "https://seeds.local/project/test#seeds-ephemeral";

/// One made-up item. `links` are written even where no parent item exists.
#[derive(Clone, Default)]
struct Item {
    id: String,
    open: bool,
    priority: i64,
    labelled: bool,
    links: Vec<String>,
}

/// A small fixed generator, so a failing board can be made again.
struct Dice(u64);
impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }
}

/// Write items straight into the store: the engine would refuse cycles,
/// missing and repeated parents, and take minutes for a large board.
fn write(b: &mut QuipuBackend, graph: &str, items: &[Item]) {
    use quipu::{Datum, Op, Value};
    use seeds::vocab::{item_iri, term, RDF_TYPE};
    let store = b.store_mut();
    let g = store.graph_create(graph).unwrap();
    store.shacl_config_mut().validate_on_write = false;
    let t = |iri: &str| store.intern(iri).unwrap();
    let (kind, action) = (t(RDF_TYPE), t(&term::work_item()));
    let (identifier, name) = (t(&term::identifier()), t(&term::name()));
    let (status, priority) = (t(&term::status()), t(&term::priority()));
    let (label, parent) = (t(&term::label()), t(&term::child_of()));
    for chunk in items.chunks(2000) {
        let mut facts = Vec::new();
        for item in chunk {
            let entity = store.intern(&item_iri(&item.id)).unwrap();
            let mut fact = |attribute, value| {
                facts.push(Datum {
                    entity,
                    attribute,
                    value,
                    valid_from: "2026-12-01T00:00:00Z".into(),
                    valid_to: None,
                    op: Op::Assert,
                });
            };
            let state = if item.open { "open" } else { "closed" };
            fact(kind, Value::Ref(action));
            fact(identifier, Value::Str(item.id.clone()));
            fact(name, Value::Str(item.id.clone()));
            fact(status, Value::Str(state.into()));
            fact(priority, Value::Int(item.priority));
            if item.labelled {
                fact(label, Value::Str("stiwi-directive".into()));
            }
            for link in &item.links {
                fact(parent, Value::Ref(store.intern(&item_iri(link)).unwrap()));
            }
        }
        store
            .transact_to_graph(&facts, "2026-12-01T00:00:00Z", None, None, g)
            .unwrap();
    }
}

/// `open` ready items and closed ones up to `links` parent links in all, with
/// the shapes a walk can go wrong on: cycles, several and missing parents,
/// dotted identifiers, closed and labelled parents, chains around the node
/// bound, and ephemeral items that shadow shared ones.
fn made_up(seed: u64, open: usize, links: usize) -> (Vec<Item>, Vec<Item>) {
    let mut dice = Dice(seed);
    let mut items: Vec<Item> = Vec::new();
    // Chains whose top carries the label: 127, 128 and 129 items long.
    for length in [127, 128, 129] {
        for n in 0..length {
            items.push(Item {
                id: format!("chain{length}-{n:03}"),
                open: n == 0,
                priority: 2,
                labelled: n == length - 1,
                links: (n + 1 < length)
                    .then(|| format!("chain{length}-{:03}", n + 1))
                    .into_iter()
                    .collect(),
            });
        }
    }
    let mut written: usize = items.iter().map(|i| i.links.len()).sum();
    let mut n = 0;
    while n < open || written < links {
        let dot = if n > 5 && dice.below(6) == 0 {
            format!("sd-{}.{n}.1", dice.below(n))
        } else {
            format!("sd-{n}")
        };
        let count = [0, 1, 1, 1, 2][dice.below(5)].max(usize::from(n >= open));
        let links: Vec<String> = (0..count)
            // Any item, so also later ones: cycles, self links, missing ones.
            .map(|_| format!("sd-{}", dice.below(n.max(40) + 20)))
            .collect();
        written += links.iter().collect::<BTreeSet<_>>().len();
        items.push(Item {
            id: dot,
            open: n < open,
            priority: i64::try_from(dice.below(3)).unwrap(),
            labelled: dice.below(60) == 0,
            links,
        });
        n += 1;
    }
    let shadows = (0..40)
        .map(|k| Item {
            id: if k % 4 == 0 {
                format!("eph-{k}")
            } else {
                items[381 + dice.below(n)].id.clone()
            },
            open: dice.below(2) == 0,
            priority: 1,
            labelled: dice.below(4) == 0,
            links: vec![format!("sd-{}", dice.below(n))],
        })
        .collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    let shadows = shadows
        .into_iter()
        .filter(|i| seen.insert(i.id.clone()))
        .collect();
    (items, shadows)
}

fn board(items: &[Item], shadows: &[Item]) -> QuipuBackend {
    let mut b = QuipuBackend::in_memory(GRAPH).unwrap();
    write(&mut b, GRAPH, items);
    write(&mut b, EPHEMERAL, shadows);
    b
}

/// The rule in plain code over the made-up items, no store and no query: does
/// `id` or an ancestor carry the label, within 128 items?
fn plainly_linked(id: &str, board: &BTreeMap<&str, &Item>) -> bool {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut next = vec![id.to_string()];
    while let Some(id) = next.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(item) = board.get(&*id) {
            next.extend(item.links.iter().cloned());
        }
        if let Some(dot) = id.rfind('.') {
            next.push(id[..dot].to_string());
        }
    }
    seen.len() <= 128
        && seen
            .iter()
            .any(|id| board.get(&**id).is_some_and(|i| i.labelled))
}

/// The page's order by the plain rule. No made-up item has a rank or a date.
fn plain_order(page: &engine::Page, items: &[Item], shadows: &[Item]) -> Vec<String> {
    // An ephemeral item replaces the shared one of the same identifier.
    let board: BTreeMap<&str, &Item> = items.iter().chain(shadows).map(|i| (&*i.id, i)).collect();
    let mut rows: Vec<_> = page
        .issues
        .iter()
        .map(|s| (s.priority, !plainly_linked(&s.id, &board), s.id.clone()))
        .collect();
    rows.sort();
    rows.into_iter().map(|(_, _, id)| id).collect()
}

/// The read before this one: every label and every parent link of the board,
/// refused past 8192 rows.
fn whole_board_evidence(b: &QuipuBackend) -> Evidence {
    const SCHEMA: &str = "https://schema.org/";
    const ITEM: &str = "https://seeds.local/item/";
    let shadow = |v: &str| {
        format!("FILTER NOT EXISTS {{ GRAPH <{EPHEMERAL}> {{ {v} a <{SCHEMA}Action> }} }}")
    };
    let mut branches = Vec::new();
    for (g, shared) in [(GRAPH, true), (EPHEMERAL, false)] {
        let (l, p) = if shared {
            (shadow("?t"), shadow("?child"))
        } else {
            Default::default()
        };
        branches.push(format!("{{ GRAPH <{g}> {{ ?t <{SCHEMA}keywords> \"stiwi-directive\" }} {l} BIND(CONCAT(\"l \", STRAFTER(STR(?t), \"{ITEM}\")) AS ?e) }}"));
        branches.push(format!("{{ GRAPH <{g}> {{ ?child <{SCHEMA}isPartOf> ?t }} {p} BIND(CONCAT(\"p \", STRAFTER(STR(?child), \"{ITEM}\"), \" \", STRAFTER(STR(?t), \"{ITEM}\")) AS ?e) }}"));
    }
    let query = format!(
        "SELECT DISTINCT ?e WHERE {{ {} }} LIMIT 8193",
        branches.join(" UNION ")
    );
    let rows = strings(b, &query);
    assert!(rows.len() <= 8192, "the old read refused this board");
    let (labels, links): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.starts_with("l "));
    let mut evidence = Evidence::default();
    for row in labels {
        evidence.add_label(&row).unwrap();
    }
    evidence.parents = links_of(&links).unwrap();
    evidence
}

fn strings(b: &QuipuBackend, query: &str) -> Vec<String> {
    let result = quipu::sparql::query(b.store(), query).unwrap();
    result
        .rows()
        .iter()
        .map(|row| match row.get("e") {
            Some(quipu::Value::Str(s)) => s.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn everything() -> ReadyReq {
    ReadyReq {
        limit: Some(0),
        ..Default::default()
    }
}

#[test]
fn the_narrow_read_orders_like_the_whole_board_read_under_its_limit() {
    for (seed, open, links) in [(1, 150, 700), (2, 250, 1200), (3, 60, 900), (4, 200, 5000)] {
        let (items, shadows) = made_up(seed, open, links);
        let mut b = board(&items, &shadows);
        let page = engine::ready(&b, &ctx(1), &everything(), None).unwrap();
        assert!(page.issues.len() >= open - 40, "{}", page.issues.len());
        assert_eq!(page.directive_unavailable, None);

        let old = whole_board_evidence(&b);
        let new = b.directive_rank_evidence(&page.issues).unwrap().unwrap();
        assert_eq!(new.targets, old.targets, "seed {seed}");
        let snapshot = b.snapshot(None).unwrap();
        for s in &page.issues {
            assert_eq!(
                new.linked(&s.id, &snapshot),
                old.linked(&s.id, &snapshot),
                "board {seed}: {}",
                s.id
            );
        }
        let linked = page.issues.iter().filter(|s| old.linked(&s.id, &snapshot));
        let linked = linked.count();
        assert!(linked > 5 && linked < page.issues.len() - 5, "{linked}");
        assert_eq!(ids(&page), plain_order(&page, &items, &shadows));

        // The remote read asks the same links as bound queries. Few items per
        // query here: an unoptimized parse of many overflows a test's stack.
        let children: Vec<String> = new.parents.keys().cloned().collect();
        let mut asked = Links::new();
        for chunk in children.chunks(20) {
            asked.extend(links_of(&strings(&b, &links_query(GRAPH, chunk))).unwrap());
        }
        assert_eq!(asked, new.parents, "board {seed}");

        // A push reader's memo changes nothing.
        b.set_read_memo(true);
        let cached = engine::ready(&b, &ctx(1), &everything(), None).unwrap();
        assert_eq!(ids(&cached), ids(&page));
    }
}

#[test]
fn a_board_past_the_old_limit_keeps_the_directive_order() {
    for (seed, links) in [(5, 12_000), (6, 25_000)] {
        let (items, shadows) = made_up(seed, 300, links);
        let b = board(&items, &shadows);
        // The read this replaced refused so many rows, and said nothing.
        let written: usize = items.iter().map(|i| i.links.len()).sum();
        assert!(written >= links && links > 8192);
        let page = engine::ready(&b, &ctx(1), &everything(), None).unwrap();
        assert_eq!(page.directive_unavailable, None);
        let expected = plain_order(&page, &items, &shadows);
        assert_eq!(ids(&page), expected);
        // Not the ordinary order by luck.
        let mut ordinary: Vec<_> = page.issues.iter().map(|s| (s.priority, &s.id)).collect();
        ordinary.sort();
        assert!(ordinary.iter().map(|(_, id)| *id).ne(expected.iter()));
        // Few of the board's links were read.
        let evidence = b.directive_rank_evidence(&page.issues).unwrap().unwrap();
        assert!(
            evidence.parents.len() < links / 5,
            "{}",
            evidence.parents.len()
        );
    }
}

/// `open` ready items with 100 parents each, the last one labelled.
fn many_parents(open: usize) -> Vec<Item> {
    (0..open)
        .map(|n| Item {
            id: format!("sd-{n:03}"),
            open: true,
            labelled: n + 1 == open,
            links: (0..100).map(|k| format!("far-{n}-{k}")).collect(),
            ..Item::default()
        })
        .collect()
}

#[test]
fn more_needed_links_than_the_bound_mark_the_ordinary_order() {
    let within = board(&many_parents(81), &[]);
    let page = engine::ready(&within, &ctx(1), &everything(), None).unwrap();
    assert_eq!(page.directive_unavailable, None);
    assert_eq!(page.issues[0].id, "sd-080");

    let past = board(&many_parents(82), &[]);
    let page = engine::ready(&past, &ctx(1), &everything(), None).unwrap();
    assert_eq!(
        page.directive_unavailable.as_deref(),
        Some("directive rank link bound")
    );
    assert_eq!(page.issues.len(), 82);
    assert!(ids(&page).is_sorted(), "ordinary order");
}

#[test]
fn a_board_without_any_signal_reads_no_link() {
    let mut items = many_parents(82);
    items[81].labelled = false;
    let page = engine::ready(&board(&items, &[]), &ctx(1), &everything(), None).unwrap();
    assert_eq!(page.directive_unavailable, None);
    assert!(ids(&page).is_sorted());
}

#[test]
fn a_failed_or_malformed_link_read_is_an_error_not_a_partial_climb() {
    let b = board(&many_parents(2), &[]);
    let page = engine::ready(&b, &ctx(1), &everything(), None).unwrap();
    for answer in [
        || links_of(&["p sd-000".to_string()]),
        || Err(seeds::error::SdError::failed("down")),
    ] {
        let mut evidence = Evidence::default();
        evidence.add_label("l sd-001").unwrap();
        assert!(evidence.climb(&page.issues, |_| answer()).is_err());
    }
}
