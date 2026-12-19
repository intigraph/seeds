# Storage modes

Remote pendant export currently acquires unpinned current facts. It does not
support historical `export --at`; that request refuses before contacting the
server or creating output. JSON output separates the requested remote graph and
unverified, unpinned source from `artifact_origin`, whose scope/store/transaction
come from the pendant's local scratch producer. The manifest is not relabeled or
resealed as remote authority. A current export has no proven cross-query snapshot
receipt; do not use its artifact transaction as a source pin. Historical work-item
reads through `show --at` remain a separate supported operation.

Where the ledger lives is configuration ([Configuration](config.md)). There are
three arrangements beyond the local default; the pendant and sync compose on a local store.

| mode | config | the ledger lives | reads need | writes go |
|---|---|---|---|---|
| **local** (default) | nothing, or `[quipu] store` (`--store`, `SEEDS_QUIPU_STORE`) | a quipu store file: by default `.seeds/seeds.db` in the nearest `.seeds/` (walking up, else the current directory), or `.quipu/local.db` in a [Quipu project](#quipu-project-graphs) | nothing | the file, created on the first write |
| **1. repo-local pendant** | `[pendant] dir = ".seeds/pendant"` (`SEEDS_PENDANT_DIR`) with a local store | a **pendant** committed in the repository, plus a local working store | nothing: clone the repo and you have the board | the working store, then exported to the pendant in the same command |
| **2. remote** | `[quipu] url = "https://…"` (`--quipu`, `SEEDS_QUIPU_URL`) | a quipu server | the server | the server, live, over HTTP |
| **3. sync** | a local store (with or without a pendant) and `[sync] remote = "https://…"` (`SEEDS_SYNC_REMOTE`, `sd sync --remote`) | both | nothing | locally; `sd sync` exchanges with the remote |

How the row is chosen:

- **Local or remote is one choice.** Flags, then environment, then the
  nearest project file, then the user file, then the default
  ([Configuration](config.md#precedence)); the highest layer that
  names a `store` or a `url` decides, and a layer that names both is refused.
  A configured server that cannot be reached is an error, never a fallback to
  a local store.
- **A pendant composes only with a local store.** `[pendant] dir` follows the
  environment, then the project file, then the user file. With a local store
  it turns on mode 1. With a remote location it is only where `sd export`
  writes when no `--to` is given; reads and writes go to the server and do not
  touch it.
- **Sync composes only with a local store.** `sd sync --remote` wins over
  `SEEDS_SYNC_REMOTE`, then the project file, then the user file. When the
  location is itself a server, `sd sync` is a usage error (exit 2): there is no
  second store to merge.
- **A read before the first write** to a local store without a pendant
  answers from an empty graph and says no store exists yet; it creates
  nothing. With a pendant, the read first loads the pendant into a new
  working store.

In every mode the core is the same: the same verbs, the same WorkItem facts,
the same [compare-and-set](storage.md#how-a-write-lands). The native CLI picks
the storage; the core never touches a file or the network, which keeps it
[wasm-clean](wasm.md).

## Quipu project graphs

A repository with `.quipu/project` uses Quipu's project identity:
`urn:quipu:project:<id>`. Without an explicit store or server setting its local
working store is `.quipu/local.db`. Its committed artifact is `.quipu/graph`.
A clone carrying just `.quipu/project` and `.quipu/graph` can be read by `sd`;
it does not need a Seeds-specific identity file. Existing destination and graph
overrides retain their precedence. Existing legacy projects keep using their
legacy identity until explicitly migrated.

```bash
sd migrate-project --json
```

Run this only in the local legacy repository, with its sealed
`.seeds/pendant` configured. The command refuses remote destinations, destination
or graph overrides, an existing `.quipu` directory, broken seals, symlinked
inputs, and a working store that differs from its artifact. It imports through
Quipu's ordinary share gates, changes only the named graph, and verifies that
**every exported fact** is identical before switching the configured artifact.
Item and comment IRIs stay unchanged. The legacy bundle and identity remain as
rollback evidence; the command never deletes them or migrates a remote board.
Back up the repository and reconcile any divergence before retrying a refusal.

The identity, verified graph and migrated Seeds config are prepared in an
undiscoverable staging directory. One directory rename publishes them together;
a failure before that commit leaves the legacy identity, config and routing
active. An abandoned stage is never adopted automatically.

Commit `.quipu/project`, `.quipu/graph`, `.quipu/.gitignore` and
`.quipu/config.toml`. The canonical config takes precedence over the retained
`.seeds/config.toml` only when the canonical identity is present. Quipu's allow-list keeps local databases and signing keys
out of `git add .quipu`. Once the migrated artifact has been independently
accepted, retire the legacy committed bundle in a separate deliberate cleanup.
Before new writes, rollback means removing the canonical directory and continuing
with the intact legacy bundle. After new writes, export and reconcile those
changes first: removing the canonical directory would select the older ledger.

Canonical project bundles are strict: reads refuse a broken seal instead of
repairing it. Updates use Quipu's share writer and atomic bundle swap. Loads and
read-only transfer previews use its verified import and named-graph promotion,
preserving facts outside Seeds' own projection.

Plain Quipu uses the same artifact:

```bash
quipu load .quipu/graph --db recipient.db --destination internal
```

The recipient must already have an explicitly admitted Seeds vocabulary profile.
The reviewed profile is `shapes/seeds.shapes.ttl` from released
`seeds-ai-v0.22.1`, peeled commit `30e17964c5a9f82b25e61614ed3fa71ada321901`,
SHA256 `b1b3bf0846298e437da15f89d3fc599ee41663f9258c3d40b03f033804d6a04f`.
Verify that file from the release source before admitting it:

```bash
quipu shapes load seeds shapes/seeds.shapes.ttl --db recipient.db
```

This explicit, reversible setup is separate from loading the data. To remove
that profile, use `quipu shapes remove seeds --db recipient.db`. Existing
recipient policies still apply; setup does not force promotion or waive them.

A truly empty Quipu store quarantines the Seeds types as `off_vocabulary`;
carrying shapes in a bundle does **not** authorize installing incoming policy.
Do not force promotion or silently load that policy to bypass the refusal.
Seeds' own local backend already installs its compiled-in Seeds profile.

## The pendant

A **pendant** is quipu's share artifact, used as is.
seeds does not have a file format of its own:

| file | what it is |
|---|---|
| `export.nt` | **the ledger**: every current fact of the project graph as RDFC-1.0 canonical N-Triples, one fact per line, sorted |
| `shapes.ttl` | the shapes the ledger conforms to |
| `manifest.json`, `manifest.ttl` | the share manifest: hashes of the two files above, the producing store and transaction, the share id |
| `.gitattributes` | how git should merge these files (below) |

`export.nt` is deterministic: the same ledger always produces the same bytes,
so a change to one seed changes only that seed's lines, and a pull request that
closes a seed shows exactly the status, closed-at and revision lines that moved.
The manifest names the store that produced it; two clones exporting the same
ledger write identical `export.nt` files and manifests that differ in that
name. seeds treats `export.nt` as the data and the manifest as a seal it
re-checks.

The pendant is stamped `destination: internal`, quipu's own marker that no
outward identifier scrub ran on it (the scrub needs an identifier-policy
catalogue a seeds store does not carry). The marker is part of the share id, so
it cannot be edited out.

`sd export --to <dir>` writes a pendant anywhere, from any mode.
`sd import <dir>` reads one into the configured store.

## Mode 1: the ledger in the repository

```toml
# .seeds/config.toml, committed
[pendant]
dir = ".seeds/pendant"
```

```text
.seeds/
  config.toml          commit
  pendant/             commit: the ledger
    export.nt
    shapes.ttl
    manifest.json
    manifest.ttl
    .gitattributes
  .gitignore           written by sd: keeps the working store out of git
  seeds.db             the local working store (ignored)
  seeds.db.pendant     which export.nt the store last matched (ignored)
```

Every command first reconciles the working store with the pendant, using the
marker file as the common base:

| working store since the marker | pendant since the marker | what sd does |
|---|---|---|
| unchanged (or no store yet: a fresh clone) | changed: a pull, a checkout, a merge | loads the pendant into the store |
| changed | unchanged | exports the store to the pendant |
| changed | changed | **refuses** (exit 4) and says how to choose: `sd import <dir> --prefer pendant\|store`, `--replace`, or `sd export` |

A write then exports to the pendant before the command returns, under the same
lock. Reading a fresh clone does not touch the pendant files, so a clone's
working tree stays clean until something actually changes.

A loaded pendant is always **validated on its own terms**, not just checked
against its manifest: every seed must hold exactly one status, priority, title
and version, every time must be a valid `xsd:date` or `xsd:dateTime`, every
`blocks` edge must point at a seed in the ledger, and (in the native build)
the whole ledger must pass the seeds shapes. A pendant that
fails is refused with every problem listed, and the store is left as it was.

### Merging branches

Two branches that both changed the ledger merge in `export.nt`. seeds ships a
git merge driver that merges the two ledgers **field by field** against their
common ancestor, with the same rules as [`sd sync`](#mode-3-sync):

```bash
git config merge.seeds.driver "sd merge-driver %O %A %B"
```

The pendant's `.gitattributes` already names it (`export.nt merge=seeds`), and
merges the manifests with `merge=union` (sd re-seals them afterwards).

- One branch closes a seed while the other relabels a different one (or the
  same one): the driver merges both.
- Both branches set the same field to different values: the driver exits
  non-zero, git marks `export.nt` conflicted, and the file's first line is a
  conflict notice that does not parse, followed by each conflict. sd refuses
  to load it until a person resolves it. Nothing is decided by picking a side.

Without the driver registered, git falls back to its line merge. That often
works too (the file is sorted, one fact per line), and when it leaves conflict
markers or two values for one field, sd refuses the result with the line
number or the field, exactly as above.

## Mode 2: a quipu server

```toml
[quipu]
url = "https://quipu.example.org"
token_file = "~/.config/seeds/quipu-token"   # if the server wants a bearer for writes
```

Reads are SPARQL on the server's `/query`, paged so the server's row ceiling
can never silently shorten a snapshot (a page count that disagrees with a
`COUNT` is re-read, then refused). The everyday commands do not read the
whole graph: `show`, `update` (but `--parent`), `close`, `comments add` and
`dep add` (but `parent-child`) read
the seeds they name, their comments, and the seeds on the other end of their
edges; `ready` runs the ready query on the server and reads only the seeds it
returns. `list` and `search` select matching subjects and compact sorting
metadata first, then retrieve full seed bodies only for the requested page.
Search matches titles by default; `search --full` explicitly includes ids,
descriptions and comments and holds a user-wide single-flight lock. Incoming-edge
counts are aggregates, so a page does not load its dependents' bodies.
`count`, `info` and `stats` use aggregate queries; even mean lead time is
computed on the server, without downloading closed seeds or comments. Local
stores keep the snapshot implementation. `--at`, recursive ready scopes and
the remaining commands read the whole graph. Writes are one SPARQL Update per command,
shaped as a compare-and-set:

```text
DELETE { GRAPH <project> { <seed> ?p ?o } }
INSERT { GRAPH <project> { …the new facts… } }
WHERE  { GRAPH <project> { <seed> schema:version 4 }       # the version read
         FILTER NOT EXISTS { GRAPH <project> { <new-seed> ?x ?y } }
         { GRAPH <project> { <seed> ?p ?o } } UNION { } }
```

quipu runs an update under its store lock, so the `WHERE` clause is an atomic
precondition: if the seed moved, nothing matches and nothing is written. The
server's `/update` reports no affected count, so seeds reads the written seeds
back and compares; a mismatch is a conflict (exit 4), never a success. Four
simultaneous `--claim`s against one server leave exactly one winner
(`tests/modes.rs`).

quipu evaluates `/update` over a slice containing the facts the update can
match or write when its planner can identify that slice. Unsupported update
forms use the full-store evaluation path. When its configured fact limit is
enabled, exceeding that limit refuses the update. Write cost therefore depends
on the update's scope and evaluation path, not just the size of the project graph.

Named graphs written by `/update` are registered after the transaction commits,
so subsequent updates include their facts in the evaluation dataset. seeds also
registers its project graph (`POST /graph/create`) before its first write.

A configured server that cannot be reached is exit 7. seeds never falls back to
a local store, because two stores would then hold two ledgers.

**A lost response is looked into, never retried blindly.** When `/update`
fails in a way that leaves the outcome open (a dropped connection, a timeout,
a 5xx), seeds reads the store back. If the write is there, the command
succeeds and says the response was lost; if not, it exits **8
(INDETERMINATE)** and names the ids to check, because the write may still
land and a retried `create` would mint a second seed.

Owner-filtered lists start regular open-family status arms from the status
index; closed and unconstrained owner lists retain the owner index first.
Default-open matching stays in the discovery query. The remote graph is shared
and mutable: another writer may add an item or remove its status between a
presence check and discovery, even within one CLI invocation. Without an
immutable revision binding those reads, seeds never caches absence or omits
the missing/irregular-status branch. Decoding still decides exact membership.

**Provenance.** quipu records the caller's declared `actor` and `source` on
`/update` transactions; these declarations are separate from the authenticated
principal. An omitted actor is unknown, and an omitted source defaults to
`sparql-update`.

seeds also writes a `seeds:Write` record into a side graph. It links each item
version (`id@revision`) produced by the write to the caller's declared agent,
harness, model and session claims. This per-item version mapping is distinct
from transaction-level attribution. The side graph is
`<project graph>#seeds-provenance`, or `<project graph>-seeds-provenance` when the
project graph already contains `#`. Exports and snapshots read the project
ledger, not this side graph.

**Tokens.** The bearer goes only where you chose to send it: a token (from
`SEEDS_QUIPU_TOKEN`, `SEEDS_QUIPU_TOKEN_FILE` or your user config's
`token_file`; a project file may not name one) is sent to a server URL from a
project file only if your user config lists its host in `trusted_hosts`, and
never over plain `http://` except to localhost or to a host your user config
lists in `allow_plain_http_hosts`.

### Explicit command-scoped credentials (native Unix)

A trusted launcher can opt in by setting both
`SEEDS_QUIPU_CREDENTIAL_PRINCIPAL` (a nonsecret declaration) and
`SEEDS_QUIPU_TOKEN_FD` (an inherited descriptor number, at least 3). The
selected descriptor wins over ambient `SEEDS_QUIPU_TOKEN` and
`SEEDS_QUIPU_TOKEN_FILE`; neither ambient credential is read. There is no
`QUIPU_AUTH_TOKEN_FILE` alias. Project configuration cannot select a descriptor
or executable resolver. The launcher must clear inherited Seeds token inputs
in the child only, clear both selection variables for unselected children, and
must not copy bearer bytes into environment, arguments,
persistent configuration or logs.

The descriptor must refer to an anonymous/unlinked, user-owned regular file,
private to its owner, containing 1–4096 printable ASCII bytes without whitespace.
An inherited anonymous file works on Linux and macOS; other platforms refuse
this selection. Destination trust and transport policy are checked **before**
reading it. The backend reads a bounded duplicate at offset zero and closes that
duplicate; the launcher owns and closes its original descriptor. Provider output
must remain private and stable until the child has read it. Pipes and linked
files are refused. Selection resolves at command/backend creation, not on every
HTTP request.

An unavailable, malformed or denied selected credential refuses the command;
there is no same-command retry using a shared credential. Blank, whitespace-only
or non-Unicode selection metadata is invalid; only both variables being absent
means deselection. To explicitly override
or return to shared defaults, remove **both** selection variables before starting
the next command and deliberately set that command's normal token inputs. Seeds
cannot infer whether an inherited environment variable was intentionally set.
A principal declaration is not proof of the principal authenticated by the
server. SDK callers explicitly construct the same native selection contract;
the core library does not import process environment or resolve providers. A
selected bearer cannot be combined with a signing identity: signed requests
authenticate the signing key instead of the selected bearer.

#### Launcher admission before provider access

Append `--credential-admission` to the intended command, using the same working
directory, arguments and sanitized child environment. Seeds resolves its normal
configuration but does not execute the operation, open a store, read a token
file/descriptor, create a project id, or make a network request. Even `init` and
other early-exit commands cannot run under this flag. Only a remote destination
admitted by the native trust/transport policy and compatible with bearer
authentication returns JSON:

```json
{"contract":"seeds-credential-admission/v1","admitted":true,"destination":"https://example.org","destination_binding":true}
```

Local stores, untrusted project destinations, unsafe transport, signing
identities, and URLs with credentials/query/fragment or malformed authority
refuse. The launcher must refuse an unsupported CLI or malformed proof **before**
accessing its provider; it must not interpret an open health response as this
admission contract.

After fetching its selected credential, the launcher supplies the returned URL
unchanged as `SEEDS_QUIPU_CREDENTIAL_DESTINATION`, alongside the principal and
descriptor metadata. Native code checks this exact destination again before
reading the descriptor, so an intervening configuration change cannot retarget
the bearer. This optional binding does not change existing explicit descriptor
callers, but a strict provider adapter requires it. Destination metadata without
both selection fields is invalid. Clear all three fields on explicit
deselection; no provider error or server refusal triggers a shared retry.

This is a source protocol, not an installed launcher or authenticated SDK
receipt. Providers and launchers remain outside the native CLI; their delivery,
private descriptor lifetime, sanitation and authenticated attribution require
separate controls.

#### Admission for an existing signing identity

A launcher that supports signed writes uses `--authentication-admission` on the
intended command **before choosing a credential provider**. This is separate
from the bearer-only `--credential-admission` contract. Both flags are local
configuration checks: neither executes the command, reads a key or token,
contacts a server, or proves enrollment or write authority. They cannot be
combined.

For a configured signing identity, the result is:

```json
{"contract":"seeds-authentication-admission/v1","admitted":true,"destination":"https://example.org","authentication":"attested_session","provider_required":false,"authenticated":false,"signing_session":"example-session"}
```

The launcher keeps the original configuration, actor, signing identity and
command. It must not fetch or select a bearer for this branch. It invokes the
normal native command, which loads the configured key, validates the receiving
store, and authenticates the existing session. The ordinary create transaction
and its preconditions are unchanged. Any authentication refusal stays terminal;
there is no fallback to another credential or an unsigned write. Admission of
configuration is not permission to retry an earlier refused operation.

The signed branch checks URL syntax and user-level project-host trust. As with
normal signed-only connections, HTTP does not require a bearer transport
exception, because no bearer is sent. A selected descriptor alongside signing
still refuses, without reading the descriptor. An untrusted project URL, local
store, or URL containing credentials, query or fragment also refuses.

Without signing, the same contract returns `authentication: "bearer"`,
`provider_required: true` and `authenticated: false`; the bearer destination and
transport restrictions still apply. This branch refuses when local identity
policy requires a signing key. A provider launcher must then use the existing
bearer admission and exact-destination binding contract before provider access.
Neither result permits it to remove signing or identity requirements to change
branches. `--result-json` reports either admission as `NOT_APPLICABLE` for
mutation, even when the intended command is `create`.


## Mode 3: sync

```toml
[pendant]
dir = ".seeds/pendant"     # optional
[sync]
remote = "https://quipu.example.org"
```

`sd sync` merges the local store and the remote against the ledger as of the
last sync **with that remote and graph** (kept per pair under
`<store>.sync/`), writes the merge to the remote, then locally, then exports
the pendant:

- a side that did not change a seed since the base yields to the side that did;
- a seed both sides changed is merged field by field; labels and dependencies
  take every addition and removal from both sides;
- a field both sides changed to different values is a **conflict**: every
  conflict is listed, and nothing is written on either side (exit 4);
- a seed one side deleted and the other changed is a conflict;
- comments are append-only: both sides' new comments are kept, and a local one
  that took the same number as a remote one is renumbered after it. A comment
  the other side already holds under another number (same author, text and
  time) is recognised as the same comment, so a sync retried after a lost
  response never duplicates it;
- **removals are refused** unless `--allow-remote-deletes`: no verb deletes a
  seed, so a seed in the base that one side lacks almost always means that
  side was reset or is a different store. Sync names the count and writes
  nothing. Syncing a new remote (no base for that pair yet) pushes the local
  ledger to it and removes nothing.

An unreadable sync base is an error, never an empty base (an empty base would
bring back seeds deleted since).

The remote write is a compare-and-set on the revisions sync read, so a remote
change that lands mid-sync fails the sync cleanly (nothing local is written)
and `sd sync` can simply run again. This is the `br sync` analogue: `export`
is the flush, `import` is the load, and `sync` is both with a three-way merge
instead of last-writer-wins.

## What each mode does not do yet

- **Pins across a pendant.** `export.nt` carries current facts only, so
  `--at <tx>` history stays in the store that recorded it. quipu's full
  reconstruction share could carry history; seeds does not use it yet.
- **Automatic sync.** `sd sync` runs when asked; nothing syncs in the
  background.
- **Delta pendants.** Every export is a full share. quipu's delta shares
  (`delta.ru`, a hash chain of updates) would make a pendant's history
  verifiable step by step.
