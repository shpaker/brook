"""Brook's version is fixed in the PR and verified again on the squash commit."""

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
FILES = ("Cargo.toml", "Cargo.lock")


def next_version(base, title):
    match = TITLE.fullmatch(title)
    if not match or title.endswith(".") or title != title.strip():
        raise ValueError("Use a Conventional Commit title such as 'fix(http): retry downloads'")
    kind, breaking = match.groups()
    major, minor, patch = map(int, base.split("."))
    if breaking and major:
        return f"{major + 1}.0.0"
    if breaking or kind == "feat":
        return f"{major}.{minor + 1}.0"
    if kind in ("fix", "perf"):
        return f"{major}.{minor}.{patch + 1}"
    return base


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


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
    expected = next_version(base, title)
    if head != expected:
        raise ValueError(f"Expected {expected}, found {head}. Wait for the version commit "
                         f"or set the brook version to {expected} in Cargo.toml and Cargo.lock.")
    return expected


def update_files(folder, target):
    # cargo-edit needs a Cargo target, but does not need the actual PR sources.
    before, locked = versions(*[(folder / f).read_text() for f in FILES])
    if before != locked or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", before):
        raise ValueError("Expected matching, stable brook versions")
    (folder / "src").mkdir()
    (folder / "src/main.rs").touch()
    (folder / "src/lib.rs").touch()
    if tuple(map(int, before.split("."))) > tuple(map(int, target.split("."))):
        # cargo-edit refuses downgrades. A title edit can undo a prior bump.
        for path in FILES:
            file = folder / path
            old = f'name = "brook"\nversion = "{before}"'
            new = f'name = "brook"\nversion = "{target}"'
            file.write_text(file.read_text().replace(old, new, 1))
    else:
        subprocess.run(["cargo", "set-version", target], cwd=folder, check=True)
    subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1"],
                   cwd=folder, check=True, stdout=subprocess.DEVNULL)
    if versions(*[(folder / f).read_text() for f in FILES]) != (target, target):
        raise ValueError(f"Failed to update brook from {before} to {target}")


def prepare(pr):
    # The privileged workflow keeps the trusted base checked out at all times.
    head = pr["head"]["sha"]
    target = next_version(read_version(pr["base"]["sha"]), pr["title"])
    if read_version(head) == target:
        return
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        print(f"target={target}", file=out)


def commit_version(head, target):
    # Never check out PR code, Git attributes, Cargo configuration or hooks.
    # Limit the index update to the exact two version lines of the expected tree.
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        for path in FILES:
            if not git("ls-tree", head, path).startswith("100644 blob "):
                raise ValueError(f"Expected a regular {path}")
            (folder / path).write_bytes(subprocess.check_output(["git", "show", f"{head}:{path}"]))
        update_files(folder, target)
        git("read-tree", head)
        for path in FILES:
            blob = git("hash-object", "-w", "--no-filters", str(folder / path))
            git("update-index", "--cacheinfo", f"100644,{blob},{path}")
        old = read_version(head)
        diff = git("diff", "--cached", "--no-ext-diff", "--no-textconv", "-U0", head)
        changes = [line for line in diff.splitlines()
                   if line.startswith(("+", "-")) and not line.startswith(("+++", "---"))]
        if changes != [f'-version = "{old}"', f'+version = "{target}"'] * 2:
            raise ValueError("Refusing to change anything except the two version lines")
        commit = git("commit-tree", git("write-tree"), "-p", head, "-m",
                     f"chore: set brook version to {target}")
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"commit={commit}", file=out)


if __name__ == "__main__":
    pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["pull_request"]
    if sys.argv[1] == "check":
        check(read_version(pr["base"]["sha"]), pr["title"], read_version(pr["head"]["sha"]))
    elif sys.argv[1] == "prepare":
        prepare(pr)
    elif sys.argv[1] == "commit":
        commit_version(pr["head"]["sha"], sys.argv[2])
    else:
        sys.exit("Expected check, prepare or commit")
