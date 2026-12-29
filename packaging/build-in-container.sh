#!/bin/bash
set -euo pipefail

version=$1
binary="$CARGO_TARGET_DIR/release/mprisence"
daemon="$CARGO_TARGET_DIR/release/mprisenced"
stage=$(mktemp -d)

# build.rs does not notice new commits, so the crate is rebuilt to refresh GIT_SHA
cargo clean --release --locked -p mprisence
cargo build --release --locked
packaging/check-binary.sh "$binary"
packaging/check-binary.sh "$daemon"

tar -C "$CARGO_TARGET_DIR/release" -czf "$stage/mprisence-v${version}-x86_64-unknown-linux-gnu.tar.gz" mprisence mprisenced
cargo deb --no-build --locked --output "$stage/"

cd "$stage"
for artifact in *.tar.gz *.deb; do
    sha256sum "$artifact" >"$artifact.sha256"
done
cp -- * /out/
