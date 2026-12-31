# sd ready

Seeds labelled `deploy-operation` never appear in ready results, even with
`--include-deferred`.

List work you can start now. This normally means an open seed with no
unfinished blocking dependency or future defer date. Seeds can also return
when a gate or deferral lapses. Sorted by priority,
then explicit rank. For tied ranks (or unranked work), operator-directive
links sort first, followed by due date and age. Unranked items follow ranked
ones within each priority. `--sort priority` retains age ordering.

```bash
sd ready --sort priority,rank --json
sd ready --assignee            # mine (the current actor)
sd ready --unassigned -l parser
```

**`ready` is not truncated.** Without `--limit` it prints every ready seed.
With `--limit N` it prints N and warns on stderr:
`ready: TRUNCATED to N of M ready seeds by --limit`. A silently short ready
list reads as "nothing else is ready", which is the wrong answer. The warning
is on stderr only: see [Check that the list is complete](#check-that-the-list-is-complete)
before a script relies on it.

| flag | meaning |
|---|---|
| `--limit N` | cut the list at N, and say so; `0` means no limit, the same as leaving it out |
| `--assignee [NAME]` | only this assignee; bare `--assignee` means the current actor |
| `--unassigned` | only unassigned |
| `-l, --label` | only with this label (repeatable) |
| `-t, --type`, `-p, --priority` | only this type / priority |
| `--parent ID` | only children of this seed |

**The definition is a query.** The core runs the SPARQL in
`seeds::vocab::ready_query` against the project graph, then applies the
filters and the defer date. The same definition is also computed directly
over the model, and `tests/core.rs` checks the two agree after every step of a
scripted sequence of dependency changes, closes and reopens.

Only `blocks` dependencies gate readiness; `related`, `parent-child` and
`discovered-from` do not.

**`--json`**: a bare array of seed objects, as br prints it. The rows carry no
`dependent_count`, so `ready` does not read it; `list --json` has it.

Remote enumeration refuses a ready set that reaches the server's bounded row
ceiling rather than treating it as a complete result. Narrow the filters if
that ceiling is reached; a refusal is an unreadable set, not an empty one.

Without `-t/--type`, human output ends with `N asks/ops hidden (-t ask to show)`
when asks or ops match the other filters. The count is before pagination.
The footer is absent at zero and from JSON output.

## Check that the list is complete

A script has two questions to answer before it uses the list. Did the read
succeed? Was anything cut off? An empty array answers neither by itself.

With three ready seeds in a local ledger:

| command | stdout | stderr | exit |
|---|---|---|---|
| `sd ready --json` | array of 3 | nothing | 0 |
| `sd ready --limit 0 --json` | array of 3 | nothing | 0 |
| `sd ready --limit 2 --json` | array of 2 | `sd: ready: TRUNCATED to 2 of 3 ready seeds by --limit` | 0 |
| `sd ready --limit 2 --result-json` | envelope, `data` is an array of 2 | **nothing** | 0 |
| `sd ready --limit 0 --result-json` | envelope, `data` is an array of 3 | nothing | 0 |

- **`ready` has no default limit.** `list`, `blocked` and `search` stop at 50
  unless told otherwise; `ready` does not. `--limit 0` asks for the same full
  list explicitly, which makes a script's intent plain.
- **A cut list is still a success.** The exit code is 0 and the array carries
  no total or marker.
- **The [result envelope](../reference.md#structured-operation-results) does
  not report a cut.** On success it leaves stderr empty, so the `TRUNCATED`
  warning is lost, and `ok` says only that the read succeeded. Never combine
  `--result-json` with a non-zero `--limit` when completeness matters.

A failed read looks different from an empty one in every mode:

| | nothing is ready | the read failed |
|---|---|---|
| exit code | 0 | not 0 |
| `--json` stdout | `[]` | an object with `error`; empty for a usage error |
| `--result-json` stdout | `"ok": true`, `"data": []` | `"ok": false`, `"data": null`, `error` set |

So check the exit code first, then the shape, and only then count rows:

```bash
if out=$(sd ready --limit 0 --result-json) &&
   rows=$(jq -ce 'select(.ok == true) | .data | arrays' <<<"$out"); then
  echo "complete: $(jq length <<<"$rows") ready"
else
  echo "UNKNOWN: the ready list was not read" >&2
fi
```

Do not pipe `sd` straight into `jq length`. The pipeline hides the exit code,
and `jq` counts the keys of an error object, or the `null` in a failed
envelope as 0. Do not replace a failed read with `[]` either.

"Complete" means every seed that matched the filters, on the ledger that was
read. A directory with no ledger is also an empty success: `--json` warns
`no seeds store at ... yet` on stderr, and the envelope omits that warning
too. Run [`sd where`](about.md) once to confirm which ledger a script reads.

To see both outcomes safely, use a scratch store and an address where nothing
listens. Every command names its target, so none of them reaches a board you
have configured:

```bash
cd "$(mktemp -d)"
sd --store ./scratch.db create "first" --silent
sd --store ./scratch.db ready --limit 0 --result-json   # exit 0, one row
sd --quipu http://127.0.0.1:1 --graph https://example.org/project/demo \
  ready --limit 0 --result-json                         # exit 7, data null
```

The last command does not fall back to the scratch store. If your user
configuration names a [push reader](../push-reads.md), it exits 5 instead: the
read is refused because the reader serves a different board. Exit 9 means
busy. [Exit codes](../reference.md#exit-codes) lists the rest.

## Why the list can change without a commit

Suppose a task is waiting only for sign-off. Its one [gate](../external-blockers.md#gates-typed-blocks-that-lapse)
has `recheck_at` set to 00:00:40 UTC. Run `sd ready` three times on the same
day without editing the board. The stored status stays `blocked` throughout.

| Read time (UTC) | Does the task appear? | Why? |
|---|---|---|
| 00:00:39 | No | The gate is still active. |
| 00:00:40 | Yes | The gate lapses at the recheck instant. |
| 00:00:41 | Yes | The task remains available for follow-up. |

Lapse brings the decision back to your attention. It does not grant sign-off.
Every gate must lapse, and other readiness checks still apply. A reader can
reuse the board index, but it checks the time on each request. A saved list
can go stale even at the same board revision.

- An explicit deferral uses `defer_until`. By default a deferred task returns
  when that time arrives if otherwise ready. An undated deferral never lapses.
- An [external prerequisite](../external-blockers.md) must be recorded as
  done and still pass when checked again. A false or unreadable condition
  keeps that task out of the list.
- A [push reader](../push-reads.md) that cannot prove freshness refuses the
  whole read. The list is unknown. Neither cached facts nor a heartbeat
  replace a fresh proof.

## Operator directive evidence

The default `priority,rank` order uses bounded advisory reads before
pagination. An item qualifies through a `stiwi-directive` label, a typed
operator Directive named `stiwi-directive-*` or `om-*` linked to it, or a
parent/dotted ancestor with that evidence. Priority and explicit rank keep
precedence; this signal never changes stored priority, rank or lane.

There are three kinds of read, the same on a local store, a push reader and a
direct remote read:

1. The labelled items, from the board graph and its ephemeral graph.
2. The typed operator Directive links, which live outside the board.
3. The parent links the candidates of this page need. The read starts at the
   candidates and climbs one level of ancestry at a time; dotted ancestors
   follow from the ID. The board's other parent links are never read, so their
   number does not matter. If the first two reads find nothing, no parent can
   pass on a signal and this read is skipped.

Shared records shadowed by ephemeral items are excluded. Cycles end the walk,
and an item with more than 128 items in its ancestry, itself included, gets no
signal.

Each read has its own bound: 8192 labelled items, 1024 typed links, and 8192
parent links needed by one page. Native remote reads also have a two-second
timeout for each of the three kinds, a 512 KiB bound per response and no
retries.

When evidence is missing, `ready` still succeeds and the page says so:

| What failed | Order | `"directive_ordering"` on each `--json` row |
|---|---|---|
| The label or parent read failed, was malformed or passed its bound | ordinary order | `"unavailable"` |
| Only the typed read failed, overflowed or is stale | label and parent evidence still orders the page; typed-only work keeps ordinary order | `"partial"` |
| Nothing | directive order | absent |

Both marks come with a warning on stderr. The one for `unavailable` gives the
reason. Text output has only the warning. Historical reads and explicit
alternate sorts do not request directive evidence, so they are never marked.
A [composed board](../graph-set-client.md) has no directive evidence either:
it keeps the ordinary order without a mark.

A push-read projection holds only the board graphs, and its reader holds only
a replication credential, so the client reads the typed links itself: one
bounded read with its own read principal, cached for five minutes under the
user cache directory (`$XDG_CACHE_HOME/seeds`). It hands the target IDs (at
most 1024) to the reader with the ready request, and a note gives their age.
A reader older than this hand-off refuses it; the client then resends without
it, and that page is marked partial.

## Bound hauls

`sd ready --hauls --json` returns a list. Without `--hauls`, members still
appear individually and hauls stay hidden, even with `--type haul`.

With `--hauls`, active hauls reserve their members. An ineligible haul,
such as one missing its repository label, hides only itself and its members.
Closing a haul releases its members to ordinary ready checks, including
when you use `sd close` directly.

A ready, open haul with no job replaces its first member at that member's
position in the sort order. The row has the haul's ID, revision and
`issue_type` of `haul`, a single repository label, and the first member's
priority and rank. Its `bound_members` array contains complete ordinary
ready rows in plan order, including each member's ID, revision, parent
and labels. Loose rows keep their usual shape.

Every member must independently qualify for ready work. A blocked member,
even one waiting on an earlier member, prevents dispatch. The view checks
the plan, repository and membership before applying filters and `--limit`.
Type and priority select the resulting row. Every member must match the
requested assignee, label and parent scope. A haul counts as one row and
a page never splits its members.

The view needs consistent, indexed reads. Missing references, conflicting
positions or truncated backend results fail the read, including when a
blocked member is the one missing. Remote reads require a transaction pin.
Consumers should recheck the haul and ordered member revisions before
acting. Listing work never creates or starts a haul.
