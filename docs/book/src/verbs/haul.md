# sd haul

Group two or more open seeds in one repository for a single context window.
Give every member the same `repo:owner/name` label. Put blockers before the
seeds that depend on them. A member with an open outside blocker or another
open haul cannot join.

```bash
sd haul create "Update examples" sd-a sd-b --estimate-k 25,32 --json
sd haul show sd-h
sd haul add sd-h sd-c --estimate-k 20
sd haul remove sd-h sd-b
```

Use the returned ID in place of `sd-h`. All commands accept `--json`
and return the haul, its plan and members in order. A rider has lower priority
than the first member. Estimates apply in order. Omitted estimates use the
plan default and carry `defaulted: true`. A new haul is ready. Edits recheck
the whole group, including the two-member minimum, and stop once it runs.
Membership never blocks readiness or changes parentage. Board counts exclude
the haul itself. Use `sd list -t haul` to find hauls.

Choose the planned harness with `--for-harness claude` or `--for-harness codex`.
Use `--window-k 475` for a larger Codex window. The global `--harness` flag
records write attribution separately. Defaults in the project or user
configuration are shown below. A project section takes precedence as a unit.

```toml
[haul]
harness = "codex"
claude_window_k = 300
codex_window_k = 258
claude_start_k = 113
codex_start_k = 58
claude_ceiling = 2
codex_ceiling = 3
fraction_pct = 70
reserve_pct = 5
estimate_k = 30
```

The `_k` values are thousands of tokens. Startup plus member estimates plus
5% of the full window must fit inside 70% of that window. The 30k fallback
is a planning assumption. No file overlap warning or dispatch runs here.

## Record a run

```bash
sd haul start sd-h --job run-1
sd haul finish sd-h --job run-1 --state done
sd haul show sd-h --json
```

Start rechecks the current members against the saved plan and records the
job and start time. Only that job can finish normally. Repeating the same
start while running or the same finish after closing makes no write.
Finish closes only the haul. Each member keeps its own status and can join
another haul if still eligible.

For an early stop use `--state handed-off --reason context`. Other reasons
are `oversize`, `blocked`, `failing` and `yield` (another ready seed outranks
the next member). Omit the reason for `done`.

Either finish can include `--actuals-file report.json`. Supply one entry per
member in a JSON file of at most 64 KiB. Outcomes are `done`, `blocked`,
`failed` and `not-started`. Counts are optional unsigned 32-bit integers
in individual tokens or seconds. Omit unknown measurements. Supply up to
32 HTTP or HTTPS pull request URLs of at most 2048 bytes each.

```json
{
  "members": [
    {"id": "sd-a", "outcome": "done", "context_before": 21000, "context_after": 54000},
    {"id": "sd-b", "outcome": "not-started"}
  ],
  "wall_seconds": 125,
  "pr_urls": ["https://example.org/project/changes/1"]
}
```

For a dead job, list permitted actor names in the active `[haul]` section
with `leads = ["supervisor"]` (empty by default). A listed lead can run
`sd haul finish sd-h --state handed-off --reason failing --force "runner lost"`.
This records the explanation and actor alongside the original job. The
list checks the CLI actor name. Deployments must authenticate writers and
protect configuration separately.

## Choose what remains after a yield

Suppose the original two-member haul `sd-h` finished with the report above.
Use the IDs from your run to compare the report with the current board.

```bash
sd haul show sd-h --json
sd show sd-a sd-b --json
sd ready --hauls --json
```

1. Check that the haul has `state: handed-off` and `reason: yield`. In
   `actuals.members`, `sd-a` is `done` and `sd-b` is `not-started`. The
   PR in `actuals.pr_urls` covers `sd-a` in this example. Verify that link
   against the PR description because the URL list belongs to the whole run.
2. Match each ID to its current `status` in `sd show`. Suppose `sd-a` is
   `closed` and `sd-b` is `open`. Only `sd-b` remains.
3. Look for `sd-b` as a standalone row in [ready](ready.md#bound-hauls).
   Select it when its turn comes. If it appears in another haul’s
   `bound_members`, consider that haul as a unit. If it is missing, check
   its blockers and haul membership before selecting it.

A closed haul with `state: done` can still have an open member. If `sd-a`
is open despite a reported PR, check what the PR delivered and what work
remains before treating the seed as complete or starting it again.
