"""Prepare a catalog from tagged upstream releases without signing or publishing."""

import argparse
import hashlib
import io
import json
import re
import sys
import urllib.request
import zipfile


MAX_ASSET = 256 << 20
PLATFORMS = {
    "macos-arm64": ("yt-dlp_macos", "deno-aarch64-apple-darwin.zip", "osx-arm64"),
    "windows-x64": ("yt-dlp.exe", "deno-x86_64-pc-windows-msvc.zip", "win-x64.exe"),
    "linux-x64": (
        "yt-dlp_linux",
        "deno-x86_64-unknown-linux-gnu.zip",
        "linux-x64-ubuntu-24.04",
    ),
}


def release(repo, tag):
    if not re.fullmatch(r"[a-zA-Z0-9._-]+", tag) or tag == "latest":
        raise ValueError(f"Expected a pinned release tag: {tag}")
    url = f"https://api.github.com/repos/{repo}/releases/tags/{tag}"
    with urllib.request.urlopen(url, timeout=30) as response:
        info = json.load(response)
    if info["draft"] or info["prerelease"] or info["tag_name"] != tag:
        raise ValueError(f"Expected a stable upstream release: {repo} {tag}")
    return {entry["name"]: entry for entry in info["assets"]}


def asset(assets, name, entry=None):
    data = assets[name]
    digest = data.get("digest")
    size = data["size"]
    if not digest or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError(f"Missing SHA-256 for {name}")
    if not 0 < size <= MAX_ASSET:
        raise ValueError(f"Unexpected size for {name}")
    result = {
        "url": data["browser_download_url"],
        "download": {"bytes": size, "sha256": digest.removeprefix("sha256:")},
    }
    if entry:
        with urllib.request.urlopen(result["url"], timeout=90) as response:
            archive = response.read(size + 1)
        if len(archive) != size or hashlib.sha256(archive).hexdigest() != result["download"]["sha256"]:
            raise ValueError(f"Invalid Deno archive: {name}")
        with zipfile.ZipFile(io.BytesIO(archive)) as bundle:
            if bundle.namelist() != [entry]:
                raise ValueError(f"Unexpected content in {name}")
            with bundle.open(entry) as binary:
                binary_size = bundle.getinfo(entry).file_size
                if not 0 < binary_size <= MAX_ASSET:
                    raise ValueError(f"Unexpected executable size for {name}")
                result["entry"] = {
                    "bytes": binary_size,
                    "sha256": hashlib.file_digest(binary, "sha256").hexdigest(),
                }
    return result


def catalog(revision, yt_dlp, ffmpeg, deno):
    yt_dlp_assets = release("yt-dlp/yt-dlp", yt_dlp)
    ffmpeg_assets = release("shaka-project/static-ffmpeg-binaries", ffmpeg)
    deno_assets = release("denoland/deno", deno)
    return {
        "schema": 1,
        "revision": revision,
        "platforms": {
            platform: {
                "yt-dlp": asset(yt_dlp_assets, yt_dlp_name),
                "ffmpeg": asset(ffmpeg_assets, f"ffmpeg-{ffmpeg_suffix}"),
                "ffprobe": asset(ffmpeg_assets, f"ffprobe-{ffmpeg_suffix}"),
                "deno": asset(
                    deno_assets,
                    deno_name,
                    "deno.exe" if platform == "windows-x64" else "deno",
                ),
            }
            for platform, (yt_dlp_name, deno_name, ffmpeg_suffix) in PLATFORMS.items()
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--revision", type=int, required=True)
    parser.add_argument("--yt-dlp", required=True, help="Stable release tag of yt-dlp")
    parser.add_argument("--ffmpeg", required=True, help="Shaka Project FFmpeg release tag")
    parser.add_argument("--deno", required=True, help="Stable release tag of Deno")
    args = parser.parse_args()
    if not 0 < args.revision < 2**64:
        parser.error("Revision must be a positive unsigned 64-bit integer")
    json.dump(catalog(args.revision, args.yt_dlp, args.ffmpeg, args.deno), sys.stdout, indent=2)
    print()


if __name__ == "__main__":
    main()
