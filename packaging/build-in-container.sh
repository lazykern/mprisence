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

appdir="$stage/mprisence.AppDir"
mkdir -p \
    "$appdir/usr/bin" \
    "$appdir/usr/share/applications" \
    "$appdir/usr/share/icons/hicolor/256x256/apps" \
    "$appdir/usr/share/icons/hicolor/scalable/apps" \
    "$appdir/usr/share/metainfo"
install -m755 packaging/appimage/AppRun "$appdir/AppRun"
install -m755 "$binary" "$appdir/usr/bin/mprisence"
install -m755 "$daemon" "$appdir/usr/bin/mprisenced"
install -m755 "$desktop" "$appdir/usr/bin/mprisence-desktop"
install -m644 "packaging/desktop/$app_id.desktop" "$appdir/$app_id.desktop"
install -m644 "packaging/desktop/$app_id.png" "$appdir/$app_id.png"
ln -s "$app_id.png" "$appdir/.DirIcon"
install -m644 "packaging/desktop/$app_id.desktop" "$appdir/usr/share/applications/$app_id.desktop"
install -m644 "packaging/desktop/$app_id.png" "$appdir/usr/share/icons/hicolor/256x256/apps/$app_id.png"
install -m644 "packaging/desktop/$app_id.svg" "$appdir/usr/share/icons/hicolor/scalable/apps/$app_id.svg"
install -m644 "packaging/desktop/$app_id.metainfo.xml" "$appdir/usr/share/metainfo/$app_id.metainfo.xml"

squashfs="$stage/mprisence.squashfs"
appimage="$stage/mprisence-v${version}-x86_64.AppImage"
mksquashfs "$appdir" "$squashfs" -root-owned -noappend -comp zstd -Xcompression-level 19 -b 1M -no-xattrs
cat /opt/appimage-runtime-x86_64 "$squashfs" >"$appimage"
chmod 755 "$appimage"
rm -r "$appdir" "$squashfs"

cd "$stage"
for artifact in *.tar.gz *.deb *.AppImage; do
    sha256sum "$artifact" >"$artifact.sha256"
done
cp -- * /out/
