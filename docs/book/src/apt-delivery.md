# Signed apt release delivery

Configure the repository secret `APT_DISPATCH_TOKEN` before the next release.
Use a fine-grained token restricted to `scbrown/apt` with Contents write access.
After publishing a release, the **Notify signed apt repository** job sends
`release-published`. If it fails, correct the credential or network issue and
rerun that job. A 204 response acknowledges the event. Check the [publisher
runs](https://github.com/scbrown/apt/actions/workflows/publish.yml) for a
`repository_dispatch` run and verify the version appears in both canary
indexes within 30 minutes of publication.

## Monitor canary freshness

Run the following every five minutes with Python 3.9 or newer from the checkout.
Set `TEXTFILE_DIR` to the node_exporter textfile collector directory. Keep
the previous scrape on failure so its timestamp can expire.

```sh
set -eu
tmp=$(mktemp "$TEXTFILE_DIR/seeds-apt.XXXXXX")
trap 'rm -f "$tmp"' EXIT
python3 scripts/apt_canary.py > "$tmp"
chmod 644 "$tmp"
mv "$tmp" "$TEXTFILE_DIR/seeds-apt.prom"
```

Load `monitoring/apt-canary.yml` in Prometheus on the instance scraping that
exporter and route warning alerts. Test with
`promtool test rules monitoring/apt-canary.test.yml`.

The collector checks the same three recent published, non-prerelease seeds
releases selected by the apt builder. It ignores the Debian revision and checks
each architecture separately. A missing version alerts after 60 minutes from
publication. A missing heartbeat or one older than 15 minutes indicates a
collector or scrape problem. The check measures visibility in the public
Packages files. Clients still verify signatures through apt.
