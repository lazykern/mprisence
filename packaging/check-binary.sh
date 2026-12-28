#!/bin/bash
set -euo pipefail

MAX_GLIBC=2.35

fail() { echo "Error: $1" >&2; exit 1; }

binary=${1:?usage: check-binary.sh <binary>}

dynamic=$(readelf -d "$binary")
needed=$(grep '(NEEDED)' <<<"$dynamic") || fail "$binary lists no shared libraries"
if openssl=$(grep -E 'lib(ssl|crypto)\.so' <<<"$needed"); then
    fail "$binary links OpenSSL:"$'\n'"$openssl"
fi

versions=$(readelf -V "$binary")
glibc=$(grep -oE 'GLIBC_[0-9.]+' <<<"$versions" | cut -d _ -f 2 | sort -uV | tail -n 1) ||
    fail "$binary requires no versioned glibc symbols"
if [ "$(printf '%s\n' "$glibc" "$MAX_GLIBC" | sort -V | tail -n 1)" != "$MAX_GLIBC" ]; then
    fail "$binary needs glibc $glibc, the limit is $MAX_GLIBC"
fi

echo "$binary needs glibc $glibc and links no OpenSSL"
