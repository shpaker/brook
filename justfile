# Resolve rustup proxies before any toolchain-specific binaries on PATH.
export PATH := if os() == "windows" { env_var("PATH") } else { env("CARGO_HOME", home_directory() / ".cargo") + "/bin:" + env_var("PATH") }

default:
    @just --list

run:
    rustup run 1.100.0 cargo run --locked

build:
    rustup run 1.100.0 cargo build --locked --release

[macos]
app: build
    #!/usr/bin/env bash
    set -euo pipefail
    app="target/release/Brook.app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    install -m 755 target/release/brook "$app/Contents/MacOS/brook"
    cp assets/{LICENSE,GPUI-LICENSE} "$app/Contents/Resources/"
    version=$(rustup run 1.100.0 cargo pkgid --locked | sed 's/.*[@#]//')
    plist="$app/Contents/Info.plist"
    plutil -create xml1 "$plist"
    plutil -insert CFBundleExecutable -string brook "$plist"
    plutil -insert CFBundleIdentifier -string org.shpaker.brook "$plist"
    plutil -insert CFBundleName -string Brook "$plist"
    plutil -insert CFBundlePackageType -string APPL "$plist"
    plutil -insert CFBundleShortVersionString -string "$version" "$plist"
    plutil -insert CFBundleVersion -string "$version" "$plist"
    plutil -insert LSMinimumSystemVersion -string 15.0 "$plist"
    plutil -insert LSUIElement -bool YES "$plist"
    plutil -insert NSHighResolutionCapable -bool YES "$plist"
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"

test:
    rustup run 1.100.0 cargo test --locked
    rustup run 1.100.0 cargo test --locked --no-default-features

fmt:
    rustup run nightly cargo fmt

check:
    rustup run nightly cargo fmt --check
    rustup run 1.100.0 cargo clippy --locked --all-targets -- -D warnings
    rustup run 1.100.0 cargo clippy --locked --no-default-features --all-targets -- -D warnings
    just test
