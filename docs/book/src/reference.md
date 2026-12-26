# Reference

The command is `sd` (crate `seeds-ai`). Each verb has its own page under
[The verbs](verbs/index.md); this page is the summary.

## Global options

Accepted on every verb.

| option | meaning |
|---|---|
| `--json` | output as JSON, in br's output shape |
| `--actor <NAME>` | actor recorded on writes and used by `--claim` (env `SEEDS_ACTOR`, else `$USER`) |
| `--store <PATH>` | use this local quipu store file ([configuration](config.md)) |
| `--quipu <URL>` | use this quipu server ([mode 2](storage-modes.md#mode-2-a-quipu-server)) |
| `--graph <IRI>` | the project's named graph ([configuration](config.md)) |
| `--at <TX>` | read as of this transaction (a [pin](pinning.md)); refused on writes |
| `-h`, `--help` / `-V`, `--version` | help and version |

## Verbs

| verb | flags (a br-compatible subset) |
|---|---|
| [`prime`](agent-primer.md) | `--static`, `--brief`, `--section <prefix>`; shared stack JSON |
| [`create [TITLE]`](verbs/create.md) | `--title`, `-t/--type`, `-p/--priority`, `-d/--description`, `--description-file`, `-a/--assignee`, `-l/--labels`, `--parent`, `--deps`, `--dry-run`, `--silent`, `--strict`, `--distinct-from <ID>` ([duplicate hints](duplicate-intake.md#hint-mode)) |
| [`show <ID>...`](verbs/show.md) | |
| [`list`](verbs/list.md) | `-s/--status`, `-t/--type`, `--assignee`, `--unassigned`, `-l/--label`, `-p/--priority`, `-a/--all`, `--limit` (default 50, 0 = all), `--sort` |
| [`ready`](verbs/ready.md) | `--hauls`, `--limit` (default: none), `--assignee [NAME]`, `--unassigned`, `-l/--label`, `-t/--type`, `-p/--priority`, `--parent` |
| [`count`](verbs/count.md) | `--by`, `--status`, `--type`, `--assignee`, `--include-closed` |
| [`update <ID>...`](verbs/update.md) | `--title`, `-d/--description`, `--notes`, `-s/--status`, `-p/--priority`, `--assignee`, `--claim`, `--add-label`, `--remove-label`, `--defer` |
| [`close <ID>...`](verbs/close.md) | `-r/--reason`, `-f/--force` |
| [`dep add <ISSUE> <DEPENDS_ON>`](verbs/dep.md) | `-t/--type` (default `blocks`) |
| [`dep remove <ISSUE> <DEPENDS_ON>`](verbs/dep.md) | `-t/--type` (default `blocks`) |
| [`dep list <ID>`](verbs/dep.md) | `--direction down\|up` |
| [`comments add <ID> [TEXT]...`](verbs/comments.md) | `-f/--file`, `-m/--message` (alias `--content`), `--author` |
| [`comments list <ID>`](verbs/comments.md) | |
| [`dupes`](duplicate-intake.md#grooming-sd-dupes) | lists open duplicate hint pairs; `--json` rows are `{id, title, status, duplicate_of, duplicate_of_title, duplicate_of_status}` (the last two `null` when unreadable) |
| [`dupes resolve <ID> <OF>`](duplicate-intake.md#grooming-sd-dupes) | `--duplicate` (close `<ID>`, outcome `superseded`; `--json` is the `close` array) or `--distinct` (record `quipu:distinctFrom`; `--json` is the seed with `tx`) |
| [`export`](verbs/sync.md#sd-export) | `--to <DIR>` |
| [`import <DIR>`](verbs/sync.md#sd-import) | `--prefer pendant\|store`, `--replace` |
| [`sync`](verbs/sync.md#sd-sync) | `--remote <URL>`, `--allow-remote-deletes`, `--dry-run`, `--status` |
| [`merge-driver <BASE> <OURS> <THEIRS>`](verbs/sync.md#sd-merge-driver) | |

`create` and `update` also take `--workflow-run <RUN>` ([Formulas](formulas.md)).

## Exit codes

Exit codes are a contract. A code is never reused or renumbered.

| code | meaning |
|---|---|
| 0 | success |
| 1 | failed: store I/O or anything without a more specific code |
| 2 | usage: an unknown verb, a bad flag or value, `--at` on a write |
| 3 | not found: an unknown id, dependency or comment |
| 4 | conflict: a lost `--claim`, the seed changed since it was read, or two ledgers disagree (import, sync, merge-driver, a pendant that changed alongside the store); nothing was written |
| 5 | refused: the shapes rejected the write, a dependency cycle, closing a seed with open blockers without `--force`, a write over the request limit (`SEEDS_MAX_WRITE_BYTES`, `SEEDS_MAX_WRITE_CLAUSES` or the server's HTTP 413; nothing was sent) |
| 6 | configuration: contradictory or unreadable config (for example `store` and `url` both set) |
| 7 | unreachable: the configured quipu server cannot be reached (seeds never falls back to a local store) |
| 8 | indeterminate: a remote write was sent and its outcome could not be confirmed, or a follow-up read could not start. The write may already have landed. Check the named ids before doing anything; do not simply retry |
| 9 | busy: a read could not start before any write was sent. Either a local dependency is starting (the push-read reader replaying its bootstrap, `read-stream`; `error.details.code` is `reader_starting`), or quipu shed the read before starting it and still did after its one retry (`error.details.code` is `read_not_started`, with `http_status` and `retry_after_s`). No write was sent. Retry after `error.details.retry_after_ms`, and never ask again for less. Distinct from a refused `push read UNKNOWN` (exit 5), which needs an operator |
| 10-18 | **retired**: the v0 shell's per-verb "not yet implemented" codes. Never reused. |
| 20 | not built: reserved for a configured capability that exists in the design but not in this build (no verb returns it today) |
| 21 | elsewhere: a br verb whose capability lives in another tool of the stack (`query`, `upgrade`, `gate`, `scheduler`, `audit`, `robot-docs`); the message says where |

In `--json` mode an error prints `{"error": {"code": "<NAME>", "message":
"..."}}` on stdout, where `<NAME>` is `FAILED`, `USAGE`, `NOT_FOUND`,
`CONFLICT`, `REFUSED`, `CONFIG`, `UNREACHABLE`, `INDETERMINATE`, `BUSY`, `NOT_BUILT` or `ELSEWHERE`. The message
always goes to stderr as well. An optional `error.details` object carries
command-specific structured diagnostics; see [caller revision guards](storage.md#caller-revision-guards).

### Reading from a Quipu read replica

A Quipu read replica (`server.replica`, kept current by `quipu follow`)
serves reads while the primary is away and refuses writes. Each response
states how stale it is in `X-Quipu-Replica-*` headers. When the server sd
connects to sends them, sd says so on stderr, and stdout is unchanged:

- text mode prints one line, for example `sd: read from a Quipu read replica;
  writes are refused. Source tx 6 (committed 2026-10-25T09:48:39Z), confirmed
  current 21 s ago, lag unknown tx.`
- `--json` prints one JSON object line: `{"replica": {"writes": "refused",
  "source_tx": 6, "source_time": "...", "confirmed_age_s": 21, "lag_tx":
  null}}`. A value the replica does not know is `null`, never 0.
- a failure, such as a refused write or an identity refusal, carries the same
  notice in its message. `sd sync` refuses a replica as its remote before
  reading or writing anything.

The values are the replica's own claims at connect time. A replica that
cannot reach its primary reports its lag as unknown, and its confirmed age
keeps growing.

### Remote request task attribution

Every remote CLI request, including health probes and signed writes, sends
`X-Quipu-Client: seeds/<command>`. The default `X-Quipu-Operation` is the
parsed top-level command. For example,
`sd comments add` sends `comments` and `sd status` sends `stats`.
Library calls outside a CLI scope use client `seeds` and default to the
read endpoint or `other` for writes.

A wrapper can set `QUIPU_OPERATION` to a label from Quipu’s operation allowlist
(such as `show`, `ready` or `list`) or a recognized wrapper verb (`create`,
`update`, `comment`, `comments`, `close`, `reopen`, `anchor` or `inbox`).
Other values fall back to the parsed command.

When the parsed or wrapper operation is `create`, reads declare their endpoint
(such as `health` or `query`) and mutation requests declare `create`. Count
confirmed creations from successful results. A single update can create
several seeds, and a refused attempt can create none.

No arguments, item IDs or free text enter the operation header. Quipu can
group unknown operations under `other`.

Set `QUIPU_TASK` explicitly to attach diagnostic `X-Quipu-Task` metadata.
Valid task ids are 1–64 ASCII letters, digits, dots, underscores or hyphens
after trimming and are lowercased. An invalid value suppresses the header.
When unset, CLI requests default to a bounded task such as `sd-list` or
`sd-other`.

Remote health, graph-list and query reads preserve explicit caller, session and
task declarations. With no caller declaration or actual harness context, reads
omit `X-Quipu-Agent`; the executable is not a crew identity. Inherited
`SHANTY_AGENT` alone remains insufficient outside a harness. Write provenance,
actors, authentication and signatures retain their existing contract.

Reads separately declare `X-Quipu-Source` (default `sd-show`, `sd-list`,
`sd-ready`, `sd-search`, `sd-stats`, `sd-count`, `sd-create`, `sd-update`,
`sd-close`, `sd-comments`, `sd-where`, `sd-info`, or `sd-other` from the parsed
CLI command). Library calls outside a CLI scope default to `seeds`.
Wrappers may supply `QUIPU_SOURCE` using the same bounded token syntax as
task ids. A supplied wrapper source such as `st-anchor` remains the outer
attribution. Command scope is restored after a call or failure. Diagnostic
headers grant no authority and do not change the graph, actor or signature.

Owner-filtered readiness discovers only explicitly open candidates before
checking dependencies. Closed ownership history does not create readiness
requests. Deferred inclusion still uses its separate existing read, and all
remaining filters and claim checks retain their existing semantics.

### Current state and comment history

On a routed project (`SEEDS_GRAPH_SET_PROFILE`), `sd history ID` lists the
versions written on the routed owner when its server admits owner-qualified
history (see [the graph-set client](graph-set-client.md)); each `tx` is the
owner's `local_tx`. A server that does not admit it makes `sd history` exit 2
with `history_unsupported_routed`. Pre-cutover versions remain in the legacy
store either way. The refusal includes a shell command with the item ID filled in, also available
as `error.details.legacy_command` in JSON. Set `SEEDS_LEGACY_QUIPU_URL` and
`SEEDS_LEGACY_GRAPH` to the operator-configured legacy server and graph, then run
that command. It uses the existing read-only `sd --quipu URL --graph IRI history ID`
path with routing disabled for that invocation. Both variables are required;
the command never selects a default destination when either is empty. Legacy
history does not include versions written after the routing cutover.

`sd show ID` displays the description and notes as current state, followed by
five recent comments in both text and JSON. Each show row includes
`comments_total`, `comments_folded` and `comments_omitted: {count, chars}`.
Character counts measure Unicode scalar values in comment text, not UTF-8 bytes.
Text reports `N earlier comments (M chars) omitted; use --all-comments`.

Use `sd show ID --comments-limit N` for a different bound (zero hides all), or
`sd show ID --all-comments` for the complete history. The latter preserves the
legacy full-history output, including its JSON key set (without
`comments_omitted`). Full-history machine consumers must request that flag.
`sd comments list ID` remains complete. These options respect `--at` and
change no stored comment, author, index or timestamp. Exports remain complete.
See [Keep seeds small](getting-started.md#keep-seeds-small) for split guidance.

After more than twenty comments, consolidate the current scope with
`sd rescope ID --spec-file current.md --quote 'original request' --summary 'current scope'`.
Rescope supersedes the current description atomically and retains its governed
specification event; it does not delete comments. Do not append prior versions
of the specification into the new description. Keep current state concise and
use history for the evidence behind it.

### Message window scope

`sd msg list`, `count`, `show` and `read` normally use the two most recent ISO
weeks. Pass `--all-windows` to include every registered local, unfrozen message
window of this project instead. This option conflicts with an explicit
`--weeks` bound. An unavailable, malformed or truncated graph registry refuses
all-window reads rather than returning a recent subset as complete. Frozen
windows and attached graphs remain outside this live scope.

Readers that must preserve old unread mail should use `--all-windows` for both
listing and read marks until an explicit expiry lifecycle is implemented.
This scope option neither archives messages nor changes inbox configuration.

Remote listings page message subjects before fetching their facts, so a server
result cap cannot split a message into a false malformed record. Each subject
query is bound to the recipient (and, for `--unread`, to messages without a
read mark and inside the TTL cutoff) and carries a `LIMIT` of 4096; the engine
evaluates the whole recipient pattern before that limit, so pages are large and
an unread backlog of a thousand messages is one subject read plus a few fact
reads of at most 512 messages each. A page or fact read that reaches its limit
is taken as possibly cut short: subjects page on, facts split. `msg list`
returns good messages and names genuinely malformed records on stderr; those
records are omitted, not repaired or marked read. Counts refuse malformed
records rather than claiming a complete unread total. Transport failures,
incomplete pages and exhausted traversal bounds remain errors. This is a live
traversal, not an atomic mailbox snapshot.

For multiple windows, a fresh bounded presence query first checks the exact
requested graphs using the same recipient and expiry filters. Only windows
proven empty are skipped; nonempty windows retain subject and fact pagination.
Incomplete or unexpected presence results refuse the read. This adds no recent
window shortcut or retained receipt cache.

`msg show` and `msg read` use a message's delivery binding when available,
without scanning unrelated mail. They still enforce the requested window
scope; messages predating bindings retain the listing compatibility path.

### Bounded inbox and direct ACK

`sd msg inbox --to reader --limit 20 --json` returns `messages`, `total`,
`returned`, `has_more`, `windows`, `since` and `to`. It selects unread mail
oldest first, ordered by send time and identifier, within the configured TTL
(default seven days). `--ttl` overrides that scope; an infinite TTL is refused.
The limit must be 1–50 and the time scope may cover at most 64 ISO weeks.
Each message includes its actual `window` for acknowledgement. A page with
`has_more: true` is successful and explicitly bounded; `total` counts all
matching unread messages in the declared scope.

The remote inbox matches unread subjects once, sharing that result for the
count and oldest-first page, then reads facts with explicit window/subject
bindings. Both queries declare only the admitted TTL windows as their named
dataset. Each query has a 4096-row sentinel ceiling: reaching it or receiving
truncated evidence fails the read, including when the matching inbox itself
reaches that ceiling. Inconsistent page coverage and malformed messages also
fail without a traversal fallback. A smaller limit can reduce payload size.
The two reads are not an atomic snapshot; concurrent changes can fail validation.
Existing `msg list` and `count` retain their output contracts.

`sd msg ack ID --to reader --window WINDOW --json` performs one conditional
update without a preceding lookup. Its recipient and unread guards run in
that update: another recipient, an absent message or an already read message
returns `marked: false`. A successful mark preserves the first read time.
The recipient guard checks the named recipient; server authentication and
write authorization remain responsible for caller identity. Missing affected
counts or a lost response remain UNKNOWN; repeating the same ACK is safe.

Remote `msg send` uses one conditional update and one binding-plus-payload
read-back, excluding connection health and identity checks. Quipu registers
the inserted graphs as part of its normal update handling. Keyed retries
return the original receipt even across week boundaries, and a conflicting
payload refuses delivery. An uncertain write is never automatically replayed.

## Structured operation results

`sd --result-json <command>` returns a `tracker-result/v1` envelope on stdout
for normal tracker operations, including failures. This opts into a new shape;
`--json` and human output retain their contracts and exit codes. Inspect both
the process status and `ok` before using `data`; failure never means empty board.

Fields: `operation_id`, `operation`, `tasks`, `graph`, `phase`,
`mutation_outcome`, `exit_code`, `data`, `error`, and `reconcile`. Unknown graph
or operation identity is null. Argument-parse failures have no guessed task.
The random operation ID correlates this invocation; it is not an idempotence
key or proof that the server stored a write. Task identities are reported for
show, update, close, delete and comments; other commands may report none.

Errors distinguish AUTH, POLICY, TIMEOUT, TRANSPORT, VALIDATION, MISSING_INPUT,
NOT_FOUND, CONFLICT, MALFORMED_RESPONSE, PARTIAL, CONFIG, INDETERMINATE and UNKNOWN.
On failure, `error.reason` is the fixed read refusal code (such as `proof_budget`
or `freshness_unknown`), `other` for an unrecognized code, or null without a tagged read refusal.
Known HTTP status is retained. Failure envelopes omit raw server bodies, private
arguments and credentials. Ordinary human diagnostics remain in legacy mode.

READ, WRITE, READBACK and INPUT identify observed boundaries; PREPARE means
no more specific boundary was witnessed. A failure before submission can report
NOT_WRITTEN. Submitted writes and failed readback preserve UNKNOWN. Multi-item
operations may partially commit before failure; UNKNOWN retains that possibility.
Success reports COMMITTED for write operations, including already satisfied
keyed operations; it does not promise a new transaction. Reads and planned
create/delete have NOT_APPLICABLE mutation outcome.

Reconcile ambiguous writes through exact task status and operation evidence.
Compare an original comment attempt's author, time and content before considering
another submission. No retry, store fallback, credential action or override is
added by this output mode.

`recovery` is null unless the SDK supplied a recognized persisted write witness.
When present it retains the native write operation IRI, provenance graph and
item IDs, without field differences or bodies. This is separate from the new
per-invocation `operation_id`; use the persisted witness for exact reconciliation.

### Connection metadata reuse

Within one process, connections using default trust roots may reuse a verified
store signing audience for at most 30 seconds (up to 64 endpoints). A configured
store pin is still checked on every connection. Custom trust roots always fetch
the audience again. This cache contains no credentials or authenticated identity.
A replaced store rejects requests signed for the previous audience.

Health checks, replica staleness and authenticated identity remain live. The
cache does not reuse freshness answers or suppress a refusal, and does not
persist across separate command invocations.
