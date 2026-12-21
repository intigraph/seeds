"""Run the release notification step offline, with curl replaced by a shell function."""

import subprocess
import re
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/release.yml"
JOB = WORKFLOW.read_text().split("\n  notify-apt:\n", 1)[1]
JOB = re.split(r"^  [^ ]", JOB, maxsplit=1, flags=re.MULTILINE)[0]
STEP = JOB.split("        run: |\n", 1)[1]


class AptDispatch(unittest.TestCase):
    def test_only_after_publication(self):
        self.assertIn("    needs: release\n", JOB)
        self.assertIn("needs.release.result == 'success' && inputs.dry_run != true", JOB)
        self.assertIn("secrets.APT_DISPATCH_TOKEN", JOB)
        self.assertNotIn("continue-on-error", JOB)

    def dispatch(self, status="204", token="test-only", rc=0):
        mock = """
        curl() {
          echo called >&2
          read -r header
          [[ "$header" == "Authorization: Bearer test-only" ]] || return 1
          [[ "$*" != *test-only* ]] || return 1
          [[ "$*" == *'--data {"event_type":"release-published"}'* ]] || return 1
          [[ "$*" == *' https://api.github.com/repos/scbrown/apt/dispatches' ]] || return 1
          printf '%s' "$STATUS"
          return "$RC"
        }
        """
        result = subprocess.run(
            ["/bin/bash", "-c", mock + STEP],
            env={"APT_TOKEN": token, "STATUS": status, "RC": str(rc), "PATH": "/nonexistent"},
            capture_output=True, text=True,
        )
        self.assertEqual(result.stderr.count("called"), int(bool(token)))
        self.assertNotIn("test-only", result.stdout + result.stderr)
        return result

    def test_missing_token_warns_and_skips_dispatch(self):
        result = self.dispatch(token="")
        self.assertEqual(result.returncode, 0)
        self.assertIn("::warning::APT_DISPATCH_TOKEN", result.stdout)
        self.assertIn("scheduled", result.stdout)
        self.assertNotIn("::error::", result.stdout + result.stderr)

    def test_requires_acknowledgement(self):
        self.assertEqual(self.dispatch().returncode, 0)
        self.assertNotEqual(self.dispatch(rc=28).returncode, 0)
        for status in ("200", "302", "403", "500"):
            with self.subTest(status=status):
                self.assertNotEqual(self.dispatch(status).returncode, 0)


if __name__ == "__main__":
    unittest.main()
