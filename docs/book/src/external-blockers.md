# External prerequisites

A seed can wait for a node in another registered Quipu graph. This is separate
from an ordinary seed-to-seed dependency; the foreign node is never retyped as
a local seed.

```sh
sd dep add example-1 --blocker urn:example:release --done-when published
sd dep add example-2 --blocker 'Approval decision' --blocker-graph urn:example:decisions --done-when decided
sd dep add example-3 --blocker urn:example:service --blocker-graph urn:example:operations --ask 'ASK { <urn:example:service> <urn:example:healthy> true }'
```

On a [split project](config.md), pass `--blocker-graph` for both names and
IRIs. The board owner alone cannot tell Seeds which other graphs to search.
Use a custom `--ask` without its own dataset so Seeds can supply the graph.

On a single store, automatic discovery checks ROOT and up to 16 named graphs. If there are more,
if the target is absent, or if a node occurs in
several graphs, declare `--blocker-graph`. The stored graph is pinned; later
reconciliation does not silently switch datasets. Without `--done-when` or
`--ask`, supported exact types select closed (Action/WorkItem), merged (PR),
published (Release), exists (Directive), or decided (Decision). An unknown or
ambiguous type requires an explicit condition. Closed without merged is not a
completed PR. IRI strings are validated before generating queries.

```sh
sd blockers reconcile --json
sd show example-1 --json
sd graph example-1 --dependencies --json
sd blockers events --json
```

Reconciliation holds an open seed while any condition is false or unreadable.
Only a feature-owned blocked status is automatically restored to open; manual
status edits, date holds and other prerequisites retain authority. Ready and
claim also reread external conditions, so a stale done observation cannot
authorize work. Show and graph distinguish recorded state from current state.

There is no notification sender in Seeds. A shared consumer reads persistent
pending unlock intents, retains its delivery receipt, and acknowledges it:

```sh
sd blockers ack example-1 seeds:unlock:example-1:1 --receipt retained-receipt-1 --json
sd blockers receipt example-1 seeds:unlock:example-1:1 --json
```

Generation identifies the actual readiness episode and survives ordinary edits.
An unknown delivery must remain pending. If ACK is uncertain, read the retained
receipt before a byte-identical retry; queue absence alone is not evidence.
No schedule is armed by declaring an edge: configure the shared consumer and
reconciler through your installation's normal schedule lane.

Remove an external prerequisite by exact IRI, then reconcile:

```sh
sd dep remove example-1 --blocker urn:example:release
sd blockers reconcile --json
```

Legacy migration first reports its count and exact revision-bound plan:

```sh
sd blockers migrate --dry-run --json
sd blockers migrate --execute --json
```

Only active `resume_when: closed:<id>` lines on deferred seeds qualify. Prose
mentions are not conditions. Multiple conditions, independent date holds,
unreadable targets and duplicate declarations refuse execution of the entire
batch. Execution is one validated revision-checked transaction, not a sequence
of per-item writes. It preserves other notes and records normal write provenance.
Review the plan before executing through your governed migration lane.

## Gates: typed blocks that lapse

A `blocked:*` label is a one-time claim: nothing rechecks it and nothing
expires it, so a seed stays hidden from ready work after its blocker clears.
seeds refuses to write one (`blocked:human` stays, as the ASK visibility
class). A block must carry a condition seeds can check:

- a dependency edge to another seed (`sd dep add`);
- an external prerequisite that `sd blockers reconcile` observes (above); or
- a **gate**: who must act, what is awaited and a `recheck_at` instant.

```bash
sd blockers gate <id> --who <who> --reason <what> [--recheck-at 2026-12-03]
sd blockers ungate <id>
```

`recheck_at` defaults to seven days from now (`P7D`) and must be in the future.
A gate with no one named or nothing awaited is a usage error.

**Lapse is computed, never remembered.** Once every gate on a seed is past its
`recheck_at`, the seed is lapsed: it is listed by `sd ready` again without any
write, while its status stays `blocked` so `sd blocked --lapsed` lists it until
someone re-gates, ungates or works it. There is no polling loop: the next
`sd blockers reconcile` records one durable event for the lapse on the existing
`sd blockers events` stream (acknowledged with `sd blockers ack`), exactly once
per gate episode. Re-gating replaces lapsed gates and starts a new episode.

`sd stats` reports `blocked_lapsed_issues` and `blocked_unchecked_issues`
(status `blocked` with no open dependency, external prerequisite or gate);
both are `null` where the backend does not compute them.

### Migrating existing labels

```bash
sd blockers migrate --labels            # print the plan (the default)
sd blockers migrate --labels --execute  # commit it in one transaction
```

Every non-closed seed carrying a `blocked:*` label gets a row. A seed with an
open dependency keeps that edge as its condition. Any other gets a gate whose
`who` is the label's suffix and whose `recheck_at` is the latest ISO date its
notes name, or the migration instant when they name none, so a seed whose
stated resume date has passed is lapsed at once and back in ready. The labels
are removed (`blocked:human` is kept). The summary counts dependency rows, gates
dated from notes, gates dated at migration, and lapsed rows; a row seeds cannot
read is refused and nothing is written.

`sd blocked` reads only seeds that are not closed, and what they depend on,
when the backend takes scoped reads, so it answers on a large shared board
instead of reading every closed seed first.


`sd show` presents decision gates separately from prerequisite dependencies and
external condition blockers. Its JSON `gates` object always contains `status`
(`exact` or `unknown`) and a `gates` array. Each gate includes `who`, `reason`,
`recheck_at`, `actor`, `created_at`, and a computed `state` (`active` or
`lapsed`). Text shows the same details. Lapsed gates remain visible until
removed or replaced; they no longer hold readiness. Historical reads retain
the selected revision's gates, judged against the caller's current time.
