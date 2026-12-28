from contextlib import chdir
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import publish
from version import git


class Planning(unittest.TestCase):
    def setUp(self):
        root = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(chdir(root))
        self.enterContext(patch.dict(os.environ, GIT_AUTHOR_NAME="Test", GIT_COMMITTER_NAME="Test",
                                     GIT_AUTHOR_EMAIL="test@example.org", GIT_COMMITTER_EMAIL="test@example.org"))
        self.latest = self.enterContext(patch("publish.api", return_value={"tag_name": "v0.7.1"}))
        git("init", "-q", "-b", "main")
        git("config", "commit.gpgSign", "false")
        git("config", "tag.gpgSign", "false")
        package = 'name = "brook"\nversion = "0.7.1"\n'
        Path("Cargo.toml").write_text("[package]\n" + package)
        Path("Cargo.lock").write_text("[[package]]\n" + package)
        git("add", "Cargo.toml", "Cargo.lock")
        self.base = self.commit("fix: last automatic release")
        git("tag", "v0.7.1")

    def commit(self, title):
        git("commit", "-q", "--allow-empty", "-m", title)
        return git("rev-parse", "HEAD")

    def test_release_range_across_transition_and_concurrent_merge(self):
        self.commit("fix: retry downloads (#77)")
        head = self.commit("feat: add notifications (#78)")
        later = self.commit("perf: reduce memory usage (#79)")
        base, tag, commit, changes = publish.plan(head, "auto")
        self.assertEqual((base, tag), ("v0.7.1", "v0.8.0"))
        self.assertEqual([sha for sha, _ in changes], [git("rev-parse", f"{head}^"), head])
        self.assertEqual(git("rev-parse", f"{commit}^"), head)
        self.assertEqual(git("rev-parse", "main"), later)
        git("tag", tag, commit)
        # A reserved tag or interrupted draft does not advance the published baseline.
        self.assertEqual(publish.plan(head, "auto"), (base, tag, commit, changes))
        self.latest.return_value = {"tag_name": tag}
        self.assertEqual(publish.plan(head, "major"), (tag, "", "", []))
        base, tag, _, changes = publish.plan(later, "auto")
        self.assertEqual((base, tag), ("v0.8.0", "v0.8.1"))
        self.assertEqual(changes, [[later, "perf: reduce memory usage (#79)"]])
        with self.assertRaises(ValueError):
            publish.plan(self.base, "auto")

    def test_maintenance_release_requires_explicit_bump(self):
        head = self.commit("ci: update checks")
        with patch.dict(os.environ, GITHUB_SHA=head, GITHUB_OUTPUT="output", BUMP="auto"), \
                patch("sys.argv", ["publish.py", "--plan"]):
            publish.main()
        self.assertEqual(Path("output").read_text(), "base=v0.7.1\ntag=\ncommit=\n")
        self.assertEqual(publish.plan(head, "patch")[1], "v0.7.2")

    def test_explicit_bump_includes_unrecognized_squash_subjects(self):
        self.commit("Hotfix update (#8)")
        head = self.commit("fix: follow up (#90)")
        with self.assertRaisesRegex(ValueError, "select patch, minor or major"):
            publish.plan(head, "auto")
        _, tag, _, changes = publish.plan(head, "patch")
        self.assertEqual(tag, "v0.7.2")
        self.latest.return_value = []
        notes = publish.release_notes(changes)
        self.assertIn("### Maintenance\n\n- Hotfix update (#8)", notes)
        self.assertIn("### Bug fixes\n\n- fix: follow up (#90)", notes)

    @patch("publish.publish")
    def test_changed_plan_prevents_publication(self, publish_release):
        head = self.commit("fix: handle retries")
        with patch.dict(os.environ, GITHUB_SHA=head, BUMP="auto"), \
                patch("sys.argv", ["publish.py", "--publish", "v0.7.1", "v0.7.2", "wrong"]), \
                self.assertRaisesRegex(ValueError, "plan changed"):
            publish.main()
        publish_release.assert_not_called()

    def test_push_only_the_release_tag(self):
        head = self.commit("fix: handle retries")
        _, tag, commit, _ = publish.plan(head, "auto")
        git("init", "-q", "--bare", "remote.git")
        git("remote", "add", "origin", "remote.git")
        self.latest.return_value = []
        publish.ensure_tag(tag, commit)
        self.assertEqual(git("ls-remote", "origin"), f"{commit}\trefs/tags/{tag}")


class Release(unittest.TestCase):
    @patch("publish.api")
    def test_grouped_notes_with_fallbacks(self, api):
        pr = {"merged_at": "today", "base": {"ref": "main"}, "number": 78,
              "title": "feat: add notifications", "body": "## Changelog\nNotifications.",
              "merge_commit_sha": "abc", "html_url": "url"}
        api.side_effect = [[], [dict(pr, merged_at=None), pr],
                           [dict(pr, merge_commit_sha="def", title="fix: retry", number=79, body="")]]
        notes = publish.release_notes([("123456789", "ci: update checks"),
                                       ("abc", "feat: add notifications (#78)"),
                                       ("def", "fix: retry (#79)")])
        self.assertEqual(notes, "### Features\n\n- Notifications. ([#78](url))\n\n"
                         "### Bug fixes\n\n- fix: retry ([#79](url))\n\n"
                         "### Maintenance\n\n- ci: update checks (1234567)")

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
                publish.publish([], "abc", "v0.2.0", directory)
            api.assert_not_called()
            for suffix in publish.SUFFIXES.values():
                (directory / f"Brook-0.2.0-{suffix}").write_bytes(b"archive")
            with self.assertRaises(ValueError):
                publish.publish([], "abc", "v0.2.0", directory)
            api.assert_not_called()
            self.sign(directory)
            api.side_effect = [[], [[]], [], {"id": 42}, {"assets": []}]
            with patch("publish.subprocess.run"), self.assertRaises(ValueError):
                publish.publish([("abc", "ci: ship")],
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
        publish.publish([], "abc", "v0.2.0", Path("dist"))
        self.assertIn("draft=false", api.call_args.args)
        api.side_effect = [[tag], [[dict(draft, draft=False, assets=assets)]]]
        publish.publish([], "abc", "v0.2.0", Path("dist"))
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
            publish.publish([], "abc", "v0.3.0", Path("dist"))
        upload.assert_not_called()
