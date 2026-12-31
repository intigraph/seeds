# The storage model

A seed is a set of facts in a [quipu](https://github.com/scbrown/quipu)
graph. This page says which facts, where they live, how a write lands, and why
seeds embeds quipu instead of calling a quipu server.

## One project, one named graph

A project is one **named graph** in a quipu store. Its IRI is the project's
identity, so "which project is this?" is answered by the data itself, never
by a separate metadata row. The default IRI is
`https://seeds.local/project/<prefix>`; set another with `[project] graph`,
`SEEDS_GRAPH` or `--graph` (see [Configuration](config.md)).

A seed is an entity in that graph, at `https://seeds.local/item/<id>`.

**Ephemeral seeds** (`sd create --ephemeral`, br's flag) live in a sibling
graph, `<project IRI>#seeds-ephemeral`. On a quipu server the first write that
registers the project's graphs also registers this one, empty, so a client that
follows both graphs (quipu's change feed refuses an IRI it has never seen) works
before the first ephemeral seed. An older project gets it with its next
`sd create`. If the server does not let the client create it (401 or 403), a
shared write says so and continues; an ephemeral write fails.
Every read (`show`, `list`, `search`, `count`, ...) sees both graphs as one
project, and the seed's `--json` carries `"ephemeral": true`. A pendant, an
export and `sd sync` carry only the project graph, so an ephemeral seed is
never shared, pulled or removed by a ledger, and it is never `ready`. A seed
stays in the graph it was created in; there is no verb to move it.

A shared seed cannot depend on an ephemeral one, by any dependency type:
the edge would be shared while its target is not, so the ledger would name a
seed no clone can resolve. br accepts such an edge, and its own
`sync --import-only` then refuses the export it wrote. seeds refuses the
edge instead (exit 2, nothing written). An ephemeral seed may depend on
anything.

## Stream-backed read integration

The native library's `StreamBoard` owns a local store and Quipu's shared
applier together. A caller first supplies an independently trusted scoped
bootstrap manifest, expected source/epoch/scope/policy binding and pinned
stream public key. The scope must include the project and its ephemeral
sibling. Bootstrap frames and signed replication frames go unchanged to the
shared applier; Seeds does not implement another record applier.

Board, plate and ready reads reuse the existing engine definitions at the
local committed transaction. They require the shared applier's signed
challenge proof within the requested freshness budget. A heartbeat is not
such a proof. Disconnect, clock discontinuity, an ended epoch or a revoked
scope prevents bounded reads. Source transaction numbers remain separate
from local transaction numbers. Claims and writes stay on the authoritative
backend; this reader exposes no writable backend.

This is a library integration, not CLI routing or a background subscriber.
The caller still owns authenticated bootstrap acquisition, transport,
random challenge nonces and a monotonic clock. Normal CLI and Telegram
readers are unchanged until that integration and its live acceptance are
complete. The pinned Git dependency includes the shared-applier repairs;
a registry release with the same required behavior is a separate release
prerequisite.

## The vocabulary

A seed is a `schema:Action`. The terms follow one order of preference: W3C
first, then [schema.org](https://schema.org/), then another public
vocabulary, then [Quechua](https://scbrown.github.io/quechua/) for the
governance terms camayoc's gate reads, and seeds' own `seeds:` namespace only
for tracker mechanics no public vocabulary names. The mapping was ruled in
aegis-bqgdr3 (table v1.1). Item, comment, principal and graph IRIs are seeds'
own and did not change with it.

| prefix | namespace |
|---|---|
| `schema:` | `https://schema.org/` |
| `quechua:` | `https://scbrown.github.io/quechua/ns#` |
| `ical:` | `http://www.w3.org/2002/12/cal/ical#` |
| `dcterms:` | `http://purl.org/dc/terms/` |
| `prov:` | `http://www.w3.org/ns/prov#` |
| `seeds:` | `https://seeds.local/ontology/` |

These are vocabulary names, not hosts anyone contacts.

| field | predicate | object |
|---|---|---|
| type | `rdf:type` | `schema:Action` |
| provenance | `quechua:sourceKind` | `"declared"` (an agent or person said so) |
| id | `schema:identifier` | `"sd-a3f"` |
| title | `schema:name` **and** `rdfs:label` | the same string in both (quipu's label floor and `/search` read `rdfs:label`; the shapes hold them equal) |
| description | `schema:description` | string |
| status | `seeds:status` | `open`, `hooked`, `in_progress`, `in_review`, `awaiting_acceptance`, `blocked`, `deferred`, `closed`, `tombstone`: the field the claim compare-and-set reads |
| public status | `schema:actionStatus` | DERIVED in the same write: `open`/`hooked`/`blocked`/`deferred` are `schema:PotentialActionStatus`, `in_progress`/`in_review`/`awaiting_acceptance` are `ActiveActionStatus`, `closed` with outcome `done` is `CompletedActionStatus`, `closed` with `abandoned`/`superseded`/`failed` is `FailedActionStatus`, a tombstone has none |
| compare-and-set token | `schema:version` | integer, 1 at create, +1 per write |
| priority | `seeds:priority` | integer 0-4 |
| type | `seeds:issueType` | `task`, `bug`, `feature`, `epic`, `chore`, `docs`, `question`, `ops` |
| assignee | `schema:agent` | principal IRI `https://seeds.local/principal/<name>` |
| creator, owner | `schema:creator`, `schema:accountablePerson` | principal IRI |
| labels | `schema:keywords` | one fact per label |
| created, updated, closed | `schema:dateCreated`, `schema:dateModified`, `schema:endTime` | `xsd:dateTime` |
| due | `ical:due` | `xsd:date` when a bare `YYYY-MM-DD`, else `xsd:dateTime` |
| defer | `schema:scheduledTime` | `xsd:date` or `xsd:dateTime`, as for due |
| latest explicit deferral | `seeds:deferredAt`, `seeds:deferredBy` | canonical `xsd:dateTime` and the writer context actor's principal IRI |
| estimate | `schema:timeRequired` | `xsd:duration` of the minutes, canonical (`PT30M`, `PT1H30M`, `P1D`) |
| close reason | `schema:result` | string |
| outcome | `quechua:outcome` | `"done"` (the default), `abandoned`, `superseded` or `failed`, only when closed |
| `in-haul` membership | `seeds:inHaul` | the haul IRI, independent of parentage and readiness |
| `blocks` dependency | `quechua:blockedOn` | the blocker's item IRI |
| `parent-child`, `related`, `discovered-from` | `schema:isPartOf`, `dcterms:relation`, `prov:wasDerivedFrom` | item IRI |
| notes, design, acceptance criteria, agent context, external ref | `seeds:notes`, `seeds:design`, `seeds:acceptanceCriteria`, `seeds:agentContext`, `seeds:externalRef` | string (an external ref need not be a URL) |
| driving workflow run | `seeds:workflowRun` | a shuttle run IRI, `urn:shuttle:run:<id>` ([Formulas](formulas.md)) |

Explicit deferred creates, `sd defer`, and updates supplying deferred status or
a defer date record the latest deferral time and actor in the same atomic
write. Redefer replaces that pair; undefer and unrelated edits preserve it.
The actor comes from the normal writer context, not its optional identity claims.
Missing or invalid context refuses the deferral before commit.

These optional fields are not backfilled. A report using them covers only
writes made after deployment of this writer and must say **since <actual
activation date>**. Missing historical provenance is UNKNOWN. Load the matching
remote admission profile before deploying the new writer; client-side profile
validation alone is not proof that the server profile has been loaded.

**Times are typed, validated and written in canonical form.** A value that
is not a valid `xsd:dateTime` (or, for due and defer, a bare `YYYY-MM-DD`
`xsd:date`) is refused with a usage error (exit 2) naming the seed, the field
and the value, and nothing is written. A space instead of `T`, for example,
is refused, not repaired.

A valid value is written in its XSD canonical spelling, which keeps the value
and changes only the bytes: trailing zeros in fractional seconds go
(`…59.014436670Z` is `…59.01443667Z`, `.000Z` is `Z`), `+00:00` is `Z`,
`24:00:00` is the next day's `00:00:00`, and an estimate of 90 minutes is
`PT1H30M`. This is the form a quipu server's `/update` stores typed literals
in, and seeds computes it with the same code (oxigraph's `oxsdatatypes`), so
a local store, a server and a sync between them hold identical bytes. `sd
cutover` reports how many times it respelled (`canonicalized_times`), and its
export gives br back the original spelling.

**A ledger in the old vocabulary is refused, not read as empty.** sd 0.1
does not read what sd 0.0.x wrote (`aegis:WorkItem`, `seeds:revision`). Every
command first asks whether the project graph holds any `seeds:revision` fact
(one bounded `ASK` on a bound predicate; every sd before 0.1.0 wrote it on
every seed), and when it does it refuses (exit 5) naming the store or server
and the graph, with the migration: `sd cutover export` with the old sd, then
`sd cutover import` with this one into a new store. That recipe drops any
new-vocabulary seed from a mixed store, and only a pre-0.1.0 sd writing beside
0.1.0 could have made one. `sd doctor` reports it as a failed
`store.vocabulary` check with the exact count (a slower `COUNT` that only
doctor runs, and on a remote ledger only with `--full`), and a pendant in the old vocabulary fails validation
the same way. A count that cannot be read (a query error, no answer, a
malformed or missing number) refuses too: the check fails closed, never as a
clean ledger. A timeout (the first query on a large graph right after a quipu
restart can outrun the server's query budget) is retried once after 2 s, then
refused with a message saying the store may be warming up. A busy answer
(below) is not a timeout and is never retried by this check, whatever status
or body it carries: it is refused at once with a message saying quipu is busy
and did not start the check, and to retry the command later.

A read that quipu sheds under load (HTTP 429 to `POST /query` or a `GET`
read) is asked again **once**, after its `Retry-After` (delta seconds or an
HTTP-date, capped at 5 s; absent or invalid waits 1 s) plus a random 0-50% of
that wait as jitter, so readers shed together do not return together. The
retry is never earlier than the server asked. A read still shed after that
fails as a **busy** error, its own class and never the query-timeout class:
kind `BUSY` (exit 9), with details
`{"code":"read_not_started","retryable":true,"http_status":429,"retry_after_s":N,"retry_after_ms":M}`.
Match the kind and `details.code`, not the message; the message (it starts
`"quipu read not started (busy): ..."`) is for people and may be reworded. The server evaluated nothing, so no
caller narrows, halves, falls back to a longer read or re-runs a check on a
busy error; it surfaces it. The one exception is the archive count, which reads
busy as unknown, as it does a timeout, with no further request. A busy error is
never a refusal. A write answered 429 is not replayed: nothing was written, and
the error carries `http_status: 429`.

Non-interactive pollers can opt in with `SEEDS_PRIORITY=background`. Quipu
reads then carry `X-Quipu-Priority: background`; writes never carry it.
Background reads retry **once** on 429, or on 503/408 with `Retry-After`,
using the same delta-seconds/HTTP-date parser, 5 s wait cap and 0-50% jitter.
An absent or invalid 429 delay waits 1 s. A second busy answer is a busy error
(UNKNOWN, the `"quipu read not started (busy): ..."` class), never an empty
result. Unset or unrecognized priority keeps interactive behavior.
This setting does not enable server shedding or configure any poller.

A comment is its own entity, `https://seeds.local/item/<id>/comment/<n>`, typed
`schema:Comment`, with `schema:parentItem` (the seed), `schema:position`
(1-based), `schema:author` (a principal IRI), `schema:text` and
`schema:dateCreated` (`xsd:dateTime`). Comments are append-only.

Who wrote what is kept in a side graph that exports and snapshots never read:
`seeds:Write` records (`seeds:actor`, `seeds:wrote`, `seeds:version`) and
their `seeds:AttributionClaim`s. That vocabulary did not change.

**One deliberate difference from camayoc's tracker projection.** camayoc's
ingress keeps mutable tracker state (status) on a versioned `Observation`
rather than on the WorkItem, because its write path (`/episode`) appends
rather than replaces. seeds *is* the tracker and writes through quipu's
transaction API, which retracts the old value and asserts the new one in the
same transaction, so status sits on the seed itself and history is still
complete: every old value stays readable with `--at`.

## Shapes

Every write in the native CLI is validated against
[`shapes/seeds.shapes.ttl`](https://github.com/scbrown/seeds/blob/main/shapes/seeds.shapes.ttl)
before it is committed. It is the whole profile from the aegis-bqgdr3 ruling,
not a subset: quipu's `/update` does not apply shapes, so on a shared board
this client-side check is the only gate.

- **`quechua:ActionGovernanceShape`**: exactly one `sourceKind`, an `outcome`
  from the closed list, and `blockedOn` pointing at an Action the graph
  actually holds (camayoc's constraints, carried onto `schema:Action`);
- **`seeds:SeedShape`**: exactly one identifier, `schema:name` (equal to the
  one `rdfs:label`), status, priority (0-4), type and version; typed dates;
  principal IRIs; and an `sh:xone` that holds status, outcome and
  `schema:actionStatus` in agreement;
- **`seeds:CommentShape`**: one parent seed, one position from 1, one author
  IRI, one text;
- **`seeds:CalendarAkaShape`**: a calendar to-do (`ical:Vtodo`) is a separate
  node linked to its seed by `skos:exactMatch`. sd writes none today.

A write that does not conform is refused whole (exit 5) and nothing is
written. The wasm build has no SHACL engine (quipu leaves it out of its own
wasm gate), so there `QuipuBackend::validates()` is false and only the
structural rules are checked by hand: `blockedOn` and comments pointing at a
real seed, single-valued fields holding one value, and the time forms.

## How a write lands

1. The verb reads a snapshot of the project.
2. It computes the complete post-state of every seed it touches, bumps each
   one's revision, and hands the backend a batch saying "based on revision N".
3. The backend re-reads each seed's current facts, refuses the whole batch
   with a **conflict** (exit 4) if any seed is no longer at the revision the
   writer read, validates the post-state against the shapes, and then writes
   the difference (retract what changed, assert its replacement) as **one**
   quipu transaction.

So a verb that touches several seeds (`close a b c`, `update a b`) lands all
of it or none of it, and the transaction id it prints is the cursor for
[`--at`](pinning.md).

### Caller revision guards

For edits prepared from an earlier read, pass that read's `revision` to
`sd update ID --if-revision N`. This is an item-wide token: even a change to
an independent field invalidates it. Reread the exact item and explicitly
rebase the intended edit before submitting the new revision. `--force` permits
text replacement; it never overrides the revision guard. Without a caller token,
the existing backend guard still protects the command's own read-to-commit
interval, but cannot detect an editor's stale preimage.

A child can change without advancing its parent's revision. For a shared
parent on a Quipu server, supply the complete set of direct child IDs observed
with status `closed` alongside the parent's revision. For example, after
checking that both children are closed, run

```sh
sd update sd-abc --status closed --if-revision 7 \
  --if-closed-children '["sd-abc.1","sd-abc.2"]' \
  --transition-comment "All children completed" --json
```

Use `[]` only for a verified empty set. Skip closure if the read was partial
or any child lacks a known closed status. The server checks every listed
edge and status, excludes extra direct children and refuses any ephemeral
child in the same update as the revision and comment. A mismatch writes
nothing. Reassess eligibility from a fresh complete read before trying again.
Local and other unsupported backends refuse this option. Omitting it retains
the ordinary revision check.

A stale revision exits 4 and writes nothing. Its JSON error adds `details` with
schema `seed-update-conflict/v1`, `item_id`, `expected_revision`,
`current_revision`, and `field_differences`. Each difference compares a supplied
scalar field against the observed current item; it is **not** a historical diff
since the expected revision. Preview objects include `text` (at most 256 Unicode
characters), full `characters`, and `truncated`. Do not reconstruct a complete
preimage from a preview. Diagnostics read only the target item; a commit-time
race may trigger one exact reread, never another write. If that reread is
unavailable, the original atomic conflict remains the result.

After a lost remote response, Seeds confirms both the exact post-state and this
operation's write-provenance marker, including for field updates. Another
writer's matching values do not confirm this operation. Unproved readback stays
UNKNOWN (exit 8), with no automatic resend. Its optional `error.details`
(`seed-write-outcome/v1`) names the `operation_id`, configured
`provenance_graph`, affected `item_ids`, and UNKNOWN outcome for exact readback.
Do not treat that identifier as a resend instruction. The marker is declared provenance;
it does not replace signing or authenticate a writer.

### Concurrency

Two `sd` processes writing the same store are serialised by an exclusive lock
on `<store>.lock`, held from the snapshot read to the commit. The second writer
reads the first's result, so nothing is lost: eight concurrent
`update --add-label` processes leave eight labels and revision 9, and six
simultaneous `--claim`s leave exactly one winner and five conflicts
(`tests/cli.rs`).

The lock is load-bearing, and the tests show it: with the lock removed, both
of those tests fail. The backend's revision check is atomic only within one
store handle, because quipu's library API has no way to hold SQLite's write
lock across a read and a `transact`. A program that writes the same file
without taking the lock can therefore still race `sd`. Closing that gap needs
an expected-value precondition on quipu's own write path, which is the same
primitive the shared-server backend needs (below).

Reads take no lock. quipu keeps the store in SQLite WAL mode, so a reader sees
the last committed transaction while a write is in flight.

A create reads which ids are free and claims one in the write itself: the
write is guarded on that id still being unused, so it can never replace or
merge with another seed. When two creates pick the same id, one lands and the
other writes nothing, takes the next free id and says so on stderr:

```text
sd: another create took sd-a3f.2 at the same moment; this one is stored as sd-a3f.3
```

This holds for children, top-level seeds, `q`, `create --file` (the whole batch
is planned again, so it still lands together) and `haul create`. An id is
printed as created only when that seed is the one stored. A create that loses
64 ids in a row stops with a conflict (exit 4) and nothing written.

On a server, a create takes another id only when its write surely did not
land. An answer that reports changes says it landed. Any other answer (no
change count, or a count of 0, which a replayed request also gets) is decided
by the create's own write marker, stored in the same transaction as the seed:

| the marker | what the create does |
|---|---|
| is there | it landed: reports that id, exit 0, even if someone has edited the seed since |
| is not there | the id is another create's: takes the next one |
| cannot be read, is incomplete, or is missing from a read copy that may be behind | UNKNOWN, exit 8: prints no id as created and does not try again |

When the server's answer is lost altogether, a marker that is there still
confirms the create. One that is not there is UNKNOWN, because the write may
still land.

Remote comment writes distinguish a failed insertion from an exact replay.
A zero-change response succeeds only when the intended comment and its
existing write-provenance marker both match. An occupied index without that
marker is a conflict; `comments add` rereads and renumbers within its bounded
retry limit. Each connection names its own markers, so two processes that add
the same text in the same second store two comments. If the response is lost, a matching comment from another writer
cannot confirm our write: the result stays UNKNOWN (exit 8) and is not retried.
The marker records declared provenance; it does not authenticate the writer.

## Why the default is an embedded quipu

The original brief sketched reads through quipu's SPARQL `/query` and writes
through `/knot` on a quipu server. seeds instead embeds quipu as a library
(`quipu-ai`) with a local store file by default, as the other stack tools do,
and reaches a server only when configured to
([Storage modes](storage-modes.md)):

1. **A lost-update-free write needs a precondition.** `/knot` has none.
   `/update`'s `WHERE` clause is one, and mode 2 uses it, but it returns no
   affected count (seeds reads back to confirm), records no actor, and copies
   the whole store into memory on every call. Embedded, seeds checks the
   revision and commits in one process, under a lock it controls, for the
   cost of the seeds that changed.
2. **Out of the box means local.** `sd create` in an empty directory works with
   no server, no credentials and no configuration.
3. **The same core runs on wasm32.** quipu's library builds for
   `wasm32-unknown-unknown` with an in-memory store; see [WebAssembly](wasm.md).
4. **Testable.** Every verb, the concurrency guarantees and the JSON shapes
   are tested against a real quipu store with nothing to stand up; the
   remote mode is tested against a real `quipu-server`.

The store file is an ordinary quipu store, and a project's ledger travels as a
pendant, quipu's own share format.

### Remote admission profile

`shapes/quipu-gate.shapes.ttl` is a separate, minimal server admission
profile for `schema:Action`, `schema:Comment`, `seeds:Write` and
`seeds:AttributionClaim`. It checks fields the item and
write-record producers always emit. It does not replace the complete
client-side profile, migrate data, or change stored class and predicate names. A server enabling vocabulary enforcement must probe every supported
write operation against its complete loaded shape set before deployment.
Write timestamps remain strings because that is the provenance producer's
contract; item creation times remain typed `xsd:dateTime`.

The Action target stays broad so missing work-item fields still refuse.
An Action explicitly marked `quechua:ScheduledJob` may instead use the
scheduled-job profile's constraints; install that profile alongside the gate.
The job branch forbids Seeds status, priority, issue type and deferral fields,
so mixed job/work-item records must still pass every board constraint.
The marker is a declaration discriminator, never execution authority.

### Embedded ephemeral reference types

When an embedded transaction writes the configured ephemeral graph, its referenced
`rdf:type` context is exactly that graph plus the configured project graph. This
allows ephemeral items to depend on shared items without joining property values
or discovering unrelated projects. ROOT is not selected for those referenced
types. The existing batch keeps its provenance, project and ephemeral writes
atomic, and shared-to-ephemeral edges remain refused.

### Observed deferral writes

New explicit deferral commits carry `seeds:observedDeferralWriteCount` and
`seeds:observedDeferralWriteCountSince` as extra RDF facts. The first is a positive
integer; the second is the dateTime of the first commit observed by this writer
protocol. They form an optional pair. Historical items without the pair have
**unknown** counts, not zero. No notes or historical events are backfilled.

This is a lower bound, not a total churn count: older clients can preserve the
facts without incrementing them. A low count therefore does not prove low churn.
Explicit create/defer/update routes increment on a committed deferral; an exact
no-op update does not. Ordinary edits and undefer preserve the pair. Invalid or
partial metadata and integer overflow refuse the whole write. The CLI JSON key
contract is unchanged. These facts alone never change priority, dispatch, or
lifecycle state.

## Pinned remote snapshots

A whole-board read from a shared server is many `/query` requests: a triple
count, the subjects of each class seeds writes, then their facts in batches.
Seeds reads the store's watermark once (`GET /watermark`) and issues every one
of those requests as of that transaction, for both the project graph and its
ephemeral graph. Writes that commit during the read are not in it, so steady
writes cannot make the read disagree with itself, and nothing is read twice.
A short answer at a pinned transaction is a truncation and is refused, not
retried. A server without `/watermark`, or an empty store, gets the earlier
read of current state, repeated up to three times while the count moves, and
sd says once that it is reading unpinned. A server that refuses `/watermark`
(HTTP 401 or 403) or fails it is an error, not a reason to read unpinned.

## Certified remote status counts

A server with declared `board` and `board_items` projections can supply a
same-snapshot compatibility certificate. Seeds requires complete class membership,
a single plain status and identifier per item, unique identifiers, and matching
transaction watermarks. Routine `sd info` can then read the issue count without
transferring every work-item subject, and reports the certified transaction.
Closed, tombstoned, iceboxed and operations items still count toward `info`.

Status counts and the status totals in `sd stats` also use this evidence when
there are no ephemeral facts, hidden work kinds or iceboxed items. Exclusion
probes run between the certificate's watermarks; a concurrent write discards the
optimization. Missing certificates and incompatible data retain the normalized
read paths. Stats goes directly to its existing status aggregate when it cannot
use the certificate, without adding a board-sized compatibility discovery.

When the server advertises the `summary` action on `/projections`, Seeds can
read `board_items` alone. Its key must be the status predicate and its
`identifier` column must contain the actual identifier. Optional scalar columns
`type`, `priority` and `assignee` map to the issue type, priority and agent
predicates. Requested breakdowns share the status snapshot when the columns
match and the graph has no tombstones. If `board` carries more requested
columns, Seeds reads its summary and validates the identifier certificate
on `board_items` at the same transaction and row count. A truncated or inconsistent answer
cannot supply partial counts.

A summary that is stale, truncated, multi-valued, ambiguous (a non-plain
group key) or that fails its certificate is declined, and the command reads
SPARQL instead. A summary that contradicts itself is a broken server
contract: a repeated group, a zero-count group, a dimension whose groups do
not sum to the total, or an open count that disagrees with the status
groups. That is reported as an error rather than hidden behind the
fallback.

The open count gives the ready count only in the absence of dependency and
deferral facts. Otherwise Seeds still checks blocker status and time. Labels,
lead time and activity retain their own queries. The snapshot guarantee covers
the projected counts, not every field of the command. The server reads the
selected graph's projection rows and the response size depends on group count.
Certificates are checked per call; Seeds maintains no client-side summary cache.

A projected ready count on a board that has dependencies needs a column the
server keeps current: one that says, for each item, whether an open blocker
or a future deferral holds it. A presence column is not enough, because a
closed blocker keeps its edge. Until a server provides such a column, the
projected ready count is unknown on such a board and Seeds runs the exact
ready query.

`sd stats --by-type --by-priority --by-assignee --no-activity` over a served
summary costs three `/projections` reads (list, summary, watermark fence) and
nine `/query` reads. That number does not grow with the number of items. The
server's own work grows linearly with the projected rows of the selected
graph. The contract test compares `sd stats` and `sd info` against a server
without projections as items are added, blocked, unblocked, closed and
deleted. It also checks the request count and the refusals:

```bash
SEEDS_TEST_PROJECTIONS_SERVER=$(command -v quipu-server) \
  cargo test --lib --features projection-contract-tests summary_contract
```

## Bound haul facts

The remote tests create and read back hauls on Quipu 0.11.0 and 0.14.0.
Admission depends on the loaded shapes. The existing remote gate
(`shapes/quipu-gate.shapes.ttl`) accepts any string issue type and allows
additional predicates, so it needs no update for hauls. The full profile
in `shapes/seeds.shapes.ttl` checks the haul fields. Deployments that
pin that profile should refresh the pin and load the updated file to
enforce those checks.

A [haul](verbs/haul.md) has `seeds:issueType` set to `haul` and one repository
label. Its single-valued plan facts use the `seeds:` namespace. The strings
`haulState` and `haulHarness` name the state and harness. The integers
`haulWindowK`, `haulStartK`, `haulDefaultK`, `haulCeiling`, `haulFractionPct`
and `haulReservePct` preserve the plan used at creation.

Each member pairs its `seeds:inHaul` IRI with a `seeds:haulSlot` string
containing the JSON tuple `[haul ID, one-based position, estimate in thousands,
defaulted]`. The ID distinguishes historical memberships. The haul and
members commit in one revision-checked batch.

Start records `seeds:haulJob` and `seeds:haulStartedAt` (dateTime).
Finish uses the ordinary close timestamp and stores optional
`seeds:haulReason` and `seeds:haulActuals` (validated JSON string).
A forced handoff also records `seeds:haulForce` and `seeds:haulForcedBy`.
Historical membership stays on the members.
