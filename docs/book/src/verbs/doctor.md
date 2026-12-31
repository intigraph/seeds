# sd doctor

Read-only checks of the configuration and the ledger.

```bash
sd doctor
sd doctor --json && echo healthy
sd doctor --quick            # the cheap checks only (skips ledger.valid)
sd doctor --full             # on a remote ledger: read all of it, run every check
sd doctor --robot-triage     # one JSON envelope for an agent
```

| check | what it asserts |
|---|---|
| `config.resolves` | the configuration resolved (and from which layer) |
| `project.id` | `.seeds/project-id` holds an id (a warning before the first write) |
| `.gitignore` | the local store's directory ignores the store file |
| `store.opens` | the store or server answers; how many seeds and comments, at which tx (remote: whether there are seeds) |
| `store.vocabulary` | no items in seeds' old vocabulary |
| `ledger.valid` | the same validation `sd import` applies: shapes, single-valued fields, dangling `blocks` edges |
| `deps.targets_exist` | every dependency of every kind points at a seed |
| `deps.no_cycles` | no cycle in `blocks` (a cycle leaves every seed on it permanently unready) |

- **Exit 1 when any check is an error**, 0 otherwise (warnings do not fail),
  so a script or CI can gate on it. Every check is reported either way.
- Read-only: `doctor` never repairs. The verbs refuse to create most of these
  states; `doctor` finds the ones a raw write or a bad merge can.

**On a remote ledger** (`[quipu] url`) doctor makes existence checks only, a
fixed number however large the board is. Reading a whole board can outrun the
server's query budget, and it holds up every other client meanwhile.

- `store.opens` is `ok` when the graph holds seeds, or is listed by the server
  and empty. It is a `warn` when the graph holds other facts and no seeds, when
  the server does not list it (nothing written yet, the wrong graph, or one
  this client may not read), and when the list cannot be read either. A read
  that is refused, times out or answers badly is an `error`, and doctor sends
  the server nothing more.
- `store.vocabulary` says whether there is old-vocabulary data, not how much.
- `ledger.valid`, `deps.targets_exist` and `deps.no_cycles` need every seed, so
  they are `skipped`. An exit of 0 says nothing about them.

**`--full`** reads the whole remote ledger and runs those three and the exact
old-vocabulary count. If the ledger cannot be read they are errors. A script
that gates on them against a remote ledger needs `--full`. It changes nothing
on a local store, which is always read in full, and excludes `--quick`.

**`--json`**: `{ok, checks: [{name, status: ok|warn|error|skipped, message}]}`.

**`--quick`** skips `ledger.valid`, the one check that exports and validates
the whole ledger (measured on 400 seeds: about 0.18 s with it, 0.01 s
without on a local store). It is reported as `skipped`, never as passed; every
other check runs as it does without the flag.

**`--robot-triage`** prints `{schema_version: "sd.doctor.triage.v1", summary,
findings, actions_planned, recommended_command, quick_ref}`. `findings` lists
every check that is not ok, each with a `recommended_command` where sd has one
(for example `sd init --force` for a missing `.gitignore`, `sd dep remove
<issue> <depends-on>` for a dangling edge). `actions_planned` is always empty,
because doctor never repairs. Exit codes are those of `sd doctor`.

br's `--fix` (its `--repair`) and `--dry-run` (a preview of that repair) have
no counterpart: nothing in a quipu ledger is derived from anything else.
