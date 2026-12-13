# Getting started

## Install

The command is `sd`. The project is **seeds** and the crate is `seeds-ai`.

- **Prebuilt binaries.** Each [GitHub release](https://github.com/scbrown/seeds/releases)
  (tag `seeds-ai-v<version>`) carries `sd-<tag>-<target>.tar.gz` for `x86_64-unknown-linux-gnu`,
  `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin` and
  `x86_64-apple-darwin`, plus a `SHA256SUMS.txt` covering every archive.
  Verify before you extract. The recipe is in the README's Install section.
- **crates.io**, once the first version is published:
  `cargo install seeds-ai --locked` (Rust 1.89 or newer).
- **From source:** `cargo install --git https://github.com/scbrown/seeds --locked`.

```bash
sd --version
```

```text
sd 0.2.4 (seeds)
```

### If you already have chmln/sd

[chmln/sd](https://github.com/chmln/sd) is a widely used find-and-replace
tool whose command is also `sd` (crates.io `sd`, Homebrew `sd`).

- `cargo install seeds-ai` refuses to overwrite an existing `~/.cargo/bin/sd`;
  `--force` replaces it.
- With both installed in different directories, `PATH` order decides which
  runs. `which -a sd` shows the order.
- To keep both, install the seeds binary under another name (for example
  `seeds`) and point the desire-path alias at that name.

## A first session

No server and no configuration are needed: the first write creates a local
store at `.seeds/seeds.db`.

```bash
sd create "Write the parser" -p 1          # created ○ sd-k2x [P1] [task] Write the parser (tx 1)
sd create "Design the grammar"             # created ○ sd-7mf ... (tx 2)
sd dep add sd-k2x sd-7mf                   # sd-k2x is blocked by sd-7mf
sd ready                                   # only sd-7mf
sd update sd-7mf --claim                   # take it (exit 4 if someone else has)
sd close sd-7mf --reason "grammar in docs/grammar.md"
sd ready                                   # now sd-k2x
sd show sd-k2x --at 2                      # sd-k2x as it stood at transaction 2
```

Add `--json` to any of them for br-shaped output. To keep the store somewhere
else, or to change the id prefix, see [Configuration](config.md).

## Troubleshooting

- **`error: unrecognized subcommand`, exit 2.** That verb is not in seeds.
  Exit 2 is always a usage error. Every code is in
  [Reference](reference.md#exit-codes).
- **`no seeds store at … yet`** on a read. Nothing has been written in this
  project (or the configuration points somewhere new); the answer is empty
  because the store is, not because nothing matched.
- **Exit 7 with a URL in the message.** A quipu server is configured
  (`[quipu] url` or `SEEDS_QUIPU_URL`) and cannot be reached. seeds does not
  fall back to a local store. See [Storage modes](storage-modes.md).
- **An older version prints.** Another copy is earlier on your `PATH`:
  `which -a sd`. If `sd --version` does not print `sd <version>`, it is
  a different `sd`.
- **A push read is slow or refused with `push read UNKNOWN
  [reason=proof_budget]`.** Run the same read again with
  `SEEDS_DEBUG_PHASES=1`, for example `SEEDS_DEBUG_PHASES=1 sd --json ready`.
  The client writes one extra JSON line to stderr (`"type":
  "sd_push_read_phases"`), even on refusal, that splits the time into reaching
  the reader, queue wait, catch-up apply, snapshot build, selection, hydration,
  render, proof check and reply transport. The largest field tells you where
  the time went. Stdout and the exit code are unchanged, and the timer costs
  nothing when the variable is unset. The reader and client must both be new
  enough to support it; restart the resident reader after upgrading. Fields are
  described in [Push-backed local reads](push-reads.md#opt-in-json-phase-timer).

## Keep seeds small

Keep the parent seed focused on current scope and a short summary of progress.
Put run reports and long logs on a linked child or an evidence record, with one
summary comment and a link on the parent. Split work with:

```bash
sd create --parent sd-a3f "Follow-up investigation"
# Or link an existing sibling:
sd dep add sd-b7c sd-a3f --type related
```

`sd comments add` warns on stderr when the seed already has at least 20 comments
or 20,000 comment characters. It still writes the comment and preserves the exit
code. The warning includes the split commands and observed counts.
`--quiet-fence` suppresses it for automation that has already split the work.
Configure the thresholds with `[comments] warn_count` and `warn_chars` in the
[seeds config](config.md#comment-growth-guidance).

`sd show` returns the last five comments by default, including in JSON, and
reports how many earlier comments and characters it omitted. Use
`sd show ID --all-comments` or `sd comments list ID` when you need all evidence.
A five-comment window bounds the number of comments, not the size of an
individual comment; keep each summary concise too.
