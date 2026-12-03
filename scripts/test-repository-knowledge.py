#!/usr/bin/env python3
"""Curated-source refusal controls. Lookup fixtures are not index coverage proof.

# arming: ci; release contract invokes this script.
"""

import contextlib
import hashlib
import io
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("knowledge", ROOT / "scripts/build-repository-knowledge.py")
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


builder_spec = importlib.util.spec_from_file_location("share_builder", ROOT / "scripts/build-repository-share.py")
builder = importlib.util.module_from_spec(builder_spec)
builder_spec.loader.exec_module(builder)


class ReleaseSnapshot(unittest.TestCase):
    def test_real_git_archive_excludes_untracked_key_and_preserves_source(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            source = root / "source"
            source.mkdir()
            subprocess.run(["git", "init", "-q", str(source)], check=True)
            (source / "README.md").write_text("tracked pointer source\n")
            subprocess.run(["git", "-C", str(source), "add", "README.md"], check=True)
            subprocess.run(
                [
                    "git",
                    "-C",
                    str(source),
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.org",
                    "commit",
                    "-qm",
                    "fixture",
                ],
                check=True,
            )
            (source / "private.key").write_text("synthetic untracked sentinel")
            revision = subprocess.check_output(["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
            copied = builder.materialize_release(source, revision, root / "copied")
            self.assertEqual((copied / "README.md").read_bytes(), (source / "README.md").read_bytes())
            self.assertFalse((copied / "private.key").exists())
            self.assertEqual((source / "private.key").read_text(), "synthetic untracked sentinel")
            self.assertFalse((source / ".bobbin").exists())


class AlignmentCarrier(unittest.TestCase):
    def test_explicit_empty_positive_missing_corrupt_and_nonempty_negative(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            target = root / "docs/knowledge"
            target.mkdir(parents=True)
            for name in ("alignments.ttl", "alignment-status.json"):
                shutil.copyfile(ROOT / "docs/knowledge" / name, target / name)
            self.assertIn("@prefix sssom:", builder.alignment_carrier(root))
            data = target / "alignments.ttl"
            original = data.read_text()
            data.unlink()
            with self.assertRaises(FileNotFoundError):
                builder.alignment_carrier(root)
            data.write_text(original + "<urn:x> <urn:p> <urn:y> .\n")
            with self.assertRaisesRegex(ValueError, "corrupt"):
                builder.alignment_carrier(root)
            import hashlib

            status = json.loads((target / "alignment-status.json").read_text())
            status["carrier_sha256"] = hashlib.sha256(data.read_bytes()).hexdigest()
            (target / "alignment-status.json").write_text(json.dumps(status))
            with self.assertRaisesRegex(ValueError, "mapping data"):
                builder.alignment_carrier(root)
            data.write_text("@prefix owl: <http://www.w3.org/2002/07/owl#> . <urn:x> <urn:p> <urn:y> .\n")
            status["carrier_sha256"] = hashlib.sha256(data.read_bytes()).hexdigest()
            (target / "alignment-status.json").write_text(json.dumps(status))
            with self.assertRaisesRegex(ValueError, "mapping data"):
                builder.alignment_carrier(root)

    def test_engine_must_seal_the_exact_reviewed_carrier(self):
        import hashlib

        expected = (ROOT / "docs/knowledge/alignments.ttl").read_bytes()
        sealed = {"files": {"alignments": "alignments.ttl"}, "alignments_hash": "sha256:" + hashlib.sha256(expected).hexdigest()}
        with tempfile.TemporaryDirectory() as folder:
            stage = Path(folder)
            (stage / "alignments.ttl").write_bytes(expected)
            (stage / "manifest.json").write_text(json.dumps(sealed))
            builder.sealed_carrier(stage, expected)
            # An engine that predates the member writes neither field nor file.
            (stage / "manifest.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "did not seal"):
                builder.sealed_carrier(stage, expected)
            (stage / "manifest.json").write_text(json.dumps(sealed))
            (stage / "alignments.ttl").write_bytes(expected + b"# altered\n")
            with self.assertRaisesRegex(ValueError, "did not seal"):
                builder.sealed_carrier(stage, expected)
            (stage / "alignments.ttl").unlink()
            with self.assertRaisesRegex(ValueError, "did not seal"):
                builder.sealed_carrier(stage, expected)


class Knowledge(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.registry = json.loads((ROOT / "docs/knowledge/repository-knowledge.json").read_text())
        for source in {r["source"] for r in self.registry["records"]}:
            target = self.root / source
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / source, target)
        (self.root / "docs/knowledge").mkdir(parents=True)
        self.save()

    def save(self):
        (self.root / "docs/knowledge/repository-knowledge.json").write_text(json.dumps(self.registry))

    def render(self, lookup=lambda _: "actual-index-label-fixture"):
        return module.render(self.root, "1" * 40, lookup)

    def test_source_bound_nonempty_content(self):
        text = self.render()
        self.assertIn("2592000", text)
        self.assertIn("reviewAfter", text)
        self.assertIn('knowledgeKind> "idea"', text)
        self.assertIn('interfaceKind> "file-format"', text)
        self.assertIn('supersessionStatus> "not-recorded-in-source"', text)
        self.assertIn('startHereOrder> "3"^^', text)
        self.assertNotIn("/content>", text)
        self.assertNotIn("owl#sameAs", text)

    def test_absent_or_ambiguous_index_pointer_refuses(self):
        for value in (None, False, ""):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "absent or ambiguous"):
                self.render(lambda _: value)

    def test_changed_source_regenerates_and_flags_summary(self):
        record = self.registry["records"][0]
        path = self.root / record["source"]
        path.write_text(path.read_text() + "\nchanged\n")
        before = (self.root / "docs/knowledge/repository-knowledge.json").read_bytes()
        with contextlib.redirect_stderr(io.StringIO()) as warnings:
            text = self.render()
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        self.assertIn('sourceHash> "' + digest + '"', text)
        self.assertIn("summary may be stale: " + record["source"], warnings.getvalue())
        self.assertIn(record["summary"], text)
        self.assertEqual(before, (self.root / "docs/knowledge/repository-knowledge.json").read_bytes())

    def test_readme_edit_without_refresh_passes_ci_generator(self):
        record = self.registry["records"][0]
        record["source"] = "README.md"
        record["subject"] = module.A + "doc/seeds/README.md"
        path = self.root / "README.md"
        path.write_text("original\n")
        record["source_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        self.save()
        path.write_text("README edit without a witness refresh\n")
        result = subprocess.run(
            [sys.executable, str(ROOT / "scripts/build-repository-knowledge.py"), str(self.root)],
            capture_output=True, text=True, check=True,
        )
        self.assertEqual(json.loads(result.stdout)["README.md"], hashlib.sha256(path.read_bytes()).hexdigest())
        self.assertIn("summary may be stale: README.md", result.stderr)
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertIn(hashlib.sha256(path.read_bytes()).hexdigest(), self.render())

    def test_unsafe_and_missing_sources_still_refuse(self):
        for path in ("../outside", "/outside", "missing"):
            self.registry["records"][0]["source"] = path
            self.save()
            with self.subTest(path=path), self.assertRaises((ValueError, FileNotFoundError)):
                self.render()

    def test_guessed_identity_refuses(self):
        self.registry["records"][0]["subject"] = "https://example.org/guessed"
        self.save()
        with self.assertRaisesRegex(ValueError, "source-backed"):
            self.render()

    def test_missing_required_content_refuses(self):
        self.registry["records"] = [r for r in self.registry["records"] if r["kind"] != "decision"]
        self.save()
        with self.assertRaisesRegex(ValueError, "inventory incomplete"):
            self.render()

    def test_bad_freshness_and_private_summary_refuse(self):
        self.registry["max_age_seconds"] = 0
        self.save()
        with self.assertRaisesRegex(ValueError, "freshness"):
            self.render()
        self.registry["max_age_seconds"] = 30
        self.registry["records"][0]["summary"] = "read /home/private/file"
        self.save()
        with self.assertRaisesRegex(ValueError, "private summary"):
            self.render()

    @unittest.skipUnless(os.environ.get("QUIPU_TEST_BIN"), "native schema control requires explicit test artifact")
    def test_actual_native_schema_positive_and_missing_freshness_negative(self):
        data = self.root / "curated.ttl"
        data.write_text(self.render())
        args = [
            os.environ["QUIPU_TEST_BIN"],
            "validate",
            "--shapes",
            str(ROOT / "docs/knowledge/repository-knowledge.shapes.ttl"),
            "--data",
            str(data),
            "--format",
            "json",
        ]
        positive = subprocess.run(args, capture_output=True, text=True, cwd=self.root)
        self.assertEqual(positive.returncode, 0, positive.stderr + positive.stdout)
        data.write_text("\n".join(line for line in data.read_text().splitlines() if "/reviewAfter>" not in line))
        negative = subprocess.run(args, capture_output=True, text=True, cwd=self.root)
        self.assertNotEqual(negative.returncode, 0, negative.stdout)


class ReleaseAliases(unittest.TestCase):
    """aegis-asv: tracked agent-file aliases no longer block a release."""

    def release(self, folder, links):
        source = Path(folder) / "source"
        source.mkdir()
        subprocess.run(["git", "init", "-q", str(source)], check=True)
        (source / "AGENTS.md").write_text("agent guide\n")
        (source / "docs").mkdir()
        (source / "docs/guide.md").write_text("guide\n")
        for name, target in links.items():
            (source / name).symlink_to(target)
        subprocess.run(["git", "-C", str(source), "add", "-A"], check=True)
        subprocess.run(
            ["git", "-C", str(source), "-c", "user.name=fixture",
             "-c", "user.email=fixture@example.org", "commit", "-qm", "fixture"],
            check=True,
        )
        revision = subprocess.check_output(
            ["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
        return builder.materialize_release(source, revision, Path(folder) / "copied")

    def test_alias_of_tracked_file_is_skipped_and_target_copied_once(self):
        with tempfile.TemporaryDirectory() as folder:
            copied = self.release(folder, {"CLAUDE.md": "AGENTS.md", "GEMINI.md": "AGENTS.md",
                                           "docs/also.md": "guide.md"})
            self.assertEqual((copied / "AGENTS.md").read_text(), "agent guide\n")
            self.assertEqual((copied / "docs/guide.md").read_text(), "guide\n")
            for alias in ("CLAUDE.md", "GEMINI.md", "docs/also.md"):
                self.assertFalse((copied / alias).exists() or (copied / alias).is_symlink())

    def test_other_links_refuse(self):
        for name, target in {
            "absolute": "/etc/hostname",
            "escaping": "../outside.md",
            "dangling": "missing.md",
            "directory": "docs",
            "chained": "CLAUDE.md",
        }.items():
            links = {"CLAUDE.md": "AGENTS.md", "LINK.md": target}
            with self.subTest(name=name), tempfile.TemporaryDirectory() as folder:
                with self.assertRaisesRegex(ValueError, "unsupported tracked release member"):
                    self.release(folder, links)

if __name__ == "__main__":
    unittest.main()
