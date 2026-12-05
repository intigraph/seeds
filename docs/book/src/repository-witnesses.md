# Repository knowledge witnesses

Repository knowledge has two distinct inputs: reviewed summaries in
`docs/knowledge/repository-knowledge.json`, and generated hashes of source files.
The registry's `source_sha256` records the source at summary review time. It is
an advisory review baseline; do not refresh those pins for ordinary source edits.

CI regenerates witnesses on pull requests, main, tags and merge groups with:

```sh
python3 scripts/build-repository-knowledge.py --output /tmp/source-witnesses.json
```

The `source-witnesses` CI artifact contains hashes computed from that checkout.
Merge-group coverage avoids bot commits and branch write credentials, including
for fork contributions. Generated witness artifacts are not committed to source.

Release pendant generation uses the same hashing function on its archived
release snapshot and writes the current hash into each `sourceHash` fact. Thus
the shipped witness covers the shipped content even when a reviewed baseline
is older. A difference emits a warning that the summary may need review; it
does not reject the release or rewrite summary text, review time or freshness.
Missing files, unsafe paths, unresolved indexed pointers and invalid curated
content still fail.

The alignment carrier's `carrier_sha256` is an approval seal for reviewed mapping
input, rather than a derived source witness. It remains strict, as do downloaded
asset checksums, executable pins and generated archive/manifest integrity checks.
Changing those bytes requires their existing approval or producer path.

`python3 scripts/test-repository-knowledge.py` exercises a README edit without
updating its review baseline, verifies both generated witnesses and rendered
facts against the new bytes, and checks that summaries and registry stay intact.
