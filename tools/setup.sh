#!/usr/bin/env bash
# Builds packtool. Needs a Rust toolchain (https://rustup.rs). Run from anywhere.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --release --manifest-path "$root/tools/packtool/Cargo.toml"
ln -sf "tools/packtool/target/release/packtool" "$root/packtool"
echo "packtool ready: run ./packtool --help from $root"
