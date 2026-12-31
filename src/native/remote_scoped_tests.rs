//! aegis-aane52 S2: every command routed to scoped reads prints exactly what
//! it printed from a whole snapshot, on a real quipu server.
//!
//! The same graph is read two ways: through [`RemoteBackend`] (scoped reads)
//! and through [`Whole`], the same backend with every scoped read turned back
//! into a whole snapshot (the S1 behaviour). Reads compare on one graph;
//! writes run on two identical graphs, one each way, and compare their
//! results and the graphs they leave.

use std::collections::BTreeSet;

use super::tests::quipu_server;
use super::RemoteBackend;
use crate::backend::{Backend, Ctx, WriteBatch};
use crate::engine::{self, CountReq, CreateReq, Filter, ListReq, ReadyReq, UpdateReq};
use crate::error::{Result, SdError};
use crate::model::Snapshot;
use crate::output;
use crate::quipu_backend::QuipuBackend;
use crate::vocab::{self, term};

/// A backend with no scoped reads: the whole-snapshot reference.
struct Whole<'a>(&'a mut RemoteBackend);

impl Backend for Whole<'_> {
    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        self.0.snapshot(at)
    }
    // The board archive is a separate graph, not a scoped read of the live
    // one: the whole-snapshot reference reads it exactly as the scoped path.
    fn snapshot_archived(&self, ids: &[String]) -> Result<Snapshot> {
        self.0.snapshot_archived(ids)
    }
    fn archived_count(&self) -> Result<Option<usize>> {
        self.0.archived_count()
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.0.ready_ids(at)
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        self.0.commit(batch, ctx)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, crate::backend::Claims)>> {
        self.0.claims_of(id)
    }
    fn max_write_bytes(&self) -> Option<usize> {
        self.0.max_write_bytes()
    }
    fn max_write_clauses(&self) -> Option<usize> {
        self.0.max_write_clauses()
    }
}

fn ctx() -> Ctx {
    Ctx {
        now: "2026-10-07T12:00:00Z".into(),
        actor: "tester".into(),
        prefix: "eq".into(),
        claims: Default::default(),
    }
}

fn err(e: &SdError) -> String {
    format!("ERR {:?}: {}", e.kind, e.message)
}

fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// A board with every shape the routed commands read: statuses, types,
/// priorities, assignees, labels, an epic with children, `blocks` chains
/// (some blockers closed), related and discovered-from edges, comments,
/// deferred seeds (one still deferred, one past its date), a tombstone, a
/// dangling edge, and ephemeral seeds; built locally, then copied.
fn corpus() -> (Snapshot, Vec<String>) {
    let mut b = QuipuBackend::in_memory("https://seeds.local/project/corpus").unwrap();
    let c = ctx();
    let mk = |b: &mut QuipuBackend, id: &str, req: CreateReq| {
        let mut c = c.clone();
        c.prefix = id.into();
        let (s, _) = engine::create(b, &c, &req).unwrap();
        s.id
    };
    let types = ["task", "bug", "feature", "chore", "docs", "ops"];
    let people = ["ian", "ellie", "alan"];
    let mut all = Vec::new();
    for n in 0..60 {
        let req = CreateReq {
            title: format!("seed {n}"),
            issue_type: Some(types[n % types.len()].into()),
            priority: Some((n % 5).to_string()),
            assignee: (n % 4 != 0).then(|| people[n % 3].to_string()),
            labels: if n == 1 {
                vec!["infra".into(), "cutover".into(), "{ ?s".into(), "?s".into()]
            } else {
                match n % 3 {
                    0 => vec!["infra".into()],
                    1 => vec!["infra".into(), "cutover".into()],
                    _ => vec![],
                }
            },
            ..CreateReq::default()
        };
        all.push(mk(&mut b, &format!("s{n:02}"), req));
    }
    let epic = mk(
        &mut b,
        "epic",
        CreateReq {
            title: "the epic".into(),
            issue_type: Some("epic".into()),
            ..CreateReq::default()
        },
    );
    for n in 0..5 {
        let child = mk(
            &mut b,
            "child",
            CreateReq {
                title: format!("child {n}"),
                parent: Some(epic.clone()),
                ..CreateReq::default()
            },
        );
        all.push(child);
    }
    // blocks chains, related, discovered-from
    for n in (1..40).step_by(3) {
        engine::dep_add(&mut b, &c, &all[n], &all[n - 1], "blocks").unwrap();
    }
    for n in (2..40).step_by(7) {
        engine::dep_add(&mut b, &c, &all[n], &all[n + 10], "related").unwrap();
        engine::dep_add(&mut b, &c, &all[n + 1], &all[n + 20], "discovered-from").unwrap();
    }
    // many dependents on one seed
    for n in 41..55 {
        engine::dep_add(&mut b, &c, &all[n], &all[3], "related").unwrap();
    }
    // comments
    for n in (0..60).step_by(4) {
        for k in 0..(n % 3 + 1) {
            engine::comment_add(&mut b, &c, &all[n], &format!("note {k} on {n}"), None).unwrap();
        }
    }
    // statuses: close some (some of them blockers), in progress, blocked, defer
    for n in (0..40).step_by(6) {
        engine::close(&mut b, &c, &[all[n].clone()], Some("done"), true).unwrap();
    }
    let set = |b: &mut QuipuBackend, id: &str, req: UpdateReq| {
        engine::update(b, &c, &[id.to_string()], &req).unwrap();
    };
    set(
        &mut b,
        &all[5],
        UpdateReq {
            status: Some("in_progress".into()),
            ..Default::default()
        },
    );
    set(
        &mut b,
        &all[8],
        UpdateReq {
            status: Some("blocked".into()),
            ..Default::default()
        },
    );
    set(
        &mut b,
        &all[9],
        UpdateReq {
            status: Some("hooked".into()),
            ..Default::default()
        },
    );
    set(
        &mut b,
        &all[11],
        UpdateReq {
            defer: Some("2099-01-01".into()),
            status: Some("deferred".into()),
            ..Default::default()
        },
    );
    set(
        &mut b,
        &all[14],
        UpdateReq {
            defer: Some("2020-01-01".into()),
            status: Some("deferred".into()),
            ..Default::default()
        },
    );
    set(
        &mut b,
        &all[17],
        UpdateReq {
            defer: Some("2099-01-01".into()),
            ..Default::default()
        },
    );
    // a deferred seed blocked by an open one
    engine::dep_add(&mut b, &c, &all[14], &all[16], "blocks").unwrap();
    engine::delete(&mut b, &c, &[all[20].clone()], "gone", false, true, false).unwrap();
    // ephemeral seeds, one depending on a shared seed, one with a comment
    let e1 = mk(
        &mut b,
        "eph",
        CreateReq {
            title: "ephemeral one".into(),
            ephemeral: true,
            labels: vec!["infra".into()],
            assignee: Some("ian".into()),
            deps: vec![all[2].clone()],
            ..CreateReq::default()
        },
    );
    engine::comment_add(&mut b, &c, &e1, "on an ephemeral seed", None).unwrap();
    all.push(epic);
    all.push(e1);
    let mut snap = b.snapshot(None).unwrap();
    // Nonzero lead times cross a century leap day and month boundary. This
    // checks the remote mean against the core's independent calendar model.
    for (index, created, closed) in [
        (0, "1999-12-31T23:00:00Z", "2000-03-01T00:00:01.999Z"),
        (6, "1900-02-28T23:00:00Z", "1900-03-01T01:00:00Z"),
        (12, "1999-12-31T23:00:00-03:00", "2000-01-01T00:00:00+03:00"),
        (24, "2026-10-07T01:00:00", "2026-10-07T02:10:00"),
    ] {
        let seed = snap.seeds.get_mut(&all[index]).unwrap();
        seed.created_at = created.into();
        seed.closed_at = Some(closed.into());
    }
    // a dangling edge: a dependency on a seed that is not in the ledger
    if let Some(s) = snap.seeds.get_mut(&all[26]) {
        s.blocked_on.insert("ghost-1".into());
    }
    (snap, all)
}

/// Where [`corpus`] puts the epic and the ephemeral seed among its ids.
const EPIC: usize = 65;
const EPH: usize = 66;

/// Copy `snap` into `graph` on the server, then add seeds some other writer
/// stored irregularly (each reads with a default in `Seed::from_facts`).
fn load(base: &str, graph: &str, snap: &Snapshot) -> RemoteBackend {
    let mut r = RemoteBackend::connect(base, graph, None, None, &[]).unwrap();
    r.subject_page = 7;
    let batch = WriteBatch {
        seeds: snap
            .seeds
            .values()
            .map(|s| crate::backend::SeedWrite {
                seed: s.clone(),
                expected_revision: None,
            })
            .collect(),
        comments: snap.comments.clone(),
        source: "seeds:test".into(),
        ..WriteBatch::default()
    };
    let mut c = ctx();
    c.now = "2026-10-07T11:00:00Z".into();
    let dangling = snap
        .seeds
        .values()
        .any(|s| s.blocked_on.contains("ghost-1"));
    // The dangling edge cannot be written through a checked commit; write
    // the rest, then add it raw below.
    let mut batch = batch;
    for w in &mut batch.seeds {
        w.seed.blocked_on.remove("ghost-1");
    }
    crate::sync_batch::commit_capped(&mut r, &batch, &c, &mut |_| {}).unwrap();
    let a = term::work_item();
    let id = term::identifier();
    let name = term::name();
    let st = term::status();
    let pr = term::priority();
    let ag = term::assigned_to();
    let ty = term::issue_type();
    let it = |s: &str| vocab::item_iri(s);
    let mut nt = String::new();
    // no status, no priority, no type: open, P2, task
    nt += &format!(
        "<{}> a <{a}> ; <{id}> \"irr-none\" ; <{name}> \"irregular none\" .\n",
        it("irr-none")
    );
    // a status no build writes: shown by a default listing
    nt += &format!("<{}> a <{a}> ; <{id}> \"irr-weird\" ; <{name}> \"weird\" ; <{st}> \"weird\" ; <{ag}> <{}> .\n", it("irr-weird"), vocab::principal_iri("ian"));
    // a language-tagged status: not read, so open
    nt += &format!("<{}> a <{a}> ; <{id}> \"irr-lang\" ; <{name}> \"lang\" ; <{st}> \"closed\"@en ; <{pr}> 1 .\n", it("irr-lang"));
    // an assignee stored as a plain string
    nt += &format!("<{}> a <{a}> ; <{id}> \"irr-str\" ; <{name}> \"string assignee\" ; <{st}> \"open\" ; <{ag}> \"ian\" ; <{ty}> \"bug\" .\n", it("irr-str"));
    // a priority out of range: the default
    nt += &format!("<{}> a <{a}> ; <{id}> \"irr-prio\" ; <{name}> \"big priority\" ; <{st}> \"open\" ; <{pr}> 300 .\n", it("irr-prio"));
    // Noninteger numeric priorities decode as the default P2, never P0.5.
    nt += &format!("<{}> a <{a}> ; <{id}> \"irr-fractional-prio\" ; <{name}> \"fractional priority\" ; <{st}> \"open\" ; <{pr}> 0.5 .\n", it("irr-fractional-prio"));
    for (suffix, value) in [
        (
            "decimal",
            "\"0\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
        ),
        ("double", "1.0e0"),
        ("long", "\"1\"^^<http://www.w3.org/2001/XMLSchema#long>"),
        ("maximum", "255"),
        ("negative", "-1"),
        ("language", "\"1\"@en"),
        ("string", "\"1\""),
    ] {
        let key = format!("irr-priority-{suffix}");
        nt += &format!("<{}> a <{a}> ; <{id}> \"{key}\" ; <{name}> \"{key}\" ; <{st}> \"open\" ; <{pr}> {value} .\n", it(&key));
    }
    // Foreign assignee IRIs do not decode as principals and stay unassigned.
    nt += &format!("<{}> a <{a}> ; <{id}> \"irr-foreign-assignee\" ; <{name}> \"foreign assignee\" ; <{st}> \"open\" ; <{ag}> <https://example.org/foreign-worker> .\n", it("irr-foreign-assignee"));
    for (suffix, value) in [
        ("language", "\"worker\"@en"),
        ("numeric", "1"),
        ("typed", "\"worker\"^^<https://example.org/typed-principal>"),
    ] {
        let key = format!("irr-assignee-{suffix}");
        nt += &format!("<{}> a <{a}> ; <{id}> \"{key}\" ; <{name}> \"{key}\" ; <{st}> \"open\" ; <{ag}> {value} .\n", it(&key));
    }
    let label = vocab::RDFS_LABEL;
    for (suffix, title) in [
        ("label-only", format!("<{label}> \"seed 1 fallback\"")),
        ("language", format!("<{name}> \"seed 1 language\"@en")),
        (
            "language-fallback",
            format!("<{name}> \"not plain\"@en ; <{label}> \"seed 1 fallback\""),
        ),
        (
            "preferred-name",
            format!("<{name}> \"preferred plain name\" ; <{label}> \"seed 1 fallback\""),
        ),
    ] {
        let key = format!("irr-title-{suffix}");
        nt += &format!(
            "<{}> a <{a}> ; <{id}> \"{key}\" ; <{st}> \"open\" ; {title} .\n",
            it(&key)
        );
    }
    for (suffix, value) in [
        ("plain", "\"needle field\""),
        ("language", "\"needle field\"@en"),
        ("typed", "\"needle field\"^^<https://example.org/text>"),
        ("empty", "\"\""),
    ] {
        let key = format!("irr-text-{suffix}");
        nt += &format!("<{}> a <{a}> ; <{id}> \"{key}\" ; <{name}> \"{key}\" ; <{st}> \"open\" ; <{}> {value} ; <{}> {value} .\n", it(&key), term::description(), term::notes());
    }
    if dangling {
        let owner = snap
            .seeds
            .values()
            .find(|s| s.blocked_on.contains("ghost-1"))
            .unwrap();
        nt += &format!(
            "<{}> <{}> <{}> .\n",
            it(&owner.id),
            term::blocked_on(),
            it("ghost-1")
        );
    }
    // Raw, as another writer would: no checks, no report needed.
    let q = format!("INSERT DATA {{ GRAPH <{graph}> {{ {nt} }} }}");
    r.post(
        "/update",
        "application/x-www-form-urlencoded",
        &format!("update={}", super::form_encode(&q)),
        true,
    )
    .unwrap();
    r
}

/// Everything a read command prints, both ways.
fn reads(b: &dyn Backend, c: &Ctx, n: &[String], all_ids: &[String], indexed: bool) -> Vec<String> {
    let mut out = Vec::new();
    for since in [None, Some("2026-01-01T00:00:00Z")] {
        out.push(format!(
            "changelog {since:?} {:?}",
            engine::changelog(b, since, None)
        ));
    }
    out.push(format!("ledger counts {:?}", b.ledger_counts()));
    for req in [
        engine::StatsReq::default(),
        engine::StatsReq {
            by_type: true,
            by_priority: true,
            by_assignee: true,
            by_label: true,
            activity_hours: Some(48),
        },
    ] {
        let stats = engine::stats(b, c, req, None).map(|mut stats| {
            // Decimal AVG and f64 summation may differ at the last bit.
            // Compare the mean to one nanohour; all other fields stay exact.
            stats.average_lead_time_hours = (stats.average_lead_time_hours * 1e9).round() / 1e9;
            stats
        });
        out.push(format!("stats {req:?} {stats:?}"));
    }
    for term in [
        "seed",
        "note",
        "ephemeral",
        "irregular",
        "no such matching text",
        "SEED 1",
    ] {
        for (full, all, offset, reverse, sort) in [
            (false, false, 0, false, "priority"),
            (false, true, 3, true, "title"),
            (true, false, 0, false, "priority"),
            (true, true, 3, true, "title"),
        ] {
            if !indexed {
                continue;
            } // Both scopes require the index; actual refusal is asserted below.
            let req = engine::SearchReq {
                query: term.into(),
                full,
                all,
                offset,
                reverse,
                sort: Some(sort.into()),
                limit: Some(100),
                ..Default::default()
            };
            out.push(match engine::search(b, &req, None) {
                Ok(result) => format!(
                    "search {req:?} hidden={} {}",
                    result.hidden_closed,
                    output::search_json(&result)
                ),
                Err(e) => format!("search {req:?} {}", err(&e)),
            });
        }
    }
    for id in all_ids.iter().map(String::as_str).chain(["nope"]) {
        out.push(format!(
            "comments {id:?} {:?}",
            engine::comment_list(b, id, None)
        ));
    }
    // aegis-9lq: dep list read the whole board; it now reads the show scope.
    for id in all_ids {
        for up in [false, true] {
            out.push(match engine::dep_list(b, id, up, None) {
                Ok(rows) => format!("dep list {id:?} up={up} {}", output::dep_list_json(&rows)),
                Err(e) => format!("dep list {id:?} up={up} {}", err(&e)),
            });
        }
    }
    let mut shows: Vec<Vec<String>> = all_ids.iter().map(|id| vec![id.clone()]).collect();
    shows.push(ids(&[n[3].as_str(), n[1].as_str(), n[EPH].as_str()]));
    shows.push(ids(&[n[0].as_str(), "nope"]));
    for v in shows {
        out.push(match engine::show(b, &v, None) {
            Ok(views) => format!(
                "show {v:?}\n{}\n{}",
                output::show_json(&views),
                views
                    .iter()
                    .map(output::view_text)
                    .collect::<Vec<_>>()
                    .join("\n\n")
            ),
            Err(e) => format!("show {v:?} {}", err(&e)),
        });
    }
    let f = |g: &dyn Fn(&mut Filter)| {
        let mut f = Filter::default();
        g(&mut f);
        f
    };
    let filters: Vec<Filter> = vec![
        Filter::default(),
        f(&|f: &mut Filter| f.status = Some("open".into())),
        f(&|f: &mut Filter| f.status = Some("closed".into())),
        f(&|f: &mut Filter| f.status = Some("deferred".into())),
        f(&|f: &mut Filter| f.status = Some("in_progress".into())),
        f(&|f: &mut Filter| f.status = Some("tombstone".into())),
        f(&|f: &mut Filter| f.assignee = Some("ian".into())),
        f(&|f: &mut Filter| {
            f.assignee = Some("ellie".into());
            f.labels = vec!["{ ?s".into(), "?s".into()];
        }),
        f(&|f: &mut Filter| f.unassigned = true),
        // Driven cohorts (aegis-efa): an explicit assignee and a single
        // non-default priority become required leading triples, so every
        // combination must still match the engine, including the default
        // priority, an assignee with no seeds and the contradictory pairs.
        f(&|f: &mut Filter| {
            f.assignee = Some("ian".into());
            f.priority = Some("1".into());
        }),
        f(&|f: &mut Filter| {
            f.assignee = Some("ian".into());
            f.priority = Some("2".into());
        }),
        f(&|f: &mut Filter| f.priority = Some("0".into())),
        f(&|f: &mut Filter| f.assignee = Some("nobody".into())),
        f(&|f: &mut Filter| {
            f.assignee = Some("ian".into());
            f.unassigned = true;
        }),
        f(&|f: &mut Filter| {
            f.assignee = Some("ian".into());
            f.priority_min = Some("1".into());
        }),
        f(&|f: &mut Filter| f.labels = vec!["infra".into()]),
        f(&|f: &mut Filter| f.labels = vec!["infra".into(), "cutover".into()]),
        f(&|f: &mut Filter| f.labels_any = vec!["cutover".into()]),
        f(&|f: &mut Filter| f.issue_type = Some("task".into())),
        f(&|f: &mut Filter| f.issue_type = Some("bug".into())),
        f(&|f: &mut Filter| f.priority = Some("2".into())),
        f(&|f: &mut Filter| f.priority = Some("1".into())),
        f(&|f: &mut Filter| f.parent = Some(n[EPIC].as_str().into())),
        f(&|f: &mut Filter| f.ids = ids(&[n[1].as_str(), n[2].as_str(), n[20].as_str(), "nope"])),
        f(&|f: &mut Filter| f.title_contains = Some("seed 1".into())),
        f(&|f: &mut Filter| f.title_contains = Some("".into())),
        f(&|f: &mut Filter| f.desc_contains = Some("needle field".into())),
        f(&|f: &mut Filter| f.notes_contains = Some("needle field".into())),
        f(&|f: &mut Filter| f.desc_contains = Some("".into())),
        f(&|f: &mut Filter| f.notes_contains = Some("".into())),
        f(&|f: &mut Filter| {
            f.status = Some("open".into());
            f.assignee = Some("ian".into());
            f.labels = vec!["infra".into()];
        }),
    ];
    for filter in &filters {
        for (all, deferred, limit, offset, sort, reverse, defer_until_present) in [
            (false, false, None, 0, None, false, false),
            (true, false, Some(0), 0, Some("created"), false, false),
            (false, true, Some(5), 3, Some("id"), true, false),
            (true, true, Some(0), 0, Some("id"), false, true),
        ] {
            let req = ListReq {
                filter: filter.clone(),
                all,
                limit,
                sort: sort.map(str::to_string),
                offset,
                reverse,
                deferred,
                defer_until_present,
                skip_dependent_counts: false,
            };
            out.push(match engine::list(b, &req, None) {
                Ok(p) => format!(
                    "list {req:?}\n{}\n{}",
                    output::list_json(&p),
                    output::page_text(&p, "matching")
                ),
                Err(e) => format!("list {req:?} {}", err(&e)),
            });
            // Text and CSV callers skip the counts; the listed seeds must not change.
            let uncounted = ListReq {
                skip_dependent_counts: true,
                ..req.clone()
            };
            out.push(match engine::list(b, &uncounted, None) {
                Ok(p) => format!(
                    "list without counts {req:?}\n{}\n{}",
                    output::seeds_json(&p.issues),
                    output::page_text(&p, "matching")
                ),
                Err(e) => format!("list without counts {req:?} {}", err(&e)),
            });
        }
        for (include_closed, by) in [
            (false, None),
            (true, Some("status")),
            (false, Some("label")),
        ] {
            let req = CountReq {
                filter: filter.clone(),
                by: by.map(str::to_string),
                include_closed,
            };
            out.push(match engine::count(b, &req, None) {
                Ok(n) => format!("count {req:?} {n:?}"),
                Err(e) => format!("count {req:?} {}", err(&e)),
            });
        }
        if filter.status.is_none() && filter.ids.is_empty() {
            for (include_deferred, limit, sort, recursive) in [
                (false, None, None, false),
                (true, Some(4), Some("hybrid"), false),
                (false, None, Some("oldest"), filter.parent.is_some()),
            ] {
                let req = ReadyReq {
                    filter: filter.clone(),
                    limit,
                    sort: sort.map(str::to_string),
                    include_deferred,
                    recursive,
                };
                out.push(match engine::ready(b, c, &req, None) {
                    Ok(p) => format!(
                        "ready {req:?}\n{}\n{}",
                        output::seeds_json(&p.issues),
                        output::page_text(&p, "ready")
                    ),
                    Err(e) => format!("ready {req:?} {}", err(&e)),
                });
            }
        }
    }
    out
}

/// One write, run both ways; its printed result with the transaction left
/// out (the two graphs commit at different transactions).
fn write(op: usize, b: &mut dyn Backend, c: &Ctx, n: &[String]) -> String {
    let claim = UpdateReq {
        claim: true,
        ..UpdateReq::default()
    };
    let r = |x: Result<String>| x.unwrap_or_else(|e| err(&e));
    match op {
        0 => r(engine::update(b, c, &ids(&[n[32].as_str()]), &claim).map(|(s, _)| format!("{s:?}"))),
        // blocked by an open seed
        1 => r(engine::update(b, c, &ids(&[n[4].as_str()]), &claim).map(|(s, _)| format!("{s:?}"))),
        // claimed by someone else
        2 => {
            let mut other = c.clone();
            other.actor = "rival".into();
            r(engine::update(b, &other, &ids(&[n[32].as_str()]), &claim)
                .map(|(s, _)| format!("{s:?}")))
        }
        // the claimer again: unchanged
        3 => r(engine::update(b, c, &ids(&[n[32].as_str()]), &claim).map(|(s, _)| format!("{s:?}"))),
        // blocked by a closed seed only, assigned to the claimer: claimable
        4 => {
            let mut ellie = c.clone();
            ellie.actor = "ellie".into();
            r(engine::update(b, &ellie, &ids(&[n[7].as_str()]), &claim)
                .map(|(s, _)| format!("{s:?}")))
        }
        5 => r(engine::update(
            b,
            c,
            &ids(&[n[10].as_str(), n[EPH].as_str()]),
            &UpdateReq {
                title: Some("retitled".into()),
                add_labels: vec!["new".into()],
                transition_comment: Some("moved".into()),
                ..UpdateReq::default()
            },
        )
        .map(|(s, _)| format!("{s:?}"))),
        6 => r(engine::update(b, c, &ids(&["nope"]), &claim).map(|(s, _)| format!("{s:?}"))),
        // close: an open blocker refuses, force passes, already closed warns
        7 => r(engine::close(
            b,
            c,
            &ids(&[n[13].as_str(), n[16].as_str()]),
            Some("x"),
            false,
        )
        .map(|(s, _, w)| format!("{s:?} {w:?}"))),
        8 => r(engine::close_as(
            b,
            c,
            &ids(&[n[13].as_str(), n[12].as_str(), n[4].as_str()]),
            Some("x"),
            None,
            true,
            Some("closing"),
        )
        .map(|(s, _, w)| format!("{s:?} {w:?}"))),
        9 => r(engine::close(b, c, &ids(&[n[12].as_str()]), None, false)
            .map(|(s, _, w)| format!("{s:?} {w:?}"))),
        10 => r(
            engine::close(b, c, &ids(&[n[26].as_str()]), Some("dangling"), false)
                .map(|(s, _, w)| format!("{s:?} {w:?}")),
        ),
        // comments
        11 => {
            r(engine::comment_add(b, c, n[8].as_str(), "first", None)
                .map(|(x, _)| format!("{x:?}")))
        }
        12 => r(engine::comment_add(b, c, n[4].as_str(), "another", None)
            .map(|(x, _)| format!("{x:?}"))),
        13 => r(
            engine::comment_add(b, c, n[EPH].as_str(), "eph again", None)
                .map(|(x, _)| format!("{x:?}")),
        ),
        14 => r(engine::comment_add(b, c, "nope", "x", None).map(|(x, _)| format!("{x:?}"))),
        // dependencies: a cycle refuses; new edges; a missing or deleted end
        15 => r(
            engine::dep_add(b, c, n[0].as_str(), n[1].as_str(), "blocks")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        16 => r(
            engine::dep_add(b, c, n[33].as_str(), n[35].as_str(), "blocks")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        17 => r(
            engine::dep_add(b, c, n[33].as_str(), n[35].as_str(), "blocks")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        18 => r(
            engine::dep_add(b, c, n[32].as_str(), n[EPH].as_str(), "related")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        19 => r(engine::dep_add(b, c, n[33].as_str(), "nope", "blocks")
            .map(|d| format!("{:?}", (d.action, d.dep_type)))),
        20 => r(
            engine::dep_add(b, c, n[33].as_str(), n[20].as_str(), "related")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        // aegis-9lq: dep remove read the whole board; it now reads only the
        // dependent. 21 removes the edge 16 added; 22 refuses a missing one.
        21 => r(
            engine::dep_remove(b, c, n[33].as_str(), n[35].as_str(), "blocks")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        22 => r(
            engine::dep_remove(b, c, n[33].as_str(), n[34].as_str(), "blocks")
                .map(|d| format!("{:?}", (d.action, d.dep_type))),
        ),
        _ => unreachable!(),
    }
}

const WRITES: usize = 23;

#[test]
fn scoped_reads_print_exactly_what_a_whole_snapshot_prints() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
        return;
    };
    let indexed = std::env::var_os("SEEDS_TEST_QUIPU_INDEX_PREPARER").is_some();
    if !indexed {
        eprintln!("Default/full search positive parity requires SEEDS_TEST_QUIPU_INDEX_PREPARER; both unprepared-server refusals are asserted below");
    }
    let (snap, n) = corpus();
    let mut a = load(&server.base, "https://seeds.local/project/scoped-a", &snap);
    let mut b = load(&server.base, "https://seeds.local/project/scoped-b", &snap);
    if !indexed {
        for full in [false, true] {
            let req = engine::SearchReq {
                query: "seed".into(),
                full,
                ..Default::default()
            };
            let error = a.search_page(&req).unwrap_err();
            assert!(
                error.message.contains("substring index")
                    || error.message.contains("substring reads require"),
                "unprepared server must refuse indexed search, full={full}: {error}"
            );
        }
    }
    let c = ctx();
    let mut all_ids: Vec<String> = a.snapshot(None).unwrap().seeds.keys().cloned().collect();
    all_ids.push("nope".into());
    let ids_seen: BTreeSet<&str> = all_ids.iter().map(String::as_str).collect();
    for want in [
        "irr-none",
        "irr-weird",
        "irr-lang",
        "irr-str",
        "irr-prio",
        &n[EPH],
        &n[20],
    ] {
        assert!(ids_seen.contains(want), "the corpus lacks {want}");
    }

    // Reads, one graph, both ways.
    let scoped = reads(&a, &c, &n, &all_ids, indexed);
    let whole = reads(&Whole(&mut a), &c, &n, &all_ids, indexed);
    assert_eq!(scoped.len(), whole.len());
    for (s, w) in scoped.iter().zip(&whole) {
        assert_eq!(s, w, "a scoped read printed something else");
    }
    // The comparison saw real answers, not only errors and empty pages.
    let shown = scoped
        .iter()
        .filter(|s| s.contains("\"comments\":[{"))
        .count();
    assert!(shown > 10, "only {shown} shows carried comments");
    assert!(scoped
        .iter()
        .any(|s| s.starts_with("list") && s.contains("irr-none")));
    assert!(scoped
        .iter()
        .any(|s| s.starts_with("ready") && s.contains(n[EPIC].as_str())));
    assert!(scoped
        .iter()
        .any(|s| s.starts_with("list") && s.contains("irr-weird")));

    // Writes, two identical graphs, one each way.
    for op in 0..WRITES {
        let sw = write(op, &mut a, &c, &n);
        let ww = write(op, &mut Whole(&mut b), &c, &n);
        assert_eq!(sw, ww, "write {op} returned something else");
        // The claims under test: one lands, one names its holder, one is blocked.
        match op {
            0 | 4 => assert!(sw.contains("in_progress"), "write {op}: {sw}"),
            1 => assert!(sw.contains("is blocked by"), "write {op}: {sw}"),
            2 => assert!(sw.contains("already claimed by tester"), "write {op}: {sw}"),
            7 => assert!(sw.contains("is blocked by"), "write {op}: {sw}"),
            16 => assert!(sw.contains("added"), "write {op}: {sw}"),
            21 => assert!(sw.contains("removed"), "write {op}: {sw}"),
            22 => assert!(sw.contains("has no"), "write {op}: {sw}"),
            _ => {}
        }
        let (sa, sb) = (a.snapshot(None).unwrap(), b.snapshot(None).unwrap());
        assert_eq!(
            format!("{:?}", sa.seeds),
            format!("{:?}", sb.seeds),
            "after write {op}"
        );
        assert_eq!(
            format!("{:?}", sa.comments),
            format!("{:?}", sb.comments),
            "after write {op}"
        );
    }
    // And the reads still agree on the graph the writes left.
    let scoped = reads(&a, &c, &n, &all_ids, indexed);
    let whole = reads(&Whole(&mut b), &c, &n, &all_ids, indexed);
    for (s, w) in scoped.iter().zip(&whole) {
        assert_eq!(
            s, w,
            "a scoped read printed something else after the writes"
        );
    }
}

// sattler's review of #100: a seed stored under an IRI other than its
// canonical one is found by the ready query (by id) but not by the scoped read
// (by IRI). ready must refuse, naming the id and both IRIs, never leave it out.
#[test]
fn ready_refuses_a_seed_stored_under_a_non_canonical_iri() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
        return;
    };
    let graph = "https://seeds.local/project/odd-iri";
    let mut r = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let c = ctx();
    let (fine, _) = engine::create(
        &mut r,
        &c,
        &CreateReq {
            title: "stored where it should be".into(),
            ..CreateReq::default()
        },
    )
    .unwrap();
    let odd = "https://seeds.local/elsewhere/odd-1";
    let q = format!(
        "INSERT DATA {{ GRAPH <{graph}> {{ <{odd}> a <{}> ; <{}> \"odd-1\" ; <{}> \"odd\" ; \
         <{}> \"open\" . }} }}",
        term::work_item(),
        term::identifier(),
        term::name(),
        term::status()
    );
    r.post(
        "/update",
        "application/x-www-form-urlencoded",
        &format!("update={}", super::form_encode(&q)),
        true,
    )
    .unwrap();
    // The whole snapshot reads it by id: it is ready.
    let whole = engine::ready(&Whole(&mut r), &c, &ReadyReq::default(), None).unwrap();
    let ids: Vec<&str> = whole.issues.iter().map(|s| s.id.as_str()).collect();
    assert!(
        ids.contains(&"odd-1") && ids.contains(&fine.id.as_str()),
        "{ids:?}"
    );
    // The scoped read cannot find it at its canonical IRI: a refusal, never
    // an answer without it.
    let e = engine::ready(&r, &c, &ReadyReq::default(), None).unwrap_err();
    assert_eq!(e.kind, crate::error::ErrorKind::Failed, "{}", e.message);
    for want in ["odd-1", odd, &vocab::item_iri("odd-1")] {
        assert!(
            e.message.contains(want),
            "{want} missing from: {}",
            e.message
        );
    }
}

#[test]
fn broad_full_search_refuses_at_the_candidate_bound() {
    let indexed = std::env::var_os("SEEDS_TEST_QUIPU_INDEX_PREPARER").is_some();
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/broad-search";
    let remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    // Enough matching metadata to exceed the request budget when read as
    // small per-subject UNION batches, without large bodies or comments.
    for batch in 0..15 {
        let mut triples = String::new();
        for n in batch * 200..(batch + 1) * 200 {
            let id = format!("broad-{n:04}");
            let status = if n % 4 == 0 { "closed" } else { "open" };
            triples +=
                &format!(
                "<{}> a <{}> ; <{}> \"{id}\" ; <{}> \"broad needle {n}\" ; <{}> \"{status}\" . ",
                vocab::item_iri(&id), term::work_item(), term::identifier(),
                term::name(), term::status());
        }
        remote
            .post(
                "/update",
                "application/x-www-form-urlencoded",
                &format!(
                    "update={}",
                    super::form_encode(&format!(
                        "INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} }}"
                    ))
                ),
                true,
            )
            .unwrap();
    }
    for all in [true, false] {
        let req = engine::SearchReq {
            query: "needle".into(),
            full: true,
            all,
            limit: Some(25),
            ..Default::default()
        };
        if !indexed {
            // The legacy-server matrix has no index preparer. Exercise its
            // refusal instead of reporting a skipped remote test as a pass.
            let error = remote.search_page(&req).unwrap_err();
            assert!(
                error.message.contains("substring")
                    || error.message.contains("acknowledge readiness"),
                "unprepared broad search must refuse, all={all}: {error}"
            );
            eprintln!("unprepared broad full search refusal verified (all={all})");
            continue;
        }
        let before = super::tests::seeds_queries(&server.base);
        let error = engine::search(&remote, &req, None).unwrap_err();
        let calls = super::tests::seeds_queries(&server.base) - before;
        assert!(
            error.message.contains("more than 25 matching identities"),
            "{error}"
        );
        assert!(calls <= 3, "broad full search made {calls} queries");
    }
}

#[test]
fn search_shadowing_and_identifier_counts_match_effective_snapshot() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/shadow-controls";
    let eph = vocab::ephemeral_graph(graph);
    let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    // Force matching metadata to page through a multi-valued subject. A row
    // boundary can split one seed's projected fields; it must not lose facts
    // or skip that seed when advancing the subject cursor.
    remote.subject_page = 2;
    let item = |id: &str| vocab::item_iri(id);
    let a = term::work_item();
    let id = term::identifier();
    let name = term::name();
    let desc = term::description();
    let status = term::status();
    let update = |r: &RemoteBackend, q: String| {
        r.post(
            "/update",
            "application/x-www-form-urlencoded",
            &format!("update={}", super::form_encode(&q)),
            true,
        )
        .unwrap();
    };
    update(&remote, format!("INSERT DATA {{ GRAPH <{graph}> {{
        <{}> a <{a}>, <https://example.org/ExtraType> ; <{id}> \"control\" ; <{name}> \"positive needle\" ; <{status}> \"open\" .
        <{}> a <{a}> ; <{id}> \"shadow\" ; <{name}> \"obsolete needle\" ; <{desc}> \"old needle description\" ; <{status}> \"open\" .
        <https://example.org/alias> a <{a}> ; <{id}> \"control\" ; <{name}> \"positive needle\" .
        <{}> a <{a}> ; <{id}> 42 ; <{name}> \"numeric needle\" .
        <{}> a <{a}> ; <{id}> \"bad-language\"@en ; <{name}> \"language needle\" .
        <{}> a <{a}> ; <{id}> <https://example.org/id> ; <{name}> \"IRI needle\" .
        <{}> <{id}> \"untyped\" ; <{name}> \"untyped needle\" .
        }} }}", item("control"),item("shadow"),item("bad-number"),item("bad-language"),item("bad-iri"),item("untyped")));
    assert_eq!(remote.ledger_issue_count().unwrap().0, 2);
    assert_eq!(
        remote.snapshot(None).unwrap().seeds.len(),
        2,
        "nonempty decoder control"
    );
    let compare = |r: &mut RemoteBackend,
                   query: &str,
                   full: bool,
                   all: bool,
                   expected: usize,
                   hidden: usize| {
        let req = engine::SearchReq {
            query: query.into(),
            full,
            all,
            limit: Some(100),
            ..Default::default()
        };
        if std::env::var_os("SEEDS_TEST_QUIPU_INDEX_PREPARER").is_none() {
            let error = engine::search(r, &req, None).unwrap_err();
            assert!(
                error.message.contains("acknowledge readiness")
                    || error.message.contains("substring index is not ready"),
                "{error:?}"
            );
            return;
        }
        let actual = engine::search(r, &req, None).unwrap();
        let old = engine::search(&Whole(r), &req, None).unwrap();
        assert_eq!(output::search_json(&actual), output::search_json(&old));
        assert_eq!(actual.page.total, expected);
        assert_eq!(actual.hidden_closed, hidden);
    };
    compare(&mut remote, "needle", false, true, 2, 0);
    compare(&mut remote, "old needle description", false, true, 1, 0);
    if std::env::var_os("SEEDS_TEST_QUIPU_INDEX_PREPARER").is_some() {
        for (query, any) in [
            ("description old needle", false),
            ("description missing", true),
            ("\"old needle\" description", false),
            ("\"description needle\"", false),
        ] {
            let req = engine::SearchReq {
                query: query.into(),
                any,
                all: true,
                ..Default::default()
            };
            let actual = engine::search(&remote, &req, None).unwrap();
            let expected = engine::search(&Whole(&mut remote), &req, None).unwrap();
            assert_eq!(
                output::search_json(&actual),
                output::search_json(&expected),
                "query={query}, any={any}"
            );
        }
    }

    update(&remote, format!("INSERT DATA {{ GRAPH <{eph}> {{ <{}> a <{a}> ; <{id}> \"shadow\" ; <{name}> \"replacement unrelated\" ; <{desc}> \"replacement unrelated\" ; <{status}> \"open\" . }} }}",item("shadow")));
    compare(&mut remote, "needle", false, true, 1, 0);
    compare(&mut remote, "old needle description", false, true, 0, 0);
    compare(&mut remote, "needle", true, true, 1, 0);
    update(
        &remote,
        format!(
            "DELETE WHERE {{ GRAPH <{eph}> {{ <{}> ?p ?o }} }}",
            item("shadow")
        ),
    );
    update(&remote, format!("INSERT DATA {{ GRAPH <{eph}> {{ <{}> a <{a}> ; <{id}> \"shadow\" ; <{name}> \"fresh needle\" ; <{desc}> \"fresh needle\" ; <{status}> \"closed\" . }} }}",item("shadow")));
    compare(&mut remote, "needle", false, false, 1, 1);
    compare(&mut remote, "needle", true, false, 1, 1);
    update(&remote, format!("DELETE DATA {{ GRAPH <{eph}> {{ <{}> <{name}> \"fresh needle\" ; <{desc}> \"fresh needle\" . }} }}; INSERT DATA {{ GRAPH <{eph}> {{ <{}> <{name}> \"unrelated\" ; <{desc}> \"unrelated\" . }} }}",item("shadow"),item("shadow")));
    update(&remote, format!("INSERT DATA {{ GRAPH <{graph}> {{ <https://example.org/comment-main> a <{}> ; <{}> <{}> ; <{}> 0 ; <{}> \"needle retained project comment\" . }} GRAPH <{eph}> {{ <https://example.org/comment-eph> a <{}> ; <{}> <{}> ; <{}> 1 ; <{}> \"ephemeral phrase\" . }} }}",term::comment(),term::comment_on(),item("shadow"),term::comment_index(),term::text(),term::comment(),term::comment_on(),item("control"),term::comment_index(),term::text()));
    compare(&mut remote, "needle", false, true, 1, 0);
    compare(&mut remote, "needle", true, false, 1, 1);
    compare(&mut remote, "needle", true, true, 2, 0);
    compare(&mut remote, "ephemeral phrase", true, true, 1, 0);
    update(&remote, format!("INSERT DATA {{ GRAPH <{graph}> {{ <https://example.org/comment-max> a <{}> ; <{}> <{}> ; <{}> 9223372036854775807 ; <{}> \"max range positive\" . }} }}", term::comment(),term::comment_on(),item("control"),term::comment_index(),term::text()));
    compare(&mut remote, "max range positive", true, true, 1, 0);
    assert_eq!(
        remote.snapshot(None).unwrap().comments.len(),
        3,
        "valid integer comment control"
    );
    for (number, position) in [
        "0.5",
        "-1",
        "\"0\"^^<http://www.w3.org/2001/XMLSchema#decimal>",
        "\"1\"^^<http://www.w3.org/2001/XMLSchema#long>",
        "\"9223372036854775808\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"18446744073709551616\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"1.5\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        "\"0\"@en",
        "\"0\"",
        "<https://example.org/index>",
    ]
    .iter()
    .enumerate()
    {
        let payload = format!("INSERT DATA {{ GRAPH <{graph}> {{ <https://example.org/invalid-comment-{number}> a <{}> ; <{}> <{}> ; <{}> {position} ; <{}> \"invalid-index-marker-{number}\" . }} }}",term::comment(),term::comment_on(),item("control"),term::comment_index(),term::text());
        let result = remote.post(
            "/update",
            "application/x-www-form-urlencoded",
            &format!("update={}", super::form_encode(&payload)),
            true,
        );
        if (4..=6).contains(&number) {
            // Some parser versions refuse oversized/invalid integer lexical
            // forms before storage. That is a proven write rejection, not an
            // empty decode result; the nonempty valid count remains controlled.
            if let Err(error) = &result {
                assert!(error.message.contains("integer"), "{error:?}");
            }
        } else {
            result.unwrap();
        }
    }
    // The served parser canonicalizes xsd:long into an integer term, which
    // the snapshot decoder accepts. Preserve that positive case as well.
    let decoded = remote.snapshot(None).unwrap();
    assert_eq!(decoded.comments.len(), 4);
    assert!(decoded
        .comments
        .iter()
        .any(|c| c.text == "invalid-index-marker-3" && c.index == 1));
    assert_eq!(
        remote.ledger_counts().unwrap().1,
        decoded.comments.len(),
        "exact count differs from the snapshot decoder"
    );
    for number in 0..10 {
        compare(
            &mut remote,
            &format!("invalid-index-marker-{number}"),
            true,
            true,
            usize::from(number == 3),
            0,
        );
    }
    assert_eq!(
        remote.ledger_issue_count().unwrap().0,
        remote.snapshot(None).unwrap().seeds.len()
    );
}

/// A direct ready on a board of 12,000 parent links orders by directive from
/// the few links its own candidates need, on a real server.
#[test]
fn direct_ready_keeps_the_directive_order_past_the_old_link_limit() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/many-links";
    let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let item = |id: &str, status: &str, parent: &str, label: &str| {
        let mut triples = format!(
            "<{}> a <{}> ; <{}> \"{id}\" ; <{}> \"{id}\" ; <{}> \"{status}\" ; <{}> <{}> .\n",
            vocab::item_iri(id),
            term::work_item(),
            term::identifier(),
            term::name(),
            term::status(),
            term::child_of(),
            vocab::item_iri(parent),
        );
        if !label.is_empty() {
            triples += &format!(
                "<{}> <{}> \"{label}\" .\n",
                vocab::item_iri(id),
                term::label()
            );
        }
        triples
    };
    let mut triples: Vec<String> = (0..12_000)
        .map(|n| item(&format!("old-{n}"), "closed", &format!("old-{}", n / 2), ""))
        .collect();
    // Two levels up, outside the candidates, every odd one carries the label.
    for n in 0..150 {
        let label = ["", "stiwi-directive"][n % 2];
        triples.push(item(
            &format!("work-{n:03}"),
            "open",
            &format!("mid-{n}"),
            "",
        ));
        triples.push(item(
            &format!("mid-{n}"),
            "closed",
            &format!("top-{n}.1"),
            "",
        ));
        triples.push(item(&format!("top-{n}"), "closed", "none", label));
    }
    for chunk in triples.chunks(1000) {
        let update = format!("INSERT DATA {{ GRAPH <{graph}> {{ {} }} }}", chunk.concat());
        remote
            .post("/update", "application/sparql-update", &update, true)
            .unwrap();
    }
    let req = ReadyReq {
        limit: Some(0),
        ..ReadyReq::default()
    };
    let started = std::time::Instant::now();
    let page = engine::ready(&remote, &ctx(), &req, None).unwrap();
    eprintln!("direct ready, 12,450 links: {:?}", started.elapsed());
    assert_eq!(page.directive_unavailable, None);
    let odd = (0..150).filter(|n| n % 2 == 1);
    let expected: Vec<String> = odd
        .chain((0..150).filter(|n| n % 2 == 0))
        .map(|n| format!("work-{n:03}"))
        .collect();
    let found: Vec<String> = page.issues.iter().map(|s| s.id.clone()).collect();
    assert_eq!(found, expected);
    // Without the evidence the same page is in the ordinary order.
    let plain = engine::ready(&Whole(&mut remote), &ctx(), &req, None).unwrap();
    assert!(plain.issues.iter().map(|s| &s.id).is_sorted());
}

// Owner history must not amplify a routine ready read. This runs against an
// isolated real server; the request counter measures discovery and readiness,
// while the unscoped ready query is the independent membership reference.
#[test]
fn owner_ready_requests_do_not_grow_with_closed_history() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/owner-history";
    let remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let owner = "reader";
    let mut triples = String::new();
    for n in 0..500 {
        triples += &format!(
            "<{}> a <{}> ; <{}> \"history-{n}\" ; <{}> <{}> ; <{}> \"closed\" .\n",
            vocab::item_iri(&format!("history-{n}")),
            term::work_item(),
            term::identifier(),
            term::assigned_to(),
            vocab::principal_iri(owner),
            term::status()
        );
    }
    for (id, status, assignment) in [
        (
            "open-iri",
            "open",
            format!("<{}>", vocab::principal_iri(owner)),
        ),
        ("open-literal", "open", format!("\"{owner}\"")),
        ("open-ops", "open", format!("\"{owner}\"")),
        ("deferred", "deferred", format!("\"{owner}\"")),
        ("blocked", "blocked", format!("\"{owner}\"")),
        ("unknown", "unexpected", format!("\"{owner}\"")),
        ("in-progress", "in_progress", format!("\"{owner}\"")),
        ("other-owner", "open", "\"different\"".into()),
        ("open-blocked", "open", format!("\"{owner}\"")),
    ] {
        triples += &format!(
            "<{}> a <{}> ; <{}> \"{id}\" ; <{}> {assignment} ; <{}> \"{status}\" .\n",
            vocab::item_iri(id),
            term::work_item(),
            term::identifier(),
            term::assigned_to(),
            term::status()
        );
    }
    triples += &format!(
        "<{}> <{}> <{}> .",
        vocab::item_iri("open-blocked"),
        term::blocked_on(),
        vocab::item_iri("blocked")
    );
    triples += &format!(
        "<{}> <{}> \"ops\" .",
        vocab::item_iri("open-ops"),
        term::issue_type()
    );
    // Missing status is not open; an unrelated graph cannot turn a local
    // blocker into a closed one or donate another owner's ready seed.
    triples += &format!(
        "<{}> a <{}> ; <{}> \"missing-status\" ; <{}> \"{owner}\" .",
        vocab::item_iri("missing-status"),
        term::work_item(),
        term::identifier(),
        term::assigned_to()
    );
    remote.post("/update", "application/sparql-update", &format!("INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} GRAPH <urn:unrelated> {{ <{}> <{}> \"closed\" . <{}> a <{}> ; <{}> \"foreign\" ; <{}> \"{owner}\" ; <{}> \"open\" . }} }}",vocab::item_iri("blocked"),term::status(),vocab::item_iri("foreign"),term::work_item(),term::identifier(),term::assigned_to(),term::status()),true).unwrap();
    let reference = remote.ready_ids(None).unwrap();
    let counter = || {
        let text = ureq::get(&format!("{}/metrics", server.base))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        text.lines()
            .filter(|line| {
                line.starts_with("quipu_http_client_requests_total{")
                    && line.contains("client=\"seeds\"")
                    && line.contains("endpoint=\"/query\"")
            })
            .map(|line| line.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
            .sum::<u64>()
    };
    let before = counter();
    let found = remote
        .ready_ids_where(&crate::backend::SeedQuery {
            assignee: Some(owner.into()),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
    let requests = counter() - before;
    assert_eq!(found, ids(&["open-iri", "open-literal"]));
    assert!(
        found.iter().all(|id| reference.contains(id)),
        "membership differs from unscoped readiness"
    );
    eprintln!("owner history: 500 closed, 2 ready, {requests} query requests");
    assert!(
        requests <= 5,
        "closed history amplified readiness into {requests} queries"
    );
}

#[test]
fn owner_ready_discovery_errors_never_become_an_empty_ready_set() {
    use std::io::{BufRead, Read, Write};
    for (status, reply, expected) in [
        ("503 Service Unavailable", "{}", "503"),
        (
            "200 OK",
            r#"{"results":{"bindings":[]},"truncated":true}"#,
            "truncated",
        ),
        ("200 OK", r#"{"rows":[]}"#, "SPARQL results JSON"),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            // Health once, then exhaust the bounded transient-read retries.
            let requests = if status.starts_with("503") { 6 } else { 2 };
            for number in 0..requests {
                let (mut stream, _) = crate::native::test_tcp::accept_until(
                    &listener,
                    std::time::Instant::now() + std::time::Duration::from_secs(30),
                    || false,
                )
                .unwrap()
                .unwrap();
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut bytes = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            bytes = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; bytes];
                reader.read_exact(&mut body).unwrap();
                let (code, content) = if number == 0 {
                    assert!(line.starts_with("GET /health "));
                    ("200 OK", "{}")
                } else {
                    assert!(line.starts_with("POST /query "));
                    (status, reply)
                };
                write!(stream, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{content}", content.len()).unwrap();
            }
        });
        let remote = RemoteBackend::connect(&base, "urn:owner-errors", None, None, &[]).unwrap();
        let error = remote
            .ready_ids_where(&crate::backend::SeedQuery {
                assignee: Some("reader".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            error.message.contains(expected),
            "expected {expected}: {error:?}"
        );
        handle.join().unwrap();
    }
}

/// A backend that refuses every whole-board read: a scoped command must
/// answer from the named items alone (aegis-9lq).
struct NoWhole<'a>(&'a mut RemoteBackend);

impl Backend for NoWhole<'_> {
    fn snapshot(&self, _at: Option<u64>) -> Result<Snapshot> {
        Err(SdError::failed("whole-board snapshot refused by the test"))
    }
    fn scoped_reads(&self) -> bool {
        true
    }
    fn snapshot_items(&self, ids: &[String]) -> Result<Snapshot> {
        self.0.snapshot_items(ids)
    }
    fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
        self.0.snapshot_seeds(ids)
    }
    fn snapshot_dependents(&self, ids: &[String]) -> Result<Snapshot> {
        self.0.snapshot_dependents(ids)
    }
    fn subjects_of_id(&self, id: &str) -> Result<Vec<String>> {
        self.0.subjects_of_id(id)
    }
    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        self.0.ready_ids(at)
    }
    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        self.0.commit(batch, ctx)
    }
    fn claims_of(&self, id: &str) -> Result<Vec<(u64, crate::backend::Claims)>> {
        self.0.claims_of(id)
    }
    fn max_write_bytes(&self) -> Option<usize> {
        self.0.max_write_bytes()
    }
    fn max_write_clauses(&self) -> Option<usize> {
        self.0.max_write_clauses()
    }
}

// aegis-9lq: on a large board, `sd dep list` and `sd dep remove` took a
// whole snapshot and the server refused the join (HTTP 422). They must answer
// from the item, its targets and its dependents.
#[test]
fn dep_list_and_remove_never_read_the_whole_board() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
        return;
    };
    let mut r = RemoteBackend::connect(
        &server.base,
        "https://seeds.local/project/dep-scope",
        None,
        None,
        &[],
    )
    .unwrap();
    let c = ctx();
    let mk = |r: &mut RemoteBackend, title: &str| {
        engine::create(
            r,
            &c,
            &CreateReq {
                title: title.into(),
                ..CreateReq::default()
            },
        )
        .unwrap()
        .0
        .id
    };
    let (a, b, other) = (
        mk(&mut r, "dependent"),
        mk(&mut r, "blocker"),
        mk(&mut r, "unrelated"),
    );
    engine::dep_add(&mut r, &c, &a, &b, "blocks").unwrap();
    let mut n = NoWhole(&mut r);
    // Positive control: a pinned read keeps the whole snapshot, so it is refused here.
    let pinned = engine::dep_list(&n, &a, false, Some(1)).unwrap_err();
    assert!(
        pinned.message.contains("whole-board snapshot refused"),
        "{}",
        pinned.message
    );
    let down = engine::dep_list(&n, &a, false, None).unwrap();
    assert_eq!(
        down.iter()
            .map(|d| d.depends_on_id.as_str())
            .collect::<Vec<_>>(),
        vec![b.as_str()]
    );
    assert!(down[0].other.is_some(), "the target's body is read too");
    let up = engine::dep_list(&n, &b, true, None).unwrap();
    assert_eq!(
        up.iter().map(|d| d.issue_id.as_str()).collect::<Vec<_>>(),
        vec![a.as_str()]
    );
    assert!(engine::dep_list(&n, &other, true, None).unwrap().is_empty());
    let missing = engine::dep_remove(&mut n, &c, &a, &other, "blocks").unwrap_err();
    assert!(missing.message.contains("has no"), "{}", missing.message);
    let removed = engine::dep_remove(&mut n, &c, &a, &b, "blocks").unwrap();
    assert_eq!(removed.action, "removed");
    assert!(
        engine::dep_list(&n, &a, false, None).unwrap().is_empty(),
        "the remove is visible on re-list"
    );
    assert!(engine::dep_list(&n, &b, true, None).unwrap().is_empty());
}

#[test]
fn label_aggregate_matches_whole_snapshot_with_ephemeral_shadowing() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIP: set SEEDS_TEST_QUIPU_SERVER for actual label aggregate control");
        return;
    };
    let (snapshot, _) = corpus();
    let mut remote = load(&server.base, "urn:label-aggregate-control", &snapshot);
    let label = term::label();
    let action = term::work_item();
    let identifier = term::identifier();
    let eph = vocab::ephemeral_graph("urn:label-aggregate-control");
    remote.register_graph(true).unwrap();
    let id = snapshot.seeds.keys().next().unwrap();
    let subject = vocab::item_iri(id);
    let query = format!("INSERT DATA {{ GRAPH <{eph}> {{ <{subject}> a <{action}> ; <{identifier}> \"{id}\" ; <{label}> \"ephemeral-only\" . }} GRAPH <urn:label-aggregate-control> {{ <urn:alias> a <{action}> ; <{identifier}> \"{id}\" ; <{label}> \"shadowed-alias\" . }} }}");
    remote
        .post(
            "/update",
            "application/x-www-form-urlencoded",
            &format!("update={}", super::form_encode(&query)),
            true,
        )
        .unwrap();
    let expected = engine::label_counts(&Whole(&mut remote), None).unwrap();
    let actual = engine::label_counts(&remote, None).unwrap();
    assert!(
        !actual.is_empty(),
        "positive labelled seeds must be covered"
    );
    assert_eq!(actual, expected);
    assert_eq!(
        engine::labels(&remote, None, None).unwrap(),
        expected.into_iter().map(|(l, _)| l).collect::<Vec<_>>()
    );
}

#[test]
fn changelog_reads_aliases_and_reopened_ephemeral_shadows() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER for changelog shadow control");
        return;
    };
    let (snapshot, _) = corpus();
    let graph = "urn:changelog-shadow-control";
    let mut remote = load(&server.base, graph, &snapshot);
    remote.register_graph(true).unwrap();
    let seed = snapshot
        .seeds
        .values()
        .find(|s| s.status == "closed")
        .unwrap();
    let eph = vocab::ephemeral_graph(graph);
    let query = format!(
        "INSERT DATA {{ GRAPH <{eph}> {{ <urn:reopened-alias> a <{}> ; <{}> \"{}\" ; <{}> \"open\" . }} }}",
        term::work_item(), term::identifier(), seed.id, term::status()
    );
    remote
        .post(
            "/update",
            "application/x-www-form-urlencoded",
            &format!("update={}", super::form_encode(&query)),
            true,
        )
        .unwrap();
    for since in [None, Some("2026-01-01T00:00:00Z")] {
        let expected = engine::changelog(&Whole(&mut remote), since, None).unwrap();
        assert!(!expected.is_empty(), "positive closed control must survive");
        assert!(expected
            .iter()
            .flat_map(|g| &g.issues)
            .all(|s| s.id != seed.id));
        assert_eq!(engine::changelog(&remote, since, None).unwrap(), expected);
    }
}

// aegis-10m: the intake gate's brief read decodes every open seed exactly as
// the full read does, apart from the bodies it leaves out.
#[test]
fn a_brief_intake_read_matches_the_full_read_apart_from_bodies() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
        return;
    };
    let (snap, _) = corpus();
    let a = load(&server.base, "https://seeds.local/project/brief-a", &snap);
    let q = crate::backend::SeedQuery {
        statuses: Some(
            ["open", "hooked", "in_progress", "blocked", "deferred"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        ),
        ..Default::default()
    };
    let full = a.snapshot_where(&q).unwrap();
    let brief = a.snapshot_where_brief(&q).unwrap();
    assert!(
        full.seeds.values().any(|s| s.description.is_some()),
        "the corpus must carry bodies for this row to mean anything"
    );
    let beads = vocab::seeds("beadsJson");
    let mut expected = full.seeds.clone();
    for s in expected.values_mut() {
        s.description = None;
        s.notes = None;
        s.design = None;
        s.acceptance_criteria = None;
        s.extra.retain(|(p, _)| p != &beads);
    }
    assert_eq!(format!("{:?}", brief.seeds), format!("{expected:?}"));
    assert!(
        brief.seeds.len() > 5,
        "only {} active seeds",
        brief.seeds.len()
    );
}

#[test]
fn haul_lifecycle_round_trips_on_remote_store() {
    let Some(server) = quipu_server() else {
        return;
    };
    let mut remote = RemoteBackend::connect(
        &server.base,
        "https://example.invalid/haul",
        None,
        None,
        &[],
    )
    .unwrap();
    let c = ctx();
    let ids = ["first", "second"].map(|title| {
        engine::create(
            &mut remote,
            &c,
            &CreateReq {
                title: title.into(),
                labels: vec!["repo:example/project".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .0
        .id
    });
    let group = crate::haul::create(
        &mut remote,
        &c,
        "group",
        &ids,
        &[],
        crate::haul::Config::default().plan(),
    )
    .unwrap();
    let expected = ids
        .iter()
        .map(|id| (crate::vocab::item_iri(id), group.id.clone()))
        .collect();
    let edges = remote
        .haul_member_edges(std::slice::from_ref(&group.id))
        .unwrap();
    assert_eq!(edges, expected);
    let mut pinned = RemoteBackend::connect(
        &server.base,
        "https://example.invalid/haul",
        None,
        None,
        &[],
    )
    .unwrap();
    // Older servers report no watermark: the view refuses there.
    if pinned.watermark().unwrap().is_some() {
        pinned.pin_haul_reads(None).unwrap();
        let (page, bound) = engine::ready_hauls(&pinned, &c, &Default::default(), None).unwrap();
        assert_eq!(page.issues.len(), 1);
        assert_eq!(page.issues[0].id, group.id);
        let listed: Vec<_> = bound[&group.id].iter().map(|s| s.id.clone()).collect();
        assert_eq!(listed, ids);
    } else {
        let err = pinned.pin_haul_reads(None).unwrap_err();
        assert_eq!(err.kind, crate::error::ErrorKind::Refused);
    }
    use crate::haul::{finish, start, Finish, State};
    let running = start(&mut remote, &c, &group.id, "runner").unwrap();
    assert_eq!(crate::haul::show(&remote, &group.id).unwrap(), running);
    let closed = finish(
        &mut remote,
        &c,
        &group.id,
        Finish {
            job: Some("runner"),
            state: State::Done,
            reason: None,
            force: None,
            actuals: None,
        },
        &[],
    )
    .unwrap();
    assert_eq!(crate::haul::show(&remote, &group.id).unwrap(), closed);
}

#[test]
fn hidden_kind_counts_match_model_without_listing_hidden_bodies() {
    let Some(server) = quipu_server() else {
        return;
    };
    let mut remote = RemoteBackend::connect(
        &server.base,
        "https://example.invalid/hidden-kinds",
        None,
        None,
        &[],
    )
    .unwrap();
    let c = ctx();
    let mut created = Vec::new();
    for (kind, label, status, defer) in [
        ("ask", "selected", "open", None),
        ("ops", "selected", "open", None),
        ("ask", "other", "open", None),
        ("ask", "selected", "closed", None),
        ("ops", "selected", "deferred", Some("2026-01-01")),
        ("ops", "selected", "deferred", Some("2027-01-01T00:00:00Z")),
        ("ask", "selected", "open", None),
        ("task", "selected", "open", None),
        ("task", "selected", "open", None),
    ] {
        let (s, _) = engine::create(
            &mut remote,
            &c,
            &CreateReq {
                title: "Count fixture".into(),
                issue_type: Some(kind.into()),
                labels: vec![label.into(), "repo:example/project".into()],
                default: (kind == "ask").then(|| "Continue".into()),
                expires_at: (kind == "ask").then(|| "2027-01-01T00:00:00Z".into()),
                status: (status != "closed").then(|| status.into()),
                defer: defer.map(str::to_string),
                ..Default::default()
            },
        )
        .unwrap();
        if status == "closed" {
            engine::close(
                &mut remote,
                &c,
                std::slice::from_ref(&s.id),
                Some("Fixture closed"),
                false,
            )
            .unwrap();
        }
        created.push(s.id);
    }
    let group = crate::haul::create(
        &mut remote,
        &c,
        "Count group",
        &created[7..],
        &[],
        crate::haul::Config::default().plan(),
    )
    .unwrap();
    assert_eq!(crate::haul::show(&remote, &group.id).unwrap(), group);
    engine::dep_add(&mut remote, &c, &created[6], &created[7], "blocks").unwrap();
    crate::blockers::engine::gate(
        &mut remote,
        &c,
        &created[0],
        "reviewer",
        "Decision needed",
        Some("2026-11-01T00:00:00Z"),
    )
    .unwrap();
    assert_eq!(
        engine::count(&remote, &Default::default(), None)
            .unwrap()
            .total,
        2
    );
    let mut requests = Vec::new();
    for labels in [vec![], vec!["selected".into()], vec!["absent".into()]] {
        let filter = Filter {
            labels,
            ..Default::default()
        };
        for all in [false, true] {
            for deferred in [false, true] {
                requests.push(engine::HiddenKindReq::List(ListReq {
                    filter: filter.clone(),
                    all,
                    deferred,
                    ..Default::default()
                }));
            }
        }
        for include_deferred in [false, true] {
            requests.push(engine::HiddenKindReq::Ready(
                ReadyReq {
                    filter: filter.clone(),
                    include_deferred,
                    ..Default::default()
                },
                c.now.clone(),
            ));
        }
    }
    for request in requests {
        let actual = engine::hidden_kind_count(&remote, &request, None).unwrap();
        let expected = engine::hidden_kind_count(&Whole(&mut remote), &request, None).unwrap();
        assert_eq!(actual, expected, "{request:?}");
    }
    assert_eq!(
        engine::hidden_kind_count(
            &remote,
            &engine::HiddenKindReq::List(ListReq::default()),
            None
        )
        .unwrap(),
        5
    );
    assert_eq!(
        engine::hidden_kind_count(
            &remote,
            &engine::HiddenKindReq::Ready(ReadyReq::default(), c.now),
            None
        )
        .unwrap(),
        4
    );
    let lapsed = engine::HiddenKindReq::Ready(ReadyReq::default(), "2027-01-02T00:00:00Z".into());
    assert_eq!(
        engine::hidden_kind_count(&remote, &lapsed, None).unwrap(),
        6
    );
    assert_eq!(
        engine::hidden_kind_count(&Whole(&mut remote), &lapsed, None).unwrap(),
        6
    );
}

#[test]
fn small_list_reuses_full_facts_and_bounds_requests() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/small-list";
    let mut remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let candidates = (0..51).map(|n| format!("small-{n:02}")).collect::<Vec<_>>();
    let mut triples = String::new();
    for (index, id) in candidates.iter().enumerate() {
        let status = if index == 0 { "closed" } else { "open" };
        triples += &format!(
            "<{}> a <{}> ; <{}> \"{id}\" ; <{}> \"Title {id}\" ; <{}> \"{status}\" .\n",
            vocab::item_iri(id),
            term::work_item(),
            term::identifier(),
            term::name(),
            term::status()
        );
    }
    remote
        .post(
            "/update",
            "application/sparql-update",
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} }}"),
            true,
        )
        .unwrap();
    let counter = || {
        let metrics = ureq::get(&format!("{}/metrics", server.base))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        metrics
            .lines()
            .filter(|line| {
                line.starts_with("quipu_http_client_requests_total{")
                    && line.contains("client=\"seeds\"")
                    && line.contains("endpoint=\"/query\"")
            })
            .map(|line| line.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
            .sum::<u64>()
    };
    for (count, expected_requests) in [(1, 2), (25, 3), (50, 3), (51, 4)] {
        for offset in [0, 3] {
            let req = ListReq {
                filter: Filter {
                    ids: candidates[..count].to_vec(),
                    ..Default::default()
                },
                limit: Some(5),
                offset,
                ..Default::default()
            };
            let before = counter();
            let actual = engine::list(&remote, &req, None).unwrap();
            let requests = counter() - before;
            let expected = engine::list(&Whole(&mut remote), &req, None).unwrap();
            assert_eq!(
                output::list_json(&actual),
                output::list_json(&expected),
                "count={count}, offset={offset}"
            );
            eprintln!("count={count}, offset={offset}: {requests} query requests");
            assert_eq!(
                requests, expected_requests,
                "count={count}, offset={offset}"
            );
        }
    }
}

// A best-effort closed-window read asks for at most cap + 1 DISTINCT ids, so
// an over-cap window is answered without reading every id closed in it, and
// the answer means what the uncapped read meant: the exact ids at or under
// the cap, None over it. An alias subject repeating an id is one id, never
// one that hides a real one past the cap.
#[test]
fn the_capped_closed_window_read_is_exact_at_the_cap_and_none_past_it() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/closed-cap";
    let remote = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let closed = |subject: &str, id: &str, at: &str| {
        format!(
            "<{subject}> a <{}> ; <{}> \"{id}\" ; <{}> \"closed\" ; <{}> \"{at}\" .\n",
            term::work_item(),
            term::identifier(),
            term::status(),
            term::closed_at()
        )
    };
    let mut triples = String::new();
    for n in 0..4 {
        triples += &closed(
            &vocab::item_iri(&format!("c-{n}")),
            &format!("c-{n}"),
            "2026-12-10T00:00:00Z",
        );
    }
    // An alias subject for c-0: the same id twice must count once.
    triples += &closed(
        "https://seeds.local/item/alias-of-c-0",
        "c-0",
        "2026-12-11T00:00:00Z",
    );
    // Closed before the window: never counted.
    triples += &closed(&vocab::item_iri("old"), "old", "2026-10-01T00:00:00Z");
    remote
        .post(
            "/update",
            "application/sparql-update",
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} }}"),
            true,
        )
        .unwrap();
    let since = Some("2026-11-13");
    let all = remote.closed_since_ids(since).unwrap().unwrap();
    assert_eq!(all.len(), 4, "{all:?}");
    // At or above the size: exactly the uncapped answer.
    assert_eq!(
        remote.closed_since_ids_capped(since, 4).unwrap(),
        Some(all.clone())
    );
    assert_eq!(
        remote.closed_since_ids_capped(since, 40).unwrap(),
        Some(all)
    );
    // Below it: None, even though the alias makes five rows for four ids.
    assert_eq!(remote.closed_since_ids_capped(since, 3).unwrap(), None);
    assert!(remote
        .snapshot_closed_since_capped(since, 3)
        .unwrap()
        .is_none());
    assert_eq!(
        remote
            .snapshot_closed_since_capped(since, 4)
            .unwrap()
            .unwrap()
            .seeds
            .len(),
        4
    );
}

/// A show or list pinned with `--at` reads only what it prints, as of its
/// pin, and prints exactly what a whole snapshot as of that pin prints. The
/// writes after the pin must not show through either way.
#[test]
fn pinned_scoped_reads_print_what_a_pinned_whole_snapshot_prints() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER to a quipu-server binary to run this");
        return;
    };
    let graph = "https://seeds.local/project/pinned";
    let (snap, n) = corpus();
    let mut a = load(&server.base, graph, &snap);
    // Compatibility servers expose the transaction log before /watermark.
    let pin = super::tests::latest_tx(&a);
    assert!(pin > 0, "fixture must have committed");
    let c = ctx();
    engine::comment_add(&mut a, &c, &n[0], "after the pin", None).unwrap();
    engine::update(
        &mut a,
        &c,
        &ids(&[n[1].as_str()]),
        &UpdateReq {
            status: Some("in_progress".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let late = CreateReq {
        title: "created after the pin".into(),
        parent: Some(n[2].clone()),
        ..Default::default()
    };
    engine::create(&mut a, &c, &late).unwrap();

    let mut pinned = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    pinned.subject_page = 7;
    pinned.pin_reads(pin);
    assert_eq!(pinned.read_pin(), Some(pin));
    let whole = Whole(&mut a);
    let mut all_ids: Vec<String> = whole
        .snapshot(Some(pin))
        .unwrap()
        .seeds
        .keys()
        .cloned()
        .collect();
    all_ids.push("nope".into());

    let show = |b: &dyn Backend, v: &[String]| match engine::show(b, v, Some(pin)) {
        Ok(views) => format!("show {v:?}\n{}", output::show_json(&views)),
        Err(e) => format!("show {v:?} {}", err(&e)),
    };
    let mut shows: Vec<Vec<String>> = all_ids.iter().map(|id| vec![id.clone()]).collect();
    shows.push(ids(&[n[3].as_str(), n[1].as_str(), n[EPH].as_str()]));
    let mut compared = 0;
    for v in &shows {
        assert_eq!(
            show(&pinned, v),
            show(&whole, v),
            "a pinned scoped show differs"
        );
        compared += 1;
    }
    assert!(compared > 60);
    assert!(!show(&pinned, &ids(&[n[0].as_str()])).contains("after the pin"));
    let current = engine::show(&*whole.0, &ids(&[n[0].as_str()]), None).unwrap();
    assert!(output::show_json(&current)
        .to_string()
        .contains("after the pin"));

    let f = |set: &dyn Fn(&mut Filter)| {
        let mut f = Filter::default();
        set(&mut f);
        f
    };
    let filters = [
        Filter::default(),
        f(&|f: &mut Filter| f.status = Some("open".into())),
        f(&|f: &mut Filter| f.labels = vec!["infra".into()]),
        f(&|f: &mut Filter| f.issue_type = Some("task".into())),
        f(&|f: &mut Filter| f.parent = Some(n[EPIC].as_str().into())),
        f(&|f: &mut Filter| f.ids = ids(&[n[1].as_str(), n[2].as_str(), "nope"])),
        f(&|f: &mut Filter| f.title_contains = Some("seed 1".into())),
    ];
    for filter in &filters {
        for (all, deferred, limit, offset, sort) in [
            (false, false, None, 0, None),
            (true, true, Some(2), 0, None),
            (true, false, Some(0), 0, Some("created")),
            (false, true, Some(5), 3, Some("id")),
        ] {
            let req = ListReq {
                filter: filter.clone(),
                all,
                limit,
                sort: sort.map(str::to_string),
                offset,
                deferred,
                ..ListReq::default()
            };
            let list = |b: &dyn Backend| match engine::list(b, &req, Some(pin)) {
                Ok(p) => format!(
                    "{}\n{}\n{:?}",
                    output::seeds_json(&p.issues),
                    output::page_text(&p, "matching"),
                    p.dependent_counts
                ),
                Err(e) => err(&e),
            };
            assert_eq!(
                list(&pinned),
                list(&whole),
                "a pinned scoped list differs: {req:?}"
            );
        }
    }
    let every = ListReq {
        all: true,
        limit: Some(0),
        ..ListReq::default()
    };
    let titles = |b: &dyn Backend, at| {
        engine::list(b, &every, at)
            .unwrap()
            .issues
            .iter()
            .any(|s| s.title == "created after the pin")
    };
    assert!(!titles(&pinned, Some(pin)));
    assert!(titles(&*whole.0, None));
}

#[test]
fn pinned_small_list_bounds_large_cohorts() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/paged#operations-log";
    let (snap, _) = corpus();
    let mut a = load(&server.base, graph, &snap);
    for chunk in 0..5 {
        let mut triples = String::new();
        for i in 0..100 {
            let id = format!("bulk-{chunk}-{i:04}");
            triples += &format!(
                r#"<{}> a <{}> ; <{}> "{id}" ; <{}> "{}" ."#,
                vocab::item_iri(&id),
                term::work_item(),
                term::identifier(),
                term::description(),
                "x".repeat(512)
            );
        }
        a.post(
            "/update",
            "application/sparql-update",
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} }}"),
            true,
        )
        .unwrap();
    }
    let item = |id: &str| {
        format!(
            r#"<{}> a <{}> ; <{}> "{id}" ; <{}> 0"#,
            vocab::item_iri(id),
            term::work_item(),
            term::identifier(),
            term::priority()
        )
    };
    let target = vocab::item_iri("first");
    let insert = |graph: &str, triples: String| {
        a.post(
            "/update",
            "application/sparql-update",
            &format!("INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} }}"),
            true,
        )
        .unwrap();
    };
    insert("urn:other", format!("{} .", item("foreign")));
    insert(
        graph,
        format!(
            r#"{} ; <{}> "closed" . {} ; <{}> <{target}> ."#,
            item("first"),
            term::status(),
            item("shadowed"),
            term::blocked_on()
        ),
    );
    insert(
        &vocab::ephemeral_graph(graph),
        format!(
            "{} . {} . {} ; <{}> <{target}> ; <{}> <{target}> .",
            item("first"),
            item("shadowed"),
            item("source"),
            term::blocked_on(),
            term::related_to()
        ),
    );
    // Neither half of an identity alone makes a member or a dependent.
    // An edge in another graph cannot borrow the main graph's identity.
    insert(
        graph,
        format!(
            r#"<urn:no-type> <{}> "incomplete" ; <{}> <{target}> .
               <urn:no-id> a <{}> ; <{}> <{target}> . {} ."#,
            term::identifier(),
            term::related_to(),
            term::work_item(),
            term::blocked_on(),
            item("valid"),
        ),
    );
    insert(
        &vocab::ephemeral_graph(graph),
        format!(
            "<{}> <{}> <{target}> .",
            vocab::item_iri("valid"),
            term::child_of()
        ),
    );
    // A target whose only incoming edge lacks a source identity must
    // remain on the page with a zero count.
    insert(
        graph,
        format!(
            "{} . <urn:no-id> <{}> <{}> .",
            item("lone"),
            term::blocked_on(),
            vocab::item_iri("lone")
        ),
    );
    let pin = super::tests::latest_tx(&a);
    insert(graph, format!("{} .", item("after")));
    a.subject_page = 1000;
    let mut pinned = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    pinned.pin_reads(pin);
    for limit in [3, 50] {
        let req = ListReq {
            limit: Some(limit),
            ..Default::default()
        };
        let expected = output::list_json(&engine::list(&Whole(&mut a), &req, Some(pin)).unwrap());
        let requests = || super::tests::seeds_requests(&server.base, "/query");
        let before = requests();
        let page = engine::list(&pinned, &req, Some(pin)).unwrap();
        assert_eq!(requests() - before, 1);
        let actual = output::list_json(&page);
        assert!(page.total > 500);
        assert_eq!(page.issues[0].id, "first");
        assert!(page.issues[0].ephemeral);
        assert_eq!(page.dependent_counts["first"], 2);
        assert_eq!(page.dependent_counts["lone"], 0);
        assert_eq!(actual["issues"].as_array().unwrap().len(), limit);
        assert_eq!(actual, expected);
    }
}

#[test]
fn pinned_small_list_keeps_current_admission_and_rejects_incomplete_pages() {
    use crate::native::attest::Signer;
    let (base, worker) = super::gateway_tests::server(vec![
        (200, r#"{"store_id":"urn:uuid:list-fixture"}"#),
        (
            200,
            r#"{"results":{"bindings":[{"probe":{"type":"literal","value":"complete"}}]}}"#,
        ),
        (
            200,
            r#"{"results":{"bindings":[{"total":{"type":"literal","value":"0"}}]}}"#,
        ),
        (
            200,
            r#"{"results":{"bindings":[{"total":{"type":"literal","value":"1"}}]}}"#,
        ),
        (200, r#"{"results":{"bindings":[]},"truncated":true}"#),
        (403, "denied"),
    ]);
    let signer = Signer::from_seed([91; 32], "fixture-session", "urn:fixture:issuer").unwrap();
    let mut remote =
        RemoteBackend::prepare(&base, "urn:board", None, Some(signer), &[], None, None).unwrap();
    remote.pin_reads(42);
    assert!(!remote.legacy_present().unwrap());
    let req = ListReq {
        limit: Some(3),
        ..Default::default()
    };
    let read = || engine::list(&remote, &req, Some(42));
    assert_eq!(read().unwrap().total, 0);
    assert!(read().is_err());
    assert!(read().is_err());
    assert!(read().unwrap_err().message.contains("403"));
    let requests = worker.join().unwrap();
    assert!(requests[0].starts_with("GET /stats "));
    let query = |index: usize| {
        assert!(requests[index].starts_with("POST /query "));
        serde_json::from_str::<serde_json::Value>(requests[index].split_once('\n').unwrap().1)
            .unwrap()
    };
    assert!(query(1).get("tx").is_none());
    let page = query(2);
    assert_eq!(page["tx"], 42);
    let sparql = page["query"].as_str().unwrap();
    assert!(sparql.contains("ORDER BY ?priority ?created ?id LIMIT 3"));
    assert!(!sparql.contains("NOT EXISTS"));
    let (scans, _) = sparql.split_once("LIMIT 3").unwrap();
    assert_eq!(scans.matches("GROUP BY ?s HAVING(COUNT(?ident) > 0 && COUNT(?action) > 0 && COUNT(?hidden) = 0 && COUNT(?kind) = 0)").count(), 4);
    assert!(!scans.contains("OPTIONAL"));
    assert!(!scans.contains("MINUS { ?s"));
    let (_, after_page) = sparql.split_once("LIMIT 3").unwrap();
    let (edges, validation) = after_page.split_once("AS ?owner").unwrap();
    for edge in super::simple_show::dependency_edges() {
        assert_eq!(
            edges.matches(&format!("?source <{edge}> ?target")).count(),
            2
        );
    }
    assert!(!edges.contains(&term::identifier()));
    let lookup = validation.split_once("AS ?check").unwrap().0;
    assert!(lookup.contains(&format!("?owner a <{}>", term::work_item())));
    assert!(!lookup.contains("OPTIONAL"));
}

#[test]
fn pinned_operations_page_with_dense_history() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/history#operations-log";
    let writer = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let insert = |triples: String| {
        writer
            .post(
                "/update",
                "application/sparql-update",
                &format!("INSERT DATA {{ GRAPH <{graph}> {{ {triples} }} }}"),
                true,
            )
            .unwrap();
    };
    // Two edges per item cross the store's 16,384-row subject
    // lookup threshold. Only one edge kind points into the page.
    for chunk in 0..140 {
        let mut triples = String::new();
        for i in chunk * 100..(chunk + 1) * 100 {
            let id = format!("entry-{i:05}");
            triples += &format!(
                r#"<{}> a <{}> ; <{}> "{id}" ; <{}> "{}" ; <{}> "{}" ; <{}> {} ; <{}> "2026-01-01" ; <{}> "{}" ; <{}> <{}> ; <{}> <{}> ."#,
                vocab::item_iri(&id),
                term::work_item(),
                term::identifier(),
                term::status(),
                if i % 5 == 0 { "open" } else { "closed" },
                term::issue_type(),
                if i % 10 == 0 { "ops" } else { "task" },
                term::priority(),
                i % 3,
                term::created_at(),
                term::description(),
                "x".repeat(512),
                term::related_to(),
                vocab::item_iri("off-page"),
                term::blocked_on(),
                vocab::item_iri(&format!("entry-{:05}", i % 100))
            );
        }
        insert(triples);
    }
    let pin = super::tests::latest_tx(&writer);
    insert(format!(
        r#"<{}> a <{}> ; <{}> "after" ; <{}> 0 ."#,
        vocab::item_iri("after"),
        term::work_item(),
        term::identifier(),
        term::priority()
    ));
    let mut reader = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    reader.pin_reads(pin);
    let requests = || super::tests::seeds_requests(&server.base, "/query");
    let before = requests();
    let start = std::time::Instant::now();
    let result = engine::list(
        &reader,
        &ListReq {
            limit: Some(3),
            ..Default::default()
        },
        Some(pin),
    );
    eprintln!(
        "dense page {:?}, queries {}",
        start.elapsed(),
        requests() - before
    );
    let page = result.unwrap();
    assert_eq!(requests() - before, 1);
    assert_eq!(page.total, 1400);
    assert!(page.has_more);
    let json = output::list_json(&page);
    assert_eq!(json["issues"].as_array().unwrap().len(), 3);
    for (issue, id) in page
        .issues
        .iter()
        .zip(["entry-00015", "entry-00045", "entry-00075"])
    {
        assert_eq!(issue.id, id);
        assert_eq!(page.dependent_counts[id], 140);
    }
}

#[test]
fn pinned_exact_show_tracks_moves_and_deletes_at_the_pin() {
    let Some(server) = quipu_server() else {
        eprintln!("SKIPPED: set SEEDS_TEST_QUIPU_SERVER");
        return;
    };
    let graph = "https://seeds.local/project/moves#operations-log";
    let eph = vocab::ephemeral_graph(graph);
    let writer = RemoteBackend::connect(&server.base, graph, None, None, &[]).unwrap();
    let item = |id: &str| {
        format!(
            r#"<{}> a <{}> ; <{}> "{id}" ."#,
            vocab::item_iri(id),
            term::work_item(),
            term::identifier()
        )
    };
    let change = |verb: &str, graph: &str, facts: String| {
        writer
            .post(
                "/update",
                "application/sparql-update",
                &format!("{verb} DATA {{ GRAPH <{graph}> {{ {facts} }} }}"),
                true,
            )
            .unwrap();
    };
    change(
        "INSERT",
        graph,
        format!(
            "{} {} <{}> <{}> <{}> .",
            item("one"),
            item("two"),
            vocab::item_iri("two"),
            term::blocked_on(),
            vocab::item_iri("one")
        ),
    );
    let first = super::tests::latest_tx(&writer);
    change("DELETE", graph, item("one"));
    change("INSERT", &eph, item("one"));
    let moved = super::tests::latest_tx(&writer);
    change("DELETE", &eph, item("one"));
    change("INSERT", "urn:other", item("one"));
    let deleted = super::tests::latest_tx(&writer);
    change("INSERT", graph, item("one"));
    for (pin, id, expected) in [
        (first, "one", Some(false)),
        (moved, "one", Some(true)),
        (moved, "two", Some(false)),
        (deleted, "one", None),
        (first, "missing", None),
    ] {
        let mut reader =
            RemoteBackend::prepare(&server.base, graph, None, None, &[], None, None).unwrap();
        reader.pin_reads(pin);
        let requests = || super::tests::seeds_requests(&server.base, "/query");
        let before = requests();
        let snapshot = reader.simple_show(id, "fixture").unwrap().unwrap();
        assert_eq!(requests() - before, 2);
        let result = engine::view(&snapshot, id);
        if let Some(ephemeral) = expected {
            let view = result.unwrap();
            assert_eq!(view.seed.ephemeral, ephemeral);
            assert_eq!(view.dependencies.len() + view.dependents.len(), 1);
            let reference = writer.snapshot(Some(pin)).unwrap();
            assert_eq!(
                output::show_json(&[view]),
                output::show_json(&[engine::view(&reference, id).unwrap()])
            );
        } else {
            assert_eq!(
                result.err().unwrap().kind,
                crate::error::ErrorKind::NotFound
            );
        }
    }
}
