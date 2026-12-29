#!/bin/sh
# Write SHA256SUMS for every release file in a directory (except SHA256SUMS itself).
# Usage: sh scripts/checksums.sh <dir>
set -eu
if [ "$#" -ne 1 ]; then
  echo "usage: $0 <dir>" >&2
  exit 2
fi
cd "$1"
if command -v sha256sum >/dev/null 2>&1; then
  hash() { sha256sum "$@"; }
else
  hash() { shasum -a 256 "$@"; }
fi
rm -f SHA256SUMS
tmp_sums=$(mktemp)
{
  for f in *; do
    [ -f "$f" ] || continue
    case "$f" in SHA256SUMS) continue ;; esac
    hash "$f"
  done
} | LC_ALL=C sort -k2 > "$tmp_sums"
mv "$tmp_sums" SHA256SUMS
cat SHA256SUMS
