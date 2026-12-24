//! `--json` is a contract: these tests pin the exact key set of every verb's
//! output, so a renamed or dropped key fails here rather than in a caller.
#![cfg(feature = "native")]
// These drive the native `sd` binary, so they use the process and the
// filesystem the core is barred from (clippy.toml).
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

// THE GOLDEN LIST. Literal on purpose: it is the independent witness. If a
// key were removed from src/schema.rs AND from the output together, a pin
// derived from schema.rs would still pass; this list would not (sattler,
// seeds#35 review). schema.rs must equal it, and output must match both.
const SEED_KEYS: &[&str] = &[
    "acceptance_criteria",
    "agent_context",
    "assignee",
    "close_reason",
    "closed_at",
    "created_at",
    "created_by",
    "defer_until",
    "dependency_count",
    "description",
    "design",
    "due_at",
    "unblocks",
    "default",
    "expires_at",
    "ephemeral",
    "estimated_minutes",
    "external_ref",
    "id",
    "issue_type",
    "labels",
    "notes",
    "owner",
    "outcome",
    "parent",
    "priority",
    "rank",
    "lane",
    "icebox_reason",
    "icebox_review",
    "revision",
    "status",
    "title",
    "updated_at",
    "workflow_run",
];
const EDGE_KEYS: &[&str] = &["dependency_type", "id", "priority", "status", "title"];
const COMMENT_KEYS: &[&str] = &["author", "created_at", "id", "issue_id", "text"];
/// The `spend` object of a show row when `[spend] query` is set: every key is
/// always present, and null when it is not known.
const SPEND_KEYS: &[&str] = &[
    "attributed_requests",
    "cache_read_tokens",
    "cache_write_tokens",
    "detail",
    "input_tokens",
    "output_tokens",
    "query",
    "reason",
    "status",
    "unattributed_requests",
    "window_end",
    "window_start",
];
/// One `sd dupes` row (aegis-8dda.12). `duplicate_of_title` and
/// `duplicate_of_status` are null when the target is unreadable, never absent.
const DUPE_PAIR_KEYS: &[&str] = &[
    "duplicate_of",
    "duplicate_of_status",
    "duplicate_of_title",
    "id",
    "status",
    "title",
];

#[test]
fn the_published_schema_tables_equal_the_golden_key_lists() {
    fn sorted(k: &[&'static str]) -> Vec<&'static str> {
        let mut v = k.to_vec();
        v.sort_unstable();
        v
    }
    assert_eq!(seeds::schema::keys(seeds::schema::SEED), sorted(SEED_KEYS));
    assert_eq!(seeds::schema::keys(seeds::schema::EDGE), sorted(EDGE_KEYS));
    assert_eq!(
        seeds::schema::keys(seeds::schema::COMMENT),
        sorted(COMMENT_KEYS)
    );
}

struct Store {
    dir: PathBuf,
}

impl Store {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("seeds-json-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn json(&self, args: &[&str]) -> Value {
        let o = Command::new(env!("CARGO_BIN_EXE_sd"))
            .args(args)
            .arg("--json")
            .current_dir(&self.dir)
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("cfg"))
            .env("SEEDS_ACTOR", "tester")
            .env_remove("SEEDS_QUIPU_STORE")
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_GRAPH")
            .env_remove("SEEDS_PREFIX")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "sd {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    }

    /// Run without requiring success (for error-envelope checks).
    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_sd"))
            .args(args)
            .current_dir(&self.dir)
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("cfg"))
            .env("SEEDS_ACTOR", "tester")
            .env_remove("SEEDS_QUIPU_STORE")
            .env_remove("SEEDS_QUIPU_URL")
            .env_remove("SEEDS_GRAPH")
            .env_remove("SEEDS_PREFIX")
            .output()
            .unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

fn set(k: &[&str]) -> BTreeSet<String> {
    k.iter().map(|s| s.to_string()).collect()
}

fn with(base: &[&str], extra: &[&str]) -> BTreeSet<String> {
    let mut s = set(base);
    s.extend(extra.iter().map(|x| x.to_string()));
    s
}

#[test]
fn every_verb_prints_its_documented_keys() {
    let st = Store::new("keys");

    let a = st.json(&["create", "a", "-l", "x", "-d", "desc"]);
    assert_eq!(keys(&a), with(SEED_KEYS, &["tx"]), "create");
    let a = a["id"].as_str().unwrap().to_string();
    let b = st.json(&["create", "b"])["id"]
        .as_str()
        .unwrap()
        .to_string();

    let dep = st.json(&["dep", "add", &a, &b]);
    assert_eq!(
        keys(&dep),
        set(&[
            "action",
            "depends_on_id",
            "issue_id",
            "status",
            "tx",
            "type"
        ]),
        "dep add"
    );
    assert_eq!(dep["action"], "added");

    let dl = st.json(&["dep", "list", &a]);
    assert_eq!(
        keys(&dl[0]),
        set(&[
            "depends_on_id",
            "issue_id",
            "priority",
            "status",
            "title",
            "type"
        ]),
        "dep list"
    );

    let c = st.json(&["comments", "add", &a, "hello"]);
    assert_eq!(keys(&c), with(COMMENT_KEYS, &["tx"]), "comments add");
    let cl = st.json(&["comments", "list", &a]);
    assert_eq!(keys(&cl[0]), set(COMMENT_KEYS), "comments list");

    let show = st.json(&["show", &a, &b]);
    assert_eq!(show.as_array().unwrap().len(), 2);
    assert_eq!(
        keys(&show[0]),
        with(
            SEED_KEYS,
            &[
                "comments",
                "comments_total",
                "comments_folded",
                "comments_omitted",
                "dependencies",
                "dependents",
                "external_blockers",
                "gates",
                "waits",
                "archived"
            ]
        ),
        "show"
    );
    assert_eq!(keys(&show[0]["dependencies"][0]), set(EDGE_KEYS));
    assert_eq!(keys(&show[1]["dependents"][0]), set(EDGE_KEYS));
    assert_eq!(keys(&show[0]["comments"][0]), set(COMMENT_KEYS));

    let list = st.json(&["list"]);
    assert_eq!(
        keys(&list),
        set(&["has_more", "issues", "limit", "offset", "total"]),
        "list"
    );
    assert_eq!(
        keys(&list["issues"][0]),
        with(SEED_KEYS, &["dependent_count"]),
        "list issues carry br's dependent_count"
    );

    let ready = st.json(&["ready"]);
    assert!(ready.is_array(), "ready is a bare array, as in br");
    assert_eq!(keys(&ready[0]), set(SEED_KEYS), "ready");

    assert_eq!(keys(&st.json(&["count"])), set(&["count"]), "count");
    let by = st.json(&["count", "--by", "status"]);
    assert_eq!(keys(&by), set(&["groups", "total"]), "count --by");
    assert_eq!(keys(&by["groups"][0]), set(&["count", "group"]));

    let up = st.json(&["update", &a, "--add-label", "y"]);
    assert!(up.is_array());
    assert_eq!(keys(&up[0]), with(SEED_KEYS, &["tx"]), "update");

    let closed = st.json(&["close", &b, "--reason", "done"]);
    assert!(closed.is_array());
    assert_eq!(keys(&closed[0]), with(SEED_KEYS, &["tx"]), "close");
    assert_eq!(closed[0]["status"], "closed");

    let rm = st.json(&["dep", "remove", &a, &b]);
    assert_eq!(rm["action"], "removed");
}

#[test]
fn dupes_and_dupes_resolve_print_their_documented_keys() {
    let st = Store::new("dupes");
    let old = st.json(&["create", "StopFailure hook drops the session report"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let new = st.json(&["create", "StopFailure hook drops session reports"]);
    assert_eq!(keys(&new), with(SEED_KEYS, &["tx"]), "create with a hint");
    let new = new["id"].as_str().unwrap().to_string();

    let pairs = st.json(&["dupes"]);
    let pairs = pairs.as_array().expect("sd dupes is an array");
    assert_eq!(pairs.len(), 1, "{pairs:?}");
    assert_eq!(keys(&pairs[0]), set(DUPE_PAIR_KEYS), "dupes");
    assert_eq!(pairs[0]["id"], new.as_str());
    assert_eq!(pairs[0]["duplicate_of"], old.as_str());

    let distinct = st.json(&["dupes", "resolve", &new, &old, "--distinct"]);
    assert_eq!(
        keys(&distinct),
        with(SEED_KEYS, &["tx"]),
        "dupes resolve --distinct"
    );
    assert_eq!(st.json(&["dupes"]), Value::Array(vec![]));

    let third = st.json(&[
        "create",
        "Session report missing after StopFailure",
        "--distinct-from",
        &new,
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dup = st.json(&["dupes", "resolve", &third, &old, "--duplicate"]);
    assert!(dup.is_array(), "dupes resolve --duplicate");
    assert_eq!(
        keys(&dup[0]),
        with(SEED_KEYS, &["tx"]),
        "dupes resolve --duplicate"
    );
    assert_eq!(dup[0]["status"], "closed");
    assert_eq!(dup[0]["outcome"], "superseded");
}

#[test]
fn value_types_are_stable() {
    let st = Store::new("types");
    let s = st.json(&["create", "typed", "-p", "P3"]);
    assert!(s["priority"].is_u64());
    assert!(s["revision"].is_u64());
    assert!(s["labels"].is_array());
    assert!(
        s["assignee"].is_null(),
        "absent values are null, never missing"
    );
    assert!(s["created_at"].as_str().unwrap().ends_with('Z'));
}

/// A small JSON Schema check: type (incl. unions), enum, required,
/// additionalProperties false, items. Enough for sd's closed-world schemas.
fn conforms(v: &Value, schema: &Value, path: &str) -> Result<(), String> {
    if let Some(expected) = schema.get("const") {
        if v != expected {
            return Err(format!("{path}: differs from const"));
        }
    }
    if let Some(parts) = schema["allOf"].as_array() {
        for part in parts {
            conforms(v, part, path)?;
        }
    }
    if let Some(condition) = schema.get("if") {
        if conforms(v, condition, path).is_ok() {
            if let Some(then) = schema.get("then") {
                conforms(v, then, path)?;
            }
        }
    }
    let ty = |t: &str| match t {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        _ => false,
    };
    match &schema["type"] {
        Value::String(t) if !ty(t) => return Err(format!("{path}: not {t}: {v}")),
        Value::Array(ts) if !ts.iter().any(|t| ty(t.as_str().unwrap_or(""))) => {
            return Err(format!("{path}: not any of {ts:?}: {v}"))
        }
        _ => {}
    }
    if let Some(e) = schema["enum"].as_array() {
        if !e.contains(v) {
            return Err(format!("{path}: {v} not in enum"));
        }
    }
    if let (Some(o), Some(props)) = (v.as_object(), schema["properties"].as_object()) {
        for r in schema["required"].as_array().into_iter().flatten() {
            let r = r.as_str().unwrap();
            if !o.contains_key(r) {
                return Err(format!("{path}: missing {r}"));
            }
        }
        for (k, val) in o {
            match props.get(k) {
                Some(s) => conforms(val, s, &format!("{path}.{k}"))?,
                None if schema["additionalProperties"] == Value::Bool(false) => {
                    return Err(format!("{path}: unexpected key {k}"))
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(sch)) = (v.as_array(), schema.get("items")) {
        for (i, it) in items.iter().enumerate() {
            conforms(it, sch, &format!("{path}[{i}]"))?;
        }
    }
    Ok(())
}

#[test]
fn real_output_conforms_to_the_published_schemas() {
    let st = Store::new("schema");
    let a = st.json(&["create", "a", "-d", "desc", "-l", "x"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b = st.json(&["create", "b"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    st.json(&["dep", "add", &b, &a]);
    st.json(&["comments", "add", &a, "hello"]);
    let schema = |t: &str| st.json(&["schema", t]);
    let strip_tx = |mut v: Value| {
        // Writes add tx on top of the seed object (documented; not a seed field).
        if let Some(o) = v.as_object_mut() {
            o.remove("tx");
        }
        v
    };
    let check = |v: &Value, t: &str| conforms(v, &schema(t), t).unwrap();
    for row in st.json(&["show", &a, &b]).as_array().unwrap() {
        check(row, "issue-details");
    }
    for row in st.json(&["show", &a, "--all-comments"]).as_array().unwrap() {
        check(row, "issue-details");
    }
    // `[spend]` adds one object to a show row, and nothing when it is unset.
    let plain = st.json(&["show", &a]);
    assert!(plain[0].get("spend").is_none());
    let config = st.dir.join("cfg/seeds");
    std::fs::create_dir_all(&config).unwrap();
    let config = config.join("config.toml");
    std::fs::write(&config, "[spend]\nquery = \"example_item_spend\"\n").unwrap();
    let mut shown = st.json(&["show", &a]);
    check(&shown[0], "issue-details");
    assert_eq!(keys(&shown[0]["spend"]), set(SPEND_KEYS));
    assert_eq!(shown[0]["spend"]["status"], "unavailable");
    assert_eq!(shown[0]["spend"]["reason"], "no_server");
    shown[0]["spend"]["status"] = "estimated".into();
    assert!(conforms(&shown[0], &schema("issue-details"), "spend").is_err());
    shown[0].as_object_mut().unwrap().remove("spend");
    assert_eq!(shown, plain, "spend changes no other key");
    std::fs::remove_file(config).unwrap();
    for row in st.json(&["list"])["issues"].as_array().unwrap() {
        check(row, "issue-with-counts");
    }
    for row in st.json(&["search", "a"])["issues"].as_array().unwrap() {
        check(row, "search-issue");
    }
    for row in st.json(&["search", "a", "--full"])["issues"]
        .as_array()
        .unwrap()
    {
        check(row, "issue-with-counts");
    }
    for row in st.json(&["blocked"])["issues"].as_array().unwrap() {
        check(row, "blocked-issue");
    }
    for row in st.json(&["ready"]).as_array().unwrap() {
        check(row, "ready-issue");
    }
    let head = st.json(&["create", "Head", "-l", "repo:example/project"]);
    let tail = st.json(&["create", "Tail", "-l", "repo:example/project"]);
    let haul = st.json(&[
        "haul",
        "create",
        "Group",
        head["id"].as_str().unwrap(),
        tail["id"].as_str().unwrap(),
    ]);
    let rows = st.json(&["ready", "--hauls", "-t", "haul"]);
    assert_eq!(rows[0]["id"], haul["id"]);
    assert_eq!(keys(&rows[0]), with(SEED_KEYS, &["bound_members"]));
    check(&rows[0], "ready-issue");
    let mut bad = rows[0].clone();
    bad["bound_members"][0]["revision"] = Value::Null;
    assert!(conforms(&bad, &schema("ready-issue"), "bad-member").is_err());
    let stats = st.json(&["stats", "--by-type", "--by-label"]);
    check(&stats, "statistics");
    assert_eq!(stats["summary"]["ops_issues"], 0);
    check(
        &strip_tx(st.json(&["comments", "add", &a, "again"])),
        "comment",
    );
    let err: Value =
        serde_json::from_slice(&st.run(&["show", "sd-nope", "--json"]).stdout).unwrap();
    check(&err, "error");
    let info = st.json(&["info"]);
    check(&info, "info");
    check(&st.json(&["info", "--exact-comments"]), "info");
    let mut fake_zero = info;
    fake_zero["comment_count"] = serde_json::json!(0);
    assert!(conforms(&fake_zero, &schema("info"), "fake-zero").is_err());
    // CONTROL: the validator can fail. A seed with an extra key must not pass.
    let mut bad = st.json(&["show", &a])[0].clone();
    bad["surprise"] = Value::Bool(true);
    assert!(conforms(&bad, &schema("issue-details"), "bad").is_err());
}

#[test]
fn structured_revision_conflict_conforms_without_loosening_error_envelope() {
    let st = Store::new("revision-error-schema");
    let made = st.json(&["create", "revision schema fixture"]);
    let id = made["id"].as_str().unwrap();
    st.json(&["update", id, "--notes", "first", "--if-revision", "1"]);
    let failed = st.run(&[
        "update",
        id,
        "--notes",
        "second",
        "--force",
        "--if-revision",
        "1",
        "--json",
    ]);
    assert_eq!(failed.status.code(), Some(4));
    let value: Value = serde_json::from_slice(&failed.stdout).unwrap();
    let schema = st.json(&["schema", "error"]);
    conforms(&value, &schema, "revision conflict").unwrap();
    let mut invalid = value;
    invalid["error"]
        .as_object_mut()
        .unwrap()
        .insert("unexpected".into(), Value::Bool(true));
    assert!(conforms(&invalid, &schema, "closed envelope").is_err());
}

#[test]
fn show_exposes_gates_separately_from_prerequisites() {
    let st = Store::new("show-gates");
    let id = st.json(&["create", "awaits approval"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        st.json(&["show", &id])[0]["gates"],
        serde_json::json!({"status":"exact","gates":[]})
    );
    st.json(&[
        "blockers",
        "gate",
        &id,
        "--who",
        "reviewer",
        "--reason",
        "approval",
        "--recheck-at",
        "2099-01-01",
    ]);
    let show = st.json(&["show", &id]);
    let row = &show[0];
    assert_eq!(row["gates"]["status"], "exact");
    assert_eq!(row["gates"]["gates"][0]["who"], "reviewer");
    assert_eq!(row["gates"]["gates"][0]["reason"], "approval");
    assert_eq!(row["gates"]["gates"][0]["state"], "active");
    assert!(row["dependencies"].as_array().unwrap().is_empty());
    assert!(row["external_blockers"]["blockers"]
        .as_array()
        .unwrap()
        .is_empty());
    let text = st.run(&["show", &id]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    for field in ["gates:", "reviewer", "approval", "2099-01-01", "active"] {
        assert!(text.contains(field), "missing {field}: {text}");
    }
    st.json(&["blockers", "ungate", &id]);
    assert!(st.json(&["show", &id])[0]["gates"]["gates"]
        .as_array()
        .unwrap()
        .is_empty());
}
