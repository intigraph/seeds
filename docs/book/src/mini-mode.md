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
