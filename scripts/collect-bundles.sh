#!/bin/sh
# Copy Tauri desktop bundles into <out-dir> with stable release names.
# Usage: sh scripts/collect-bundles.sh <bundle-dir> <os-name> <arch> <out-dir>
#   bundle-dir: desktop/src-tauri/target[/<triple>]/release/bundle
# Names:
#   spacemux-desktop-<version>-macos-<arch>.dmg
#   spacemux-desktop-<version>-windows-<arch>.msi
#   spacemux-desktop-<version>-windows-<arch>.exe   (NSIS installer)
#   spacemux-desktop-<version>-linux-<arch>.AppImage
#   spacemux-desktop-<version>-linux-<arch>.deb
set -eu

if [ "$#" -ne 4 ]; then
  echo "usage: $0 <bundle-dir> <os-name> <arch> <out-dir>" >&2
  exit 2
fi
bundle=$1
os_name=$2
arch=$3
out=$4

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
version=$(awk -F '"' '/^version = /{ print $2; exit }' "$root/Cargo.toml")
mkdir -p "$out"

copy_one() {
  src_glob=$1
  dest=$2
  # shellcheck disable=SC2086 # glob expansion is intended
  set -- $src_glob
  if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
    echo "expected exactly one file matching $src_glob, found: $*" >&2
    ls -la "$(dirname "$src_glob")" >&2 || true
    exit 1
  fi
  cp "$1" "$out/$dest"
  echo "$out/$dest"
}

base="spacemux-desktop-$version-$os_name-$arch"
case "$os_name" in
  macos) copy_one "$bundle/dmg/*.dmg" "$base.dmg" ;;
  windows)
    copy_one "$bundle/msi/*.msi" "$base.msi"
    copy_one "$bundle/nsis/*-setup.exe" "$base.exe"
    ;;
  linux)
    copy_one "$bundle/appimage/*.AppImage" "$base.AppImage"
    copy_one "$bundle/deb/*.deb" "$base.deb"
    ;;
  *) echo "unknown os: $os_name" >&2; exit 1 ;;
esac
