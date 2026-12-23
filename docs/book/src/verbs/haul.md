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

Use the returned ID in place of `sd-h`. All four commands accept `--json`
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
