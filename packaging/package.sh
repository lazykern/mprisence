#!/bin/bash
set -euo pipefail

fail() { echo "Error: $1" >&2; exit 1; }

[ -f Cargo.toml ] || fail "This script must be run from the root of the project"
command -v docker >/dev/null 2>&1 || fail "Docker is required to build the release packages"
docker info >/dev/null 2>&1 || fail "Docker is not running or this user cannot reach it"

VERSION=$(grep '^version = ' Cargo.toml | cut -d '"' -f 2)
DIST_DIR="$PWD/dist"
CACHE_DIR="$PWD/.package-cache"
IMAGE=mprisence-package

echo "--- Packaging mprisence version ${VERSION} ---"

mkdir -p "$DIST_DIR" "$CACHE_DIR"
rm -f "$DIST_DIR/mprisence-v${VERSION}-x86_64-unknown-linux-gnu.tar.gz"{,.sha256} \
    "$DIST_DIR/mprisence-desktop-v${VERSION}-x86_64-unknown-linux-gnu.tar.gz"{,.sha256} \
    "$DIST_DIR/mprisence-v${VERSION}-x86_64.AppImage"{,.sha256} \
    "$DIST_DIR/mprisence_${VERSION}-"*_amd64.deb{,.sha256}

docker build --platform linux/amd64 -t "$IMAGE" packaging

# build.rs reads the commit, and a worktree keeps its git data outside the project
git_mount=()
if git_dir=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null); then
    git_mount=(-v "$git_dir:$git_dir:ro")
fi

docker run --rm --init --platform linux/amd64 \
    --user "$(id -u):$(id -g)" \
    -e HOME=/tmp \
    -e CARGO_HOME=/cache/cargo \
    -e CARGO_TARGET_DIR=/cache/target \
    -v "$PWD:$PWD:ro" \
    "${git_mount[@]}" \
    -v "$CACHE_DIR:/cache" \
    -v "$DIST_DIR:/out" \
    -w "$PWD" \
    "$IMAGE" packaging/build-in-container.sh "$VERSION"

echo
echo "--- Packaging complete! ---"
echo "Find your packages in $DIST_DIR"
