#!/usr/bin/env bash
# Builds the release binary and copies it to bin/otter.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release
cp target/release/otter bin/otter.new
mv -f bin/otter.new bin/otter
ls -la bin/otter
