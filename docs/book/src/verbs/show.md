# sd show

Show one or more seeds with their dependencies, dependents and comments.

```bash
sd show sd-a3f
sd show sd-a3f sd-b7c --json
sd show sd-a3f --at 12          # as it stood at transaction 12
```

**`--json`**: an array, one object per id, with every [seed key](list.md)
plus:

- `dependencies`: what this seed depends on, each `{id, title, status,
  priority, dependency_type}`;
- `dependents`: what depends on this seed, same shape;
- `comments`: the last five by default, each `{id, issue_id, author, text, created_at}`;
- `comments_total` and `comments_folded`: total and omitted comment counts;
- `comments_omitted`: `{count, chars}` for omitted text (Unicode character counts).

Use `--comments-limit N` for a different window (zero hides all), or
`--all-comments` for the legacy complete output and JSON key set, without
`comments_omitted`. Text prints the omitted counts too. These flags respect
`--at`. Full-history consumers must request `--all-comments`; exports and
`sd comments list` remain complete.

With `[spend] query` configured, text gains one `Spend:` line for each seed and
`--json` gains a `spend` object: `status` (`measured`, `partial` or
`unavailable`), `reason` and `detail` (null unless unavailable), `input_tokens`,
`output_tokens`, `cache_read_tokens`, `cache_write_tokens`,
`attributed_requests`, `unattributed_requests`, `window_start`, `window_end` and
`query`. All keys are always present, and null when not known. `reason` is one of
`no_records`, `timeout`, `refused`, `incomplete`, `malformed`, `server_error`,
`unreachable`, `not_sent`, `historical` or `no_server`. It is off by default: see
[Spend line](../config.md#spend-line-in-sd-show).

**Exit codes**: 0; 3 when any id does not exist (nothing is printed for the
others).
