# Staged reader install: keep the old reader serving through an upgrade

Status: design note only. Nothing here is implemented. The change it needs
lives in the operator's service unit and supervisor, plus one packaging choice.

Since this note, `sd read-stream` owns its socket through a lock and has its own
handover, `--take-over-within`, which needs no staging socket and no rename. See
"One reader per socket" in `docs/book/src/push-reads.md`. A reader whose socket
was renamed as below holds the lock of its first path, not of the new one; the
new path is still protected, because its socket answers.

## The outage today

An operator runs `sd read-stream` under a supervisor that watches the
installed `sd` executable. When a package upgrade replaces that file, the
supervisor stops the reader and starts it again on the new binary, so the
reader serves the SDK it was installed with. Between the stop and the new
reader's bind, the private socket does not exist. Every board read is refused
as not ready.

| Event | Board down for |
|---|---|
| Upgrade without a snapshot | full replay of the pinned cut plus bind and catch-up (`M`: minutes, growing with the board) |
| Upgrade with a pre-staged snapshot (`--write-snapshot`, `--check-snapshot`) | resume (seconds) plus catch-up from the image's `source_tx` |
| Failed upgrade, rolled back | the above, plus the rollback's own start: a full replay when the older version cannot resume the newer packet or image |
| Rollback after a good upgrade | a full replay on the older version |

A failed install therefore costs the install's outage plus `M`, and the
rollback path is the slowest one.

## The proposal: start the new reader beside the old, then swap the socket

1. **Versioned executables.** Install each SDK version at its own path (for
   example `/usr/lib/seeds/<version>/sd`) and point `/usr/bin/sd` at the
   current one. The serving reader runs from its versioned path, so an upgrade
   never replaces the file a running reader executes. The supervisor's
   executable watch moves from `/usr/bin/sd` to the unit's own versioned path.
   Installing a version then means making it available, not restarting.
2. **A second reader instance on a staging socket.** A templated unit runs the
   new version with a copy of the packet that differs only in its `socket` (a
   staging path in the same private directory) and its `snapshot` path. That
   copy carries the same pin, binding and credential. The new reader resumes
   its staged image (or replays) and catches up while the old reader keeps
   serving.
3. **Readiness, measured against the old reader.** The new instance is ready
   when its own signed proof is fresh and its `source_tx` is within a small
   bound of the serving reader's head. That is the same comparison
   `--check-snapshot` makes, run against two live readers.
4. **Atomic swap.** `rename()` the staging socket over the serving socket path.
   New connections reach the new reader at once; a client sees the same
   binding (store, epoch, scope and policy digests) and the same freshness
   proof contract, so no client changes. The old reader's listener keeps its
   inode but is unreachable by path. Let its in-flight replies drain, then
   stop it. This is safe because a running reader uses its socket path only to
   bind at start (and refuses to unlink or adopt an existing socket, which is
   why the new reader cannot bind the serving path directly).
5. **Rollback.** Before the swap: stop the new instance. The old reader never
   stopped. After the swap: the same handover in reverse. An older version that
   cannot resume a newer image replays in the background on the staging
   socket, which costs time but not availability.

## What it removes

| Event | Today | Staged install |
|---|---|---|
| Upgrade | install outage (`M`, or resume plus catch-up) | about 0: one `rename()` |
| Failed upgrade | install outage plus `M` | 0: the old reader never stopped |
| Rollback after a good upgrade | `M` | 0 outage; `M` of background replay |

## What it costs

- Two replicas resident during the handover: memory and swap headroom for both
  (size the second unit's own memory cap), plus disk for a second image.
- Replay or catch-up I/O and CPU while the old reader serves.
- A second packet copy whose socket and snapshot paths must stay private and
  must never collide with the serving reader's (the existing staged-path rules
  apply).
- Operator changes, outside this repository:
  - the templated reader unit;
  - the supervisor's executable watch target;
  - a readiness probe that takes a socket path;
  - versioned install paths in packaging.

## Open questions

- Whether the reader should keep a guard that it still owns its socket path
  (it does not look today), so that a stray second swap is detected rather
  than silent.
- Whether a client parked on the old socket during the swap should be refused
  as busy or answered; today it is answered by the old reader until it stops.
- Packaging: versioned paths inside the package, or an operator-side copy of
  each admitted binary.
