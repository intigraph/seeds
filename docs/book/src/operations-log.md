# Operations log

Machine records can leave the work board without losing IDs or comments.
Close an `ops` record with an explicit disposition first, then plan a move:

```sh
sd archive --operations-log --id project-example --closed-before 2030-01-01T00:00:00Z --protect protect.json --batch 1
```

The destination is the project graph with `#operations-log` appended. Only the
explicit IDs are considered; ordinary work, open records, protected dependency
targets and existing destination records are refused or retained. Add `--execute
--log move.jsonl` to move the selected records. The SDK logs each intent before
sending one signed update and verifies exact source/destination facts afterward.
An uncertain result stops the run; inspect both graphs before continuing.

Restore with `sd unarchive --operations-log --from-log move.jsonl --execute`.
The inverse retains the recorded closed disposition. Reopening work is a separate
operator action. Do not mix archive and operations-log intent files.

Remote creates reserve IDs across the work, ephemeral, archive and operations-log graphs. Moving a record does not release its ID. A keyed create targeting an ID owned by another graph is refused. Restore moved records before downgrading to an SDK without this reservation.

Exact-ID operations-log selection checks incoming dependencies against the named targets. Live resume notes are read with literal status selection and complete bounded results. Unknown status metadata or a truncated protection read refuses the move.

## Read one record

Keep the normal remote project selected and run
`sd show --operations-log project-example --json`. The command derives the
log graph from that project and reads only the current record and its comments.
The default shows the five latest comments. Use `--all-comments` for all of them.
The JSON row carries `operations_log: true`. The read leaves board dependencies
unresolved and does not refresh external blockers.

This scope requires one ID. It rejects historical reads, local stores and
graph sets. A configured push reader must still match the project. The log
is outside its board replica, so the command reads the log directly from the
primary. An ordinary board read never falls back to this log.
