#!/bin/sh
# Fill the Homebrew, Scoop and Winget templates with the version and SHA256
# values of a release build. Writes files only; never submits anything.
# Usage: sh packaging/render-manifests.sh <release-dir> <out-dir> [--source-sha256 HASH]
#   release-dir: contains the release files and SHA256SUMS
set -eu

if [ "$#" -lt 2 ]; then
  echo "usage: $0 <release-dir> <out-dir> [--source-sha256 HASH]" >&2
  exit 2
fi
release_dir=$1
out=$2
shift 2
source_sha=""
if [ "$#" -gt 0 ]; then
  if [ "$1" = "--source-sha256" ] && [ "$#" -eq 2 ]; then
    source_sha=$2
  else
    echo "unknown option: $*" >&2
    exit 2
  fi
fi

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
version=$(awk -F '"' '/^version = /{ print $2; exit }' "$root/Cargo.toml")
tag="v$version"
sums="$release_dir/SHA256SUMS"
[ -f "$sums" ] || { echo "missing $sums" >&2; exit 1; }

sha_of() {
  value=$(awk -v want="$1" '{ name = $2; sub(/^\*/, "", name); if (name == want) print tolower($1) }' "$sums")
  if [ -z "$value" ]; then
    echo "no SHA256SUMS entry for $1" >&2
    exit 1
  fi
  printf '%s' "$value"
}

cli_mac_arm=$(sha_of "spacemux-cli-$version-macos-aarch64.tar.gz")
cli_mac_x64=$(sha_of "spacemux-cli-$version-macos-x86_64.tar.gz")
cli_linux=$(sha_of "spacemux-cli-$version-linux-x86_64.tar.gz")
cli_win=$(sha_of "spacemux-cli-$version-windows-x86_64.zip")
dmg_arm=$(sha_of "spacemux-desktop-$version-macos-aarch64.dmg")
dmg_x64=$(sha_of "spacemux-desktop-$version-macos-x86_64.dmg")

if [ -z "$source_sha" ]; then
  src_url="https://github.com/ashark-ai-05/spacemux/archive/refs/tags/$tag.tar.gz"
  tmp=$(mktemp)
  if curl -fsSL "$src_url" -o "$tmp"; then
    source_sha=$(sha256sum "$tmp" | cut -d ' ' -f 1)
  else
    echo "warning: could not download $src_url (tag not pushed yet?); leaving source hash as a placeholder" >&2
    source_sha="SOURCE_SHA256_UNAVAILABLE"
  fi
  rm -f "$tmp"
fi

mkdir -p "$out/homebrew" "$out/scoop" "$out/winget"

render() {
  sed -e "s|@VERSION@|$version|g" \
      -e "s|@TAG@|$tag|g" \
      -e "s|@SOURCE_SHA256@|$source_sha|g" \
      -e "s|@SHA_CLI_MACOS_AARCH64@|$cli_mac_arm|g" \
      -e "s|@SHA_CLI_MACOS_X86_64@|$cli_mac_x64|g" \
      -e "s|@SHA_CLI_LINUX_X86_64@|$cli_linux|g" \
      -e "s|@SHA_CLI_WINDOWS_X86_64@|$cli_win|g" \
      -e "s|@SHA_DMG_MACOS_AARCH64@|$dmg_arm|g" \
      -e "s|@SHA_DMG_MACOS_X86_64@|$dmg_x64|g" \
      "$1" > "$2"
  if grep -q '@[A-Z_]*@' "$2"; then
    echo "unfilled placeholder in $2" >&2
    exit 1
  fi
  echo "$2"
}

render "$root/packaging/homebrew/spacemux.rb" "$out/homebrew/spacemux.rb"
render "$root/packaging/homebrew/spacemux-desktop.rb" "$out/homebrew/spacemux-desktop.rb"
render "$root/packaging/scoop/spacemux.json" "$out/scoop/spacemux.json"
for f in "$root"/packaging/winget/*.yaml; do
  render "$f" "$out/winget/$(basename "$f")"
done
