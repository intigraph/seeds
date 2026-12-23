# Pinning: `--at <tx>`

Pinning is the clearest case for fact-level versioning.

## The idea

In a snapshot-versioned store, "what did this look like before?" means
checking out the whole database at an older commit. Everything else rewinds
with it.

In seeds, every fact carries the transaction that asserted it and, once
replaced, the transaction that retracted it. So "what did this one seed look
like at transaction 1042?" is a query over that seed's facts alone. Nothing
else rewinds.

## The demo

```bash
sd create "Ship the parser" -p 1            # created sd-k2x ... (tx 1042)
sd update sd-k2x --status in_progress        # (tx 1043)
sd update sd-k2x --title "Ship the streaming parser" -p 0   # (tx 1051)

sd show sd-k2x               # today: P0, "Ship the streaming parser", in_progress
sd show sd-k2x --at 1042     # the pin: P1, "Ship the parser", open
sd ready --json              # the project has moved on without it
```

The pin still resolves to the old state while the rest of the project reads
current. That is a fact-level pin.

## Routed projects

A number alone belongs to the legacy store. On a routed project, capture
the owner's published watermark once and reuse the entire coordinate.

```bash
pin=$(sd list --limit 1 --at owner-head --json | jq -ce '.at')
sd list --at "$pin" --json
sd show sd-k2x --at "$pin" --json
```

The JSON response contains `data` (the ordinary command output) and `at`
with `store_id`, `log_epoch` and `local_tx`. Text output prints the pin on
stderr. The transaction is local to that owner and epoch. A central
`/watermark` number or an isolated `local_tx` cannot identify this state.
For a routed history version, combine its `tx` as `local_tx` with the
history response's `owner` fields.

On Unix, the following board reads accept an owner pin.

- `list`, `show`, `ready`, `blocked`, `stale`, `search`, `stats` and `count`
- `graph`, `dep list`, `comments list`, `label list` and `label list-all`
- `spec-state`, `changelog`, `lint`, `orphans`, `epic status` and
  `epic close-eligible --dry-run`

Only board facts rewind. For example, `orphans` still reads local git history.
Historical search uses the snapshot because the substring index covers current
data only. See [graph-set admission](graph-set-client.md) for access requirements.

## A pin that crosses teams

When a ledger is shared as a pendant (see [Sharing a ledger](pendant-sharing.md)),
a pinned reference is three things:

- the payload hash of the shared ledger;
- the transaction id;
- the seed's IRI.

Together they name exactly one version of one work item, in another team's
ledger, without either team exposing the rest of its history.

## Status

The transaction numbers in the demo are illustrative; use the `(tx N)` your
own writes print.

`--at <tx>` pins the board reads: `show`, `list`, `ready`, `count`,
`search`, `blocked`, `stale`, `stats`, `graph`, `lint`, `orphans`,
`changelog`, `epic status`, `dep list`, `comments list` and `label list`.
Every write prints its transaction as `(tx N)`, and `--json` carries it as
`tx`. A write with `--at` is refused (exit 2): a write always applies to the
current state.

Some reads take no pin and refuse `--at` with exit 2: `history` (it already
lists every version), the `blockers` commands, the spec delivery reads
(`spec-events`, `spec-changes`, `spec-receipt`, `spec-query-definition`),
the remote `show --operations-log`, and `cutover`. A remote `export --at` is refused
(exit 5), since no historical source receipt exists. A local `export` does not
pin: it writes the current state whatever `--at` says.

`tests/core.rs` (`at_pins_a_seed_to_an_earlier_transaction`) and
`tests/cli.rs` (`comments_from_a_file_and_pins_through_the_cli`) pin a seed
to the transaction before its title and priority changed, and check that the
current read still shows the change.

On a remote project, a pinned `show` or `list` costs what the current read
costs: every query it sends names the pin, so it reads only the items it
prints (one item query for an isolated seed) instead of every fact of the
project graph as of the pin. The old-vocabulary gate still reads current
state. A pinned read never writes; a write request on a pinned connection is
refused before it is sent. `src/native/remote_scoped_tests.rs`
(`pinned_scoped_reads_print_what_a_pinned_whole_snapshot_prints`) proves the
pinned answers equal a whole snapshot as of the same transaction; it runs only
when `SEEDS_TEST_QUIPU_SERVER` names a quipu-server binary.

The cross-team pin (payload hash plus transaction plus IRI) requires a verified source snapshot receipt; current remote pendant export
is unpinned and cannot supply that receipt.
