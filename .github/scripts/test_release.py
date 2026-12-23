import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import publish
import version


class Versions(unittest.TestCase):
    def test_rules(self):
        for title, expected in {
            "fix(http): retry requests": "0.2.1",
            "perf: reduce memory usage": "0.2.1",
            "feat: add a queue": "0.3.0",
            "refactor(db)!: remove legacy profiles": "0.3.0",
            "fix!: drop compatibility": "0.3.0",
            "chore(deps): bump reqwest": "0.2.0",
            "ci: test releases": "0.2.0",
        }.items():
            with self.subTest(title=title):
                self.assertEqual(version.next_version("0.2.0", title), expected)
        self.assertEqual(version.next_version("1.2.3", "feat!: change profiles"), "2.0.0")

    def test_invalid_titles(self):
        for title in ("fiex: typo", "fix", "fix: ", "fix: Title", "fix: title.", "fix: a\nb"):
            with self.subTest(title=title), self.assertRaises(ValueError):
                version.next_version("0.2.0", title)

    def test_recalculate_from_base_on_edit_or_merge(self):
        with self.assertRaises(ValueError):
            version.check("0.2.0", "feat: add a queue", "0.2.1")
        with self.assertRaises(ValueError):
            version.check("0.2.0", "docs: update readme", "0.2.1")
        self.assertEqual(version.check("0.2.1", "fix: retry downloads", "0.2.2"), "0.2.2")

    def test_initial_release_only_for_designated_pr(self):
        pr = {"number": 123, "title": "ci: automate releases"}
        self.assertEqual(publish.release_tag(pr, "0.2.0", "0.2.0", "123"), "v0.2.0")
        self.assertIsNone(publish.release_tag(pr, "0.2.0", "0.2.0", ""))
        self.assertIsNone(publish.release_tag(pr, "0.2.0", "0.2.0", "124"))
        with self.assertRaises(ValueError):
            publish.release_tag(pr, "0.2.0", "0.2.1", "123")
        pr["title"] = "fix: retry downloads"
        self.assertEqual(publish.release_tag(pr, "0.2.0", "0.2.1", "124"), "v0.2.1")

    def test_lockfile_mismatch(self):
        with patch("version.git", side_effect=[
            '[package]\nname = "brook"\nversion = "0.2.0"',
            '[[package]]\nname = "brook"\nversion = "0.2.1"',
        ]), self.assertRaises(ValueError):
            version.read_version("HEAD")

    def test_title_edit_can_undo_a_feature_bump(self):
        for title in ("docs: update readme", "fix: retry downloads"):
            target = version.next_version("0.2.0", title)
            with self.subTest(title=title), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                package = 'name = "brook"\nversion = "0.3.0"\n'
                (root / "Cargo.toml").write_text('[package]\n' + package + 'edition = "2021"\n')
                (root / "Cargo.lock").write_text('version = 4\n\n[[package]]\n' + package)
                version.update_files(root, target)
                files = [(root / f).read_text() for f in version.FILES]
                self.assertEqual(version.versions(*files), (target, target))


class Release(unittest.TestCase):
    @patch("sys.argv", ["publish.py", "--plan"])
    @patch("publish.publish")
    @patch("publish.read_version")
    @patch("publish.api")
    def test_only_release_commits_plan_builds(self, api, read_version, publish_release):
        for title, version, initial, tag in [
            ("ci: publish releases", "0.2.0", "64", "v0.2.0"),
            ("ci: update checks", "0.2.0", "12", ""),
            ("docs: fix spelling", "0.2.0", "12", ""),
            ("fix: retry downloads", "0.2.1", "12", "v0.2.1"),
        ]:
            with self.subTest(title=title), tempfile.TemporaryDirectory() as tmp:
                output = Path(tmp) / "output"
                api.return_value = [{"number": 64, "merged_at": "today", "base": {"ref": "main"},
                                     "merge_commit_sha": "abc", "title": title}]
                read_version.side_effect = ("0.2.0", version)
                with patch.dict(os.environ, GITHUB_SHA="abc", GITHUB_OUTPUT=str(output),
                                INITIAL_PR=initial):
                    publish.main()
                self.assertEqual(output.read_text(), f"tag={tag}\n")
                publish_release.assert_not_called()

    def test_changelog(self):
        pr = {"title": "fix: retry downloads",
              "body": "## Why\r\nReason\r\n## Changelog\r\n\r\nRetries.\r\n\r\n## How to test\r\nRun"}
        self.assertEqual(publish.changelog(pr), "Retries.")
        body = "## Verification\nTests ran.\n## Changelog\n<!-- Explain the change -->\nRetries."
        self.assertEqual(publish.changelog(dict(pr, body=body)), "Retries.")
        for body in (None, "no section", "## Changelog\n\n## How to test\nRun",
                     "## Changelog\n<!-- A placeholder\nfor release notes -->"):
            self.assertEqual(publish.changelog(dict(pr, body=body)), pr["title"])

    def sign(self, directory):
        private = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
        public = directory.parent / "test.pub"
        subprocess.run(["openssl", "pkey", "-pubout", "-out", public], input=private, check=True)
        self.enterContext(patch("publish.UPDATE_KEY", public))
        with patch.dict(os.environ, BROOK_UPDATE_KEY=private.decode()):
            publish.checksums(directory, "0.2.0", signing=True)

    def test_signed_manifest_detects_tampering(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "dist"
            directory.mkdir()
            for suffix in publish.SUFFIXES.values():
                asset = directory / f"Brook-0.2.0-{suffix}"
                asset.write_bytes(b"archive")
            with patch.dict(os.environ, BROOK_UPDATE_KEY=""), self.assertRaises(ValueError):
                publish.checksums(directory, "0.2.0", signing=True)
            self.sign(directory)
            hashes = publish.checksums(directory, "0.2.0")
            self.assertEqual(len(hashes), 5)
            signature = directory / "SHA256SUMS.sig"
            self.assertEqual(hashes[signature.name], hashlib.sha256(signature.read_bytes()).hexdigest())
            asset.write_bytes(b"altered")
            with self.assertRaises(ValueError):
                publish.checksums(directory, "0.2.0")
            asset.write_bytes(b"archive")
            signature.write_bytes(bytes(64))
            with self.assertRaises(subprocess.CalledProcessError):
                publish.checksums(directory, "0.2.0")

    @patch("publish.api")
    def test_never_move_tags(self, api):
        api.return_value = [{"ref": "refs/tags/v0.2.0", "object": {"sha": "abc"}}]
        publish.ensure_tag("v0.2.0", "abc")
        with self.assertRaises(ValueError):
            publish.ensure_tag("v0.2.0", "def")
        self.assertEqual(api.call_count, 2)

    @patch("publish.api")
    def test_incomplete_upload_is_not_published(self, api):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "dist"
            directory.mkdir()
            with self.assertRaises(ValueError):
                publish.publish({}, "abc", "v0.2.0", directory)
            api.assert_not_called()
            for suffix in publish.SUFFIXES.values():
                (directory / f"Brook-0.2.0-{suffix}").write_bytes(b"archive")
            with self.assertRaises(ValueError):
                publish.publish({}, "abc", "v0.2.0", directory)
            api.assert_not_called()
            self.sign(directory)
            api.side_effect = [[], {}, [[]], {"id": 42}, {"assets": []}]
            with patch("publish.subprocess.run"), self.assertRaises(ValueError):
                publish.publish({"number": 1, "body": None, "title": "ci: ship", "html_url": "url"},
                                "abc", "v0.2.0", directory)
            manifest = (directory / "SHA256SUMS").read_text()
            self.assertEqual(manifest.count(hashlib.sha256(b"archive").hexdigest()), 3)
            self.assertEqual(api.call_args.args, ("releases/42",))

    @patch("publish.subprocess.run")
    @patch("publish.api")
    @patch("publish.checksums", return_value={"SHA256SUMS": "0123"})
    def test_retry_resumes_only_the_matching_draft(self, checksums, api, upload):
        draft = {"id": 42, "target_commitish": "abc", "draft": True, "tag_name": "v0.2.0"}
        assets = [{"name": "SHA256SUMS", "digest": "sha256:0123"}]
        tag = {"ref": "refs/tags/v0.2.0", "object": {"sha": "abc"}}
        api.side_effect = [[tag], [[draft]], {"assets": assets}, tag, {"html_url": "published"}]
        publish.publish({}, "abc", "v0.2.0", Path("dist"))
        self.assertIn("draft=false", api.call_args.args)
        api.side_effect = [[tag], [[dict(draft, draft=False, assets=assets)]]]
        publish.publish({}, "abc", "v0.2.0", Path("dist"))
        upload.assert_called_once()

    @patch("publish.subprocess.run")
    @patch("publish.api")
    @patch("publish.checksums", return_value={"SHA256SUMS.sig": "0123"})
    def test_retry_rejects_replaced_signature_without_touching_release(self, checksums, api, upload):
        tag = {"ref": "refs/tags/v0.3.0", "object": {"sha": "abc"}}
        release = {"draft": False, "tag_name": "v0.3.0",
                   "assets": [{"name": "SHA256SUMS.sig", "digest": "sha256:abcd"}]}
        api.side_effect = [[tag], [[release]]]
        with self.assertRaisesRegex(ValueError, "Published assets differ"):
            publish.publish({}, "abc", "v0.3.0", Path("dist"))
        upload.assert_not_called()
