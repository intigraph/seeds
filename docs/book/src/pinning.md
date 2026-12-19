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

## A pin that crosses teams

When a ledger is shared as a pendant (see [Sharing a ledger](pendant-sharing.md)),
a pinned reference is three things:

- the payload hash of the shared ledger;
- the transaction id;
- the seed's IRI.

Together they name exactly one version of one work item, in another team's
ledger, without either team exposing the rest of its history.

## Status

`--at <tx>` works on every read (`show`, `list`, `ready`, `count`,
`dep list`, `comments list`). Every write prints its transaction as `(tx N)`.
A write with `--at` is refused (exit 2): a write always applies to the current
state. `tests/core.rs` (`at_pins_a_seed_to_an_earlier_transaction`) and
`tests/cli.rs` run the demo above.

On a remote project, a pinned `show` or `list` costs what the current read
costs: every query it sends names the pin, so it reads only the items it
prints (one item query for an isolated seed) instead of every fact of the
project graph as of the pin. The old-vocabulary gate still reads current
state. A pinned read never writes; a write request on a pinned connection is
refused before it is sent. `remote_scoped_tests.rs`
(`pinned_scoped_reads_print_what_a_pinned_whole_snapshot_prints`) proves the
pinned answers equal a whole snapshot as of the same transaction.

The cross-team pin (payload hash plus transaction plus IRI) requires a verified source snapshot receipt; current remote pendant export
is unpinned and cannot supply that receipt.
