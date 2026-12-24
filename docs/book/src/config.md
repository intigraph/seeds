# Configuration

With no configuration at all, `sd` uses a **local** quipu store at
`.seeds/seeds.db` and creates it on the first write. Nothing needs a server.

## Where the graph lives

Two keys, and a store uses exactly one of them:

```toml
# .seeds/config.toml (or ~/.config/seeds/config.toml)
[quipu]
store = ".seeds/seeds.db"            # a local quipu store file (the default)
# url = "https://quipu.example.org"  # OR a shared quipu server
# token_file = "~/.config/seeds/quipu-token"   # bearer for writes: USER config only
# read_token_file = "~/.config/seeds/quipu-read-token" # optional read bearer: USER config only
# trusted_hosts = ["quipu.example.org"]       # USER config only: see below
# allow_plain_http_hosts = ["quipu.internal.example"]      # USER config only: see below
# signing_key_file = "~/.config/seeds/keys/<session>.key"  # signed writes: USER config only
# signing_session = "<session>"
# signing_introducer = "<who registered it>"
# signing_version = "v2"              # default; "v1-legacy" only for a pre-write-v2 server
# signing_store_id = "urn:uuid:..."   # optional pin: refuse any other store (GET /stats)

[project]
prefix = "sd"                        # id prefix for new seeds (default sd)
# graph = "https://seeds.local/project/sd"   # the project's named graph

[pendant]
# dir = ".seeds/pendant"             # keep the ledger in the repo (mode 1)

[sync]
# remote = "https://quipu.example.org"   # what `sd sync` exchanges with (mode 3)
```

Which combination gives which arrangement is in
[Storage modes](storage-modes.md).

- `store` is a path. Relative paths resolve against the directory that holds
  `.seeds/` (in the project file) or against the user config directory (in the
  user file). `~/` expands to your home directory.
- `url` is an `http://` or `https://` quipu server.
- A file (or the environment) that sets **both** is refused with exit 6.
  Choose one.
- `graph`, when set, must be a plain absolute IRI; anything that could break
  out of the SPARQL it is written into is refused (exit 6).
- Unknown keys are refused too, so a typo such as `stroe` fails loudly instead
  of being ignored.

## Precedence

Highest first. A layer is consulted only when every layer above it says
nothing about that setting.

| # | layer | location keys | other keys |
|---|---|---|---|
| 1 | flags | `--store <path>`, `--quipu <url>` | `--graph` |
| 2 | environment | `SEEDS_QUIPU_STORE`, `SEEDS_QUIPU_URL` | `SEEDS_GRAPH`, `SEEDS_PREFIX`, `SEEDS_ACTOR`, `SEEDS_PENDANT_DIR`, `SEEDS_SYNC_REMOTE`, `SEEDS_QUIPU_TOKEN`, `SEEDS_MAX_WRITE_BYTES`, `SEEDS_MAX_WRITE_CLAUSES` |
| 3 | project file | the nearest `.seeds/config.toml`, walking up from the current directory like git | `[project]`, `[pendant]`, `[sync]`, `token_file` |
| 4 | user file | `$XDG_CONFIG_HOME/seeds/config.toml`, else `~/.config/seeds/config.toml` | the same |
| 5 | default | a local store at `<project>/.seeds/seeds.db` | prefix `sd` |

`<project>` in the default is the directory holding the nearest `.seeds/`
(walking up), or the current directory when there is none.

The store location is **one** choice: the highest layer that names either a
`store` or a `url` decides it. A project file that says `store` wins over a
user file that says `url`; the environment wins over both; a flag wins over
everything.

## A shared server

`url` is a shared, team-wide quipu server, read and written live over HTTP
([mode 2](storage-modes.md#mode-2-a-quipu-server)). Writes send
`Authorization: Bearer <token>` when a token is configured (`SEEDS_QUIPU_TOKEN`
or `[quipu] token_file`). Reads send no bearer by default. To read routed
graphs with a named bearer, set `[quipu] read_token_file` in your user config
or `SEEDS_QUIPU_READ_TOKEN_FILE` to a file containing the read token.
The `/query` and `/resolve` requests retain unsigned read provenance and omit
the signed attestation even when a signing key is configured. Write credentials
and signed writes are unchanged. `sd config` reports only whether the read
credential is configured, never its value.

For a split project on Unix, set `owner_snapshots = true` under `[quipu]`
in a dedicated user config. The default is off. This setting applies to
all remote boards using that config. Whole-board reads use the same owner
head as `--at owner-head` and skip central board projections. The read
bearer needs access to the graph-set cut, the qualified transaction log
and the project family. An unavailable owner or unverified cut fails the
read. For version history, also select the matching `SEEDS_GRAPH_SET_PROFILE`.
Use the returned owner’s `store_id` and `log_epoch` with the version’s
`tx` as `local_tx` when passing a JSON coordinate to `--at`.

Routed graphs currently reject the complete substring contract. Full-text
search reports that limitation and refuses a snapshot fallback; configuring
a read bearer does not remove that search constraint.

### Write provenance

Every write request to the server carries `X-Quipu-Client: seeds` and up to five
provenance headers, filled from the environment, never typed:

| header            | first of                                                                  |
|-------------------|---------------------------------------------------------------------------|
| `X-Quipu-Agent`   | `QUIPU_AGENT`; `SHANTY_AGENT` inside an agent session; `seeds`            |
| `X-Quipu-Harness` | `QUIPU_HARNESS`; `claude` (`CLAUDECODE=1`); `codex` (`CODEX_HOME`); `cli` |
| `X-Quipu-Model`   | `QUIPU_MODEL`; `SHANTY_MODEL`                                             |
| `X-Quipu-Session` | `QUIPU_SESSION`; `CLAUDE_CODE_SESSION_ID`                                 |
| `X-Quipu-Host`    | `QUIPU_HOST`; the machine's hostname                                      |

An agent session is `CLAUDECODE=1` or a set `CODEX_HOME`; outside one,
`SHANTY_AGENT` is ignored. A cron or service running `sd` names itself with
the `QUIPU_*` overrides, e.g. `QUIPU_AGENT=nightly-sync QUIPU_HARNESS=cron`.
A field that cannot be filled is omitted. Values keep only printable ASCII,
at most 128 characters, so no header can be injected.

On reads and writes that send `X-Quipu-Agent`, set `QUIPU_AGENT_CLASS` to
group requests in Quipu metrics, for example `worker-review`. Seeds sends
the class as `X-Quipu-Agent-Class` and leaves the agent and recorded author
unchanged. Seeds takes the text before the first slash, space, tab or line
break, lowercases it, and keeps the first 32 ASCII letters, digits, dots,
underscores or hyphens. If unset, blank or empty after filtering, the header
is omitted. Seeds never infers a class from the agent name.

A configured URL that cannot be reached is **exit 7**, "cannot reach quipu at
…". seeds **never** falls back to a local store when a configured server is
down, because the two would then hold different ledgers.

### Where the token may go

A cloned repository's `.seeds/config.toml` is not yours, so it is not trusted
with your token:

- `token_file`, `read_token_file`, `trusted_hosts` and `allow_plain_http_hosts` are honoured
  only in your **user** config (or `SEEDS_QUIPU_TOKEN_FILE` /
  `SEEDS_QUIPU_TOKEN` / `SEEDS_QUIPU_READ_TOKEN_FILE`); a project file that sets any of them is refused.
- A server URL that came from a **project** file gets your token only if its
  host is in your `trusted_hosts`. A URL you chose (flag, environment, user
  file) always does.
- A token is never sent over plain `http://`, except to localhost or to a
  host your user config lists in `allow_plain_http_hosts`. That list is for a
  server on a network you trust that has no TLS. An entry matches exactly: a
  bare host (`quipu.internal.example`) admits any port on that host, `host:port` admits only
  that port, and nothing is matched by suffix.

### Signed writes: no bearer on the wire

A quipu server that accepts signed writes (`POST /knot`, `/update`, `/episode`)
does not need your bearer at all. `sd key init` makes an Ed25519 key that never
leaves your machine; its public half is registered **once** on the server by
someone else (your lead or a human, never you). After that every write carries
an `x-quipu-attestation` header: a signature over that one request (method,
path, content type, body hash) with a single-use nonce. Nothing in it can be
reused as another request. Use HTTPS or an explicitly trusted local transport.
The destination trust guard still applies to signed evidence; the plain-HTTP
transport refusal covers bearer tokens only. The server records the protected binding principal as authenticated
evidence separately from declared payload metadata.

```toml
# ~/.config/seeds/config.toml (USER config only; sd key init prints these)
[quipu]
signing_key_file = "~/.config/seeds/keys/seeds-myhost-me.key"
signing_session = "seeds-myhost-me"
signing_introducer = "<lead>"
```

- A signed write never also sends the bearer.
- Every signed request is `quipu-write-v2`: the signature names the receiving
  store, so another store that trusts the same key refuses it. **This needs
  quipu `quipu-ai-v0.12.0` or later**, the first release that verifies
  write-v2 and reports `store_id` in `GET /stats`. Against an older quipu every
  signed request is refused until you set `signing_version = "v1-legacy"`. sd reads that
  id from the server's `GET /stats` once, before it signs anything, and refuses
  to connect when `/stats` fails or names no usable `store_id`. It never falls
  back to the audience-free v1 on its own.
- `signing_store_id` pins the store: when it is set, sd refuses a server whose
  `/stats` reports any other id, so a server answering at that URL cannot get
  your key to sign for itself. Leave it unset if one key signs for several
  stores.
- `signing_version = "v1-legacy"` signs the old `quipu-write-v1`, which names no
  server, for a quipu server older than write-v2. It cannot be combined with
  `signing_store_id`. An operator can refuse a session's v1 writes with
  `quipu attest require-v2 <session>`.
- A key is still used only for a server you would send your token to: a URL
  from a project file needs its host in `trusted_hosts`, and a project file
  cannot set any `signing_*` key.
- `/graph/create` is signed too. seeds creates a graph only when the server
  does not already list it (`GET /graphs`). A server too old to accept a signed
  route refuses; the client does not retry that operation with a bearer.
- The key must be registered **with write granted** (`--allow-write`, or
  `quipu attest allow-write <session>` later). A key registered only to trust
  someone's shares is refused with `scope`.
- A refusal says which check failed: `skew` (fix this machine's clock),
  `unbound` (the key is not registered: `sd key show`), `scope` (registered
  without write), `revoked`/`expired`, `replay`, `badsig`.

See [sd key](verbs/key.md). To set up an agent end to end (its own user, its key,
enrollment on the Quipu host, verification and revocation), follow TAMBO's
[agent identity and write access](https://intigraph.github.io/tambo/agents.html#agent-identity-and-write-access)
guide.

## The project id

With no `graph` configured, a project's graph is
`https://seeds.local/project/<prefix>-<id>`, where `<id>` is a random id kept
in `.seeds/project-id`. It is created on the first write (or first use of a
server) and should be **committed**: it is what keeps two repositories that
never set a prefix from sharing one ledger on a shared server. A plain read in
a directory that never wrote creates nothing. A local store that exists
without its project id is refused rather than read as empty.

## CI

Point a job at a throwaway store with the environment, which beats any config
file in the checkout:

```bash
export SEEDS_QUIPU_STORE="$RUNNER_TEMP/seeds.db" SEEDS_ACTOR=ci
sd create "smoke" --silent
```

## Where this lives in the code

Configuration is resolved only in the native CLI (`src/native/config.rs`). The
core never reads a file or an environment variable; it is handed a storage
backend that is already open, which is what keeps it
[wasm-clean](wasm.md). The precedence rules above are unit-tested there, and
end to end in `tests/cli.rs`.


## Key-derived identity profile

`sd identity --json` sends an existing session-attestation signature to the
server's protected `/identity` endpoint. Its principal comes from the enrolled
public-key binding, not `SEEDS_ACTOR`, `USER`, or caller headers. A bearer alone
cannot answer this command. The client checks the returned key ID and session.

Set `require_identity = true` in the **user** `[quipu]` configuration only after
installing the matching server and enrolling that user's own signing key using
the existing introducer. In this profile, writes require a remote signing key;
a local or unkeyed write refuses before opening a store. Signed requests do not
carry caller-declared agent/session headers, and signature refusal never falls
back to a shared bearer.

The **user** `[quipu]` setting `actor_principal_mode` independently controls a
declared `--actor` / `SEEDS_ACTOR` differing from the verified signing principal:

Read the resolved host mode with `sd config get quipu.actor_principal_mode`.

| Mode | Mismatched declared actor |
| --- | --- |
| `off` | Keep the actor without an identity observation. |
| `observe` (default) | Keep the actor, record the mismatch, and warn. |
| `enforce` | Refuse before a destination write. |

A project cannot set this host policy. Unknown mode names refuse configuration.
Enforce also requires an enrolled remote signing key; local and unkeyed writes
refuse before opening a store, even without `require_identity = true`.
In observe and enforce, an omitted actor uses the verified principal. The
signature still authenticates the key principal; a claimed actor is attribution,
not proof that the named agent owns that key. Identity/signature errors remain
errors. Neither a mismatch nor a failed observation counter refuses an observe
write.

Observe stores a cumulative `mismatches_total` and the latest 64 mismatch
attempts in `$XDG_STATE_HOME/seeds/actor-principal.json`, falling back to
`~/.local/state/seeds/actor-principal.json`. Entries contain actor, principal,
verb and time, each bounded to 128 characters. The host lock serializes counter
updates and the file is replaced atomically. Waiting for that lock is bounded
to one second; contention warns UNKNOWN and the write continues. These are attempted writes, not
commit receipts. Counter failure warns `UNKNOWN`, rather than claiming zero.
A deliberately mismatched canary must increment the counter before a zero
mismatch interval can establish anything. Do not turn on enforce for agents
still sharing one host key: enroll individual principals, observe a measured
interval with a daily positive control, then canary enforcement separately.

Signed requests without a bearer retain the same plain-HTTP exposure as 0.6.7.
The bearer-token refusal above is unchanged, including its explicit host
allowlist. Signatures bind the method, path, content type and body; server time
and nonce checks constrain replay, but do not encrypt traffic or bind the
destination. An interceptor can read or relay a captured request within its
validity window. Use a trusted route; moving signed traffic to HTTPS requires
the server write route and client CA trust, rather than a changed client default.

Keep the key in an owner-only regular file owned by the current effective Unix
UID. Symlinks, foreign owners, group/world permissions and oversized files are
refused through the same descriptor used to read the seed. This protects the
file boundary only when agents have **different OS users**; mode 0600 under one
shared user cannot prevent borrowing another agent's key.

Migration order: install compatible binaries; prepare distinct private user
homes; enroll each user's public binding; verify own-key identity, wrong-key,
replay and cross-user refusal; configure required identity; then activate server
key enforcement in the separately reviewed migration window. Preserve the old
configuration and public binding inventory for rollback. Never copy another
agent's private key. Do not enable strict server policy while required clients
still depend on unsigned endpoints. The signed server profile currently covers
read routes and the four audited mutation routes, without URL query strings;
unsupported mutations refuse rather than silently using bearer authentication.

## Private HTTPS trust roots

Set these keys in the **user** config (`$XDG_CONFIG_HOME/seeds/config.toml`,
otherwise `~/.config/seeds/config.toml`):

```toml
[quipu]
url = "https://graph.example.invalid"
ca_file = "roots.pem"
# Optional: exactly 64 lowercase hex digits for the PEM file's SHA-256.
# ca_sha256 = "<reviewed SHA-256 of roots.pem>"
```

`ca_file` is a PEM certificate bundle. A relative path resolves against the
`seeds` directory containing this user config; `~/` resolves against HOME.
Configured roots **replace** built-in roots. TLS chain and hostname verification
remain enabled for all requests, including health, identity attestation,
queries, signed writes and sync. The endpoint must use HTTPS when a CA is set.
Without `ca_file`, the existing default TLS roots remain in use.

A missing/unreadable file, an empty or invalid bundle, or a `ca_sha256` mismatch
is a hard error identifying the configured file. There is no system-root fallback
and no insecure mode. A digest without `ca_file` is refused. These keys are
user-level only: a cloned project's `.seeds/config.toml` cannot change your
trust roots or file digest. There is no CA environment-variable override.
For an isolated job, its protected launcher must carry the reviewed user-config
directory into that job identity and retain the job's own enrolled signing key.

## Comment growth guidance

```toml
[comments]
warn_count = 20
warn_chars = 20000
```

Before adding a comment, warn if either existing count reaches its threshold.
Characters count Unicode scalar values in comment text. Each key resolves from
the project file, then the user file, then the defaults above. Zero means always
warn; thresholds never refuse a write. `sd config list` exposes the resolved
values. After splitting to a linked seed, `sd comments add --quiet-fence`
suppresses the advisory check. See [Keep seeds small](getting-started.md#keep-seeds-small).

## Spend line in `sd show`

Off by default. With no `[spend] query`, `sd show` sends no extra request and
its output is byte for byte what it was.

```toml
[spend]
query = "example_item_spend"   # a stored query on the project's Quipu server
item_param = "workitem"        # its parameter for the item's full IRI (default)
timeout_ms = 500               # 1 to 500 (default 500)
```

Each key resolves from the project file, then the user file, then the default.
A `[spend]` section is unknown to older `sd` releases, which refuse the file:
upgrade every reader of a shared file before you add it, and remove it before
you go back to an older release.

When it is on, `sd show` sends one `POST /ask` for each shown item, with the
item's full IRI, and adds one line:

```text
Spend: 111 input, 222 output, 333 cache-read, 444 cache-write tokens (measured; 3 requests attributed, 0 unattributed in the same sources; window 2026-01-01T01:00:00Z to 2026-01-01T03:00:00Z)
Spend: unavailable (no usage records for this item)
```

- **measured** covers the usage records the server holds for the item in that
  window. It is not a claim about the item's whole lifetime.
- **partial** means the numbers can be too low: some requests in the same
  sources belong to no item, or a source is not known to be complete.
- **unavailable** means there are no numbers, with the reason. It is never
  shown as zero. A single token count the query does not state is `unknown`.

`timeout_ms` is the deadline for all items of one command together. There is no
retry, no redirect, no cache and no write. A failed read never changes the exit
code of `sd show`. No other command reads spend.

The read uses `read_token_file` when one is configured for that server, under
the same transport rules as other reads. It is not signed, so a server that
accepts only signed reads shows as unavailable. So do a local store, `--at`, and
a server that does not report `truncated` in its answer. Proposal mode
(`--mini`) and `--operations-log` show no line.

### What the query must return

One row with `row_kind` `"summary"`, and any number of `"detail"` rows, which
`sd` checks but does not add up. Columns of the summary row:

| column | value |
|---|---|
| `status` | `"measured"` or `"partial"` |
| `attributed_requests` | whole number, at least 1 |
| `unattributed_requests_in_same_sources` | whole number; above 0 only with `"partial"` |
| `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens` | whole number, or unbound when not known |
| `window_start`, `window_end` | RFC 3339 time, or unbound when not known |
| `refused` | bound only when the query refuses to answer |

No row means no records. Any other shape is unavailable (`malformed`). `sd` shows
no price: this contract carries none.
