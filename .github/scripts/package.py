"""Package and check the executable built by the current desktop matrix job."""

import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tarfile
import tempfile
import zipfile

from version import read_version

SUFFIXES = {
    "darwin": "macos-arm64.zip",
    "win32": "windows-x64.zip",
    "linux": "linux-x64.tar.gz",
}
LICENSES = [Path("assets") / name for name in ("LICENSE", "GPUI-LICENSE")]


def package(version, output, unpacked):
    build = Path("target/release")
    archive = output / f"Brook-{version}-{SUFFIXES[sys.platform]}"
    if sys.platform == "darwin":
        subprocess.run(["ditto", "-c", "-k", "--keepParent", build / "Brook.app", archive], check=True)
        subprocess.run(["ditto", "-x", "-k", archive, unpacked], check=True)
        app = unpacked / "Brook.app"
        binary = app / "Contents/MacOS/brook"
        resources = app / "Contents/Resources"
        plist = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        for key in ("CFBundleVersion", "CFBundleShortVersionString"):
            if plist[key] != version:
                raise ValueError(f"Incorrect {key}")
        if plist.get("LSUIElement") is not True:
            raise ValueError("Expected LSUIElement=true")
        subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        subprocess.run(["lipo", binary, "-verify_arch", "arm64"], check=True)
    elif sys.platform == "win32":
        binary = unpacked / "brook.exe"
        resources = unpacked
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as bundle:
            for path in [build / binary.name, *LICENSES]:
                bundle.write(path, path.name)
        with zipfile.ZipFile(archive) as bundle:
            bundle.extractall(unpacked)
        with binary.open("rb") as exe:
            exe.seek(0x3C)
            exe.seek(int.from_bytes(exe.read(4), "little"))
            if exe.read(6) != b"PE\0\0\x64\x86":
                raise ValueError("Expected Windows x64")
    else:
        binary = unpacked / "brook"
        resources = unpacked
        with tarfile.open(archive, "w:gz") as bundle:
            for path in [build / binary.name, *LICENSES]:
                bundle.add(path, path.name)
        with tarfile.open(archive) as bundle:
            bundle.extractall(unpacked, filter="data")
        if "x86-64" not in subprocess.check_output(["file", binary], text=True):
            raise ValueError("Expected Linux x64")
        deps = subprocess.check_output(["ldd", binary], text=True)
        print(deps)
        if "not found" in deps:
            raise ValueError("Missing shared library")

    for path in LICENSES:
        if (resources / path.name).read_bytes() != path.read_bytes():
            raise ValueError(f"Invalid {path.name}")
    result = subprocess.check_output(
        [binary, "--version"], text=True, timeout=20,
        env={**os.environ, "BROOK_APP_DIR": str(unpacked / "profile")},
    )
    if result.strip() != f"Brook {version}":
        raise ValueError(f"Unexpected version: {result!r}")
    print(f"Verified {archive}")


if __name__ == "__main__":
    output = Path("dist")
    output.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        package(read_version("HEAD"), output, Path(tmp))
