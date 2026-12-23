"""Offline regression cases for provider selection in Rust callers."""

import unittest

from forge_lint import findings


class ForgeLintTests(unittest.TestCase):
    def test_dispatch(self):
        for code in (
            'matches!(to, Some("github"))',
            'matches!(name,\n "GitLab")',
            '"github" => build(),',
            'Some("forgejo") => build(),',
            'name == "GitHub"',
            '"gitlab" != name',
            'name.eq_ignore_ascii_case("forgejo")',
            'if let Some("github") = name {}',
            '#[arg(value_parser = ["github"])]',
        ):
            with self.subTest(code=code):
                self.assertEqual(list(findings("\n" + code, ".rs")), [2])

    def test_non_dispatch(self):
        code = """
        // "github" => example,
        /* name == "gitlab" */
        let example = Some("github");
        matches!(value, Some("directory"));
        assert_eq!(name, "forgejo");
        """
        self.assertEqual(list(findings(code, ".rs")), [])


if __name__ == "__main__":
    unittest.main()
