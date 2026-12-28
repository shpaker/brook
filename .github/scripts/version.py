"""Check PR versions and build versioned release commits from main."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

TITLE = re.compile(
    r"(feat|fix|perf|build|chore|ci|docs|refactor|revert|style|test)"
    r"(?:\([a-z0-9][a-z0-9._/-]*\))?(!)?: [a-z][^\r\n]*"
)
SQUASH_SUFFIX = re.compile(r" \(#[0-9]+\)$")
STABLE_VERSION = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}")
FILES = ("Cargo.toml", "Cargo.lock")


def parse_title(title):
    match = TITLE.fullmatch(title)
    if not match or title.endswith(".") or title != title.strip():
        raise ValueError("Use a Conventional Commit title such as 'fix(http): retry downloads'")
    return match.groups()


def category(title):
    kind, breaking = parse_title(SQUASH_SUFFIX.sub("", title))
    if breaking:
        return "Breaking changes"
    return {
        "feat": "Features",
        "fix": "Bug fixes",
        "perf": "Performance",
    }.get(kind, "Maintenance")


def version_parts(version):
    if not STABLE_VERSION.fullmatch(version):
        raise ValueError(f"Expected a stable Brook version, found {version}")
    return tuple(map(int, version.split(".")))


def next_version(base, titles, bump):
    major, minor, patch = version_parts(base)
    if bump not in ("auto", "patch", "minor", "major"):
        raise ValueError(f"Unsupported version bump: {bump}")
    titles = list(titles)
    if not titles:
        return base
    if bump == "auto":
        try:
            categories = {category(title) for title in titles}
        except ValueError as exc:
            raise ValueError("Cannot infer the version from a squash commit. "
                             "Review the changes and select patch, minor or major.") from exc
        breaking = "Breaking changes" in categories
        if breaking and major:
            bump = "major"
        elif breaking or "Features" in categories:
            bump = "minor"
        elif categories & {"Bug fixes", "Performance"}:
            bump = "patch"
        else:
            return base
    if bump == "major":
        return f"{major + 1}.0.0"
    if bump == "minor":
        return f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch + 1}"


def git(*args, env=None, data=None):
    return subprocess.check_output(
        ["git", "--no-replace-objects", *args], env=env, input=data
    ).decode("utf-8").strip()


def versions(manifest, lock):
    package = tomllib.loads(manifest)["package"]
    if package["name"] != "brook":
        raise ValueError("Expected the brook package")
    local, = (p for p in tomllib.loads(lock)["package"]
              if p["name"] == "brook" and "source" not in p)
    return package["version"], local["version"]


def read_version(ref):
    current, locked = versions(*(git("show", f"{ref}:{path}") for path in FILES))
    if current != locked:
        raise ValueError(f"{ref}: brook version differs between Cargo.toml and Cargo.lock")
    return current


def check(base, title, head):
    parse_title(title)
    if head != base:
        raise ValueError(f"Expected {base}, found {head}. Keep the Brook version unchanged in "
                         "Cargo.toml and Cargo.lock. The release workflow sets the version.")
    return base


def release_commit(source, version):
    source = git("rev-parse", "--verify", "--end-of-options", f"{source}^{{commit}}")
    before = read_version(source)
    if version_parts(version) <= version_parts(before):
        raise ValueError(f"Release version {version} must be newer than {before} at {source}")
    timestamp = git("show", "-s", "--no-notes", "--no-show-signature", "--format=%ct", source)
    date = f"@{timestamp} +0000"
    pattern = rb'(?m)(^name = "brook"\r?\nversion = ")' + re.escape(before.encode()) + rb'("(?=\r?$))'
    replacement = rb"\g<1>" + version.encode() + rb"\g<2>"
    with tempfile.TemporaryDirectory() as tmp:
        env = {
            **os.environ,
            "GIT_INDEX_FILE": str(Path(tmp) / "index"),
            "GIT_AUTHOR_NAME": "github-actions[bot]",
            "GIT_AUTHOR_EMAIL": "41898282+github-actions[bot]@users.noreply.github.com",
            "GIT_AUTHOR_DATE": date,
            "GIT_COMMITTER_NAME": "github-actions[bot]",
            "GIT_COMMITTER_EMAIL": "41898282+github-actions[bot]@users.noreply.github.com",
            "GIT_COMMITTER_DATE": date,
        }
        # The temporary index holds the full tree without creating a shared index.
        index_options = ("-c", "core.splitIndex=false", "-c", "core.sparseCheckout=false")
        git(*index_options, "read-tree", source, env=env)
        for path in FILES:
            if not git("ls-tree", source, "--", path).startswith("100644 blob "):
                raise ValueError(f"Expected a regular {path}")
            # Keep the committed bytes, independent of local line-ending and filter settings.
            raw = subprocess.check_output(
                ["git", "--no-replace-objects", "cat-file", "blob", f"{source}:{path}"]
            )
            updated, count = re.subn(pattern, replacement, raw)
            if count != 1:
                raise ValueError(f"Expected one Brook version line in {path}")
            blob = git("hash-object", "-w", "--stdin", "--no-filters", data=updated)
            git(*index_options, "update-index", "--cacheinfo", f"100644,{blob},{path}", env=env)
        tree = git(*index_options, "write-tree", env=env)
        if read_version(tree) != version:
            raise ValueError(f"Failed to set the release version to {version}")
        return git("-c", "commit.gpgSign=false", "-c", "i18n.commitEncoding=UTF-8",
                   "commit-tree", tree, "-p", source, "-m", f"chore: set brook version to {version}", env=env)


def checkout_release(source, tag, expected):
    version = tag.removeprefix("v")
    if tag != f"v{version}":
        raise ValueError(f"Expected a Brook release tag, found {tag}")
    commit = release_commit(source, version)
    if commit != expected:
        raise ValueError(f"Expected release commit {expected}, generated {commit}")
    git("checkout", "--detach", commit)


if __name__ == "__main__":
    if sys.argv[1:] == ["check"]:
        pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["pull_request"]
        check(read_version(pr["base"]["sha"]), pr["title"], read_version(pr["head"]["sha"]))
    elif len(sys.argv) == 4 and sys.argv[1] == "checkout":
        checkout_release(os.environ["GITHUB_SHA"], *sys.argv[2:])
    else:
        sys.exit("Expected check or checkout vX.Y.Z EXPECTED_SHA")
