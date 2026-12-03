# Repository knowledge witnesses

The repository pendant builder generates each `sourceHash` from the exact tracked
release snapshot it exports. CI also regenerates a `repository-witnesses` artifact
for its checkout with `python3 scripts/build-repository-knowledge.py`. Both paths
use the same generator. No branch write permission or manual hash commit is
needed, including for fork pull requests.

`docs/knowledge/repository-knowledge.json` contains human-reviewed summaries and
review-time hash baselines. A difference from a baseline warns that the summary
may be stale; it does not prevent generation. Do not refresh those baselines merely
to satisfy CI. Update summaries and their review metadata through content review.
Generation does not change summary text, review dates or freshness deadlines.

A generated hash proves which file bytes shipped, not that a summary remains
accurate. Missing files, paths outside the snapshot, unresolved indexed pointers,
invalid summaries and malformed freshness metadata still fail. Alignment carrier
hashes protect separately reviewed mapping approvals and remain strict; they are
not generated source witnesses.

This repository uses generation during its existing pendant publication path
rather than bot commits: the publisher materializes the explicit release commit,
then renders knowledge before sealing the share. This keeps hashes tied to the
actual release content and avoids extra commits that can invalidate merge checks.
The hosted CI artifact is diagnostic; release generation remains authoritative.

The CI source controls include a README edit without a baseline refresh, asserting
that generation succeeds, emits the new hash and flags the potentially stale
summary. They also check that source changes leave the curated registry unchanged.
