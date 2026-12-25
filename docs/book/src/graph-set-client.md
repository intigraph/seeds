# Opt-in graph-set client

The native Unix client has a source pilot for an explicitly routed owner.
It is disabled unless `SEEDS_GRAPH_SET_PROFILE` names a private, user-owned
JSON file. Without that selection the existing requests and output stay the
same. Selecting a profile requires a remote primary, one named bearer and
already provisioned writable project, ephemeral and provenance graphs, plus
the explicitly admitted identity-read family on the same owner. Signing is
refused rather than downgraded.

The profile has these fields:

```json
{
  "base": "https://graph.example.test",
  "project": "urn:example:project",
  "store_id": "expected-owner-store-id",
  "log_epoch": "expected-owner-log-epoch",
  "principal": "declared-expected-principal",
  "credential_id": "declared-expected-credential-id",
  "denied_control_graph": "urn:example:ungranted-control",
  "state_dir": "/private/user/state/seeds/attempts",
  "read_graphs": [
    "urn:example:project",
    "urn:example:project#seeds-ephemeral",
    "urn:example:project#seeds-archive",
    "urn:example:project#operations-log",
    "urn:example:project#operations-log-seeds-ephemeral",
    "urn:example:project#operations-log-seeds-archive",
    "urn:example:project#seeds-provenance"
  ]
}
```

`base` and `project` must equal the selected remote configuration. Principal
and credential ID are operator declarations, not authentication or the actor
field. The bearer authenticates each request; its digest binds recovery to the
same credential without storing the bearer. `state_dir` defaults to
`$XDG_STATE_HOME/seeds/attempts`, or `$HOME/.local/state/seeds/attempts`.
It must be absolute and private. The profile and attempts must have no group
or other permissions and must be regular, singly linked files owned by the
current user. Symlinks are refused. Concurrent invocations share a nonblocking
journal lock; the second invocation refuses before sending a write.

Each invocation first requires `/version.routed_update_completion` to advertise
an enabled `/update` v2 completion contract and the expected status and seal
routes. It then verifies a granted composed `ASK` and an ungranted-graph control
that must return HTTP 403 with only `composed read denied`. Missing support,
wrong lineage, incomplete answers and denied reads refuse without a legacy
fallback. Reads use `/graph-sets/query` with the complete seven-graph read set and
validate the returned composition cut. For [historical reads](pinning.md#routed-projects),
`--at owner-head` takes a watermark from a complete single-owner cut.
Every data query then uses an explicit owner dataset and the same coordinate
on `/query`. Both capture and replay check the qualified transaction log.
They refuse missing owners, wrong lineage, incomplete answers and pins
with no project or ephemeral facts, including empty and pre-move snapshots.
Pinned reads leave pending write recovery to an ordinary invocation.

Central clients without a profile use their configured read bearer.
Capturing a watermark requires that reader in the graph-set registry with
access to the seven graphs. Replaying a known coordinate through central
reads requires the qualified log and historical query permissions alone.
The selected profile, when present, still requires its normal controls and
must agree with the pin.

### Owner pin refusals

For `--at owner-head` and coordinate replay, match the exact JSON
`error.message` as `graph-set mode: <reason>; no legacy fallback`.
Stderr adds the prefix `sd: `. These refusals exit 5 with empty stdout in
text mode. With `--json`, stdout contains `error.code` set to `REFUSED`
and the specific code below.

| `error.details.code` | Exact reason |
| --- | --- |
| `owner_store_mismatch` | `store_id differs from selected profile` |
| `owner_epoch_mismatch` | `log_epoch differs from selected profile` |
| `owner_epoch_stale` | `stale owner epoch in qualified log` |
| `owner_absent` | `store absent from qualified log: wrong owner or owner not attached` |
| `owner_log_missing` | `server does not serve owner-qualified history` |
| `owner_log_incomplete` | `incomplete qualified log` |
| `owner_log_malformed` | `qualified log JSON` |
| `owner_log_refused` | `authenticated request refused` |

Profile checks compare the store first, even when both fields differ.
Central reads skip these two checks. A complete log can establish a stale
epoch for a known store. If the store is absent, the client cannot distinguish
a wrong owner from an unattached owner. The last four outcomes leave the
owner unknown. The client stops without retrying or reading unpinned data.

### Owner history

`sd history` reads the owner's own history when the server admits it. The
server must answer `GET /transactions?qualified=true` with a `next_cursor`
vector that names the profile's `store_id` and `log_epoch`; a server without
central composed reads answers the legacy shape and is not admitted. Each
version is read with a single-owner historical query, `tx:
{store_id, log_epoch, local_tx}`, over an explicit `FROM`/`FROM NAMED`
dataset of the profile graphs the read names. Version `tx` values are that
owner's `local_tx`, and JSON adds `owner: {store_id, log_epoch}`.

Anything short of admission (an unreachable server, a legacy-only server, a
stale epoch or an absent owner) keeps the explicit refusal: exit 2,
"history is not available on routed projects yet", with
`error.details.code = "history_unsupported_routed"`, the legacy read command,
and `error.details.capability` naming why. A pinned read that quipu refuses
after admission (a stale epoch, a cross-owner pin) exits 2 with
`error.details.code = "history_owner_refused"`. A seed migrated to the
owner at cutover has its earliest owner version above revision 1; its earlier
versions are only in the legacy store, so it exits 2 with
`error.details.code = "history_precutover_routed"`,
`earliest_routed_revision` and the legacy read command. None of these prints
partial history, and none falls back to legacy history. `--retained-facts` still
refuses before any request.
Legacy projects retain transaction history.

The current-state command set is create, update, close, comments add/list, show,
list, ready, blocked, search, count and history. Other commands refuse. Bulk create,
stdin payloads and file-indirected agent context are outside this pilot.
Description and comment files are bounded to 1 MiB and included by content in
the intent digest; a changed file refuses before send. The global semantic
resolver is not queried in this mode; creation uses the existing active-item
intake corpus on the admitted owner view. `sd create` says so: it warns
`duplicate check UNKNOWN (resolver not queried: ...)`, records that state and
creates, and `--strict` refuses. See
[Resolver not queried](duplicate-intake.md#resolver-not-queried). The advisory
directive lookup is not sent either; a create that would have used it prints
`directive hints UNKNOWN` (`--silent` hides that line, as always).
Projection routes are not attempted; owner reads use explicit SPARQL.

Before sending, the client publishes one 0600 attempt envelope using a fresh
staging file, file fsync, atomic publication and directory fsync. It retains the
exact update text and form, generated write ID, body and intent digests, item
IDs, expected state and provenance, owner lineage and credential binding.
This local custody record is not a ledger or an authorization grant.

A send occurs once. Recovery calls authenticated `/update/status`, never
replays the old update, and seals an admitted uncommitted attempt through
`/update/seal`. Unknown, stopped, malformed or unavailable custody remains on
disk. Elapsed time does not authorize another write. Only a verified finished
or sealed attempt can be removed.

A complete receipt must bind the expected store/epoch and witness transaction.
Each new request declares the three writable members in `write_membership`;
the exact form is retained before sending, and status/seal repeat that declaration.
The server binds the declaration to the write ID and enforces it within existing
bearer authority. `owner.write_authorized` must equal those three members, while
`graphs[]` reports actual committed mutations and must be a subset.
`owner.write_mutated` must echo those deltas exactly. An empty
mutation list is valid custody evidence; a guarded no-op still reports its
ordinary conflict rather than claiming a new intent applied.

`owner.dependency_cut` is labelled `dependency_cut_phase: post_commit`. Its
canonical token is required and compared to the admitted read family for
observability. A parseable member, lineage or behind-witness mismatch appears
as `completion.dependency_observation.matches_expected: false`; it does not
authorize writes or fail the write guard. Missing or unparseable receipt fields
remain indeterminate. This observation is never a precondition snapshot proof.
Older receipts with only `owner.cut` are indeterminate under this client. A commit witness alone returns exit 8 with state
`committed_witness_only`, its write ID, owner and local transaction. It can
be promoted only when one authenticated composed answer proves all intended
state and the exact operation provenance at or beyond the witness. Such a
`committed_proven` result retains custody until the server finishes the
receipt or a later authorized recovery resolves it.

Before dispatch, the client resolves pending attempts. The intent digest
includes the parsed command, normalized declared arguments, actor and project;
it excludes clocks, generated IDs and display-only create `--silent`.
A matching intent returns exit 0 with a typed recovered record and original
item IDs instead of dispatching again. A sealed record says `applied:false`;
resolution does not claim that the old intent ran. A different intent reports
`recovered_prior` and dispatches normally with a new ID. Unresolved custody
blocks the same intent or item; a different item may proceed with a warning.

Opt-in mutation JSON wraps ordinary output in `data` and includes a typed
`completion` record. Legacy `tx` slots are null: the owner's `local_tx` is
available only under the owner receipt and must never be treated as a main
store transaction. Recovery of a prior different intent adds
`recovered_prior`; human output carries the typed receipt on stderr. Disabled
mode retains its existing JSON contract.

Source qualification does not activate routing or authorize a cutover. Live
credential, owner provisioning, composed cross-owner joins, CI, review and
installed acceptance remain separate gates. Turn off profile selection to
restore the legacy client path; retain unresolved envelopes for later recovery.

The read set must equal the project's six work/log identity graphs plus its
provenance graph, without duplicates or the denied control graph. It is required
explicitly; an older three-graph profile refuses before update. The archive and
operations-log reads preserve ID ownership and archived workflow-key idempotence.
All members must be physically catalogued and granted on the same owner. This
read admission never permits writes to archive or operations-log members: update
templates remain restricted to project, project ephemeral and project provenance.
Write receipts and intended-state/provenance proof branches retain that write set.
The composed-read capacity cap is unchanged; a small fixture does not qualify
production/archive size.
