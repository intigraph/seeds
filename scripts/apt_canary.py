"""Emit node_exporter textfile metrics for the seeds apt canary channel."""

import json
import re
import time
from datetime import datetime
from email.parser import Parser
from urllib.request import urlopen

RELEASES = "https://api.github.com/repos/intigraph/seeds/releases"
CANARY = "https://scbrown.github.io/apt/dists/canary/main"


def fetch(url):
    with urlopen(url, timeout=15) as response:
        return response.read().decode()


def indexed_versions(packages, arch):
    required = ("Package", "Architecture", "Version", "Filename", "Size")
    has_complete_entry = False
    versions = set()
    for stanza in packages.split("\n\n"):
        fields = Parser().parsestr(stanza)
        if not all(fields.get(key, "").strip() for key in required):
            continue
        if not re.fullmatch(r"[0-9a-fA-F]{64}", fields.get("SHA256", "")):
            continue
        has_complete_entry = True
        if fields["Package"] == "seeds" and fields["Architecture"] == arch:
            match = re.fullmatch(r"(.+)-[0-9]+", fields["Version"])
            if match:
                versions.add(match[1])
    if not has_complete_entry:
        raise ValueError(f"No complete entries in {arch} Packages index")
    return versions


def collect():
    # Match the apt builder's release order and --latest 3 retention window.
    releases = [r for r in json.loads(fetch(RELEASES))
                if not r["draft"] and not r["prerelease"]
                and r["tag_name"].startswith("seeds-ai-v")][:3]
    if not releases:
        raise ValueError("No published seeds releases found")
    lines = []
    for arch in ("amd64", "arm64"):
        versions = indexed_versions(fetch(f"{CANARY}/binary-{arch}/Packages"), arch)
        for release in releases:
            version = release["tag_name"].removeprefix("seeds-ai-v")
            if version in versions:
                continue
            published = datetime.fromisoformat(release["published_at"].replace("Z", "+00:00"))
            lines.append(
                f'seeds_apt_missing_release_timestamp_seconds{{arch="{arch}",'
                f'version={json.dumps(version)}}} {int(published.timestamp())}'
            )
    lines.append(f"seeds_apt_check_timestamp_seconds {int(time.time())}")
    return "\n".join(lines)


if __name__ == "__main__":
    print(collect())
