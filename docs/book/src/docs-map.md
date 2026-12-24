# Docs map

Every document in this repository, and where it lives.

| document | what it is |
|---|---|
| [Keep seeds small](getting-started.md#keep-seeds-small) | split-and-link guidance, comment fence and bounded reads |
| [Spend line in `sd show`](config.md#spend-line-in-sd-show) | the default-off `[spend]` setting and what its stored query must return |
| `README.md` | the front page: what seeds is, and a first run |
| `AGENTS.md`, `CLAUDE.md` | instructions for coding agents working in this repo |
| `docs/book/src/task-managers.md` | one-shot GitHub Issues mappings, identity, conflict and credential contract |
| `docs/book/src/operations-log.md` | closed machine records moved out of work counts with their original IDs and comments |
| `docs/book/src/lanes.md` | lanes (triage, later, next, now, icebox), WIP caps as data and the icebox rule |
| `docs/knowledge/` | reviewed pendant inputs; [generated source witnesses](repository-witnesses.md) |
| `docs/book/` | this book; every page is listed in the sidebar |
| `shapes/seeds.shapes.ttl` | the SHACL shapes every write is validated against ([The storage model](storage.md)) |
| `clippy.toml` | the rule that keeps the core wasm-clean ([WebAssembly](wasm.md)) |
| `docs/book/src/graph-set-client.md` | default-off routed-owner reads, durable attempt custody and recovery |
| `docs/book/src/per-agent-mini-mode.md` | per-agent descriptors, admission, receipts and disposable acceptance |
| `docs/book/src/mini-mode.md` | explicit local proposal backend and merge boundary |
| `docs/book/src/push-reads.md` | operator-pinned push consumer and private local reads |
| Release comparison adapter and API controls | [Reproducible release API comparison](semver-baseline.md) |
| Release notification and canary monitoring | [Signed apt release delivery](apt-delivery.md) |
| `docs/demos/task-transfer/` | loopback GitHub transfer recording, before transcript and replay caption |
| `docs/demos/push-read/` | isolated push/IPC CLI replay and caption |
| `docs/demos/locked-semver/` | recorded source-fixture API comparisons and replay caption |

Additional documents under `docs/` are folded into a book page or listed here.

For ordered work in one context window, see [Bound hauls](verbs/haul.md).

For lossless beads JSONL rehearsal and cutover sync, see [Cutover](verbs/cutover.md).
To import a bd (Dolt) board and for the bd to sd command audit, see
[Moving from beads](from-beads.md).

Board fluent integration and local qualification: [board-fluents.md](board-fluents.md).
