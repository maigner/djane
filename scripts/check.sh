#!/bin/sh
# Everything that should hold before a change is kept: no warnings, all
# tests, and the builds that an ordinary `cargo build` does not try.
#
#     scripts/check.sh
#
# The release build and the one with pictures are checked as well: code
# that exists only in development builds (or only without a feature) has
# broken them before without anything else noticing.
set -eu

cd "$(dirname "$0")/.."

echo "== no warnings"
cargo clippy --workspace --all-targets -- -D warnings
echo "== tests"
cargo test --workspace
echo "== the release build"
cargo check --release --workspace --all-targets
echo "== the build with pictures"
cargo clippy -p djane --features screenshot -- -D warnings
echo "All good."
