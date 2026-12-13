# Per-agent mini mode

Each agent can edit its own disposable mini file, then submit proposals to the
home process with `quipu mini merge`. Local claims, assignments and comments
stay local until admission; the home process decides what becomes authoritative.
See [Explicit mini proposals](mini-mode.md) for supported Seeds commands.
Add `--mini-home HOME.db` for live mode. Claims and other actionable writes go
to home first as a compare-and-set, then mirror into the mini. `sd close`
merges pending narrative before closing at home. See
[Live mode](mini-mode.md#live-mode-opt-in).

## Select and check a registered mini

Save the JSON emitted by `quipu mini register` as a descriptor. Supply both paths:

```sh
sd --mini minis/agent-a.db --mini-descriptor agent-a.json --graph urn:example:project ready
```

The descriptor has no file locator. `--mini-descriptor` without `--mini` is a
usage error (exit 2). Seeds checks `quipu-mini-descriptor/v1`, home and mini
store IDs and epochs, fork name, writable and reference membership, and all
base pins, including the shape hash and digest, against the opened mini.
Missing, malformed or mismatched descriptors refuse (exit 5), with no fallback.

`owner` is an opaque label copied from the registration command. The mini does
not record an owner alias, so Seeds cannot verify it. JSON results display
`descriptor_owner` and `descriptor_owner_verified: false`; that label never
grants home authority. A matching descriptor also does not authenticate a mini.
Home admission verifies the registered lineage and proposal evidence separately.

## Standalone (UNBOUND) proposal minis

A catalog-free Quipu owner entry registers a standalone mini whose descriptor
says `base: "UNBOUND"` and `state: "unbound"`, with `home: null` and no
references. Seeds selects this mode from the descriptor alone, so
`--mini-descriptor` is required. It opens the file through Quipu's standalone
proposal store and never through the home-bound reader. The descriptor's fork
name, owner, mini store ID and epoch, state and writable list must match the
identity recorded in the file. Any mismatch refuses (exit 5) and nothing is
written.

```sh
sd --mini minis/seat.db --mini-descriptor seat.json --graph urn:example:project create "proposal"
```

Register the project graph and its provenance graph as writable members.
For `urn:example:project`, the companion is `urn:example:project#seeds-provenance`.
If the project IRI already contains `#`, append `-seeds-provenance` instead.
If Quipu accepts only one writable graph, use a version that supports the pair
and register a new mini. A project-only mini refuses writes (exit 5).
`create`, `update`, `close` and `comments` then write both graphs in one local
transaction. A graph outside the writable members refuses before any write. JSON
results report `base_cut: "UNBOUND"`.

There is no home, so nothing in a standalone mini can merge. `sync` refuses,
`--mini-home` (live mode) refuses, and `quipu mini merge` refuses with
`catalog-unbound`. Proposals stay in the mini for an explicit lead decision.
Without its descriptor, a standalone file is read as a bound mini and refuses.

## Merge, reconcile and retire

Register both minis from the same adopted home, with a catalog pinned after
adoption and member graphs committed before registration. Include the project,
its `#seeds-ephemeral` and provenance graphs as writable members when those writes
are needed. Read-only reference members remain read-only.

```sh
quipu mini merge --owner local --name agent-a --timestamp 2026-01-01T00:00:00Z
```

Disjoint proposals can merge. Competing single-valued edits hold atomically;
there is no automatic winner. A refused merge may update SQLite header change
counters even without a data effect. Acceptance checks unchanged transaction
count and a canonical digest of all logical SQL records, rather than file bytes.
Resolve a held merge with `quipu mini plan --owner local --name agent-a
--timestamp 2026-01-01T00:00:00Z`. Preview leaves home and mini unchanged.
Save a version 1 decision file containing the returned `plan_digest`, a `reviewer`,
and `decisions`: each entry names the conflict's `graph`, `subject`, `predicate`
and explicit `choice` (for example, `theirs` for the incoming proposal). Submit it
with `quipu mini merge --decisions decisions.json` using the same owner, name and
timestamp. Preserve receive/decide receipts. Stored writer declarations remain
carried evidence; the authenticated home process supplies admission authority.

After a lost reply, recover the receipt using the frozen incoming coordinate
with `quipu mini receipt --incoming STORE@EPOCH#TX`. A repeated applied merge
returns the original receipt without another home transaction. Later edits
merge against the witnessed merged head. A held remainder must be settled
before a new incoming head can be admitted.

Retire a fully merged mini with `quipu mini retire --reason final-merge`.
Retirement fences further local writes. Retained home receipts remain available
after deleting the disposable mini file. Nonmember writes, wrong identity and stale owner configuration refuse admission.
Seeds local writes refuse changed shape pins. Quipu 0.19.15 also refuses edited
stored carriage declarations and newly carried shapes without home effects.

## Disposable acceptance

On Linux x86-64, `just mini-test` downloads the pinned Quipu 0.19.18 release, verifies the archive
SHA-256 before execution, verifies the executable again in the tests, and runs
all 15 cases in `tests/e2e_mini_two_agents.rs`, including both integrity
regressions, plan-based conflict resolution, and live mode: a losing second
claim, close after the merge receipt, a crash before the merge, and a refused
merge that keeps the item in progress. Fixtures contain only synthetic X/Y/Z items.
The CI job runs this command separately from ordinary `cargo test`; external
binary tests are explicitly ignored by the ordinary test run. No production
board, remote enrollment or rollout is involved.
