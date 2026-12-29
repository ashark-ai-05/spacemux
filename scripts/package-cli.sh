#!/bin/sh
# Build a release archive of the spacemux CLI for one target.
# Usage: sh scripts/package-cli.sh <rust-target> <os-name> <arch> <out-dir>
# Produces <out-dir>/spacemux-cli-<version>-<os-name>-<arch>.tar.gz (or .zip on Windows).
# Run from the repository root. Works in sh on Linux/macOS and in Git Bash on Windows.
set -eu

if [ "$#" -ne 4 ]; then
  echo "usage: $0 <rust-target> <os-name> <arch> <out-dir>" >&2
  exit 2
fi
target=$1
os_name=$2
arch=$3
out=$4

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

version=$(awk -F '"' '/^version = /{ print $2; exit }' Cargo.toml)
[ -n "$version" ] || { echo "cannot read version from Cargo.toml" >&2; exit 1; }

cargo build --release --locked --target "$target"

ext=""
[ "$os_name" = windows ] && ext=".exe"
bin="target/$target/release/spacemux$ext"
[ -f "$bin" ] || { echo "missing $bin" >&2; exit 1; }

name="spacemux-cli-$version-$os_name-$arch"
stage="$out/.stage-$name"
rm -rf "$stage"
mkdir -p "$stage/$name" "$out"
cp "$bin" "$stage/$name/"
cp README.md LICENSE "$stage/$name/"

out_abs=$(CDPATH='' cd -- "$out" && pwd)
if [ "$os_name" = windows ]; then
  rm -f "$out_abs/$name.zip"
  # zip and 7z are both on GitHub's windows-latest runners (Git Bash / Program Files\7-Zip).
  if command -v zip >/dev/null 2>&1; then
    (cd "$stage" && zip -qr "$out_abs/$name.zip" "$name")
  elif command -v 7z >/dev/null 2>&1; then
    (cd "$stage" && 7z a -tzip "$out_abs/$name.zip" "$name" >/dev/null)
  else
    echo "zip or 7z is required to build the Windows archive" >&2
    exit 1
  fi
  echo "$out_abs/$name.zip"
else
  tar -czf "$out_abs/$name.tar.gz" -C "$stage" "$name"
  echo "$out_abs/$name.tar.gz"
fi
rm -rf "$stage"
