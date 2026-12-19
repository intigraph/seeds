# sd ready

Seeds labelled `deploy-operation` never appear in ready results, even with
`--include-deferred`.

List seeds that are ready to work on: status `open`, no `blocks` dependency on
a seed that is not closed, and no defer date in the future. Sorted by priority,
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
list reads as "nothing else is ready", which is the wrong answer, so seeds
never produces one.

| flag | meaning |
|---|---|
| `--limit N` | cut the list at N, and say so |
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

**`--json`**: a bare array of seed objects, as br prints it.

Remote enumeration refuses a ready set that reaches the server's bounded row
ceiling rather than treating it as a complete result. Narrow the filters if
that ceiling is reached; a refusal is an unreadable set, not an empty one.

Without `-t/--type`, human output ends with `N asks/ops hidden (-t ask to show)`
when asks or ops match the other filters. The count is before pagination.
The footer is absent at zero and from JSON output.

## Operator directive evidence

The default `priority,rank` order uses one bounded advisory read before
pagination. An item qualifies through a `stiwi-directive` label, a typed
operator Directive named `stiwi-directive-*` or `om-*` linked to it, or a
parent/dotted ancestor with that evidence. Flat label and parent relations
are read from the selected board and its ephemeral graph; shared records
shadowed by ephemeral items are excluded. Ancestry is resolved locally,
with cycle detection and a 128-node bound. Priority and explicit rank keep
precedence; this signal never changes stored priority, rank or lane.

Native remote reads have a two-second timeout, a 512 KiB response bound and
no retries. A partial, malformed, unsupported, over-bound or failed read
preserves ordinary ordering and successful readiness. Historical reads and
explicit alternate sorts do not request current directive evidence.

Directive evidence is two bounded reads: label and parent edges from the
board graphs, and typed operator Directive links, which live outside the
board. A failed board read leaves ordinary order. A failed, overflowing or
stale typed read is UNKNOWN, never an empty answer: the label and parent
evidence still orders the page, typed-only work keeps ordinary order, and the
page is marked. Each `--json` row then carries `"directive_ordering":
"partial"`, and a warning says the ordering is partial.

A push-read projection holds only the board graphs, and its reader holds only
a replication credential, so the client reads the typed links itself: one
bounded read with its own read principal, cached for five minutes under the
user cache directory (`$XDG_CACHE_HOME/seeds`). It hands the target IDs (at
most 1024) to the reader with the ready request, and a note gives their age.
A reader older than this hand-off refuses it; the client then resends without
it, and that page is marked partial.
