import contextlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import version


class Versions(unittest.TestCase):
    def test_squash_categories(self):
        for title, expected in {
            "refactor(db)!: remove legacy profiles (#12)": "Breaking changes",
            "feat(ui): add a queue (#13)": "Features",
            "fix(http): retry requests": "Bug fixes",
            "perf: reduce memory usage (#14)": "Performance",
            "docs: explain releases": "Maintenance",
        }.items():
            with self.subTest(title=title):
                self.assertEqual(version.category(title), expected)

    def test_auto_takes_one_highest_bump(self):
        for base, titles, expected in (
            ("0.2.3", ["chore(deps): update reqwest"], "0.2.3"),
            ("0.2.3", ["fix: retry requests", "perf: reduce memory usage"], "0.2.4"),
            ("0.2.3", ["fix: retry requests", "feat: add a queue", "feat: add filters"], "0.3.0"),
            ("0.2.3", ["fix!: drop compatibility", "feat: add a queue"], "0.3.0"),
            ("1.2.3", ["fix: retry requests", "fix!: drop compatibility"], "2.0.0"),
        ):
            with self.subTest(base=base, titles=titles):
                self.assertEqual(version.next_version(base, iter(titles), "auto"), expected)

    def test_explicit_bumps_and_empty_history(self):
        for bump, expected in {"patch": "1.2.4", "minor": "1.3.0", "major": "2.0.0"}.items():
            with self.subTest(bump=bump):
                self.assertEqual(version.next_version("1.2.3", ["fix!: remove profiles"], bump), expected)
                self.assertEqual(version.next_version("1.2.3", ["ci: update checks"], bump), expected)
                self.assertEqual(version.next_version("1.2.3", [], bump), "1.2.3")
        self.assertEqual(version.next_version("1.2.3", [], "auto"), "1.2.3")
        with self.assertRaises(ValueError):
            version.next_version("1.2.3", ["fix: retry requests"], "unknown")
        for base in ("1.2.3-dev", "1.2.3+build", "1.02.3"):
            with self.subTest(base=base), self.assertRaises(ValueError):
                version.next_version(base, [], "auto")

    def test_pr_title_and_unchanged_version(self):
        self.assertEqual(version.check("0.2.1", "feat: add a queue", "0.2.1"), "0.2.1")
        with self.assertRaisesRegex(ValueError, "Keep the Brook version unchanged"):
            version.check("0.2.1", "feat: add a queue", "0.3.0")
        for title in ("fiex: typo", "fix", "fix: Title", "fix: a. ", "fix: a.", "fix: a\nb"):
            with self.subTest(title=title), self.assertRaises(ValueError):
                version.check("0.2.1", title, "0.2.1")
        with self.assertRaises(ValueError):
            version.category("fix: retry downloads. (#42)")

    def test_lockfile_mismatch(self):
        with patch("version.git", side_effect=[
            '[package]\nname = "brook"\nversion = "0.2.0"',
            '[[package]]\nname = "brook"\nversion = "0.2.1"',
        ]), self.assertRaisesRegex(ValueError, "version differs"):
            version.read_version("HEAD")


class ReleaseCommit(unittest.TestCase):
    def setUp(self):
        self.repo = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(contextlib.chdir(self.repo))
        version.git("init", "--quiet")
        version.git("config", "user.name", "Initial author")
        version.git("config", "user.email", "initial@example.invalid")
        version.git("config", "core.autocrlf", "false")
        version.git("config", "commit.gpgSign", "false")
        Path("Cargo.toml").write_bytes(b'[package]\r\nname = "brook"\r\nversion = "0.2.1"\r\n')
        Path("Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "brook"\nversion = "0.2.1"\n\n'
            '[[package]]\nname = "brook"\nversion = "0.1.0"\nsource = "registry+example"\n'
        )
        Path("unrelated").write_text("committed\n")
        version.git("add", "--", *version.FILES, "unrelated")
        version.git("commit", "--quiet", "-m", "feat: add a queue")
        self.source = version.git("rev-parse", "HEAD")

    def test_deterministic_commit_leaves_working_tree_and_index_alone(self):
        manifest = Path("Cargo.toml").read_bytes()
        Path("unrelated").write_text("staged\n")
        version.git("add", "--", "unrelated")
        Path("unrelated").write_text("working copy\n")
        old_index = Path(".git/index").read_bytes()

        commit = version.release_commit(self.source, "0.3.0")
        for key, value in {
            "user.name": "Different user",
            "user.email": "different@example.invalid",
            "commit.gpgSign": "true",
            "gpg.program": "does-not-exist",
            "i18n.commitEncoding": "ISO-8859-1",
            "core.autocrlf": "true",
            "core.splitIndex": "true",
        }.items():
            version.git("config", key, value)
        with patch.dict(os.environ, GIT_AUTHOR_DATE="2001-01-01T00:00:00-11:00",
                        GIT_COMMITTER_DATE="2021-01-01T00:00:00+09:00"):
            self.assertEqual(version.release_commit(self.source, "0.3.0"), commit)

        self.assertEqual(version.git("show", "-s", "--format=%P", commit), self.source)
        self.assertEqual(version.git("rev-parse", "HEAD"), self.source)
        self.assertEqual(Path(".git/index").read_bytes(), old_index)
        self.assertEqual(list(Path(".git").glob("sharedindex.*")), [])
        self.assertEqual(Path("unrelated").read_text(), "working copy\n")
        self.assertEqual(Path("Cargo.toml").read_bytes(), manifest)
        self.assertEqual(version.git("diff", "--name-only", self.source, commit).splitlines(),
                         ["Cargo.lock", "Cargo.toml"])
        self.assertEqual(version.read_version(commit), "0.3.0")
        for path in version.FILES:
            original = subprocess.check_output(["git", "show", f"{self.source}:{path}"])
            updated = subprocess.check_output(["git", "show", f"{commit}:{path}"])
            self.assertEqual(updated, original.replace(b'version = "0.2.1"', b'version = "0.3.0"'))

    def test_rejects_non_increasing_version(self):
        for target in ("0.2.0", "0.2.1"):
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "must be newer"):
                version.release_commit(self.source, target)

    def test_checkout_cli_checks_expected_sha_before_switching(self):
        commit = version.release_commit(self.source, "0.3.0")
        command = [sys.executable, version.__file__, "checkout", "v0.3.0"]
        env = {**os.environ, "GITHUB_SHA": self.source}
        failed = subprocess.run([*command, self.source], env=env, capture_output=True, check=False)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn(b"Expected release commit", failed.stderr)
        self.assertEqual(version.git("rev-parse", "HEAD"), self.source)
        subprocess.run([*command, commit], env=env, capture_output=True, check=True)
        self.assertEqual(version.git("rev-parse", "HEAD"), commit)
        self.assertEqual(version.read_version("HEAD"), "0.3.0")
        self.assertEqual(version.git("rev-parse", "--abbrev-ref", "HEAD"), "HEAD")
