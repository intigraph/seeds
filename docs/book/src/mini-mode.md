# Explicit mini proposals

`sd --mini PATH --graph IRI` selects an already materialized mini-Quipu file.
It is opt-in on each invocation and conflicts with `--store` and `--quipu`.
There is no environment or configuration setting that selects a mini, and
selection never changes the project's board.

This phase supports create, update (including local compare-and-set claims),
comments, close, show, list, ready and count. Other commands refuse. In
particular, `sync` and `sync --push-only` refuse: mini proposals merge back through
`quipu mini merge`, using Quipu's home-registry verification.

The backend opens with `MiniQuipu::open_recorded`: local proposal mode only;
a mini vouching for itself is not authority. Local assignee and claim changes
are proposals, never authoritative scheduler claims or home notifications.
No home file, credential or network fallback is opened by the mini backend.
The project's configured graph (or explicit `--graph`) must already exist;
Seeds neither creates member graphs nor installs shapes in a mini.

Each write builds the same item, ephemeral and provenance datums as the owned
backend, then submits one membership-checked `MiniQuipu::transact_graphs` call.
The recorded shape hash must still match. Reference and nonmember destinations
refuse. Revision preconditions retain the ordinary conflict behavior. Reads
use the mini's store; numeric `--at` positions refer only to its local history.
The library's identity-bearing cursor admission refuses foreign store IDs or
epochs.

Every mini JSON result carries `mode: "mini-proposal"`, `store_id`, `log_epoch`
and `base_cut`. Array or scalar results are wrapped under `data` to carry this
metadata. Failed opens report null identity fields. `--result-json` retains
its usual envelope and adds the same proposal metadata. Ordinary mode keeps
its existing JSON shape.

## Live mode (opt-in)

`--mini-home PATH` selects live mode for a registered mini. It requires
`--mini` and `--mini-descriptor`; without it, proposal mode is unchanged.
PATH is the mini's registered home store. It must already exist and match the
recorded home store ID and epoch. Seeds creates no graphs and installs no shapes
there. Only a local home file is implemented.

Writes are classified by one rule, `seeds::mini_live::classify`. Seeds declares
a narrative allowlist: `notes`, and comments without a question mark or
`@name` mention. Any other write is actionable, including claims, assignment,
status, close and reopen. This also covers dependencies, labels, priority, rank,
due dates, deferral and lane. New items, deletions and comments that ask are
actionable too.

- Narrative writes stay local proposals, exactly as in proposal mode.
- An actionable write is built from a fresh home read, never from the mini's
  cut. Before writing, Seeds re-reads each target at home and refuses unless its
  revision still matches. The write is then a compare-and-set at home. Its
  provenance source names the mini (`;live-mini=FORK@MINI_STORE_ID`). After home
  confirms, the same post-state, revision and time included, is mirrored into
  the mini. Pending local narrative stays. A losing claim writes nothing.
- `sd close ID` (one item) re-reads the item at home and dry-runs the close.
  It refuses if another agent holds the item. It then copies home's
  revision and actionable state onto narrative-only local differences and merges
  through `quipu mini status|merge|receipt` (`--mini-quipu PATH`, default
  `quipu` on PATH, owner from the descriptor). The home close cites the merge
  receipt in the close reason. A receipt that already exists for the current
  head is reused. A lost reply is reconciled with `quipu mini receipt
  --incoming`, never by resending. A held or refused merge closes nothing; the
  item stays in progress. A crash before the merge leaves the proposal in the
  mini and the home claim in place, and rerunning `sd close` resumes.
- Reads use the mini. Live mode also accepts reopen, defer, undefer and dep.
  JSON results carry `mode: "mini-live"` and a `live` field (`"mini"`,
  `"mini-proposal"`, or the home transaction and mirror outcome).

Merging narrative onto a home-written item reuses home's revision until the
close bumps it. The pinned Quipu release's home shape gate refuses merged Seeds
comments, so a pending local comment makes a live close refuse.
