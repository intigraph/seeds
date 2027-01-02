# Push-backed local reads

On Unix, `sd read-stream --config /absolute/private/reader.json` runs one
resident consumer of the existing Quipu replication applier. Short-lived
`list`, `ready`, `blocked`, and `show` commands can read its private Unix socket.
The existing engine renders each result at one local transaction; source and
local transaction identifiers remain distinct.

One thread applies the source's frames, and two others render reads, so a slow
`ready` holds up neither `show` and `list` nor the applier. See
[Slow reads](#slow-reads).

This is an opt-in transport, not a new tracker. Writes and claims retain the
configured primary backend. Explicit historical `--at` reads retain their
existing path. Configuring this reader does not route other clients or eliminate
polling performed independently by another application.

## Admission packet

Only the user configuration may set `[quipu] read_stream_config` to an absolute
packet path. A project configuration cannot select this transport. The packet
must be a bounded regular file owned by the current UID, with no group or other
permissions. Its JSON fields are:

| Field | Meaning |
|---|---|
| `primary_url`, `graph` | Exact existing authoritative backend URL and board graph |
| `principal` | Operator-admitted registry principal; not a response attestation |
| `replication_credential_file` | Absolute path to a separate private Replicate-only bearer file |
| `store_id`, `log_epoch` | Admitted source identity and epoch |
| `scope_digest`, `policy_digest` | Admitted shared-applier scope and policy |
| `stream_key` | 64 hexadecimal characters encoding the admitted public signing key |
| `manifest` | Absolute path to the private bootstrap manifest |
| `manifest_sha256` | SHA-256 of the admitted manifest bytes |
| `bootstrap` | Absolute path to the private bootstrap SSE frames |
| `socket` | Absolute Unix socket path in a UID-owned private directory |
| `max_freshness_ms` | Required bound, from 1 through 5000 milliseconds |
| `snapshot` | Optional absolute path, in a UID-owned private directory, for the replica's restart image (see below) |
| `graph_set_owner` | Optional, default `false`. `true` says that `store_id` and `log_epoch` are those of a routed [graph-set owner](#follow-a-board-to-a-graph-set-owner) |

These trust inputs must come from the reviewed upstream admission process.
They are not learned from an untrusted response. The manifest must cover the
entire board and its ephemeral graph, without additional context graphs. The
existing applier verifies bootstrap completion, signatures, scope and epoch.
No automatic bootstrap cut, credential registration, or service installation is
performed by this command.

The bootstrap must carry the source's `manifest_signature`, and every
transaction body must carry its signature over session, store, epoch, scope,
frame sequence, source transaction and records digest. The consumer fixes this
bootstrap authority before the first frame, so an unsigned bootstrap, or a
missing, malformed, foreign-key or tampered transaction signature, is refused
without applying facts or advancing the cursor.

Run `sd read-stream --config /absolute/private/reader.json --check` first. It
validates the pinned local inputs without opening a socket or network connection.
This check does not prove live authorization or freshness.

## One reader per socket

Exactly one `sd read-stream` owns a socket at a time. The owner holds an
exclusive `flock` on a private file beside the socket, named after it with
`.lock` (`read.sock.lock`), from before it loads its copy until its process
ends. The kernel frees the lock at every kind of end, also after `SIGKILL`.

A second reader for the same socket exits with code 5 before it loads anything:

```text
sd: sd read-stream: another reader owns this socket (its lock /absolute/private/read.sock.lock is held); nothing was changed
```

This holds while the owner loads, while it serves, and while somebody has moved
the socket path away. The lock must be a regular file of this user without group
or other permissions. A symbolic link is refused. The file is empty, and it stays
after the reader ends. **Do not remove it:** a reader that starts after that
locks a new file and does not see the owner's lock.

An ended reader leaves its socket path behind. The next start replaces it, but
only while it holds the lock and only if the path is a socket of this user on
which nobody answers. Anything else at that path is refused and stays.

Releases before this lock take none, so a free lock does not prove that the path
is free. A socket that answers is therefore never replaced. One case cannot be
seen: a reader of an older release whose socket path was moved away. Do not move
the path of a serving reader.

### Hand over to a new reader

By default a new reader can start only after the old one has ended, and reads are
BUSY while it loads. With `--take-over-within SECONDS` (1 to 86400) it loads
beside the old one instead:

```text
sd read-stream --config /absolute/private/reader.json --take-over-within 600
```

1. It loads its copy, follows the stream and stays current, without the lock and
   without a socket. It answers nobody. It does not write, clean or remove the
   restart image, which still belongs to the old reader.
2. When it is current, and its own start marker is in place where clients can
   read it, it says so once, with its last transaction:
   `sd read-stream: ready to take over: source_tx=… after_ms=… limit_s=…`.
   **Wait for this line, then end the old reader.** The new one never ends it.
3. It takes the lock as soon as it is free. If a reader without a lock still
   answers on the socket, it goes on waiting and looks again every 200 ms. A look
   is not a connection: the old reader does not see it, and a reader that is
   stopped or has a full queue still counts as one that answers.
4. It asks the source for a new proof, and binds the socket only after the source
   has answered. That proof covers everything the old reader can have shown, so no
   client sees an older transaction after a newer one across the switch.
5. It logs `sd read-stream: took over: source_tx=… vacant_ms=…` and serves.

The limit counts from the start of the process and includes the load. If it
passes, the reader exits with code 5, says what it was waiting for, and leaves the
socket, the lock and the old reader's files as they were. The lock file may be
new if the old reader had none.

A start marker (`read.sock.starting`) that a dead start left behind, whole or
not, is replaced. The marker of another live process is left alone, because it
says BUSY only while that process lives. The reader is ready once that marker is
gone: when the old reader has finished loading, or when another waiting reader
has taken over or ended. A marker that is not a private file of this user is left
alone too: the reader is then never ready, and says so when the limit passes.
Remove that marker and start again.

Between the two readers clients get the same BUSY answer as during a start (exit
9), because the new reader has put its start marker in place before. A read that
the old reader had already accepted when it ended is BUSY too, unless the new
reader serves by then. There is no new freshness rule: the 5000 ms bound, the one
retry with its warning and the proofs are unchanged.

The gap is about one round trip for a proof, whatever the size of the copy. Both
readers are in memory while they overlap, so plan for twice the memory of one.
Give both the same packet, or packets that differ only in `snapshot`.

`cargo test --test read_stream_takeover -- --nocapture` runs handovers between
real processes, with 16 clients and a commit every 0.5 s, and prints the gap.
`SEEDS_HANDOVERS` sets the number of handovers, and `SEEDS_PROOF_DELAY_MS` how long
the test source takes to answer a challenge.

### Way back

- Before the old reader ends: stop the new one. Nothing has changed.
- To a release with this option: start the old version with
  `--take-over-within`, wait for its ready line, and end the new reader.
- To an older release: it has no such option, ignores the lock file, and refuses
  to start while the socket path exists. End the new reader, check that no reader
  runs, remove the socket path, and start the old version. Reads are refused until
  it has loaded. While it serves, a newer reader does not take its socket.

## Restart from a snapshot

Replaying the bootstrap cut writes every fact through the shared applier's
guarded write path. That runs at about 10,000 facts per second, so a board of
about 2.1 million facts takes minutes to replay. The socket does not exist
until the replay finishes, so each reader restart is a read outage of that
length. Measured on a synthetic cut of real seed facts:

| Board | Replay the cut | Resume from a snapshot |
|---|---|---|
| 200,000 facts | 12 s | — |
| 1,000,000 facts | 88–98 s | 0.43 s (540 MB image, written in 1.3 s) |

With `snapshot` set, the reader starts serving after bootstrap and schedules
the first image on a worker. After a successful write, the reader waits an hour
and requires newly applied frames before refreshing. Only one write runs at a time.

**The first image** after a full replay has no older image to start from.
The worker copies the live replica with SQLite online backup,
starting with one page and taking up to 64 pages per step. Reads and updates
can contend with one step for SQLite's lock. The worker also flushes the
private temporary file and renames it over the previous image. On Linux it
writes the image's pages to disk and drops them from the page cache every 64
steps (up to 16 MiB), while it does not hold SQLite's lock. Those pages count
towards the reader's cgroup memory limit. Left in the cache, an image larger
than the room left under `MemoryHigh` stalls the copy while it holds the lock,
and every read waits with it.

Every commit to the replica during that copy restarts SQLite's backup from
its first page. The commit comes from another connection than the copy's, so
the backup cannot update the pages it has already copied. Each source transaction is two commits on the
replica: its records, then the coverage frame that follows them. Reads,
challenges and a proof that does not move the watermark commit nothing. On a
busy board, a copy that takes longer than the gap between two source
transactions never finishes. After two restarts, a third restart or
exhaustion of a three-pass page budget abandons the attempt. After a restart
limit the reader retries after 1, 2, 4, 8 and then 15 minutes until a write
succeeds and resets the delay. Other failures wait an hour.

**Every later image is a refresh of the image file**, and never reads the
serving replica's memory. The worker:

1. copies the last image to a private temporary file next to it, in 1 MiB
   chunks, dropping both files' pages from the page cache every 64 MiB;
2. opens that copy in place as a board (`StreamBoard::follow_file_of`), under
   the same guards as a resume: the operator pin, source kind, store, log
   epoch, a signed bootstrap and a committed cursor;
3. opens a stream session of its own from the copy's cursor and applies its
   frames with the same guarded applier, until the copy holds the
   transaction the serving replica had when the refresh started, then drops
   the session. It stops after 5 minutes and keeps what it applied, so an
   old image catches up over several refreshes;
4. closes the board, opens the file again under the same guards and checks
   that it resumes at that cursor, folds the write-ahead log back into the
   file (`journal_mode=DELETE`, the format every image has, which 0.47.0
   reads), flushes it and renames it over the old image.

A commit on the serving replica changes nothing the refresh reads, so a busy
board no longer restarts it. The refresh runs on a thread of the reader, not
a separate process: it needs the pinned packet, the replication credential
and the schedule the reader already holds, and its memory is SQLite's page
cache for a file (at most 32 MB of cache and a 256 MB file mapping), not a
copy of the replica. On Linux the thread lowers its own CPU priority (nice
19) and disk priority (idle class); both are per thread there. Any failure,
a check that refuses, or a frame that ends the lineage leaves the old image
in place and removes the copy and its `-wal`, `-shm` and `.writer-lease`
siblings. If the reader stops in the middle, the old image is untouched and
the next start removes what is left next to it, so there is never a second
large file after a restart. A stream that ends the lineage is handled by the
serving loop as before: it cancels the refresh and removes the image. If the
image is missing, the next write is a copy of the replica again.

A refresh costs one image's worth of disk writes plus the frames applied: at
one refresh an hour, a 4.6 GB image is about 110 GB written a day. The
interval is fixed. An image can therefore be a little over an hour old when a
reader restarts, and the restart replays that gap.

Each completed image contains the facts and cursor of one committed state.
The image format does not change. A failed attempt logs `snapshot not
written`, removes its own temporary file and keeps the previous image.

Run `sd read-stream --config reader.json --status` for the local reader's
snapshot diagnostics as JSON. This uses the private socket even while
disconnected. It gives no assurance of freshness against the server.
The ten-minute log and Prometheus text output report the same sample.
Each gauge name is the field below prefixed with `seeds_push_read_`.

| Field | Meaning |
|---|---|
| `snapshot_age_tx` | Last transaction applied locally minus the saved image's source transaction. **Watch this for restart replay cost.** |
| `snapshot_source_tx` | Source transaction committed in the saved image. |
| `snapshot_age_s` | Seconds since the saved file's last modification. A recent partial refresh can still leave many transactions to replay. |
| `snapshot_last_success_seconds` | Unix time in seconds of the last successful image write, taken from that file's modification time. |
| `snapshot_failed_writes` | Failed attempts since the last successful write, or since startup before the first image. |

A missing or unrecognized image gives unknown ages, transaction and write
time (`null` in JSON, `UNKNOWN` in the log, `NaN` in gauges). A saved cursor
ahead of the local reader also gives unknown lag. The reader recovers the
cursor and time on restart. It saves the failure count in the image's
`user.seeds.snapshot_failed_writes` extended attribute. Where attributes
cannot be saved or are stripped during copying, the count starts over on
restart. The log counters `snapshot_attempts` and `snapshot_restart_limits`
cover the current process.

For example, alert when `seeds_push_read_snapshot_age_tx > 50000` holds
for two hours, choosing the threshold from the replay budget. Also alert
when `time() - seeds_push_read_snapshot_last_success_seconds > 10800`
on an active reader. An idle reader can legitimately skip writes. Monitor
missing or NaN samples separately because threshold comparisons miss them.

Shutdown cancels the worker without joining it. Ending the lineage cancels
publication and removes the previous image too.

Each attempt needs disk space for a second image alongside the first.
Memory includes a worker stack and the destination's SQLite page cache.
The worker never allocates a second full image in RAM.
The completion log gives backup calls (`steps`, 0 for a refresh), elapsed
time (`ms`) and the longest gap between loop passes during the write
(`max_pause_us`). That gap includes other loop work and scheduling delays.
A refresh adds its time (`refresh_ms`), the source transactions it applied
(`txs`) and the bytes it wrote (`bytes`; on Linux the thread's own write
count, elsewhere the size of the copy).

Every 10 minutes the reader also logs two `loop_gap` lines, one for passes
with an image write running (`image_write=true`) and one for all others.
Each covers the time since the previous report:

- `max_us` is the longest gap between passes. A read or a proof that arrives
  during it waits that long for the loop.
- `max_answering_us`, `answers` and `answering_us` count replies that the loop's
  own thread rendered. They stay 0 while the render threads answer, and then
  the `render_lane` lines have the replies ([Slow reads](#slow-reads)). Without
  them, `max_answering_us` close to `max_us` says that a slow read caused the
  gap, and `answering_us` over `answers` is the mean cost of a read.

In one Linux run of the ignored `snapshot_peak_memory` test, a small signed
replica padded with SQLite pages produced a 3.29 GiB image in 19.8 s.
The test completed 2,522 uncached board reads with a longest loop gap of
197 ms. Peak process RSS was 3.58 GiB, 3.1 MiB above the pre-write RSS.
This measures the copy cost. Allow separately for real board queries, stream
buffers and filesystem cache when sizing a reader with a 10 GiB limit.

A restart opens the image and resumes the signed stream from the image's own cursor. It replays the
cut only when there is no usable image. Reads stay refused until a fresh signed
proof arrives, just as after a bootstrap. The startup log line
`sd read-stream: replay_load source=snapshot|bootstrap ms=… source_tx=…`
says which path ran and how long it took.

The image has the same trust as the packet. It must be a private regular file
owned by this UID, and symlinks are never followed. It resumes only under the
exact pin it was written under: stream key, source, epoch, scope, policy and
manifest hash, all checked against the applier's persisted admission. The image
also carries its source kind, so an image of the server's own store never
resumes under a `graph_set_owner` packet, and the other way round. An image from
a release before that setting is one of the server's own store. It also
needs a committed bootstrap at or past the pinned watermark. If any of these
checks fail, the reader logs the reason, replays the pinned cut and writes a
fresh image. A signed rebootstrap, revocation or epoch end on the stream
deletes the image, so a restart never resumes a lineage the source has ended.
One signed end keeps it: graphs that [moved to another
owner](#when-the-source-moves) do not end the old store's log. The kept image is
still [not a way back](#go-back-to-the-old-store) after the server returns them.
Pinning a new cut therefore never needs the old image removed by hand. A
chunked source transaction is buffered outside the store until its commit
barrier, so no image holds part of one; the resumed stream replays it from the
image's cursor.

The image is copied between the in-memory replica and the file page by page,
with SQLite's online backup API, in both directions. It never passes through
one buffer, so its size is not bounded by SQLite's limit on a single
allocation (about 2 GiB), and loading it does not hold it twice in memory.

`--check` always validates the pinned bootstrap and ignores the snapshot.

### Routine version upgrades

Keep the old reader serving while you check a restart image with the target
binary. Default to a checked snapshot for a version change with the same
packet and pin. Budget **seconds for resume and a fresh proof, plus the
remaining catch-up time**. Estimate that time as the transaction gap divided
by the measured replay rate for similar writes. Allow for service restart
and head movement too. Reads are unavailable from stop until the new reader
has a fresh signed proof. A socket alone does not signal readiness.

1. Prefer the serving reader's refreshed snapshot under the same pin. It
   refreshes at most once an hour after frames arrive. Check its
   actual lag just before the upgrade with the command below, using the
   configured snapshot path as the image argument. Preserve the image and
   its private directory across package replacement.
2. If you need to build an image, run the offline staging step below while
   the old reader serves. A deployment lane with `--seeds-snapshot-stage`
   can do this when the pin is recent enough. It cannot advance an old pin
   to the live head. Check the staged file before installing it and avoid
   replacing a newer snapshot with an older one.
3. Choose `--max-lag-tx` from the outage budget and measured rate. On
   refusal or UNKNOWN, leave the old reader up. Wait for a refresh or
   prepare a newer signed cut and repeat the check. Only after a pass,
   stop the reader, install the checked image if staged, upgrade and start.
   Verify `replay_load source=snapshot` and a successful fresh board read.
   Keep the previous binary, packet and compatible image for rollback.

Without a usable image, plan a maintenance window of **minutes** for the
full cut plus catch-up. A rollback that cannot resume its image costs
another replay. Offline staging prepares a file. To load the new reader before
the old one stops, use a [handover](#hand-over-to-a-new-reader).

During sustained catch-up the source polls pages before draining its
eight pending challenges. At a 1.5 s cadence the ninth challenge can get
HTTP 429 after 12 s. The reader keeps applying transactions through that
response while making progress. A committed transaction resets the next
disconnect wait to 0.5–1 s. Repeated failures without progress still back
off up to 60 s. A busy reply never proves freshness.

### Stage the image offline

The first start with `snapshot` set still replays the whole cut, and a cut that
replays close to the readiness ceiling can fail that start. To avoid that,
build the image beside the serving reader instead:

```text
sd read-stream --config /absolute/private/reader.json --write-snapshot /absolute/private/staging/replica.snapshot
```

`--write-snapshot` loads the packet, replays the pinned cut in full (it never
reads an existing image) and writes the image to a temporary file it creates
exclusively in the staged directory. It drops the replica, resumes that image
under the same pin and checks that its cursor equals the bootstrap's. Only then
does it publish the image to the staged path with `link()`, which never
replaces an existing file. It opens no stream, socket or network connection and
reads no credential, so it can run on a copy of the same pinned cut while the
reader serves. On any error (a write error, an image that does not resume, or a
file that appeared at the staged path meanwhile) it exits non-zero and nothing
is published; only its own temporary file is removed, and if that removal
fails the error says so. The output reports `replay_ms`, `write_ms`, `bytes`
and `source_tx`. If the image was published and verified but its temporary
file could not be removed, the command exits 1 with `"published": true` and
`temp_left` naming the file and the error: the image is usable, and the
leftover file is removed by hand. Its error code is
`SNAPSHOT_PUBLISHED_CLEANUP_FAILED` with category `PARTIAL`. A run that failed
before publication and also left its temporary file behind exits non-zero with
`SNAPSHOT_UNPUBLISHED_CLEANUP_FAILED`. A `--result-json` failure carries no
paths or OS text, so those codes are how automation tells the two apart.

Writes never remove a file they did not create, so a crash (of the reader's
own refresh or of `--write-snapshot`) can leave a temporary file next to the
image, named `.<image name>.<pid>.<nanoseconds>.<n>.tmp`. Nothing reads it.
Remove it by hand once no process with that pid is running.

The staged path must be absolute, in a directory private to this UID, and must
not exist yet (no file, directory or symlink, even dangling). It must not name
any input the command reads or the reader serves from: the packet, manifest,
bootstrap, credential file, socket or the active `snapshot` image, however the
path is spelled. It cannot be combined with `--check`. The packet's socket and
active `snapshot` directories need not exist yet, since the command reads
neither; the serving start and `--check` still require them, and a missing one
is refused by name (`socket parent`, `snapshot parent` or, for the staged path,
`staged snapshot parent`) without its path.

To use the image, install it at the packet's `snapshot` path (a private 0600
file owned by the reader's UID) before the reader starts. That start logs `replay_load source=snapshot`.

### Check a staged image before installing it

A resumed reader must obtain a fresh proof. It catches up through the signed stream
from its own `source_tx`, so the further it lags the live head, the longer that
catch-up. The reader itself cannot refuse an old image at start: its only
fallback is the pinned bootstrap cut, which is older still. Check the staged
image before installing it instead:

```text
sd read-stream --config /absolute/private/reader.json --check-snapshot /absolute/private/staging/replica.snapshot --max-lag-tx 50000
```

`--check-snapshot` resumes the staged image offline under the packet's pin to
read its `source_tx`. Like any resume, this holds the image in memory. It then
asks the serving reader for the live head over the packet's private socket. The
query is `ASK {}`, which reads no facts, so its cost does not grow with the
board, and readers of earlier versions answer it too. The answer is accepted
only under the packet's exact binding and within its freshness bound. The check
refuses, exiting non-zero, when the head minus the image's `source_tx` exceeds
`--max-lag-tx`; then re-stage the image. A head that cannot be read (no serving
reader, another binding, a stale reply, or a reader refusal) is `UNKNOWN` and
never a pass. If the image is replaced while it is checked, for example by the
serving reader's own periodic write, the check starts again once with the new
image. A second replacement is `UNKNOWN`. The command writes, moves and installs
nothing, and it reports `image_source_tx`, `head_source_tx` and `lag_tx`.

The bound is a flag rather than a packet key because readers refuse unknown
packet keys, including an older reader you may roll back to. It is in
transactions because a reader reply carries no source commit time. To bound
the catch-up time, divide by a measured catch-up rate.

An image written by `--write-snapshot` is always at the pinned cut's
`source_tx`, so its lag is the pin's age. If the lag is too large, cut a newer
pin, not a newer image of the same pin.

## Follow a board to a graph-set owner

A server can move the board graphs out of its own store into a graph-set owner.
The owner is another store: it has its own `store_id`, its own `log_epoch` and
its own transaction numbers. A cursor of one store means nothing in the other,
so a reader does not cross over by itself. It needs a new signed copy, a new
packet and one restart.

With `"graph_set_owner": true` the reader resumes its stream with
`owner_cursor`, made from the packet's `store_id` and `log_epoch` and the last
transaction it holds, and never sends `since`. Without the setting the request
is the same as in earlier releases. Releases before this setting refuse a packet
that has it.

### When the source moves

The reader refuses every board read at once, with the reason code
`source_moved`, when the source says one of these things:

- the graphs now belong to another owner, or no longer to the admitted one;
- the store is not the admitted store;
- the log epoch is not the admitted epoch.

Only the source's own statement counts: a signed stream frame, or the refusal
that names the change, with HTTP 400 on the stream request or 409 on a
challenge.

One more answer has its own reason code, `new_copy_needed`: HTTP 409 on the
stream request with the code `member_migration_boundary`. The graphs moved between
stores after the reader's copy was made, and the source does not continue from it.
Waiting does not help. Only this exact code counts. Any other 409 has the same
effect as before.

The reader logs each change once, and never shows the text of the source's answer.

A stream that just ends, a timeout, a lost grant or any other error is not
evidence of a move. The reader then drops its proofs, refuses with
`freshness_unknown` and reconnects with backoff, as before.

A moved source is not a network failure. The reader asks again every 30 to 60
seconds, without backoff and without another read path. Reads start again only
after the admitted source answers a new challenge with a signed proof:

- After a move of graphs that the server took back, that proof does not come. The
  reader's cursor is from before the move, and the server refuses to continue
  from it. The reason code changes to `new_copy_needed` at the next request, and
  the reads stay refused until you [start the reader from a new
  copy](#go-back-to-the-old-store). The reader does not make that copy itself.
- After a signed change of store or epoch, this replica has ended and its image
  is deleted. If the admitted source returns, the refusal says so and asks for a
  restart, which replays the pinned bootstrap. The reader stops asking then.

### Prepare the switch

Do steps 1 to 4 while the old reader runs. It serves until the source moves the
graphs, and refuses with `source_moved` from then on. It never serves the old
board as the current one.

1. Get the owner's first copy: `POST /share/asof` with `"owner_cut": true` for
   the board graph and its ephemeral graph. The response is the new bootstrap,
   and the `manifest` in its first frame is the new manifest. Admit both through
   the same review as any other pin. Store them under new names. Do not
   overwrite the old manifest and bootstrap.
2. Write a new packet beside the old one. Keep `primary_url`, `graph`,
   `principal` and `socket`. Take `store_id` and `log_epoch` from the manifest's
   `source`, and the digests from the manifest. Set `"graph_set_owner": true`.
   Give `snapshot` a new path, or the new reader replaces the old image.
3. Check the copy and build its image. Neither command opens the network or the
   socket:

   ```text
   sd read-stream --config /absolute/private/owner.json --check
   sd read-stream --config /absolute/private/owner.json --write-snapshot /absolute/private/staging/owner.snapshot
   ```

   The reported `source_tx` must equal the manifest's `watermark_tx`. Install
   the image at the new packet's `snapshot` path.
   `--check-snapshot` cannot help here: the old reader counts the transactions
   of another store, so the answer is `UNKNOWN`. The new reader must catch up on
   all owner writes since the copy, so use a recent one.
4. Keep the old packet, manifest, bootstrap and a copy of the old image until the
   new reader works. They are still good if the server does not move the graphs
   after all. After the move they are evidence, not a way back: [going
   back](#go-back-to-the-old-store) needs a new copy.
5. Restart once. Stop the old reader, retire its socket, put the new packet at
   the path that `read_stream_config` names, and start the reader. Check the log
   for `replay_load source=snapshot`, then make a board read.

Clients read the same packet. Between the two halves of step 5 a client with the
new packet refuses a reply from the old reader, and the other way round.

### Go back to the old store

After the graphs have moved, going back needs one new copy, a new packet and one
restart, the same as the switch did. The retained packet and image do not work.

1. Let the server give the graphs back to the old store first, and wait until that
   is complete. From then on the owner's packet gets `source_moved`.
2. Stop the reader and retire its socket.
3. Make one new copy of the board from the server that has the graphs now, and
   write a new packet for it. Follow steps 1 and 2 of [Prepare the
   switch](#prepare-the-switch), with two differences: send `POST /share/asof`
   without `owner_cut`, and leave `graph_set_owner` out of the packet. Use new
   names for the manifest, the bootstrap and the `snapshot` path.
4. Check the new packet. This replays the whole copy, but opens no network
   connection and no socket:

   ```text
   sd read-stream --config /absolute/private/returned.json --check
   ```

5. Put the new packet at the path that `read_stream_config` names, and start the
   reader. It replays the copy again, logs `replay_load source=bootstrap` and
   writes a new image later. If that replay can exceed the start limit of your
   service, [stage the image offline](#stage-the-image-offline) first.
6. Make a board read. The reader is ready when the read succeeds, not when the
   socket exists.

**Board reads through the reader are not available from the switch back until the
new reader is ready.** You cannot prepare the copy earlier to shorten this. Before
the server gives the graphs back, the old store has only the board as it was at the
move, and the server refuses to continue from a copy of that too. Expect minutes.
The time grows with the size of the board: the copy, the check and the start each
go through all of it.

**The server refuses the old packet and the old image, and this is not a fault.**
Both continue from a position before the move. The server answers their stream
request with HTTP 409 and the code `member_migration_boundary`, because the old
copy does not have the writes made on the owner. The new copy has them: the server
writes them into the old store when it gives the graphs back.

With the old packet:

- `--check` still passes, because it does not ask the server;
- a start can still log `replay_load source=snapshot`;
- every board read is refused with `new_copy_needed`, and the reader logs this
  once. A reader that has run since before the move says `source_moved` first, and
  `new_copy_needed` after its next request, 30 to 60 seconds later at most.
  Waiting longer does not help: do steps 2 to 6.

Releases before this reason code refuse with `freshness_unknown` or
`source_moved` instead. The way back is the same.

Keep the retained packet, manifest, bootstrap and image until the new reader works.
They are evidence of the board before the move, not a way back.

## Read-only projection queries

`sd read-stream-query` accepts a JSON object with one `query` string on stdin
and requires the same user-level reader packet. It uses the same private socket
and proof validation. It does not open another backend. Only SELECT and ASK
queries are admitted, with parsed graph patterns restricted to constant names
of the board and ephemeral graphs. ROOT reads, variable graph names, external
services, dataset/BASE overrides, updates and unsupported algebra refuse. Scope
checks descend into EXISTS, filters, ordering and aggregates. Query time and
intermediate rows are bounded; a budget failure refuses rather than returning
a truncated empty answer. JSON results retain full term values.

### Opt into RDF terms

A query alone keeps the legacy IPC v1 representation. To request v2, include
`"term_format":"rdf-terms-v2"` beside `query`. The reader returns the
`quipu.query/rdf-terms-v2` contract within the existing proof envelope.
SELECT rows include every declared column, with null for unbound cells.
URI and blank node cells have a type and value. Literal cells also carry
a datatype and language literals carry `xml:lang`. Blank node labels are
local to the response. ASK returns a boolean result. The maximum v2 result
size is 1 MiB and the row limit is 10,000.

Upgrade the reader and CLI first. Verify both with an explicit v2 request
and check the response contract before selecting this route. A refusal,
missing capability or version mismatch means the answer is unknown. Never
retry a failed v2 read through another representation. To roll back, restore
the previous explicit reader configuration before downgrading either peer.
The same graph restrictions apply and primary profiling remains unavailable.

The supported scope is the board graph and its ephemeral graph, named as
constants. A v2 query that reaches the default (ROOT) graph, another graph or a
variable graph refuses as `UNKNOWN`; it never returns an empty result. Cells are
not reinterpreted: an IRI and a string with the same text stay distinct, and a
typed literal keeps its datatype and lexical form (`"007"^^xsd:integer` stays
`007`). For the same query at the same cut, the reader's v2 bytes equal the
primary store's v2 serialization, so item and context readers can switch the
push route on or off without a change in output. The client accepts a reply
only when its version and its `contract` both match the request. A legacy reply,
or a reply under another contract, refuses.

## Live behavior and recovery

The consumer uses only its separate Replicate-only bearer file for fixed
replication endpoints. It rereads this private, bounded regular file on every
operation; removal, rotation or malformed content never reuses cached bytes.
Ordinary read/write tokens and signing keys are never consulted. The server
registry authenticates the request principal; the packet principal is an
operator admission input, not a client response attestation. Source signing
key, epoch, scope and policy pins are separately required. Signed
challenges establish a freshness bound; a heartbeat alone cannot establish it.
The consumer issues at most one challenge every two seconds. This control
traffic is distinct from board queries or watermark polling.

A missing, stale, disconnected, mismatched or corrupt projection is reported as
`UNKNOWN`, never as an empty board. A fresh complete view preserves the
ordinary missing-seed exit code 3 and JSON error; lack of a valid projection
proof still refuses UNKNOWN rather than proving absence. The local client charges IPC elapsed time
against the proof budget. Configured head reads do not silently fall back to
primary polling; the one exception is explicit and documented below
(closed-inclusive lists go to the primary). Other board bindings refuse rather than reuse this projection.

When a validated reader reply exceeds `max_freshness_ms` only after the
client charges the full round trip, the client records a warning and retries
once through the same admitted reader. If the second valid reply also exceeds
the cap, it returns that read with both measured warnings. Warnings include the
cap, reader bound, wait, and source/local transactions; the returned read still
reports its measured freshness. JSON stdout is unchanged. Binding mismatches,
invalid packets, transport failures and reader refusals still fail; this retry
never polls the primary or accepts an unproved projection.

### Waiting for freshness

A read that arrives without freshness headroom waits for a new proof instead
of being refused at once. Under a write burst the proof arrives behind the
writes, and the replica catches up in seconds rather than in under one. The
wait is bounded: `SEEDS_READ_PARK_MS`, then user `[quipu] read_park_ms`,
default 5000 ms, at most 10000 ms, `0` for no wait. A parked read is
re-checked when the replica applies a frame, when the stream drops, and at
its deadline, and the reader keeps issuing rate-limited challenges while
reads wait. A release is bounded: one pass hands at most 8 parked reads, oldest
first, to the render threads, and then goes back to applying frames. Without
render threads ([Slow reads](#slow-reads)) the pass renders them itself, and
also stops after 250 ms of render time (at least one read). Up to 64 reads park at once; past that a read is answered
without waiting. At the deadline the read is answered as before and refuses if it
is still not fresh, naming the wait, the staleness bound, the last frame's age
and the source and local cursors. Time spent parked is not staleness of the
cut answered after it: the reader reports how long it held the request, and
the client charges its bound plus only the rest of its round trip against
`max_freshness_ms` (aegis-az3d.2). The hold is timed from when the reader
accepts the connection, so work the reader did earlier in the same pass is
never counted. A read that did not park reports no hold and is charged its
whole round trip. Its reported bound is measured at render start, so the
client charges rendering exactly once. The reader still checks the bound after
rendering against the same cap before sending a successful reply. Older readers
that report a post-render bound without a hold remain conservatively charged.

The reader waits a caller's `read_park_ms` only up to its own. A caller that
sends none waits the default, so a reader configured longer cannot outlast
that caller's reply timeout (the park plus 2 s). Mixed versions: an older
client still decodes an unparked reply, because the hold field is left out.
A parked reply carries it, which an older client refuses. An older client
gives up after 2 s anyway, and it would charge the park as staleness, so it
refuses that read either way. Restart the reader after upgrading `sd`.

A bounded closed-inclusive list (`sd list --all`, `sd list --status closed`,
any `--limit` but 0) is served by the primary, not the reader. Its render on a
production board outran the client's IO timeout, so every such read was
refused, and every `show` and `list` behind it would wait for that render. `--limit 0` stays on the reader and refuses there.

The socket is create-only. The consumer never removes or adopts a pre-existing
socket, and retains its socket after termination. Recovery must stop the old
consumer and deliberately retire its socket through the normal supervised
operator procedure before starting a replacement. A stream failure invalidates
freshness at once; the reader then reconnects with backoff, from its committed
cursor. Removing the opt-in
user setting through the normal configuration procedure restores ordinary
primary reads. Keep installation, authorization and measured traffic acceptance
separate from source and local fixture checks.

## Slow reads

The reader has three threads for reads. The loop owns the socket, the applier
and the only writable connection to the replica. Two render threads each own a
read-only connection:

| Thread | Commands |
|---|---|
| `short` | `show`, `list` |
| `long` | `ready`, `blocked`, `read-stream-query` |

A render can therefore take long without delaying a commit, a proof or a read
of the other thread. Reads of the same thread still wait for one another. At
most 64 wait for each thread; the next is refused at once. A read whose client
has already given up is refused without being rendered. So is a read that still
waits when the reader ends.

**One answer is one state.** The replica is a database in WAL mode. A render
holds one read transaction, and SQLite shows that transaction the same
committed state to its end, whatever the applier commits meanwhile. The thread
takes the local head, the source transaction and the source identity in one
statement, and renders only when its transaction is at that same head. The
source transaction commits together with its facts, so the number in the reply
always belongs to the facts in it.

**No answer is older than its bound.** After each pass the loop posts the
latest proof the applier has accepted. A render thread takes that proof first
and opens its transaction after, so its state holds everything the proof
covers. The bound is the age of the proof at the end of the render, checked
against the freshness limit as before. A slow `ready` past the limit is refused,
not answered late. A clock discontinuity, a source that moves or a log that
ends during a render withdraws the proof, and the read is refused.

**Typed links stay with their request.** Each thread answers one request at a
time. The client's typed Directive links are set for that request and removed
when it ends.

On Linux the replica is a file in `/dev/shm`. The reader makes it in a private
directory, opens every connection and then removes the name, so no other
process can open it and the memory is free again however the reader ends. A
reader that is killed while it starts can leave a directory `sd-replica-…`
there, which the next start removes.

The start asks for room for the most that the replica and its write-ahead log
take together: one and a half times the replica, and 128 MiB, the
[bound of the log](#the-write-ahead-log). The
replica is as large as the snapshot, or about five times the bootstrap cut. The
limit of the process for one file (`RLIMIT_FSIZE`) counts as well. Filling the
replica never takes more than that. A snapshot is copied in with no journal. A
bootstrap is one transaction, and in WAL mode all of it would be in the log
before it reached the file, so the memory would hold the replica twice. The
reader therefore builds it with a rollback journal, which stays almost empty for
a new database, and opens it in WAL mode when it is complete.

Without that room, without `/dev/shm`, or if the file system gets full while the
replica is built, nothing of it is left behind. The reader then keeps the replica
in its own memory, and one thread applies frames and renders, as versions before
this one did. The start log says which:

```text
sd read-stream: reads are rendered beside the applier, on a shared in-memory replica
sd read-stream: no room for a shared in-memory replica: one thread applies frames and renders reads
```

**A write that fails ends the reader.** When the file system is full, a commit
can fail and leave the applier's connection inside its transaction. Later
transactions would then seem to be applied, while the render threads still read
the old state. So the applier's word is not enough: after every frame another
connection must see the committed cursor. The cursor of the reader is never past
the last commit, in memory or in a restart image. [What can
fail](#what-can-fail) has every other case.

This does not make `ready` itself faster. It only keeps one slow `ready` from
holding up `show`, `list` and the applier.

### The write-ahead log

The log is memory too. SQLite can use it again from its start only at a moment
when no read needs it, and reads that overlap never leave such a moment. So the
reader makes one. The log has a bound of 128 MiB:

| Size | What happens |
|---|---|
| above 64 MiB | The render threads make a moment without a read, and the log is emptied. |
| above 96 MiB | The applier also takes no more transactions until the log is empty. |
| 96 to 128 MiB | Room for the one transaction that passes 96 MiB. |

Only one transaction that alone writes more than 32 MiB of log can pass the
bound, by what it writes more.

**How long a read waits for this.** First only the `long` thread stops. Its next
reads wait behind the running one anyway, and `show` and `list` go on. When that
read is done, the `short` thread stops too, and the log is emptied as soon as
nobody reads. So a `ready` waits for the rest of one `show` or `list`, and a
`show` waits for the log to be emptied, never for a `ready`. No read waits longer
than about 500 ms for it, and then it goes on. The wait is part of the answer: it
counts in the freshness limit of 5 s, and a read that gets too old by it is
refused.

**A read that runs very long** keeps the log from being emptied. If it still runs
when the log reaches 96 MiB, the applier waits, and the proofs wait with the
transactions. Reads are answered from the last state until it is 5 s old, and
then refused. When the slow read ends, the log is emptied and the applier
continues where it stopped. Nothing is lost. The reader logs both moments:

```text
sd read-stream: the replica's log is full; the applier waits until it is emptied
sd read-stream: the replica's log is empty again after 1840 ms
```

This has a limit too: after 60 s the reader ends.

Every ten minutes each render thread logs its answers, the longest time a read
waited for it, the longest time one answer took, and how many reads waited for
the log and how long. Another line has the size of the replica, in pages of
usually 4 KiB, and of its log, the most that the log had, how often it was
emptied between reads and the longest time the applier waited for that.

```text
sd read-stream: render_lane=short answers=812 max_wait_ms=14 max_answer_ms=96 log_waits=2 median_log_wait_ms=31 max_log_wait_ms=31
sd read-stream: render_lane=long answers=133 max_wait_ms=611 max_answer_ms=702 log_waits=3 median_log_wait_ms=44 max_log_wait_ms=58
sd read-stream: shared_replica pages=1003520 log_bytes=4931640 max_log_bytes=68214112 log_emptied=3 max_applier_wait_ms=0
```

### What can fail

There is one rule for the replica, its log and its connections. **What is busy may
be so for a limited time. Every other error, and a wait past its limit, ends the
reader.** Nothing is repaired in place. The reader refuses the reads it still has,
and the error it ends with names the cause:

```text
sd: push read UNKNOWN: the replica's write-ahead log cannot be written back: disk I/O error; no primary polling fallback
```

The next start builds the replica again, so run the reader under a supervisor that
restarts it. Until then every read is refused.

So each case has one of three ends. *Goes on*: the answers stay right. *Recovers*:
reads are refused for a limited time, and then it goes on by itself. *Ends*: as
above.

| What fails or waits | How it is noticed | What readers get | End, and how long at most |
|---|---|---|---|
| **Start:** no room, no directory, a connection that does not open, a file system that gets full | the call's error | answers from one thread | Goes on, without render threads |
| The restart image stays locked | SQLite waits 5 s for each try | nothing yet | Goes on with the bootstrap cut, after two tries |
| A render thread does not start | the call's error | nothing yet | Ends at once |
| **Write:** a write, a commit or a rollback fails | the applier's error, or the cursor is not there for the other connection | refusals | Ends in the same pass of the loop |
| The applier's `Ok` without a commit | the cursor is not there | refusals | Ends in the same pass |
| The write lock stays busy | SQLite waits 5 s | answers until the proof is 5 s old, then refusals | Ends after 5 s |
| The connection that checks the cursor cannot read | its error counts as "not there" | refusals | Ends in the same pass; if it is busy, after 5 s |
| **Log:** SQLite's own write-back after a commit fails | not at once; the log grows | right answers, because the log has the state | Goes on up to 64 MiB, then the next line |
| The log cannot be written back or cut off | the error of the checkpoint | refusals | Ends at the first try, above 64 MiB |
| The log is busy: a read or an image copy uses it | the checkpoint says so | a wait of 500 ms at most; above 96 MiB answers until the proof is 5 s old, then refusals | Recovers when it is free; ends after 60 s above 96 MiB |
| The log is being emptied | nothing fails | a read that begins meanwhile waits for it | Goes on after one copy inside memory, of the log's size at most |
| The size of the log cannot be read | the error of the call | refusals | Ends in the same pass |
| **Read:** a render thread cannot read the cursor or begin a transaction | its error; if busy, after 5 s | that read is refused with the cause | Ends in the next pass |
| The database fails during a render (I/O, damage, no room for a temporary file, busy for 5 s) | the error's fixed text | that read is refused with the cause | Ends in the next pass |
| A read asks for something that SQLite refuses, or runs into its own deadline | the error | that read is refused | Goes on |
| Commits come faster than a read can find a state | 64 tries | that read is refused | Recovers with the next read |
| A read takes longer than 5 s | the age of its proof | that read is refused; its thread's next reads wait for it | Recovers when it ends; ends after 60 s |
| A render thread dies | the loop looks at each pass | refusals | Ends in the next pass |
| **Queue:** 64 reads wait for a thread | the queue is full | the next one is refused at once | Recovers when one is taken |
| No fresh proof comes | the age of the last one | a wait of `read_park_ms`, then a refusal | Recovers with the next proof |
| A client does not take its answer | the socket's limit | that client gets nothing more | Goes on after 2 s without progress |
| The clock jumps, or the host slept | both clocks are compared | refusals, also for a running read | Recovers with the next proof |
| **End:** a read still runs when the reader ends | the loop waits for its thread | that read is refused if it took too long | Ends after 5 s at most |
| A restart image cannot be copied or written | the copy's error | right answers | Goes on with the older image, and tries again later |

Only the system itself can end the reader without a cause in its log, for example
when the service reaches its memory limit.

With one thread and no shared replica, there is no log and no render thread. The
lines on writes, the proof, the clock and the image hold there too. A slow read
holds up the others, as in versions before this one.

## Memory

The consumer holds the whole scoped board as an in-memory replica. A replica in
`/dev/shm` is shared memory: it counts towards the service's memory limit as
before, but `rss_kb` below holds only the part that is mapped, so read its size
from the `shared_replica` line. Each render thread adds a page cache of at most
32 MB and its own caches of terms and answers. The figures below are from
versions that kept the replica in the process, where the
resident set is large from the start: a `--check` bootstrap of a board of
about two million facts peaks at about 3.4 GB before any stream traffic. That
cost is the replica, not a leak. Measure growth from the first stats line
after start, never from zero: dividing the resident set by uptime reports
the bootstrap as hourly growth. Every ten minutes the consumer logs its
challenge counters and its own `rss_kb`, `data_kb` and `swap_kb` (from
`/proc/self/status`; `?` where a field is unreadable), so a growth claim is
read from its log. Applied transactions add versioned facts, so slow growth
under write traffic is expected; a bootstrap cut that has aged also means
every restart replays the stream since that cut.

A served reader reaches its working size within its first twenty minutes and
stays there. On one host, with swap off for the service and a bootstrap cut
about a week old, the service manager's recorded memory peak per run did not
follow uptime: 4.9 GB after 20 minutes, 4.6 GB after 24 minutes, 4.8 GB
after 5 h 45 min, 4.9 GB after 17 h 16 min, 5.1 GB after 21 h 31 min. A
run 12 h old held 4.76 GB resident, 11 MB below its own high-water mark, and
a later 55-minute run's own stats line held `rss_kb` between 3 756 624 and
3 760 884. A leak of hundreds of MB per hour would have reached the service's
memory cap inside a day. When the
reader's pages land in swap and reads slow down, the cause is host swap
pressure, so keep the service out of swap and size its memory cap for the
replica held resident. Refreshing an aged bootstrap cut shortens the replay
at start; it is not a fix for growth.

### Freshness bound histograms

The periodic reader metrics log exports `seeds_push_read_freshness_ms` in
Prometheus histogram text format, with fixed `phase` and `outcome` labels.
Outcomes are `ok` and `refused`. Phases are `send_to_receive`,
`receive_to_reply`, and `total`. The two component sums equal the total bound:
the first starts at the verified challenge send time and ends when its answer
frame is parsed from the stream; the second includes the local frame queue,
apply, proof age, and rendering through the reader's reply freshness check.
Socket encoding/write time remains in the separate `send_ms` diagnostic.
These observations do not claim source commit, server emission, or server
queue timings: the stream does not carry those timestamps.

Every read with an attributable verified bound increments the histograms,
including refusals and fast reads. Reads without a verified bound cannot be
timed and are counted by the existing refusal counters instead. Refusal details
include `dominant_phase` (or `unknown` when no bound can be attributed).
Histogram counts are cumulative since reader startup; finite buckets are
10, 50, 100, 500, 1000, 2500, 5000, and 10000 milliseconds, plus infinity.
The freshness cap and fail-closed behavior are unchanged.

### Bounded phase diagnostics

Slow reads (at least 1000 ms) and refusals emit `phase_span` diagnostics to
stderr. Labels are restricted to `list`, `ready`, `show`, `blocked`,
`read-stream-query`, and `other`; request arguments, item contents, credentials,
bindings and error text are never included in these spans. Each process emits
at most one diagnostic per category per minute. A short-lived CLI emits at most
one. Reader lines include the count suppressed since the previous line.

Reader `accept_to_render_ms` covers request decoding, any parked wait and the
wait for the render thread after acceptance, `render_ms` covers local rendering, and `send_ms` covers reply
encoding and socket writes. Client `connect_ms` ends after socket connection;
`connect_to_reply_ms` starts immediately before connection and ends after reply
decoding. `observed_ms` also includes local reply validation. A stage not reached
is `unknown`. These are elapsed wall spans and include descheduling, not just
CPU time. The client interval excludes command startup and configuration reads.

**Worked example — two separate `sd ready` calls.** Both use the default
5000 ms park and a 5000 ms freshness cap. The client allows its configured
park plus 2000 ms for a socket read (7000 ms here). The reader parks for at
most the shorter of the caller and reader settings. Waiting for a fresh proof
does not extend the cap.

* **Late reply.** Suppose the socket read times out before the reply arrives.
  The client might emit this span and report
  `push read UNKNOWN: local transport or pinned input unavailable`.

  ```text
  sd read-stream: phase_span side=client category=ready connect_ms=1 connect_to_reply_ms=unknown observed_ms=7012 failed=true
  ```

  The client connected but never decoded a reply. The elapsed time fits a
  timeout, though other I/O failures can produce the same error. The span
  alone cannot tell whether the reader refused the read.

* **Reader refusal.** Suppose the bound is 2300 ms when rendering starts and
  rendering takes 2900 ms. The reader checks 2300 + 2900 = 5200 ms against
  the 5000 ms cap. The client decodes a refusal with this prefix even if
  plenty of socket time remains.

  ```text
  push read UNKNOWN [reason=proof_budget]: push read UNKNOWN: read exceeded proof budget (bound 5200 ms, cap 5000 ms)
  ```

  The tag identifies the rejection. A clock discontinuity during rendering
  can also trigger it, so check the reported bound before inferring an overrun.

Reader spans are limited by category and `refusal reason=proof_budget` lines
separately by reason, each once per minute. On a refusal line, `total=4
suppressed=2` means the reader counted four refusals of that kind and skipped
two log lines since the previous one. Concurrent calls share these labels
and the lines carry no request ID. Adjacent timestamps cannot tie a reader
refusal to the timed-out client. Use the reason returned to that call.

In both cases **UNKNOWN means no ready count**, even if the last count was
zero. Do not fall back to polling or raise the freshness cap.

A slow or failed `list` also emits `list_phase_span`, limited to one line per
fixed outer freshness outcome per minute per process (at most three lines).
An accepted slow read cannot hide the first refused query shape. `backend_query_ms` sums the original backend read calls,
including transport (for remote backends), query evaluation and response
materialization. For a local replica it measures local backend work, not an HTTP
round trip. `local_render_ms` is the rest of the list operation, including local
filtering, sorting and output formatting. These non-overlapping wall spans help
separate backend work from local work; backend time is not pure network latency.
For the embedded replica, fixed local phases split selection query evaluation
(`selection_query_ms`), subject decoding (`selection_decode_ms`), entity-fact
fetches (`facts_read_ms`), fact decoding (`facts_decode_ms`) and item assembly
(`snapshot_build_ms`). Whole-snapshot fallback uses `whole_query_ms` and
`whole_decode_ms` instead. Each phase has a fixed numeric `_calls` count. These
callbacks contain no clocks in the portable core; the native per-list observer
measures monotonic elapsed time. No remote request exists on this serving path;
query evaluation includes the embedded engine's result materialization, not a
separate network or server-evaluation measurement.

For a current local selection including `open`, the backend first reads only
the type and status indexes in each project graph. If every work item has a
plain status literal, it omits the correlated missing-status default branch.
The local transaction cut is checked before the probe and after selection. If
it changes, the backend repeats selection once with the conservative default
branch. Attached stores, whose files have independent transaction cuts, keep
the conservative plan. This is not a cached assumption about externally written
data. Missing or non-plain statuses retain the conservative default branch.
Remote and historical reads keep their existing plans. The index probe is
included in selection time and call counts. Neither
this plan nor a fast inner result changes the reader's outer freshness limit.

Local owner queries for `in_progress`, `in_review`, `awaiting_acceptance`,
`blocked`, `hooked` or `deferred` also
use the combined owner plan when their other filters allow it. A query that
does not request `open` cannot select a missing status, so it needs neither
the status-presence probe nor its transaction-cut retry. Attached-store
queries retain their existing conservative plans.

For an otherwise simple local owner query with a nonempty status set and labels,
selection reads the owner/status superset and the caller applies exact labels
after hydration, as the backend contract permits. Closed/custom status sets and
inclusion of other statuses retain their original meaning. This avoids repeated
scoped label joins without broadening beyond the same owner/status matches.
Other filters and attached stores keep their existing plans; missing-status
probes, transaction-cut retries and the outer proof limit remain unchanged.
Synthetic timing is not an installed freshness acceptance result.

The text listing's hidden-kind footer selects only ask/ops candidates in both
project graphs. It hydrates those candidates and, for readiness, their blocker
targets and any parent chains needed by recursive filtering. Counts retain the
model's exact filters and ephemeral precedence without hydrating visible board
history or comments. Historical counts retain the temporal snapshot path.


Current local selections constrained only by status read the type and status
attribute indexes together instead of evaluating a SPARQL join. Missing and
non-plain statuses retain their default `open` behavior; external custom statuses
and multiple values still pass through the engine's exact filter after hydration.
Attached stores and selections with other filters retain their existing plans.
This reduces rendering cost inside the existing proof budget without extending
the validity of a challenge or changing freshness checks. The signed replica
qualification can be run with `cargo test -p seeds-ai --lib
large_signed_replica_read_latency -- --ignored --nocapture`; it reports list and
ready timings and the challenge count on warm reads, checks direct-read JSON
parity, and refuses an expired proof. It uses disposable synthetic data and the
shared signed applier, without a live HTTP service.

`backend_remainder_ms` exposes backend time outside those boundaries, including
unobserved backend implementations; zero phase times alone do not mean no work.
`selection_shape_mask` records only filter presence, with bits 0 through 9 for
statuses, status includes open, other statuses, type, type is task, assignee,
labels, priority, parent and lane respectively. Bit 10 marks a nonempty,
active-family-only status set without other statuses; bit 11 marks the presence
of `closed`. These fixed categories distinguish active-family, closed and other
status shapes without retaining filter values.
`selection_shape_calls` counts scoped selection requests in this list operation;
the mask combines their bits when there is more than one. A zero call count
means this operation did not use the observed scoped-selection boundary.
`phase_accounting_valid=false` flags incomplete/overlapping phase events instead
of claiming a complete split. `list_total_ms` covers the entire inner operation.
The same reader line adds `reader_wait_ms` (decode/queue/parked proof wait),
`reader_render_ms` and `reader_remainder_ms` (reader render time outside the list).
Durations round down to milliseconds; totals can differ by rounding. These are
wall spans including descheduling, not CPU counters or causal attribution.

`failed` retains the **inner list result**. The reader defers that observation
until the same request's unchanged outer proof gate decides
`freshness_outcome=accepted|refused|not_evaluated`. An inner `failed=false` can
therefore accompany `freshness_outcome=refused`; this is not a successful client
read. `not_evaluated` also labels standalone list diagnostics and outer exits
before a post-render proof decision. Send and client validation remain separate
in the existing outer/client spans. No request identifiers, query bodies, item
contents or error text are logged, and observations are never joined by guessed
timestamps. A successful fast list is normally omitted; an outer freshness
refusal can emit even when its inner list was fast, under its own fixed-outcome
one-line per minute process cap. Failed and early-exit requests cannot leave a pending sample
for a later request or another thread.

These observations do not change the IPC envelope, retry a refusal, or relax
the maximum 5000 ms freshness bound. They are sampled diagnostics, not a count
of every request or a correlated source-transaction trace. A natural observation
on an installed build is required before attributing a production delay.

### Opt-in JSON phase timer

To investigate a slow live push read, run the client with
`SEEDS_DEBUG_PHASES=1 sd --json list` (also works for `ready`, `show`, `blocked`,
and `read-stream-query`). The reader and client must both support this option;
restart the resident reader after upgrading. Older readers refuse the diagnostic
request. There is no polling fallback. No setting on the reader is required.
Unset the variable, or use any value other than `1`, to disable the timer.

Each opted-in invocation writes exactly one additional JSON line to **client
stderr**, even on refusal. Ordinary stdout, exit status, freshness checks and
existing coarse diagnostics retain their contracts. Filter stderr by
`type == "sd_push_read_phases"`; `version` is `1`, `failed` is a boolean,
and the following fields are fractional milliseconds measured by monotonic clocks:

| Field | Interval |
| --- | --- |
| `reach_reader_ms` | Entry to the push-read function through receipt of the reader's acceptance marker: config loading, argument encoding, connect, socket backlog and request decoding. |
| `connect_to_accept_ms` | Just before the last connection attempt through receipt of the reader's acceptance marker. A subset of `reach_reader_ms`; see below. |
| `queue_wait_ms` | Accepted request to rendering, excluding the measured apply batches below. Includes parked proof wait, scheduling and other requests ahead of it. |
| `catch_up_apply_ms` | Stream drain/apply batches while this request is parked; includes shared-applier verification. Replay before acceptance is included in `reach_reader_ms`. |
| `snapshot_build_ms` | Building snapshots from decoded facts at the embedded backend's instrumented seams. |
| `selection_ms` | Embedded selection query evaluation and selection decoding. |
| `hydration_ms` | Reading/decoding selected facts, or whole-graph query/decoding on historical paths. |
| `render_ms` | Reader render interval minus measured backend and initial proof phases: CLI parsing, engine work, formatting and remaining uninstrumented work. |
| `proof_check_ms` | Initial reader progress/proof check, final reader budget check and client binding/freshness validation. |
| `reply_transport_ms` | Reader's ready-to-send marker to the decoded reply: encoding, writes, transport, client decoding and scheduling. |
| `total_ms` | Whole push-read function, including errors and local notices. |

The reader serves one connection at a time, so a read can wait in the socket
backlog before the reader sees it. That wait is absent from the reader's own
`accept_to_render_ms` and `queue_wait_ms`, which start at acceptance.
`connect_to_accept_ms` shows it. The client measures the whole interval on its
own clock; nothing is subtracted across processes. It is a direct measurement of
that interval but an **upper estimate** of the backlog wait, because it also
includes connecting, sending the request, the reader decoding it, and the marker
coming back. It is `null` when no marker arrived, and never carries over from an
earlier attempt when the client resends. Without `SEEDS_DEBUG_PHASES=1` no marker
is sent, so this wait is not measured.

Unavailable phases are `null` (for example, a failed connection); measured seams
that did no work are zero. Raw `read-stream-query` evaluation currently falls
under `render_ms`, since it bypasses the embedded board selection/hydration
seams. The phases describe elapsed time including descheduling, not CPU usage.
Small marker/diagnostic overhead and bookkeeping mean their sum need not equal
`total_ms`. Timers never alter proof budgets or grant authority.

The disabled path creates no diagnostic timers, captures, JSON allocations,
markers or extra wire fields. Existing backend observations and coarse logs
continue as before. Diagnostic lines contain only fixed field names, numbers and
booleans; no query text, item values, source bindings or credentials are logged.

## What the reader keeps between two reads

The reader keeps what it has read from the replica: the facts of single items,
the results of queries, and one index of types, statuses, labels and `blocks`
edges. It never keeps a finished answer. Deferral dates, gates, filters and the
order are worked out again for every read.

A commit does not throw this away. The next read asks the replica's change feed
which items the commits since then touched, and reads only those again. What an
item contributes to the index follows from its own facts, so the result is the
one a new scan would give. Whether an item is blocked depends on other items, so
that is joined anew after every commit. Query results are dropped.

The reader starts over with a scan of the whole board

- at its first `ready`,
- after more than 256 transactions or 4,096 changed facts between two reads,
- when a commit brings a kind of fact that the board did not have before,
- whenever it cannot tell exactly what changed.

After a commit it keeps the facts of at most 16,384 items; above that it drops
them and reads them again when they are needed. Nothing of this changes the
freshness limit: a read that has no proof in time is refused, as before.

`cargo test --release --lib ready_cost -- --ignored --nocapture` prints where the
time of a `ready` goes on a made-up board, with and without what was kept.
`READY_DIVIDE=4` makes the board a quarter of its full size. The full size needs
about 4 GB of memory.

## Measure an unlimited ready read across writes

Run the offline census against a temporary board from the repository root.

```sh
SEEDS_ACTIVE=12 SEEDS_BLOCKED=4 SEEDS_CLOSED=4 cargo test --test ready_one_scan ready_census -- --ignored --nocapture
```

The first active seed blocks all four waiting seeds. The same reader returns
12 rows cold, 12 warm and 12 after a title edit. Closing the prerequisite
removes it and releases all four dependents, giving 15 rows. Adjust the three
counts to scale the fixture, keeping at least one active seed.

Each phase prints selection scans (`scans`), total observed queries, row and
byte counts, and render and serialization times. The benchmark checks ordered
IDs against an uncached read outside the timed intervals. It also checks the
new title and compares membership independently of order.
