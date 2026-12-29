#!/bin/bash
set -euo pipefail

version=$1
binary="$CARGO_TARGET_DIR/release/mprisence"
daemon="$CARGO_TARGET_DIR/release/mprisenced"
desktop="$CARGO_TARGET_DIR/desktop/mprisence-desktop"
app_id=io.github.lazykern.mprisence
stage=$(mktemp -d)

# build.rs does not notice new commits, so the crate is rebuilt to refresh GIT_SHA
cargo clean --release --locked -p mprisence
cargo build --release --locked
packaging/check-binary.sh "$binary"
packaging/check-binary.sh "$daemon"

cargo clean --profile desktop --locked -p mprisence
cargo build --profile desktop --locked -p mprisence-desktop
packaging/check-binary.sh "$desktop"
# cargo-deb only looks for the assets in the release directory
install -m755 "$desktop" "$CARGO_TARGET_DIR/release/mprisence-desktop"

tar -C "$CARGO_TARGET_DIR/release" -czf "$stage/mprisence-v${version}-x86_64-unknown-linux-gnu.tar.gz" mprisence mprisenced
mkdir "$stage/desktop"
cp "$desktop" LICENSE "packaging/desktop/$app_id".{desktop,metainfo.xml,png,svg} "$stage/desktop/"
tar -C "$stage/desktop" -czf "$stage/mprisence-desktop-v${version}-x86_64-unknown-linux-gnu.tar.gz" .
rm -r "$stage/desktop"
cargo deb --no-build --locked --output "$stage/"

cd "$stage"
for artifact in *.tar.gz *.deb; do
    sha256sum "$artifact" >"$artifact.sha256"
done
cp -- * /out/
