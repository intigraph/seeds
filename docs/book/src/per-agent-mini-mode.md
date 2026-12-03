# Per-agent mini mode

Each agent can edit its own disposable mini file, then submit proposals to the
home process with `quipu mini merge`. Local claims, assignments and comments
stay local until admission; the home process decides what becomes authoritative.
See [Explicit mini proposals](mini-mode.md) for supported Seeds commands.

## Select and check a registered mini

Save the JSON emitted by `quipu mini register` as a descriptor. Supply both paths:

```sh
sd --mini minis/agent-a.db --mini-descriptor agent-a.json --graph urn:example:project ready
```

The descriptor has no file locator. `--mini-descriptor` without `--mini` is a
usage error (exit 2). Seeds checks `quipu-mini-descriptor/v1`, home and mini
store IDs and epochs, fork name, writable and reference membership, and all
base pins, including the shape hash and digest, against the opened mini.
Missing, malformed or mismatched descriptors refuse (exit 5), with no fallback.

`owner` is an opaque label copied from the registration command. The mini does
not record an owner alias, so Seeds cannot verify it. JSON results display
`descriptor_owner` and `descriptor_owner_verified: false`; that label never
grants home authority. A matching descriptor also does not authenticate a mini.
Home admission verifies the registered lineage and proposal evidence separately.

## Merge, reconcile and retire

Register both minis from the same adopted home, with a catalog pinned after
adoption and member graphs committed before registration. Include the project,
its `#seeds-ephemeral` and provenance graphs as writable members when those writes
are needed. Read-only reference members remain read-only.

```sh
quipu mini merge --owner local --name agent-a --timestamp 2026-01-01T00:00:00Z
```

Disjoint proposals can merge. Competing single-valued edits hold atomically;
there is no automatic winner. A refused merge may update SQLite header change
counters even without a data effect. Acceptance checks unchanged transaction
count and a canonical digest of all logical SQL records, rather than file bytes. One supported resolution is a fresh fork from
the new home cut followed by an explicit redo of the chosen edit. Preserve
receive/decide receipts. On pinned Quipu 0.19.10, stored writer declarations and shapes carried by `quipu mini merge`
are **unverified evidence**, never home authority. The home applier is the
authenticated home process.

After a lost reply, recover the receipt using the frozen incoming coordinate
with `quipu mini receipt --incoming STORE@EPOCH#TX`. A repeated applied merge
returns the original receipt without another home transaction. Later edits
merge against the witnessed merged head. A held remainder must be settled
before a new incoming head can be admitted.

Retire a fully merged mini with `quipu mini retire --reason final-merge`.
Retirement fences further local writes. Retained home receipts remain available
after deleting the disposable mini file. Nonmember writes, wrong identity and stale owner configuration refuse admission.
Seeds local writes refuse changed shape pins, but the pinned home merge does
not yet reject newly carried shapes.
The pinned release currently accepts edited stored carriage declarations. The
forged-declaration and carried-shape regressions remain ignored pending the upstream Quipu
stored-declaration and carried-shape integrity fixes. Re-enable them when updating the release pin
to a version containing that fix; full acceptance remains open until then.

## Disposable acceptance

On Linux x86-64, `just mini-test` downloads Quipu 0.19.10, verifies the archive
SHA-256 before execution, verifies the executable again in the tests, and runs
`tests/e2e_mini_two_agents.rs`. Fixtures contain only synthetic X/Y/Z items.
The CI job runs this command separately from ordinary `cargo test`; external
binary tests are explicitly ignored by the ordinary test run. No production
board, remote enrollment or rollout is involved.
