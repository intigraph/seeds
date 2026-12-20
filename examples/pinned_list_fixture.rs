//! Generate a fresh disk fixture for an offline pinned list benchmark.
//! Build in memory. Allow disk space for two database images during export.
//! Run `cargo run --release --example pinned_list_fixture -- NEW_DIR < shape.json`.
//! Shape fields use frequencies so no source identifiers or fact values are needed.
//! `items` rows give count, transaction depth, Action assertions, hidden flag and
//! outgoing edge count. `past` rows give count, board assert/retract cycles and
//! archive events (alternating assertion and retraction). `comments` is optional.
//!
//! Serve NEW_DIR/fixture.db locally and use the printed graph and pin with
//! `sd --json list --limit 3`. The server needs its normal signed test identity.
//! Input contains aggregate frequencies only. For example
//! ```json
//! {"graphs":8,"items":[[4,1,1,false,0],[7,4,1,true,1]],"past":[[90,1,1]]}
//! ```
//! The empty ephemeral graph must exist. Absent graph terms skip the lookup.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
use quipu::{Datum, Op, Store, Value};
use seeds::vocab::{self, term};
use serde::Deserialize;
use std::{env, error::Error, fs, io, path::Path};

const GRAPH: &str = "https://seeds.local/project/bench";
const DATE: &str = "2025-01-01T00:00:00Z";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    graphs: usize,
    // Number of synthetic comments to spread over the current subjects.
    #[serde(default)]
    comments: usize,
    // Frequency, transactions, Action assertions, hidden, outgoing edges.
    items: Vec<(usize, usize, usize, bool, usize)>,
    // Frequency, complete board assert/retract cycles, events in another graph.
    past: Vec<(usize, usize, usize)>,
}

fn datum(entity: i64, attribute: i64, value: Value, op: Op) -> Datum {
    Datum {
        entity,
        attribute,
        value,
        valid_from: DATE.into(),
        valid_to: None,
        op,
    }
}

// Mix entity order independently for each pass. A value-first scan then
// fetches scattered table pages, even when a batch shares a transaction.
fn mix(i: usize, pass: usize) -> u64 {
    let mut x = (i as u64).wrapping_add((pass as u64).wrapping_mul(0x9e3779b97f4a7c15));
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

fn generate(path: &Path, shape: Shape) -> Result<i64, Box<dyn Error>> {
    if shape.graphs < 5 || shape.items.is_empty() {
        return Err("need five graphs and current items".into());
    }
    let total = shape
        .items
        .iter()
        .try_fold(0usize, |sum, row| sum.checked_add(row.0))
        .ok_or("item count overflow")?;
    for &(_, depth, actions, _, edges) in &shape.items {
        if actions == 0
            || actions > depth.div_ceil(2)
            || actions > usize::MAX / 2
            || depth > i64::MAX as usize
            || edges >= total
        {
            return Err("invalid action history or edge count".into());
        }
    }
    if shape
        .past
        .iter()
        .any(|&(_, cycles, _)| cycles > usize::MAX / 2)
    {
        return Err("history length overflow".into());
    }
    // Reserve a new directory so this can never open an existing ledger.
    fs::create_dir(path)?;
    let mut db = Store::open_in_memory()?;
    let board = db.graph_create(GRAPH)?;
    db.graph_create(&vocab::ephemeral_graph(GRAPH))?;
    let archive = db.graph_create("urn:fixture:archive")?;
    // ROOT and metadata are already present in a new store.
    for g in 5..shape.graphs {
        db.graph_create(&format!("urn:fixture:graph:{g}"))?;
    }
    let ty = db.intern("http://www.w3.org/1999/02/22-rdf-syntax-ns#type")?;
    let id = db.intern(&term::identifier())?;
    let name = db.intern(&term::name())?;
    let status = db.intern(&term::status())?;
    let kind = db.intern(&term::issue_type())?;
    let priority = db.intern(&term::priority())?;
    let created = db.intern(&term::created_at())?;
    let version = db.intern(&term::revision())?;
    let edge = db.intern(&term::blocked_on())?;
    let class = db.intern(&term::work_item())?;
    let fields = (0..15)
        .map(|i| db.intern(&format!("urn:fixture:field:{i}")))
        .collect::<Result<Vec<_>, _>>()?;
    let desc = db.intern(&term::description())?;
    let mut past = Vec::new();
    for (n, cycles, events) in shape.past {
        for _ in 0..n {
            let e = db.intern(&format!("urn:fixture:past:{}", past.len()))?;
            past.push((e, cycles * 2, events));
        }
    }
    for (graph, board_pass) in [(board, true), (archive, false)] {
        let mut order: Vec<_> = (0..past.len()).collect();
        for pass in 0.. {
            order.retain(|&i| pass < if board_pass { past[i].1 } else { past[i].2 });
            if order.is_empty() {
                break;
            }
            order.sort_unstable_by_key(|&i| mix(i, pass + usize::from(board_pass)));
            let op = if pass % 2 == 0 {
                Op::Assert
            } else {
                Op::Retract
            };
            for chunk in order.chunks(128) {
                let mut rows = Vec::new();
                for &i in chunk {
                    let e = past[i].0;
                    rows.push(datum(e, ty, Value::Ref(class), op));
                    rows.push(datum(e, id, Value::Str(format!("old-{i}")), op));
                    rows.push(datum(
                        e,
                        name,
                        Value::Str(format!("old-{i} {}", "x".repeat(320))),
                        op,
                    ));
                    if board_pass {
                        // Preserve the distance between indexed Action rows in the
                        // fact table, including rows for retracted attributes.
                        for (a, v) in [
                            (priority, Value::Int(2)),
                            (kind, Value::Str("task".into())),
                            (created, Value::Str(DATE.into())),
                            (status, Value::Str("closed".into())),
                            (version, Value::Int(1)),
                            (desc, Value::Str("x".repeat(80))),
                        ] {
                            rows.push(datum(e, a, v, op));
                        }
                        for (j, &a) in fields.iter().enumerate() {
                            let v = if j < 4 {
                                Value::Str("x".repeat(160))
                            } else {
                                Value::Int(j as i64)
                            };
                            rows.push(datum(e, a, v, op));
                        }
                    }
                }
                db.transact_to_graph(&rows, DATE, None, None, graph)?;
            }
            eprintln!("history pass {pass} subjects {}", order.len());
        }
    }
    let mut items = Vec::new();
    for (n, depth, actions, hidden, edges) in shape.items {
        for _ in 0..n {
            let key = format!("item-{:06}", items.len());
            let e = db.intern(&vocab::item_iri(&key))?;
            items.push((e, key, depth, actions, hidden, edges));
        }
    }
    let comment = db.intern(&term::comment())?;
    let parent = db.intern(&term::comment_on())?;
    let text = db.intern(&term::text())?;
    let position = db.intern(&term::comment_index())?;
    let author = db.intern(&term::author())?;
    let worker = db.intern("urn:fixture:author")?;
    for start in (0..shape.comments).step_by(512) {
        let mut rows = Vec::new();
        for i in start..shape.comments.min(start + 512) {
            let e = db.intern(&format!("urn:fixture:comment:{i}"))?;
            for (a, v) in [
                (ty, Value::Ref(comment)),
                (parent, Value::Ref(items[i % items.len()].0)),
                (created, Value::Str(DATE.into())),
                (position, Value::Int((i / items.len() + 1) as i64)),
                (author, Value::Ref(worker)),
                (text, Value::Str("x".repeat(640))),
            ] {
                rows.push(datum(e, a, v, Op::Assert));
            }
        }
        db.transact_to_graph(&rows, DATE, None, None, board)?;
    }
    let mut order: Vec<_> = (0..items.len()).collect();
    let mut pin = 0;
    for pass in 0.. {
        order.retain(|&i| pass < items[i].2);
        if order.is_empty() {
            break;
        }
        order.sort_unstable_by_key(|&i| mix(i, pass));
        for chunk in order.chunks(256) {
            let mut rows = Vec::new();
            for &i in chunk {
                let (e, ref key, _, actions, hidden, edges) = items[i];
                if pass < actions * 2 - 1 {
                    let op = if pass % 2 == 0 {
                        Op::Assert
                    } else {
                        Op::Retract
                    };
                    rows.push(datum(e, ty, Value::Ref(class), op));
                    rows.push(datum(e, id, Value::Str(key.clone()), op));
                }
                if pass == 0 {
                    for (a, v) in [
                        (name, Value::Str(format!("Issue {i}"))),
                        (created, Value::Str(DATE.into())),
                        (
                            status,
                            Value::Str(if hidden { "closed" } else { "open" }.into()),
                        ),
                        (kind, Value::Str("task".into())),
                        (priority, Value::Int((i % 4) as i64)),
                    ] {
                        rows.push(datum(e, a, v, Op::Assert));
                    }
                    for k in 1..=edges {
                        rows.push(datum(
                            e,
                            edge,
                            Value::Ref(items[(i + k) % items.len()].0),
                            Op::Assert,
                        ));
                    }
                } else {
                    rows.push(datum(e, version, Value::Int(pass as i64), Op::Retract));
                }
                rows.push(datum(e, version, Value::Int(pass as i64 + 1), Op::Assert));
            }
            pin = db.transact_to_graph(&rows, DATE, None, None, board)?;
        }
    }
    // SQLite's single allocation limit is below the size of a large fixture.
    // Use the file export so SQLite can copy the store in pages.
    eprintln!("exporting fixture");
    let options = quipu::pack::PackOptions {
        destination: quipu::share_scrub::ShareDestination::Internal,
        ..Default::default()
    };
    quipu::pack_full::pack_full(
        &db,
        path.join("fixture.db")
            .to_str()
            .ok_or("expected a UTF-8 path")?,
        &options,
        DATE,
    )?;
    Ok(pin)
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args_os().nth(1).ok_or("expected a new directory")?;
    let pin = generate(Path::new(&path), serde_json::from_reader(io::stdin())?)?;
    println!("--graph {GRAPH} --at {pin}");
    Ok(())
}

#[cfg(all(test, feature = "native"))]
#[test]
fn history_survives_serialization() -> Result<(), Box<dyn Error>> {
    use rusqlite::{Connection, OpenFlags};
    let root = tempfile::tempdir()?;
    let path = root.path().join("generated");
    let shape = || Shape {
        graphs: 8,
        comments: 5,
        items: vec![(4, 1, 1, false, 0), (7, 4, 1, true, 1), (2, 5, 2, false, 1)],
        past: vec![(10, 1, 1), (3, 0, 3)],
    };
    let mut impossible = shape();
    impossible.items[0].2 = 2;
    assert!(generate(&path, impossible).is_err());
    assert!(!path.exists());
    let pin = generate(&path, shape())?;
    assert!(generate(&path, shape()).is_err());
    let db =
        Connection::open_with_flags(path.join("fixture.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0));
    assert_eq!(count("SELECT max(id) FROM transactions")?, pin);
    assert_eq!(count("SELECT count(*) FROM graphs")?, 8);
    let graph = |iri: &str| {
        db.query_row("SELECT id FROM terms WHERE iri=?1", [iri], |r| {
            r.get::<_, i64>(0)
        })
    };
    let ephemeral = graph(&vocab::ephemeral_graph(GRAPH))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM facts WHERE g=?1", [ephemeral], |r| {
            r.get::<_, i64>(0)
        })?,
        0
    );
    let board = graph(GRAPH)?;
    let action = Value::Ref(graph(&term::work_item())?).to_bytes();
    let totals = db.query_row(
        "SELECT count(*),sum(g=?1),sum(g=?1 AND op=1 AND valid_to IS NULL)
         FROM facts WHERE v=?2",
        rusqlite::params![board, action],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        },
    )?;
    assert_eq!(totals, (56, 37, 13));
    let hidden = Value::Str("closed".into()).to_bytes();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM facts WHERE v=?1 AND op=1 AND valid_to IS NULL",
            [hidden],
            |r| r.get::<_, i64>(0)
        )?,
        7
    );
    let depths = count("SELECT max(n) FROM (SELECT count(DISTINCT tx) n FROM facts GROUP BY e)")?;
    assert_eq!(depths, 5);
    Ok(())
}
