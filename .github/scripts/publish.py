"""Publish exactly one verified set of archives for a squash commit on main."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from package import SUFFIXES
from version import check, read_version


def api(path, *args):
    response = subprocess.check_output(
        ["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}", *args], text=True
    )
    return json.loads(response)


def changelog(pr):
    body = (pr["body"] or "").replace("\r\n", "\n")
    section = re.search(r"^## Changelog[ \t]*$\n(.*?)(?=^#{1,2} |\Z)", body, re.M | re.S)
    notes = section and section[1].strip()
    return notes or pr["title"]


def release_tag(pr, base, version, initial_pr):
    if str(pr["number"]) == initial_pr:
        if version != "0.2.0" or base != version or not pr["title"].startswith("ci: "):
            raise ValueError("The initial release must keep version 0.2.0")
    else:
        check(base, pr["title"], version)
        if base == version:
            return None
    return f"v{version}"


def checksums(directory, version):
    expected = {f"Brook-{version}-{suffix}" for suffix in SUFFIXES.values()}
    if {p.name for p in directory.iterdir()} != expected:
        raise ValueError(f"Expected exactly {sorted(expected)}")
    hashes = {}
    for name in sorted(expected):
        path = directory / name
        if not path.is_file() or path.is_symlink() or not path.stat().st_size:
            raise ValueError(f"Invalid asset: {name}")
        with path.open("rb") as file:
            hashes[name] = hashlib.file_digest(file, "sha256").hexdigest()
    data = "".join(f"{digest}  {name}\n" for name, digest in hashes.items()).encode()
    (directory / "SHA256SUMS").write_bytes(data)
    hashes["SHA256SUMS"] = hashlib.sha256(data).hexdigest()
    return hashes


def ensure_tag(tag, sha):
    ref = f"refs/tags/{tag}"
    matches = api(f"git/matching-refs/tags/{tag}")
    for existing in matches:
        if existing["ref"] == ref:
            if existing["object"]["sha"] != sha:
                raise ValueError(f"{tag} already points to another commit")
            return
    api("git/refs", "-f", f"ref={ref}", "-f", f"sha={sha}")


def find_release(tag):
    pages = api("releases?per_page=100", "--paginate", "--slurp")
    return next((r for page in pages for r in page if r["tag_name"] == tag), None)


def publish(pr, sha, tag, directory):
    hashes = checksums(directory, tag[1:])
    ensure_tag(tag, sha)
    release = find_release(tag)
    if release and not release["draft"]:
        if {a["name"] for a in release["assets"]} != hashes.keys():
            raise ValueError("Published assets differ. Inspect the release before retrying.")
        print(f"{tag} is already published")
        return
    if release and release["target_commitish"] != sha:
        raise ValueError("The existing draft belongs to another commit")
    if not release:
        notes = f"""## What's changed

{changelog(pr)}

[PR #{pr['number']}]({pr['html_url']})

## Downloads

Use the archive for your platform and check it against `SHA256SUMS`.

- macOS 15+ (Apple silicon): locally signed, without Developer ID or notarization. Gatekeeper may block launch.
- Windows x64: unsigned. SmartScreen may warn or block launch.
- Linux x64: built on Ubuntu 24.04. Requires a graphical session, system libraries and a compatible graphics driver."""
        release = api("releases", "-f", f"tag_name={tag}", "-f", f"target_commitish={sha}",
                      "-f", f"name=Brook {tag}", "-f", f"body={notes}", "-F", "draft=true")

    # Only an unpublished draft can be repaired. Never overwrite published assets.
    subprocess.run(["gh", "release", "upload", tag, *[directory / n for n in hashes],
                    "--clobber"], check=True)
    path = f"releases/{release['id']}"
    uploaded = api(path)
    if {a["name"]: a["digest"] for a in uploaded["assets"]} != {
        name: f"sha256:{digest}" for name, digest in hashes.items()
    }:
        raise ValueError("Uploaded assets do not match the verified archives")
    if api(f"git/ref/tags/{tag}")["object"]["sha"] != sha:
        raise ValueError(f"{tag} moved during upload")
    result = api(path, "--method", "PATCH", "-F", "draft=false", "-f", "make_latest=legacy")
    print(result["html_url"])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--plan", action="store_true", help="Only report the tag to GitHub Actions")
    args = parser.parse_args()
    sha = os.environ["GITHUB_SHA"]
    pr, = (pr for pr in api(f"commits/{sha}/pulls")
           if pr["merged_at"] and pr["merge_commit_sha"] == sha and pr["base"]["ref"] == "main")
    tag = release_tag(pr, read_version(f"{sha}^"), read_version(sha),
                      os.environ.get("INITIAL_PR", ""))
    if args.plan:
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"tag={tag or ''}", file=out)
    elif tag:
        publish(pr, sha, tag, Path("dist"))


if __name__ == "__main__":
    main()
