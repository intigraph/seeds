"""Exercise the canary collector against synthetic release and Packages responses."""

import json
import unittest
from unittest.mock import patch

import apt_canary


class Canary(unittest.TestCase):
    def test_missing_version_per_architecture(self):
        releases = [
            dict(tag_name=f"seeds-ai-v1.0.{i}", draft=i == 5, prerelease=i == 4,
                 published_at="2026-01-01T00:00:00Z")
            for i in reversed(range(6))
        ]
        responses = {apt_canary.RELEASES: json.dumps(releases)}
        for arch in ("amd64", "arm64"):
            responses[f"{apt_canary.CANARY}/binary-{arch}/Packages"] = "\n\n".join(
                f"Package: {package}\nArchitecture: {arch}\nVersion: 1.0.{i}-2"
                for i in (1, 2, 3)
                for package in ["other" if arch == "arm64" and i == 2 else "seeds"]
            )
        with patch.object(apt_canary, "fetch", responses.__getitem__):
            lag, heartbeat = apt_canary.collect().splitlines()
        self.assertEqual(lag, 'seeds_apt_missing_release_timestamp_seconds'
                              '{arch="arm64",version="1.0.2"} 1767225600')
        self.assertTrue(heartbeat.startswith("seeds_apt_check_timestamp_seconds "))

    def test_unavailable_index_does_not_refresh_heartbeat(self):
        release = dict(tag_name="seeds-ai-v1.0.0", draft=False, prerelease=False)
        with patch.object(apt_canary, "fetch", side_effect=[json.dumps([release]), TimeoutError]):
            with self.assertRaises(TimeoutError):
                apt_canary.collect()


if __name__ == "__main__":
    unittest.main()
