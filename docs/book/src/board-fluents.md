# Board counters and readiness: integration contract

This is a local design and qualification kernel, not an activated producer or
consumer. `examples/board_counter_plan.rs` exercises signed counter planning
without store access. It is not wired into `sd stats` or `sd ready`.

## Counts

Resolve each logical item across main and ephemeral graphs at one admitted
source cut. Compare the effective before and after item exactly once per ID.
Physical assertions, shadow creation and source replay are not extra items.
Coalesce all signed differences once per bucket per transaction. Require an
explicit declaration for each nonzero bucket; preserve unknown status names.

Buckets are live board total, status, priority, status × priority, tombstones,
and operations. Match the current model: tombstones precede kind filtering;
operations have a separate count; asks and icebox work do not enter board
counts. Priority retains the decoded u8 domain, including external values.
Archive totals remain a separate scope, not deleted live items counted twice.
The kernel accepts normalized inputs; it does not prove wire decoding parity.

The admitted item change and all observations must commit or roll back in the
same writer reservation and transaction, including ephemeral graph changes.
Bind the before cut, source identity, epoch, operation receipt and declaration
profile. Check final aggregate overflow after coalescing. A replay must reconcile
the original operation receipt without applying item changes a second time.
Concurrent transitions from the same old revision cannot both be admitted.
A second HTTP append after an ordinary item update does not meet this contract.

The initial bootstrap is a frozen-cut recount with a new explicit epoch and
coverage receipt. Never treat absent counters as zero. Current totals must be
bounded reads of a source-bound materialization, rather than replaying all
observations. Invalidating and rebuilding that materialization is transactional.
Union deduplicates admitted events; it does not resolve competing item slots.

## Readiness

Use the existing Seeds ready model at the same cut, including blocker statuses,
known absence, effective shadowing, deferred deadlines, external prerequisites,
lapsed gates, icebox exclusion and filters. Preserve priority/rank ordering and
page semantics. Incomplete dependency coverage is UNKNOWN, not ready.
Maintain reverse dependency invalidation and the next time deadline; advancing
time can change readiness without a write. Reopening a blocker must remove its
dependents from ready. A grow-only set cannot represent this result.

Current native observables combine existing fluent observations through
latest/max/sum/set only. Those reducers do not themselves evaluate item-slot
predicates, arbitrary blocker joins or deadline transitions. Do not encode
Seeds-specific predicates in Quipu or broaden a reducer silently. A generic,
bounded source/view contract must be designed and qualified separately before
this consumer is enabled. Do not allocate one native registry entry per item
against a finite 128-base/128-observable registry.

## Consumer and qualification

Admit capabilities explicitly before selecting the projected path. Declared
unsupported scopes must remain visibly separate; transport, authentication,
timeout and stale coverage errors never trigger hidden fallback or scans.
Status/priority totals alone do not implement the full stats JSON: lead time,
activity, epic closure, blocked-condition classifications, labels, assignees,
operations and archive totals need their declared sources and one-cut contract.
Keep JSON keys and existing output semantics intact.

Before integration, qualify the generic atomic writer and current-value reader;
then compare counters and ready against an independent frozen-board recount.
Cover create, close/reopen, type/priority/status/lane changes, tombstone/archive,
main/ephemeral shadowing, dependency changes, deadline passage, conflict, replay,
rollback, partial coverage, epoch replacement and missing declarations. Compare
request frequency, reader/writer occupancy, wall time, memory and result bytes
on the same workload. Pure planner tests establish only their stated arithmetic
and refusal properties. Source, hosted CI, merge, install and served acceptance
remain separate gates. Consumer rollback retains facts and observations.
