#!/bin/sh
# Run from Terminal with: sh macos.sh "$HOME/Music/VOID"
set -eu
if [ "$(uname -s)" != Darwin ]; then
    echo 'This launcher is for macOS.' >&2
    exit 1
fi
if ! xcode-select -p >/dev/null 2>&1; then
    echo 'Install the Apple command line tools first: xcode-select --install' >&2
    exit 1
fi
if [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
if ! command -v cargo >/dev/null 2>&1; then
    echo 'Install Rust stable from https://rustup.rs and reopen Terminal.' >&2
    exit 1
fi
root=$(CDPATH= cd "$(dirname "$0")" && pwd)
music=${1:-"$HOME/Music/VOID"}
if [ "$music" != '--build-only' ]; then
    if [ ! -d "$music" ]; then
        echo "Music folder not found: $music" >&2
        echo 'Usage: sh macos.sh "/path/to/your/music"' >&2
        exit 1
    fi
    music=$(CDPATH= cd "$music" && pwd)
fi
cd "$root"
export CARGO_TARGET_DIR="$root/target"
if [ ! -x target/release/void ] || [ "$music" = '--build-only' ]; then
    cargo test --locked --release
fi
cargo build --locked --release
./target/release/void --version
if [ "$music" = '--build-only' ]; then exit 0; fi
if [ ! -f "$music/.void/library.sqlite3" ] && [ ! -f "$music/.void/index.json" ]; then
    ./target/release/void index "$music"
fi
exec ./target/release/void "$music"
