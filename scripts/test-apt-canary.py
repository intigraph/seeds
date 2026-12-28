"""Exercise the canary collector against synthetic release and Packages responses."""

import json
import unittest
from http.client import HTTPResponse, IncompleteRead
from io import BytesIO
from unittest.mock import Mock, patch

import apt_canary


def packages(arch):
    return "\n\n".join(
        f"Package: seeds\nArchitecture: {arch}\nVersion: 1.0.{i}-2\n"
        f"Filename: pool/seeds_1.0.{i}-2_{arch}.deb\nSize: 123\nSHA256: {'a' * 64}"
        for i in (1, 2, 3)
    )


class Canary(unittest.TestCase):
    def setUp(self):
        releases = [
            dict(tag_name=f"seeds-ai-v1.0.{i}", draft=i == 5, prerelease=i == 4,
                 published_at="2026-01-01T00:00:00Z")
            for i in reversed(range(6))
        ]
        self.releases = json.dumps(releases)

    def collect(self, arm64):
        responses = {apt_canary.RELEASES: self.releases,
                     f"{apt_canary.CANARY}/binary-amd64/Packages": packages("amd64"),
                     f"{apt_canary.CANARY}/binary-arm64/Packages": arm64}
        with patch.object(apt_canary, "fetch", responses.__getitem__):
            return apt_canary.collect().splitlines()

    def test_complete_indexes_emit_only_heartbeat(self):
        heartbeat, = self.collect(packages("arm64"))
        self.assertTrue(heartbeat.startswith("seeds_apt_check_timestamp_seconds "))

    def test_missing_version_per_architecture(self):
        lag, heartbeat = self.collect(packages("arm64").replace("Package: seeds", "Package: other", 1))
        self.assertEqual(lag, 'seeds_apt_missing_release_timestamp_seconds'
                              '{arch="arm64",version="1.0.1"} 1767225600')
        self.assertTrue(heartbeat.startswith("seeds_apt_check_timestamp_seconds "))

    def test_incomplete_last_entry_reports_missing_release(self):
        for field in ("Filename", "Size", "SHA256"):
            with self.subTest(field=field):
                index = packages("arm64").rsplit("\n" + field + ":", 1)[0]
                lag, heartbeat = self.collect(index)
                self.assertEqual(lag, 'seeds_apt_missing_release_timestamp_seconds'
                                      '{arch="arm64",version="1.0.3"} 1767225600')
                self.assertTrue(heartbeat.startswith("seeds_apt_check_timestamp_seconds "))

    def test_last_entry_requires_full_sha256(self):
        index = packages("arm64")[:-64]
        digest = "aB09" * 16
        for length in range(64):
            with self.subTest(length=length):
                self.assertEqual(apt_canary.indexed_versions(index + digest[:length], "arm64"),
                                 {"1.0.1", "1.0.2"})
        self.assertEqual(apt_canary.indexed_versions(index + digest, "arm64"),
                         {"1.0.1", "1.0.2", "1.0.3"})

    def test_invalid_sha256_cannot_make_an_index_usable(self):
        entry = packages("arm64").split("\n\n")[0]
        for suffix in ("g", "０", "aa"):
            with self.subTest(suffix=suffix), self.assertRaisesRegex(ValueError, "arm64"):
                self.collect(entry[:-1] + suffix)

    def test_complete_unrelated_package_keeps_index_usable(self):
        other = packages("arm64").split("\n\n")[0].replace("Package: seeds", "Package: other")
        index = other + "\n\n" + packages("arm64").replace("a" * 64, "a")
        self.assertEqual(apt_canary.indexed_versions(index, "arm64"), set())

    def test_each_metadata_field_is_required(self):
        entry = packages("arm64").split("\n\n")[0]
        for field in ("Filename", "Size", "SHA256"):
            with self.subTest(field=field), self.assertRaises(ValueError):
                apt_canary.indexed_versions(entry.replace(field + ":", "Other:"), "arm64")

    def test_unusable_index_does_not_refresh_heartbeat(self):
        for index in ("", "<html>Unavailable</html>", "Package: seeds\nArchitecture: arm64\nVersion: 1.0.3-2"):
            with self.subTest(index=index), self.assertRaisesRegex(ValueError, "arm64"):
                self.collect(index)

    def test_short_transfer_does_not_refresh_heartbeat(self):
        body = packages("amd64").encode()
        header = f"HTTP/1.1 200 OK\r\nContent-Length: {len(body)}\r\n\r\n".encode()
        sock = Mock()
        sock.makefile.return_value = BytesIO(header + body[:len(body) // 2])
        response = HTTPResponse(sock)
        response.begin()
        with patch.object(apt_canary, "urlopen", side_effect=[BytesIO(self.releases.encode()), response]):
            with self.assertRaises(IncompleteRead):
                apt_canary.collect()

    def test_unavailable_index_does_not_refresh_heartbeat(self):
        with patch.object(apt_canary, "fetch", side_effect=[self.releases, TimeoutError]):
            with self.assertRaises(TimeoutError):
                apt_canary.collect()


if __name__ == "__main__":
    unittest.main()
