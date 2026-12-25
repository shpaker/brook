# Media components

Brook asks to install media tools the first time a user needs them. It downloads the pinned standalone builds of [yt-dlp](https://github.com/yt-dlp/yt-dlp/releases), [FFmpeg and FFprobe](https://github.com/shaka-project/static-ffmpeg-binaries/releases) and [Deno](https://github.com/denoland/deno/releases) directly from their release pages. Refer to those projects for source and license information. The Deno download is a ZIP containing one executable.

The [bundled catalog](../assets/media-catalog.json) supports the same platforms as Brook's releases. Its sizes describe the exact downloads and installed executables. `BROOK_APP_DIR` redirects installation to an isolated profile for tests.

Brook verifies each asset's size and SHA-256 before making a staged installation available. Before activation, Brook starts each verified tool and checks that FFmpeg supports the required audio encoders and file descriptors. It verifies all four executable files before resolving their paths. A damaged installation can be repaired from its authenticated catalog. Catalog entries are restricted to pinned upstream release URLs and known tools. Existing installations remain in the profile so in-flight tasks can keep their paths. Unchanged executables are hard-linked into a new bundle when the filesystem permits it.

## Updating the catalog

Brook checks the `media-tools-v1` branch of the Brook repository for independent updates. The branch serves `manifest.json` and `manifest.sig`. A missing feed leaves the bundled version available. The catalog's revision is an increasing positive integer. An update from an older revision is ignored. Every revision must list compatible tool builds and carry a signature from the same key as Brook desktop updates.

Generate and review a new catalog on a trusted machine.

```sh
python3 .github/scripts/media_catalog.py --revision 2 \
  --yt-dlp 2026.12.12 --ffmpeg n8.1.2-1 --deno v2.9.10 > manifest.json
```

Substitute the release tags you intend to ship. The script reads GitHub release asset digests and verifies the Deno ZIP before recording both its download digest and its extracted executable digest. Confirm the four tools run on each release platform in a disposable profile. On macOS, use `otool -l` to check the minimum deployment version of each arm64 executable. Check that FFmpeg supports the `fd` protocol and the AAC and MP3 encoders.

To bundle a new bootstrap catalog with Brook, append the new catalog's SHA-256 to [media-catalog-digests](../assets/media-catalog-digests). Retain the digests of prior bootstrap catalogs so previously verified installations remain usable after an app upgrade. Published catalogs keep their bytes and revision.

Sign the exact manifest bytes offline. `BROOK_SIGNING_KEY_FILE` refers to a local, access-controlled PEM file. Verify the signature before publishing it.

```sh
openssl pkeyutl -sign -rawin -inkey "$BROOK_SIGNING_KEY_FILE" \
  -in manifest.json -out manifest.sig
openssl pkeyutl -verify -rawin -pubin -inkey assets/update.pub \
  -in manifest.json -sigfile manifest.sig
```

Update both feed files in the same commit on the media channel. Keep the signing key out of the repository and untrusted CI jobs. Treat an invalid feed or incomplete download as a failed update and keep the last verified installation.
