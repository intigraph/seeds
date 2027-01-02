//! [`Backend`] on a quipu store.
//!
//! One project is one named graph. A seed is an entity in that graph; each
//! field is a fact (see [`crate::model::Seed::facts`]). A write retracts the facts that
//! changed and asserts their replacements in ONE quipu transaction, so the
//! transaction id is the cursor and `--at <tx>` reads any seed as it stood.
//!
//! The store is target-agnostic: the native CLI opens a file, wasm32 and the
//! tests open one in memory. Nothing here touches the filesystem or a clock.

use std::collections::{BTreeMap, BTreeSet};

use quipu::sparql::{query_temporal, TemporalContext};
use quipu::store::{Datum, Store};
use quipu::types::{Op, Value};

use crate::backend::{Backend, Ctx, WriteBatch};
use crate::error::{Result, SdError};
use crate::model::{Fact, Obj, Seed, Snapshot};
use crate::validate;
use crate::vocab::{self, term};

mod read_memo;
mod read_phases;
mod ready_index;
mod status_defaults;
pub use read_phases::{ReadObserver, ReadPhase};

/// The name the seeds shapes are registered under in a store, so a pendant
/// exported from it carries them in `shapes.ttl`.
pub const SHAPES_NAME: &str = "seeds";

/// A project stored as a named graph in a quipu store.
pub struct QuipuBackend {
    store: BackendStore,
    graph_iri: String,
    writable: bool,
    lane_caps: crate::model::LaneCapSettings,
    read_observer: Option<ReadObserver>,
    /// The store holds only the board graphs (a push projection), so typed
    /// Directive links are out of scope: UNKNOWN, never an empty answer.
    board_scope_only: bool,
    /// A client's typed Directive side-read for the current board-only read.
    typed_directive: Option<(BTreeSet<String>, u64)>,
    /// Current-state read memo; only the push reader turns it on
    /// ([`QuipuBackend::set_read_memo`]).
    memo: read_memo::Slot,
}

// Mini handles expose only immutable Store access. Mutation is dispatched below.
enum BackendStore {
    Owned(Box<Store>),
    #[cfg(feature = "native")]
    Mini(Box<quipu::store::graph_owner::mini_fork::local::MiniQuipu>),
    /// A standalone (UNBOUND) proposal mini: no home, cut or pinned shapes.
    #[cfg(feature = "native")]
    Unbound(Box<quipu::store::graph_owner::mini_fork::local::unbound::UnboundMini>),
}
impl std::ops::Deref for BackendStore {
    type Target = Store;
    fn deref(&self) -> &Store {
        match self {
            Self::Owned(store) => store,
            #[cfg(feature = "native")]
            Self::Mini(mini) => mini.store(),
            #[cfg(feature = "native")]
            Self::Unbound(mini) => mini.store(),
        }
    }
}
impl BackendStore {
    fn owned_mut(&mut self) -> Result<&mut Store> {
        match self {
            Self::Owned(store) => Ok(store),
            #[cfg(feature = "native")]
            Self::Mini(_) => Err(SdError::refused(
                "mini proposals require membership-checked writes",
            )),
            #[cfg(feature = "native")]
            Self::Unbound(_) => Err(SdError::refused(
                "mini proposals require membership-checked writes",
            )),
        }
    }
    fn write_graph(&self, iri: &str) -> Result<i64> {
        match self {
            Self::Owned(store) => Ok(store.graph_create(iri)?),
            #[cfg(feature = "native")]
            Self::Mini(_) => self.committed_graph_id(iri)?.ok_or_else(|| {
                SdError::refused(format!("mini graph is absent: {iri}; nothing was written"))
            }),
            #[cfg(feature = "native")]
            Self::Unbound(_) => self.committed_graph_id(iri)?.ok_or_else(|| {
                SdError::refused(format!(
                    "{iri} is not a writable graph of this unbound mini; nothing was written"
                ))
            }),
        }
    }
}

type PreparedWrite = (i64, i64, Vec<(i64, Vec<Datum>)>);

/// Bound `UNION` branches per local dependents read (ids x edge predicates).
/// Kept small: the SPARQL parser recurses per branch, and 128 overflowed a
/// 2 MiB test-thread stack in a debug build.
const DEPENDENT_BRANCHES_PER_READ: usize = 32;

impl QuipuBackend {
    #[cfg(feature = "native")]
    pub(crate) fn mini(
        mini: quipu::store::graph_owner::mini_fork::local::MiniQuipu,
        graph: &str,
    ) -> Self {
        Self {
            store: BackendStore::Mini(Box::new(mini)),
            graph_iri: graph.into(),
            writable: true,
            lane_caps: Default::default(),
            read_observer: None,
            board_scope_only: false,
            typed_directive: None,
            memo: None,
        }
    }

    /// Wrap a standalone (UNBOUND) proposal mini. No graph or shapes are created.
    #[cfg(feature = "native")]
    pub(crate) fn unbound(
        mini: quipu::store::graph_owner::mini_fork::local::unbound::UnboundMini,
        graph: &str,
    ) -> Self {
        Self {
            store: BackendStore::Unbound(Box::new(mini)),
            graph_iri: graph.into(),
            writable: true,
            lane_caps: Default::default(),
            read_observer: None,
            board_scope_only: false,
            typed_directive: None,
            memo: None,
        }
    }

    #[cfg(feature = "native")]
    pub(crate) fn unbound_entry(
        &self,
    ) -> &quipu::store::graph_owner::mini_fork::local::unbound::UnboundEntry {
        match &self.store {
            BackendStore::Unbound(mini) => mini.entry(),
            _ => unreachable!("only called by UnboundBackend"),
        }
    }

    #[cfg(feature = "native")]
    pub(crate) fn mini_entry(&self) -> &quipu::store::graph_owner::mini_fork::MiniForkEntry {
        match &self.store {
            BackendStore::Mini(mini) => mini.entry(),
            _ => unreachable!("only called by MiniBackend"),
        }
    }

    /// Install optional clock-free read events (native diagnostics only).
    /// Reads, results and authority remain identical without an observer.
    pub fn set_read_observer(&mut self, observer: Option<ReadObserver>) {
        self.read_observer = observer;
    }

    /// Declare that this store holds only the board and its ephemeral graph.
    /// Advisory reads that need other graphs then report UNKNOWN for that part.
    pub fn set_board_scope_only(&mut self, board_only: bool) {
        self.board_scope_only = board_only;
    }

    /// Memo current-state store reads between replica transactions (the push
    /// reader). Answers are identical with or without it; see `read_memo`.
    /// Read-only backends only: a writer's own commits do not pass through
    /// `store_mut`, so it never memoizes.
    pub fn set_read_memo(&mut self, on: bool) {
        self.memo = (on && !self.writable).then(Default::default);
    }

    /// Start a read: bring the memo to the store's transaction head. Commits
    /// since it was filled take out what they touched; if that cannot be told
    /// exactly, the memo starts empty.
    pub fn sync_read_memo(&self) -> Result<()> {
        if let Some(memo) = &self.memo {
            let head = self.store.transaction_head()?;
            let mut memo = memo.lock().unwrap_or_else(|e| e.into_inner());
            // A failed carry is no failed read: the read starts cold, and asks
            // the store itself.
            if !matches!(self.carry_memo(&mut memo, head), Ok(true)) {
                memo.at(head);
            }
        }
        Ok(())
    }

    fn memo(&self) -> Option<std::sync::MutexGuard<'_, read_memo::Memo>> {
        self.memo
            .as_ref()
            .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A current-state query, through the memo when it is on.
    fn current_rows(&self, sparql: &str) -> Result<std::sync::Arc<quipu::sparql::QueryResult>> {
        if let Some(hit) = self.memo().and_then(|m| m.rows(sparql)) {
            return Ok(hit);
        }
        let rows = std::sync::Arc::new(query_temporal(&self.store, sparql, &Self::ctx(None)?)?);
        if let Some(mut m) = self.memo() {
            m.put_rows(sparql, rows.clone());
        }
        Ok(rows)
    }

    /// Typed Directive targets a client read from the primary, with their age
    /// in seconds, for board-only reads. `None` leaves them UNKNOWN.
    pub fn set_typed_directive(&mut self, typed: Option<(BTreeSet<String>, u64)>) {
        self.typed_directive = typed;
    }

    fn phase(&self, phase: ReadPhase) -> read_phases::Guard {
        read_phases::Guard::new(self.read_observer, phase)
    }

    /// Hand the backend the project file's `[lanes]` caps (aegis-8dda.3).
    pub fn set_lane_cap_config(&mut self, caps: crate::model::LaneCapSettings) {
        self.lane_caps = caps;
    }

    /// Wrap a store opened for writing: registers the project graph and the
    /// seeds shapes (once; a store that already holds these exact shapes is
    /// left alone).
    pub fn writable(mut store: Store, graph_iri: &str) -> Result<Self> {
        store.graph_create(graph_iri)?;
        let current = store
            .list_shapes()?
            .into_iter()
            .find(|(name, _, _)| name == SHAPES_NAME)
            .map(|(_, turtle, _)| turtle);
        if current.as_deref() != Some(vocab::SHAPES_TURTLE) {
            store.load_shapes(SHAPES_NAME, vocab::SHAPES_TURTLE, "1970-01-01T00:00:00Z")?;
        }
        Ok(Self {
            store: BackendStore::Owned(Box::new(store)),
            graph_iri: graph_iri.to_string(),
            writable: true,
            lane_caps: Default::default(),
            read_observer: None,
            board_scope_only: false,
            typed_directive: None,
            memo: None,
        })
    }

    /// Wrap a writable store whose project graph already exists, without
    /// creating graphs or installing shapes (a mini's registered home, whose
    /// shape pins must not move).
    pub fn existing(store: Store, graph_iri: &str) -> Result<Self> {
        if store.committed_graph_id(graph_iri)?.is_none() {
            return Err(SdError::refused(format!(
                "graph {graph_iri} does not exist in this store; nothing was written"
            )));
        }
        Ok(Self {
            store: BackendStore::Owned(Box::new(store)),
            graph_iri: graph_iri.to_string(),
            writable: true,
            lane_caps: Default::default(),
            read_observer: None,
            board_scope_only: false,
            typed_directive: None,
            memo: None,
        })
    }

    /// Wrap a store opened read-only. [`Backend::commit`] refuses.
    pub fn read_only(store: Store, graph_iri: &str) -> Self {
        Self {
            store: BackendStore::Owned(Box::new(store)),
            graph_iri: graph_iri.to_string(),
            writable: false,
            lane_caps: Default::default(),
            read_observer: None,
            board_scope_only: false,
            typed_directive: None,
            memo: None,
        }
    }

    /// A fresh in-memory store: the wasm32 backend, and the tests'.
    pub fn in_memory(graph_iri: &str) -> Result<Self> {
        Self::writable(Store::open_in_memory()?, graph_iri)
    }

    /// Whether writes are validated against [`vocab::SHAPES_TURTLE`]. True in
    /// builds with the `shacl` feature (the native CLI); the wasm build has no
    /// SHACL engine and says so here rather than claiming a check. The
    /// structural rules in [`crate::validate`] run in every build.
    pub fn validates(&self) -> bool {
        validate::runs_shapes()
    }

    /// The project graph IRI.
    pub fn graph_iri(&self) -> &str {
        &self.graph_iri
    }

    /// The underlying store (for callers that want quipu's own surfaces, such
    /// as exporting a pendant).
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The underlying store, mutably (for loading a pendant into it).
    pub fn store_mut(&mut self) -> &mut Store {
        if let Some(memo) = &mut self.memo {
            memo.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        }
        self.store.owned_mut().expect("owned backend")
    }

    /// Only the replica applier may advance this store between reads. A
    /// heartbeat or proof needs mutable access too, but does not commit data.
    /// StreamBoard checks the transaction head before every subsequent read.
    #[cfg(feature = "native")]
    pub(crate) fn apply_replica_frame(
        &mut self,
        applier: &mut quipu::applier::Applier,
        event: &str,
        data: &str,
        now_ms: u64,
    ) -> quipu::Result<quipu::applier::Outcome> {
        let store = self.store.owned_mut().expect("owned backend");
        applier.apply_frame(store, event, data, now_ms)
    }

    fn ctx(at: Option<u64>) -> Result<TemporalContext> {
        let as_of_tx = match at {
            None => None,
            Some(t) => Some(
                i64::try_from(t)
                    .map_err(|_| SdError::usage(format!("--at {t} is out of range")))?,
            ),
        };
        Ok(TemporalContext {
            as_of_tx,
            ..TemporalContext::default()
        })
    }

    fn obj_of(&self, v: &Value) -> Result<Option<Obj>> {
        Ok(match v {
            Value::Ref(id) => Some(Obj::Iri(self.store.resolve(*id)?)),
            Value::Str(s) => Some(Obj::Str(s.clone())),
            Value::Int(n) => Some(Obj::Int(*n)),
            // Everything else a NEWER sd can write, kept with its type
            // (aegis-w3k75d.14): dropping it here would drop it from the
            // seed, and so from every import, sync and renumber.
            Value::Lang { lexical, lang } => Some(Obj::Lang {
                lexical: lexical.clone(),
                lang: lang.clone(),
            }),
            Value::Typed { lexical, datatype } => Some(Obj::Typed {
                lexical: lexical.clone(),
                datatype: datatype.clone(),
            }),
            Value::Bool(b) => Some(Obj::Typed {
                lexical: b.to_string(),
                datatype: crate::model::XSD_BOOLEAN.into(),
            }),
            Value::Float(f) => Some(Obj::Typed {
                lexical: format!("{f:E}"),
                datatype: crate::model::XSD_DOUBLE.into(),
            }),
            Value::Bytes(b) => Some(Obj::Typed {
                lexical: b.iter().map(|x| format!("{x:02X}")).collect(),
                datatype: "http://www.w3.org/2001/XMLSchema#hexBinary".into(),
            }),
            Value::Triple(_) => {
                return Err(SdError::refused(
                    "quoted triple objects are not supported by the seed model",
                ));
            }
        })
    }

    fn value_of(&self, o: &Obj) -> Result<Value> {
        Ok(match o {
            Obj::Iri(iri) => Value::Ref(self.store.intern(iri)?),
            Obj::Str(s) => Value::Str(s.clone()),
            Obj::Int(n) => Value::Int(*n),
            Obj::Lang { lexical, lang } => Value::Lang {
                lexical: lexical.clone(),
                lang: lang.clone(),
            },
            // Stored as quipu's own ingest stores it, so a rewrite of the
            // same fact is no change (no retract-and-assert churn).
            Obj::Typed { lexical, datatype } if datatype == crate::model::XSD_BOOLEAN => {
                Value::Bool(matches!(lexical.as_str(), "true" | "1"))
            }
            Obj::Typed { lexical, datatype } => Value::Typed {
                lexical: lexical.clone(),
                datatype: datatype.clone(),
            },
        })
    }

    /// The current facts of one entity in the project graph, as seeds facts.
    /// `None` when it holds none.
    /// One advisory SELECT of a single string column, refused rather than cut
    /// at `max_rows`.
    fn directive_column(&self, query: &str, column: &str, max_rows: usize) -> Result<Vec<String>> {
        let result = self.current_rows(query)?;
        if result.rows().len() > max_rows {
            return Err(SdError::failed("directive rank row bound"));
        }
        result
            .rows()
            .iter()
            .map(|row| match row.get(column) {
                Some(Value::Str(v)) => Ok(v.clone()),
                _ => Err(SdError::failed("directive rank malformed row")),
            })
            .collect()
    }

    /// The parent links of `children`, read from their own facts: the same
    /// answer as [`crate::directive_rank::links_query`], and the ready read
    /// has already loaded most of them. An ephemeral item shadows the shared
    /// one, whose links then do not count.
    fn directive_links(&self, children: &[String]) -> Result<crate::directive_rank::Links> {
        let mut links = crate::directive_rank::Links::new();
        let shared = self.store.lookup(&self.graph_iri)?;
        let ephemeral = self
            .store
            .lookup(&vocab::ephemeral_graph(&self.graph_iri))?;
        for id in children {
            let iri = vocab::item_iri(id);
            for graph in [ephemeral, shared].into_iter().flatten() {
                let Some(facts) = self.facts_of(graph, &iri)? else {
                    continue;
                };
                let parents = facts.iter().filter_map(|(p, o)| match o {
                    Obj::Iri(parent) if *p == term::child_of() => vocab::item_id(parent),
                    _ => None,
                });
                for parent in parents.filter(|p| !p.is_empty()) {
                    links.entry(id.clone()).or_default().insert(parent);
                }
                let item = Obj::Iri(term::work_item());
                if facts
                    .iter()
                    .any(|(p, o)| p == vocab::RDF_TYPE && *o == item)
                {
                    break;
                }
            }
        }
        Ok(links)
    }

    fn facts_of(&self, g: i64, iri: &str) -> Result<Option<Vec<Fact>>> {
        if let Some(hit) = self.memo().and_then(|m| m.facts(g, iri)) {
            return Ok(hit.map(|f| f.as_ref().clone()));
        }
        let found = self.facts_of_store(g, iri)?;
        if let Some(mut m) = self.memo() {
            m.put_facts(g, iri, found.clone().map(std::sync::Arc::new));
        }
        Ok(found)
    }

    fn facts_of_store(&self, g: i64, iri: &str) -> Result<Option<Vec<Fact>>> {
        let Some(e) = self.store.lookup(iri)? else {
            return Ok(None);
        };
        let mut out = Vec::new();
        let facts = {
            let _phase = self.phase(ReadPhase::FactsRead);
            self.store.entity_facts_in_graph(e, g)?
        };
        let _phase = self.phase(ReadPhase::FactsDecode);
        for f in facts {
            if let Some(o) = self.obj_of(&f.value)? {
                out.push((self.store.resolve(f.attribute)?, o));
            }
        }
        Ok((!out.is_empty()).then_some(out))
    }

    fn retract_all(&self, g: i64, iri: &str, out: &mut Vec<Datum>) -> Result<()> {
        if let Some(e) = self.store.lookup(iri)? {
            for f in self.store.entity_facts_in_graph(e, g)? {
                out.push(Datum {
                    entity: e,
                    attribute: f.attribute,
                    value: f.value.clone(),
                    valid_from: f.valid_from.clone(),
                    valid_to: None,
                    op: Op::Retract,
                });
            }
        }
        Ok(())
    }

    fn revision_of(&self, g: i64, iri: &str) -> Result<(bool, Option<u64>)> {
        let Some(e) = self.store.lookup(iri)? else {
            return Ok((false, None));
        };
        let rev_attr = self.store.intern(&term::revision())?;
        let facts = self.store.entity_facts_in_graph(e, g)?;
        let rev = facts.iter().find_map(|f| match (&f.value, f.attribute) {
            (Value::Int(n), a) if a == rev_attr => u64::try_from(*n).ok(),
            _ => None,
        });
        Ok((!facts.is_empty(), rev))
    }
}

/// Refuse a write whose seeds are not at the revisions the writer read.
pub(crate) fn check_revision(
    id: &str,
    expected: Option<u64>,
    exists: bool,
    current: Option<u64>,
) -> Result<()> {
    match (expected, exists) {
        (None, false) => Ok(()),
        (None, true) => Err(SdError::conflict(format!(
            "{id} already exists; nothing was written"
        ))),
        (Some(_), false) => Err(SdError::not_found(id)),
        (Some(want), true) if current == Some(want) => Ok(()),
        (Some(want), true) => Err(SdError::conflict(format!(
            "{id} changed since it was read (read at revision {want}, now {}); \
             nothing was written. Re-read it and retry.",
            current.map_or_else(|| "unknown".to_string(), |r| r.to_string())
        ))),
    }
}

impl QuipuBackend {
    /// Every fact in one named graph, grouped by subject IRI.
    fn subjects(&self, graph: &str, at: Option<u64>) -> Result<BTreeMap<String, Vec<Fact>>> {
        let q = format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} }}");
        let result = {
            let _phase = self.phase(ReadPhase::WholeQuery);
            query_temporal(&self.store, &q, &Self::ctx(at)?)?
        };
        let _phase = self.phase(ReadPhase::WholeDecode);
        let mut by_subject: BTreeMap<String, Vec<Fact>> = BTreeMap::new();
        let mut names: BTreeMap<i64, String> = BTreeMap::new();
        for row in result.rows() {
            let (Some(Value::Ref(s)), Some(Value::Ref(p)), Some(o)) =
                (row.get("s"), row.get("p"), row.get("o"))
            else {
                continue;
            };
            let Some(o) = self.obj_of(o)? else { continue };
            let s = match names.get(s) {
                Some(n) => n.clone(),
                None => {
                    let n = self.store.resolve(*s)?;
                    names.insert(*s, n.clone());
                    n
                }
            };
            let p = self.store.resolve(*p)?;
            by_subject.entry(s).or_default().push((p, o));
        }
        Ok(by_subject)
    }

    /// The subjects of `graph` matching a bound seed pattern on `?s`, current
    /// state. A local store has no row cap or HTTP budget, so one query.
    fn subjects_matching(&self, graph: &str, pattern: &str) -> Result<BTreeSet<String>> {
        let q = format!("SELECT DISTINCT ?s WHERE {{ GRAPH <{graph}> {{ {pattern} }} }}");
        let result = {
            let _phase = self.phase(ReadPhase::SelectionQuery);
            self.current_rows(&q)?
        };
        let _phase = self.phase(ReadPhase::SelectionDecode);
        let mut out = BTreeSet::new();
        for row in result.rows() {
            if let Some(Value::Ref(s)) = row.get("s") {
                out.insert(self.store.resolve(*s)?);
            }
        }
        Ok(out)
    }

    /// [`vocab::ready_query`]'s answer for the current state, as two flat
    /// reads joined here: open Actions with their ids, and the blocked-on
    /// edges of open Actions with each blocker's status, both in the project
    /// graph. Same set: an open Action is ready unless one of its blockers
    /// holds a status other than closed or tombstone. The correlated FILTER
    /// NOT EXISTS took 17 s on a ~733k-record replica (aegis-xdvg.4); these
    /// take well under one, and the edge read is bounded by open items, not
    /// by closed history.
    ///
    /// Like the definition (and every backend's `ready_ids`), only the
    /// project graph is read: an ephemeral seed is never ready, and a shared
    /// seed cannot be blocked by an ephemeral one (the engine refuses that
    /// edge), so no blocker status is missed. The parity tests pin both.
    fn ready_ids_current(&self) -> Result<Vec<String>> {
        let g = &self.graph_iri;
        let open = format!(
            "SELECT ?item ?id WHERE {{ GRAPH <{g}> {{ ?item <{}> \"open\" . ?item a <{}> ; <{}> ?id . FILTER NOT EXISTS {{ ?item <{}> \"{}\" }} }} }}",
            term::status(),
            term::work_item(),
            term::identifier(), term::label(), vocab::DEPLOY_OPERATION
        );
        let edges = format!(
            "SELECT ?item ?bs WHERE {{ GRAPH <{g}> {{ ?item <{}> \"open\" . ?item <{}> ?blocker . ?blocker <{}> ?bs . ?item a <{}> }} }}",
            term::status(),
            term::blocked_on(),
            term::status(),
            term::work_item()
        );
        let mut blocked = BTreeSet::new();
        for row in self.current_rows(&edges)?.rows() {
            let (Some(Value::Ref(item)), Some(bs)) = (row.get("item"), row.get("bs")) else {
                continue;
            };
            let done = matches!(bs, Value::Str(s) if s == "closed" || s == "tombstone");
            if !done {
                blocked.insert(*item);
            }
        }
        let mut ids: Vec<String> = self
            .current_rows(&open)?
            .rows()
            .iter()
            .filter_map(|r| match (r.get("item"), r.get("id")) {
                (Some(Value::Ref(item)), Some(Value::Str(id))) if !blocked.contains(item) => {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// A current-state [`Snapshot`] of exactly `subjects`, read from the
    /// project graph and its ephemeral graph like a whole snapshot is
    /// (aegis-xdvg.4: a push-fed replica must not hydrate the whole board
    /// for one read).
    fn snapshot_of(&self, subjects: &BTreeSet<String>) -> Result<Snapshot> {
        let mut graphs = Vec::new();
        for graph in [
            self.graph_iri.clone(),
            vocab::ephemeral_graph(&self.graph_iri),
        ] {
            let mut facts = BTreeMap::new();
            if let Some(g) = self.store.lookup(&graph)? {
                for iri in subjects {
                    if let Some(found) = self.facts_of(g, iri)? {
                        facts.insert(iri.clone(), found);
                    }
                }
            }
            graphs.push(facts);
        }
        let _phase = self.phase(ReadPhase::SnapshotBuild);
        let mut snapshot = Snapshot::from_graphs(&graphs[0], &graphs[1]);
        snapshot.tx = u64::try_from(self.store.transaction_head()?).unwrap_or(0);
        Ok(snapshot)
    }
}

/// The statuses a hidden asks/ops count can include, as a selection superset
/// (`None`: any status). A default listing never counts closed items, nor
/// deferred ones unless asked; readiness counts only open, lapsed-blocked and
/// deferred items. An explicit status filter or `--all` keeps every status.
fn hidden_kind_statuses(req: &crate::engine::HiddenKindReq) -> (Option<BTreeSet<String>>, bool) {
    match req {
        crate::engine::HiddenKindReq::List(r) if r.filter.status.is_none() && !r.all => (
            Some(
                crate::model::STATUSES
                    .iter()
                    .filter(|s| **s != "closed" && (r.deferred || **s != "deferred"))
                    .map(|s| (*s).to_string())
                    .collect(),
            ),
            // Statuses outside the known set are neither closed nor deferred.
            true,
        ),
        crate::engine::HiddenKindReq::List(_) => (None, false),
        crate::engine::HiddenKindReq::Ready(..) => (
            Some(["open", "blocked", "deferred"].map(String::from).into()),
            false,
        ),
    }
}

impl Backend for QuipuBackend {
    fn message_send(
        &mut self,
        ctx: &Ctx,
        window: &str,
        message: &crate::message::Message,
        source: &str,
    ) -> Result<(bool, u64)> {
        if !self.writable {
            return Err(SdError::failed(
                "this store was opened read-only; a write needs a writable store",
            ));
        }
        if !crate::message::is_window_of(&self.graph_iri, window) {
            return Err(SdError::usage(format!(
                "{window} is not a message window of {}; nothing was written",
                self.graph_iri
            )));
        }
        let problems = message.problems();
        if !problems.is_empty() {
            return Err(SdError::usage(format!(
                "message not written: {}",
                problems.join("; ")
            )));
        }
        let iri = crate::message::message_iri(&message.id);
        let bg = self
            .store
            .graph_create(&crate::message::binding_graph(&self.graph_iri))?;
        let wg = self.store.graph_create(window)?;
        if let Some((_, original)) = self.message_receipt(&message.id)? {
            if !original.same_delivery(message) {
                return Err(SdError::conflict(
                    "delivery key is already bound to a different message",
                ));
            }
            // Same id = same delivery key (or same recipient/time/body): already sent.
            return Ok((
                false,
                u64::try_from(self.store.transaction_head()?).unwrap_or(0),
            ));
        }
        let e = self.store.intern(&iri)?;
        let mut datums = Vec::new();
        for (p, o) in message.facts() {
            datums.push(Datum {
                entity: e,
                attribute: self.store.intern(&p)?,
                value: self.value_of(&o)?,
                valid_from: ctx.now.clone(),
                valid_to: None,
                op: Op::Assert,
            });
        }
        // The provenance record board writes carry, in the window's own side graph.
        let pg = self.store.graph_create(&vocab::provenance_graph(window))?;
        let write_iri = format!(
            "urn:seeds:write:{}",
            &crate::pendant::sha256(
                format!("{}\n{}\n{source}\n{iri}", ctx.now, ctx.actor).as_bytes()
            )[7..31]
        );
        let w = self.store.intern(&write_iri)?;
        let mut prov = Vec::new();
        for (p, o) in [
            (vocab::RDF_TYPE.to_string(), Obj::Iri(vocab::seeds("Write"))),
            (vocab::seeds("actor"), Obj::Str(ctx.actor.clone())),
            (vocab::seeds("source"), Obj::Str(source.to_string())),
            (vocab::seeds("at"), Obj::Str(ctx.now.clone())),
            (vocab::seeds("wrote"), Obj::Iri(iri.clone())),
        ] {
            prov.push(Datum {
                entity: w,
                attribute: self.store.intern(&p)?,
                value: self.value_of(&o)?,
                valid_from: ctx.now.clone(),
                valid_to: None,
                op: Op::Assert,
            });
        }
        // Native sd holds the store's exclusive writer lock for this whole verb.
        // Bind and deliver in one transaction: a failed message write cannot leave
        // a claim behind, and a retry in any later week checks the same slot.
        let binding = vec![Datum {
            entity: e,
            attribute: self.store.intern(&crate::message::binding_predicate())?,
            value: Value::Ref(self.store.intern(window)?),
            valid_from: ctx.now.clone(),
            valid_to: None,
            op: Op::Assert,
        }];
        self.store.owned_mut()?.transact_graph_batches(
            &[(bg, binding), (pg, prov), (wg, datums)],
            &ctx.now,
            Some(&ctx.actor),
            Some(source),
        )?;
        Ok((
            true,
            u64::try_from(self.store.transaction_head()?).unwrap_or(0),
        ))
    }

    fn message_receipt(&self, id: &str) -> Result<Option<(String, crate::message::Message)>> {
        let Some(bg) = self
            .store
            .lookup(&crate::message::binding_graph(&self.graph_iri))?
        else {
            return Ok(None);
        };
        let iri = crate::message::message_iri(id);
        let facts = self.facts_of(bg, &iri)?.unwrap_or_default();
        let values: Vec<_> = facts
            .iter()
            .filter(|(p, _)| p == &crate::message::binding_predicate())
            .collect();
        if values.is_empty() {
            return Ok(None);
        }
        let window = match values.as_slice() {
            [(_, Obj::Iri(w))] if crate::message::is_window_of(&self.graph_iri, w) => w.clone(),
            _ => return Err(SdError::failed("malformed or ambiguous message binding")),
        };
        let wg = self
            .store
            .lookup(&window)?
            .ok_or_else(|| SdError::failed("message binding points at a missing window"))?;
        let facts = self
            .facts_of(wg, &iri)?
            .ok_or_else(|| SdError::failed("message binding points at a missing message"))?;
        let message = crate::message::Message::from_facts(&facts)
            .filter(|m| m.id == id)
            .ok_or_else(|| SdError::failed("message binding points at a malformed message"))?;
        Ok(Some((window, message)))
    }

    fn message_in_window(&self, window: &str, id: &str) -> Result<Option<crate::message::Message>> {
        let suffix = id.strip_prefix("msg-").unwrap_or("");
        if suffix.len() != 20 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(SdError::usage("invalid message id"));
        }
        if !crate::message::is_window_of(&self.graph_iri, window) {
            return Err(SdError::usage("not a message window of this project"));
        }
        let Some(wg) = self.store.lookup(window)? else {
            return Ok(None);
        };
        let facts = self
            .facts_of(wg, &crate::message::message_iri(id))?
            .unwrap_or_default();
        if facts.is_empty() {
            return Ok(None);
        }
        crate::message::Message::from_facts(&facts)
            .filter(|m| m.id == id)
            .map(Some)
            .ok_or_else(|| SdError::failed(format!("message {id} in {window} is malformed")))
    }

    fn message_ack(&mut self, ctx: &Ctx, window: &str, id: &str, recipient: &str) -> Result<bool> {
        crate::message::validate_ack(&self.graph_iri, window, id, recipient)?;
        let Some(message) = self.message_in_window(window, id)? else {
            return Ok(false);
        };
        if message.recipient != recipient {
            return Ok(false);
        }
        self.message_mark_read(ctx, window, id)
    }

    fn message_mark_read(&mut self, ctx: &Ctx, window: &str, id: &str) -> Result<bool> {
        if !self.writable {
            return Err(SdError::failed(
                "this store was opened read-only; a write needs a writable store",
            ));
        }
        let iri = crate::message::message_iri(id);
        let Some(wg) = self.store.lookup(window)? else {
            return Err(SdError::new(
                crate::error::ErrorKind::NotFound,
                format!("no message {id} in {window}"),
            ));
        };
        let facts = self.facts_of(wg, &iri)?.unwrap_or_default();
        let Some(m) = crate::message::Message::from_facts(&facts) else {
            return Err(SdError::new(
                crate::error::ErrorKind::NotFound,
                format!("no message {id} in {window}"),
            ));
        };
        if m.read_at.is_some() {
            return Ok(false);
        }
        let (p, o) = crate::message::read_fact(&ctx.now);
        let datum = Datum {
            entity: self.store.intern(&iri)?,
            attribute: self.store.intern(&p)?,
            value: self.value_of(&o)?,
            valid_from: ctx.now.clone(),
            valid_to: None,
            op: Op::Assert,
        };
        self.store.owned_mut()?.transact_graph_batches(
            &[(wg, vec![datum])],
            &ctx.now,
            Some(&ctx.actor),
            Some("sd msg read"),
        )?;
        Ok(true)
    }

    fn message_windows(&self) -> Result<Vec<String>> {
        let mut windows: Vec<_> = self
            .store
            .list_graphs(None, None)?
            .into_iter()
            .filter(|g| {
                g.source.is_none()
                    && g.lifecycle.as_deref() != Some("frozen")
                    && crate::message::is_window_of(&self.graph_iri, &g.iri)
            })
            .map(|g| g.iri)
            .collect();
        windows.sort();
        Ok(windows)
    }

    fn messages(
        &self,
        windows: &[String],
        recipient: Option<&str>,
    ) -> Result<Vec<crate::message::Message>> {
        let listing = self.message_listing(windows, recipient)?;
        if !listing.warnings.is_empty() {
            return Err(SdError::failed(listing.warnings.join("; ")));
        }
        Ok(listing.messages)
    }

    fn message_listing(
        &self,
        windows: &[String],
        recipient: Option<&str>,
    ) -> Result<crate::message::Listing> {
        let mut out = Vec::new();
        let mut warnings = Vec::new();
        for window in windows {
            let Some(wg) = self.store.lookup(window)? else {
                continue;
            };
            let filter = recipient
                .map(|r| {
                    format!(
                        " ; <{}recipient> <{}>",
                        vocab::SCHEMA,
                        vocab::principal_iri(r)
                    )
                })
                .unwrap_or_default();
            let q = format!(
                "SELECT ?id WHERE {{ GRAPH <{window}> {{ ?m a <{s}Message> ; <{s}identifier> ?id{filter} }} }}",
                s = vocab::SCHEMA
            );
            let result = query_temporal(&self.store, &q, &Self::ctx(None)?)?;
            for row in result.rows() {
                let Some(Value::Str(id)) = row.get("id") else {
                    return Err(SdError::failed(format!(
                        "the message listing of {window} returned a row without an id"
                    )));
                };
                let facts = self
                    .facts_of(wg, &crate::message::message_iri(id))?
                    .unwrap_or_default();
                match crate::message::Message::from_facts(&facts) {
                    Some(m) => out.push(m),
                    None => {
                        warnings.push(format!(
                            "message {id} in {window} is malformed; omitted from this listing"
                        ));
                    }
                }
            }
        }
        out.sort_by(|a, b| (&a.sent_at, &a.id).cmp(&(&b.sent_at, &b.id)));
        Ok(crate::message::Listing {
            messages: out,
            warnings,
        })
    }

    fn project_graph(&self) -> Option<&str> {
        Some(&self.graph_iri)
    }
    fn blocker_query(
        &self,
        query: &str,
        graph: Option<&str>,
        at: Option<u64>,
    ) -> Result<serde_json::Value> {
        let mut input = serde_json::json!({"query": query});
        if let Some(graph) = graph {
            input["graph"] = graph.into();
        }
        if let Some(at) = at {
            input["tx"] = at.into();
        }
        let (result, truncated) = quipu::observed_query_result(&self.store, &input)?;
        let (_, bytes) =
            quipu::w3c::serialize(&self.store, &result, quipu::w3c::ResultFormat::SparqlJson)?
                .ok_or_else(|| SdError::refused("blocker query must return ASK or SELECT"))?;
        let mut value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| SdError::failed("invalid blocker query serialization"))?;
        value["truncated"] = truncated.into();
        Ok(value)
    }
    fn snapshot_items(&self, ids: &[String]) -> Result<Snapshot> {
        let mut graphs = Vec::new();
        for graph in [&self.graph_iri, &vocab::ephemeral_graph(&self.graph_iri)] {
            let mut subjects = BTreeMap::new();
            if let Some(g) = self.store.lookup(graph)? {
                for id in ids {
                    let iri = vocab::item_iri(id);
                    if let Some(facts) = self.facts_of(g, &iri)? {
                        subjects.insert(iri.clone(), facts);
                    }
                    let query = format!(
                        "SELECT ?c WHERE {{ GRAPH <{graph}> {{ ?c <{}> <{iri}> }} }}",
                        term::comment_on()
                    );
                    let result = self.current_rows(&query)?;
                    for row in result.rows() {
                        if let Some(Value::Ref(c)) = row.get("c") {
                            let comment = self.store.resolve(*c)?;
                            if let Some(facts) = self.facts_of(g, &comment)? {
                                subjects.insert(comment, facts);
                            }
                        }
                    }
                }
            }
            graphs.push(subjects);
        }
        let mut snapshot = Snapshot::from_graphs(&graphs[0], &graphs[1]);
        snapshot.tx = u64::try_from(self.store.transaction_head()?).unwrap_or(0);
        Ok(snapshot)
    }

    fn snapshot(&self, at: Option<u64>) -> Result<Snapshot> {
        let project = self.subjects(&self.graph_iri, at)?;
        let ephemeral = self.subjects(&vocab::ephemeral_graph(&self.graph_iri), at)?;
        let _phase = self.phase(ReadPhase::SnapshotBuild);
        let mut snap = Snapshot::from_graphs(&project, &ephemeral);
        snap.tx = u64::try_from(self.store.transaction_head()?).unwrap_or(0);
        if let Some(at) = at {
            snap.tx = snap.tx.min(at);
        }
        Ok(snap)
    }

    /// Current-state reads touch only the seeds a command answers from
    /// (aegis-xdvg.4). Every scoped method below returns exactly the seeds
    /// its [`Backend`] contract promises on a local store (comments only
    /// where that contract promises them: `snapshot_items`, not
    /// `snapshot_seeds`, `snapshot_where` or `snapshot_dependents`); the
    /// remaining defaults fall back to a whole snapshot, never to less.
    fn scoped_reads(&self) -> bool {
        true
    }

    fn hidden_kind_count(&self, req: &crate::engine::HiddenKindReq) -> Result<Option<usize>> {
        // Select only hidden kinds through bound patterns in both graphs.
        // Hydrate the union after selection so ephemeral overlays retain the
        // same precedence as a whole snapshot, including changed kinds.
        //
        // Narrow by status where the count cannot include a status: closed
        // asks/ops accumulate without bound, and hydrating every one of them
        // to print a footer dominated `sd list` on a large board. Each graph
        // matches on its own status fact, so an item whose effective status
        // is eligible is still selected from whichever graph supplies it; the
        // oracle below reapplies every filter to the hydrated union.
        let (statuses, other_statuses) = hidden_kind_statuses(req);
        let mut subjects = BTreeSet::new();
        let mut query = crate::backend::SeedQuery {
            statuses,
            other_statuses,
            ..Default::default()
        };
        for graph in [&self.graph_iri, &vocab::ephemeral_graph(&self.graph_iri)] {
            if self.store.attachments().is_empty() {
                subjects.extend(self.indexed_subjects(graph, &query, true)?);
            } else {
                // Attached stores need the query engine's cross-file view.
                for kind in ["ask", "ops", "haul"] {
                    query.issue_type = Some(kind.into());
                    let pattern = vocab::seed_query_pattern(&query)
                        .ok_or_else(|| SdError::failed("hidden kind has no query pattern"))?;
                    subjects.extend(self.subjects_matching(graph, &pattern)?);
                }
            }
        }
        let mut snap = self.snapshot_of(&subjects)?;
        if let crate::engine::HiddenKindReq::Ready(ready, _) = req {
            crate::engine::with_blocker_targets(self, &mut snap, &["open", "blocked", "deferred"])?;
            if ready.recursive && ready.filter.parent.is_some() {
                // Only ancestors of candidates can connect them to the root.
                // Track attempted ids too: missing parents and cycles terminate.
                let mut seen: BTreeSet<String> = snap.seeds.keys().cloned().collect();
                loop {
                    let parents: Vec<String> = snap
                        .seeds
                        .values()
                        .filter_map(|s| s.parent.clone())
                        .filter(|id| seen.insert(id.clone()))
                        .collect();
                    if parents.is_empty() {
                        break;
                    }
                    crate::backend::merge_snapshots(&mut snap, self.snapshot_seeds(&parents)?);
                }
            }
        }
        crate::engine::hidden_kind_count_in(self, req, &snap, None).map(Some)
    }

    /// The named seeds WITHOUT their comments, as the trait allows (a
    /// listing never prints them; `show` reads through `snapshot_items`,
    /// which keeps them): one bound subject read each instead of a comment
    /// query per seed. Ids are percent-encoded into their IRI
    /// ([`vocab::item_iri`]), so no id can break out of the `<...>` term.
    fn snapshot_seeds(&self, ids: &[String]) -> Result<Snapshot> {
        let subjects: BTreeSet<String> = ids.iter().map(|id| vocab::item_iri(id)).collect();
        self.snapshot_of(&subjects)
    }

    fn snapshot_where(&self, q: &crate::backend::SeedQuery) -> Result<Snapshot> {
        let mut other_filters = q.clone();
        other_filters.statuses = None;
        if self.store.attachments().is_empty() && other_filters.is_unconstrained() {
            let probe_cut = self.store.transaction_head()?;
            let ephemeral = vocab::ephemeral_graph(&self.graph_iri);
            let mut subjects = self.status_subjects(&self.graph_iri, q)?;
            subjects.extend(self.status_subjects(&ephemeral, q)?);
            if probe_cut != self.store.transaction_head()? {
                // Validate both graph reads together: an external writer can
                // change the project while the ephemeral index is being read.
                let Some(pattern) = vocab::seed_query_pattern(q) else {
                    return self.snapshot(None);
                };
                subjects = self.subjects_matching(&self.graph_iri, &pattern)?;
                subjects.extend(self.subjects_matching(&ephemeral, &pattern)?);
            }
            return self.snapshot_of(&subjects);
        }
        // Labels turn the owner/status plan into repeated scoped joins. For
        // an otherwise simple owner/status selection, select that same status
        // superset and let the caller apply exact labels (the Backend contract).
        // Keep closed/custom status semantics, other-status inclusion and the
        // local missing-status/cut checks; attached stores retain their plan.
        let mut selection = q.clone();
        if self.store.attachments().is_empty()
            && q.assignee.is_some()
            && !q.labels.is_empty()
            && q.statuses
                .as_ref()
                .is_some_and(|statuses| !statuses.is_empty())
        {
            let mut other_filters = q.clone();
            other_filters.assignee = None;
            other_filters.statuses = None;
            other_filters.labels.clear();
            if other_filters.is_unconstrained() {
                selection.labels.clear();
            }
        }
        let q = &selection;
        let Some(original) = vocab::seed_query_pattern(q) else {
            return self.snapshot(None);
        };
        let mut subjects = BTreeSet::new();
        for graph in [
            self.graph_iri.clone(),
            vocab::ephemeral_graph(&self.graph_iri),
        ] {
            // A replica cannot change during rendering. A file-backed store
            // can, so validate the local transaction cut after selection.
            // Attached files have independent cuts: keep their default plan.
            let probe_cut = if self.store.attachments().is_empty()
                && q.statuses
                    .as_ref()
                    .is_some_and(|statuses| statuses.contains("open"))
            {
                Some(self.store.transaction_head()?)
            } else {
                None
            };
            let include_defaults = if probe_cut.is_some() {
                self.has_default_status_candidates(&graph)?
            } else {
                // A local query without open cannot match a missing status.
                // No absence probe is needed to use its combined owner plan.
                // Attached stores retain their existing conservative plan.
                !self.store.attachments().is_empty()
                    || q.statuses
                        .as_ref()
                        .is_some_and(|statuses| statuses.contains("open"))
            };
            let pattern =
                vocab::seed_query_pattern_var_with_status_defaults(q, "?s", include_defaults)
                    .unwrap_or_else(|| original.clone());
            let mut selected = self.subjects_matching(&graph, &pattern)?;
            if !include_defaults
                && probe_cut.is_some()
                && probe_cut != Some(self.store.transaction_head()?)
            {
                // One conservative retry, not a cached absence claim. A
                // concurrent external writer may have introduced a default.
                selected = self.subjects_matching(&graph, &original)?;
            }
            subjects.extend(selected);
        }
        self.snapshot_of(&subjects)
    }

    /// Ids are deduplicated and read in chunks: one `UNION` of bound
    /// patterns (an index lookup each) per chunk and graph, never a query
    /// per id, and never `VALUES` (quipu does not push a `VALUES` block into
    /// the pattern, so it scans; see the remote backend's `read_subjects`).
    /// Every id is percent-encoded into its IRI ([`vocab::item_iri`]): a
    /// malformed id reads as a seed with no dependents, never as SPARQL.
    fn snapshot_dependents(&self, ids: &[String]) -> Result<Snapshot> {
        let edges = [
            term::blocked_on(),
            term::child_of(),
            term::related_to(),
            term::discovered_from(),
            term::in_haul(),
        ];
        let items: Vec<String> = ids
            .iter()
            .map(|id| vocab::item_iri(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let per = (DEPENDENT_BRANCHES_PER_READ / edges.len()).max(1);
        let mut subjects = BTreeSet::new();
        for graph in [
            self.graph_iri.clone(),
            vocab::ephemeral_graph(&self.graph_iri),
        ] {
            for chunk in items.chunks(per) {
                let branches: Vec<String> = chunk
                    .iter()
                    .flat_map(|item| {
                        edges
                            .iter()
                            .map(move |p| format!("{{ ?s <{p}> <{item}> }}"))
                    })
                    .collect();
                subjects.extend(self.subjects_matching(&graph, &branches.join(" UNION "))?);
            }
        }
        self.snapshot_of(&subjects)
    }

    fn haul_member_edges(&self, hauls: &[String]) -> Result<BTreeSet<(String, String)>> {
        let mut edges = BTreeSet::new();
        for id in hauls {
            let pattern = format!("?s <{}> <{}>", term::in_haul(), vocab::item_iri(id));
            for subject in self.subjects_matching(&self.graph_iri, &pattern)? {
                edges.insert((subject, id.clone()));
            }
        }
        Ok(edges)
    }

    fn claims_of(&self, id: &str) -> Result<Vec<(u64, crate::backend::Claims)>> {
        let result = query_temporal(
            &self.store,
            &vocab::claims_query(&self.graph_iri, id),
            &Self::ctx(None)?,
        )?;
        let rows = result
            .rows()
            .iter()
            .map(|r| {
                r.iter()
                    .filter_map(|(k, v)| match v {
                        Value::Str(s) => Some((k.clone(), crate::model::Obj::Str(s.clone()))),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        Ok(crate::backend::claims_rows(id, rows))
    }

    fn legacy_present(&self) -> Result<bool> {
        for graph in [&self.graph_iri, &vocab::ephemeral_graph(&self.graph_iri)] {
            if self.store.lookup(graph)?.is_none() {
                continue;
            }
            match query_temporal(
                &self.store,
                &vocab::legacy_presence_query(graph),
                &Self::ctx(None)?,
            )? {
                quipu::sparql::QueryResult::Ask(false) => {}
                quipu::sparql::QueryResult::Ask(true) => return Ok(true),
                other => {
                    return Err(SdError::failed(format!(
                        "the old-vocabulary check on graph {graph} could not be completed: \
                         an ASK answered {other:?}"
                    )))
                }
            }
        }
        Ok(false)
    }

    fn legacy_items(&self) -> Result<u64> {
        let mut n = 0;
        for graph in [&self.graph_iri, &vocab::ephemeral_graph(&self.graph_iri)] {
            if self.store.lookup(graph)?.is_none() {
                continue;
            }
            let result = query_temporal(
                &self.store,
                &vocab::legacy_count_query(graph),
                &Self::ctx(None)?,
            )?;
            let counts = result
                .rows()
                .iter()
                .map(|r| r.get("n").map(|v| self.obj_of(v)).transpose())
                .collect::<Result<Vec<_>>>()?;
            let counts: Vec<Option<&Obj>> = counts
                .iter()
                .map(|c| c.as_ref().and_then(Option::as_ref))
                .collect();
            n += crate::backend::legacy_count(graph, &counts)?;
        }
        Ok(n)
    }

    fn directive_rank_evidence(
        &self,
        candidates: &[Seed],
    ) -> Result<Option<crate::directive_rank::Evidence>> {
        use crate::directive_rank::{label_query, Evidence, MAX_ROWS};
        let mut evidence = Evidence::default();
        for row in self.directive_column(&label_query(&self.graph_iri), "e", MAX_ROWS)? {
            evidence.add_label(&row)?;
        }
        if self.board_scope_only {
            // Typed links live outside a board projection: a client's bounded
            // side-read, or UNKNOWN. Never an empty answer.
            match &self.typed_directive {
                Some((targets, age_s)) => {
                    evidence.targets.extend(targets.iter().cloned());
                    evidence.typed_age_s = Some(*age_s);
                }
                None => evidence.typed_unknown = true,
            }
        } else {
            match self.directive_column(
                &crate::directive_rank::typed_query(),
                "target",
                crate::directive_rank::MAX_TYPED,
            ) {
                Ok(targets) => targets.iter().for_each(|t| evidence.add_typed(t)),
                Err(_) => evidence.typed_unknown = true,
            }
        }
        evidence.climb(candidates, |children| self.directive_links(children))?;
        Ok(Some(evidence))
    }

    fn lane_cap_config(&self) -> crate::model::LaneCapSettings {
        self.lane_caps.clone()
    }

    fn lane_cap_graph(&self) -> Result<crate::model::LaneCapSettings> {
        let g = &self.graph_iri;
        let q = format!(
            "SELECT ?v WHERE {{ GRAPH <{g}> {{ <{}> <{}> ?v }} }} LIMIT {}",
            vocab::board_iri(g),
            term::lane_cap(),
            crate::model::LANE_CAP_FACTS_MAX + 1
        );
        let mut out = crate::model::LaneCapSettings::new();
        let result = query_temporal(&self.store, &q, &Self::ctx(None)?)?;
        let rows = result.rows();
        if rows.len() > crate::model::LANE_CAP_FACTS_MAX {
            return Err(crate::model::lane_cap_facts_truncated());
        }
        for row in rows {
            if let Some(Value::Str(v)) = row.get("v") {
                crate::model::insert_lane_cap_fact(&mut out, v)?;
            }
        }
        Ok(out)
    }

    fn ready_ids(&self, at: Option<u64>) -> Result<Vec<String>> {
        if at.is_none() {
            if self.board_scope_only && self.memo.is_some() && self.store.attachments().is_empty() {
                return self.replica_ready_ids();
            }
            return self.ready_ids_current();
        }
        let result = query_temporal(
            &self.store,
            &vocab::ready_query(&self.graph_iri),
            &Self::ctx(at)?,
        )?;
        let mut ids: Vec<String> = result
            .rows()
            .iter()
            .filter_map(|r| match r.get("id") {
                Some(Value::Str(s)) => Some(s.clone()),
                _ => None,
            })
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    fn commit(&mut self, batch: &WriteBatch, ctx: &Ctx) -> Result<u64> {
        if !self.writable {
            return Err(SdError::failed(
                "this store was opened read-only; a write needs a writable store",
            ));
        }
        #[cfg(feature = "native")]
        if let BackendStore::Mini(mini) = &self.store {
            let shapes = mini
                .store()
                .get_combined_shapes_as_of(&quipu::store::AsOf {
                    tx: None,
                    valid_at: None,
                })?
                .unwrap_or_default();
            if crate::pendant::sha256(shapes.as_bytes()) != mini.entry().shapes_hash {
                return Err(SdError::refused(
                    "mini shape pin changed; nothing was written",
                ));
            }
        }
        let (g, ge, batches) = self.prepare_write(batch, ctx)?;
        if batches.is_empty() {
            return Ok(u64::try_from(self.store.transaction_head()?).unwrap_or(0));
        }
        #[cfg(feature = "native")]
        if matches!(self.store, BackendStore::Mini(_) | BackendStore::Unbound(_)) {
            let named: Vec<_> = batches
                .iter()
                .map(|(g, d)| self.store.resolve(*g).map(|iri| (iri, d.clone())))
                .collect::<std::result::Result<_, _>>()?;
            let parts: Vec<_> = named.iter().map(|(g, d)| (g.as_str(), d.clone())).collect();
            if let BackendStore::Mini(mini) = &mut self.store {
                return Ok(u64::try_from(mini.transact_graphs(
                    &parts,
                    &ctx.now,
                    Some(&ctx.actor),
                )?)
                .unwrap_or(0));
            }
            // One local transaction across every part; membership is checked
            // by the mini before staging and again by its SQL triggers.
            if let BackendStore::Unbound(mini) = &mut self.store {
                return Ok(u64::try_from(mini.transact_graphs(
                    &parts,
                    &ctx.now,
                    Some(&ctx.actor),
                )?)
                .unwrap_or(0));
            }
        }
        let write = |store: &mut Store| {
            store.transact_graph_batches(&batches, &ctx.now, Some(&ctx.actor), Some(&batch.source))
        };
        if ge != g && batches.iter().any(|(graph, _)| *graph == ge) {
            // An ephemeral dependency may reference a shared Action. Only this
            // configured project may supply its type; property values and all
            // other destination graphs retain their own validation scope.
            self.store
                .owned_mut()?
                .with_write_reference_graphs(ge, &[ge, g], write)?;
        } else {
            write(self.store.owned_mut()?)?;
        }
        Ok(u64::try_from(self.store.transaction_head()?).unwrap_or(0))
    }
}

impl QuipuBackend {
    /// Build identical item and provenance datums for owned and mini stores.
    fn prepare_write(&self, batch: &WriteBatch, ctx: &Ctx) -> Result<PreparedWrite> {
        let g = self.store.write_graph(&self.graph_iri)?;

        // 0. Which graph each written entity lives in: the project graph, or
        // its ephemeral graph (never shared; created on first use). A seed
        // never moves between them, and a comment lives with its seed.
        let eph_iri = vocab::ephemeral_graph(&self.graph_iri);
        let existing_ge = self.store.lookup(&eph_iri)?;
        let lives_in_eph = |id: &str| -> Result<bool> {
            match existing_ge {
                Some(ge) => Ok(self.facts_of(ge, &vocab::item_iri(id))?.is_some()),
                None => Ok(false),
            }
        };
        let mut eph: BTreeSet<String> = BTreeSet::new();
        for w in &batch.seeds {
            let id = &w.seed.id;
            let (in_main, _) = self.revision_of(g, &vocab::item_iri(id))?;
            let in_eph = lives_in_eph(id)?;
            if (w.seed.ephemeral && in_main) || (!w.seed.ephemeral && in_eph) {
                return Err(SdError::conflict(format!(
                    "{id} already exists in the {} graph, and a seed cannot move between the \
                     shared and the ephemeral graph; nothing was written",
                    if in_eph { "ephemeral" } else { "shared" }
                )));
            }
            if w.seed.ephemeral {
                eph.insert(id.clone());
            }
        }
        let others = batch
            .delete_seeds
            .iter()
            .map(|(id, _)| id)
            .chain(batch.comments.iter().map(|c| &c.seed))
            .chain(batch.delete_comments.iter().map(|(s, _)| s));
        for id in others {
            if !batch.seeds.iter().any(|w| &w.seed.id == id) && lives_in_eph(id)? {
                eph.insert(id.clone());
            }
        }
        let ge = match (eph.is_empty(), existing_ge) {
            (false, _) => self.store.write_graph(&eph_iri)?,
            (true, Some(ge)) => ge,
            (true, None) => g,
        };
        let graph_of = |id: &str| if eph.contains(id) { ge } else { g };

        // 1. Every precondition, before anything is staged.
        for (id, expected) in &batch.read_revisions {
            let (exists, rev) = self.revision_of(g, &vocab::item_iri(id))?;
            check_revision(id, Some(*expected), exists, rev)?;
        }
        for w in &batch.seeds {
            let (exists, rev) =
                self.revision_of(graph_of(&w.seed.id), &vocab::item_iri(&w.seed.id))?;
            check_revision(&w.seed.id, w.expected_revision, exists, rev)?;
        }
        for (id, want) in &batch.delete_seeds {
            let (exists, rev) = self.revision_of(graph_of(id), &vocab::item_iri(id))?;
            check_revision(id, Some(*want), exists, rev)?;
        }
        for c in &batch.comments {
            if self
                .facts_of(graph_of(&c.seed), &vocab::comment_iri(&c.seed, c.index))?
                .is_some()
                && !batch
                    .delete_comments
                    .iter()
                    .any(|(s, i)| *s == c.seed && *i == c.index)
            {
                return Err(SdError::conflict(format!(
                    "comment {} on {} already exists; nothing was written",
                    c.index, c.seed
                )));
            }
        }
        validate::validate_batch(batch, &mut |id| {
            let iri = vocab::item_iri(id);
            match self.facts_of(g, &iri)? {
                Some(f) => Ok(Some(f)),
                None => match existing_ge {
                    Some(ge) => self.facts_of(ge, &iri),
                    None => Ok(None),
                },
            }
        })?;
        validate::no_shared_edge_to_ephemeral(batch, &mut |id| lives_in_eph(id))?;

        // 2. The diff: retract what changed, assert its replacement, per graph.
        let mut by_graph: BTreeMap<i64, Vec<Datum>> = BTreeMap::new();
        for (id, _) in &batch.delete_seeds {
            let gg = graph_of(id);
            self.retract_all(gg, &vocab::item_iri(id), by_graph.entry(gg).or_default())?;
        }
        for (seed, index) in &batch.delete_comments {
            // A comment deleted and re-added in the same batch is diffed below.
            if !batch
                .comments
                .iter()
                .any(|c| c.seed == *seed && c.index == *index)
            {
                let gg = graph_of(seed);
                self.retract_all(
                    gg,
                    &vocab::comment_iri(seed, *index),
                    by_graph.entry(gg).or_default(),
                )?;
            }
        }
        let mut entities: Vec<(i64, String, Vec<Fact>)> = batch
            .seeds
            .iter()
            .map(|w| {
                (
                    graph_of(&w.seed.id),
                    vocab::item_iri(&w.seed.id),
                    w.seed.facts(),
                )
            })
            .collect();
        entities.extend(batch.comments.iter().map(|c| {
            (
                graph_of(&c.seed),
                vocab::comment_iri(&c.seed, c.index),
                c.facts(),
            )
        }));
        // Only predicates this build models are replaced; any other fact on
        // the entity came from a newer sd and is carried forward
        // (aegis-w3k75d.13). A predicate never interned is on no entity.
        let mut modelled = std::collections::BTreeSet::new();
        for p in crate::model::Seed::modelled_predicates() {
            if let Some(id) = self.store.lookup(p)? {
                modelled.insert(id);
            }
        }
        // These carried predicates are owned even though they live in Seed::extra
        // rather than modeled work-item fields. Replace their prior values on
        // edits; unioning snapshots/origins makes the next export ambiguous.
        // Keep it outside modelled_predicates(): the reader must still carry it
        // in extra, and unrelated future predicates must remain untouched.
        for p in crate::model::Seed::owned_extra_predicates() {
            if let Some(id) = self.store.lookup(&p)? {
                modelled.insert(id);
            }
        }
        for (eg, iri, new_facts) in &entities {
            let datums = by_graph.entry(*eg).or_default();
            let e = self.store.intern(iri)?;
            let facts = self.store.entity_facts_in_graph(e, *eg)?;
            let mut desired = Vec::new();
            for (p, o) in new_facts {
                desired.push((self.store.intern(p)?, self.value_of(o)?));
            }
            for f in &facts {
                if modelled.contains(&f.attribute)
                    && !desired
                        .iter()
                        .any(|(a, v)| *a == f.attribute && *v == f.value)
                {
                    datums.push(Datum {
                        entity: e,
                        attribute: f.attribute,
                        value: f.value.clone(),
                        valid_from: f.valid_from.clone(),
                        valid_to: None,
                        op: Op::Retract,
                    });
                }
            }
            for (a, v) in desired {
                if !facts.iter().any(|f| f.attribute == a && f.value == v) {
                    datums.push(Datum {
                        entity: e,
                        attribute: a,
                        value: v,
                        valid_from: ctx.now.clone(),
                        valid_to: None,
                        op: Op::Assert,
                    });
                }
            }
        }
        by_graph.retain(|_, d| !d.is_empty());
        if by_graph.is_empty() {
            return Ok((g, ge, Vec::new()));
        }
        // The same provenance record remote mode writes, in the same
        // transaction: who, why, when, which seeds, and any attribution claims.
        let pg = self
            .store
            .write_graph(&crate::vocab::provenance_graph(&self.graph_iri))?;
        let write_iri = format!(
            "urn:seeds:write:{}",
            &crate::pendant::sha256(
                format!("{}\n{}\n{}\n{by_graph:?}", ctx.now, ctx.actor, batch.source).as_bytes()
            )[7..31]
        );
        let mut prov = Vec::new();
        for (iri, facts) in crate::backend::write_record(&write_iri, batch, ctx) {
            let e = self.store.intern(&iri)?;
            for (p, o) in &facts {
                prov.push(Datum {
                    entity: e,
                    attribute: self.store.intern(p)?,
                    value: self.value_of(o)?,
                    valid_from: ctx.now.clone(),
                    valid_to: None,
                    op: Op::Assert,
                });
            }
        }
        // Provenance first, so the head afterwards is a data write's
        // transaction: the tx sd reports and `--at` reads. The project graph
        // precedes the ephemeral one (BTreeMap order is not graph order).
        let mut batches = vec![(pg, prov)];
        if let Some(d) = by_graph.remove(&g) {
            batches.push((g, d));
        }
        batches.extend(by_graph);
        Ok((g, ge, batches))
    }
}
