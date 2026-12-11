#!/usr/bin/env bash
# Build the single Rust binary of hArnaïs.
# Usage: ./build.sh  ->  dist/harnais-<os>-<arch>
# Requires: a Rust toolchain (cargo, rustc).
set -euo pipefail

cargo build --release --manifest-path rust-port/Cargo.toml

NAME="harnais-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
mkdir -p dist
if [ -f rust-port/target/release/harnais.exe ]; then
    cp rust-port/target/release/harnais.exe "dist/$NAME.exe"
    echo "Built dist/$NAME.exe"
else
    cp rust-port/target/release/harnais "dist/$NAME"
    chmod +x "dist/$NAME"
    echo "Built dist/$NAME"
fi
