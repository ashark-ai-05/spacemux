#!/bin/sh
# spacemux installer for macOS and Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/ashark-ai-05/spacemux/main/scripts/install.sh | sh
#
# Downloads the spacemux CLI archive for this OS/CPU from GitHub Releases,
# checks its SHA256 against the release's SHA256SUMS file, and installs it into
# ~/.local/bin (or --dir DIR). Never uses sudo.
#
# Options (environment variables in brackets):
#   --version TAG     release tag to install, e.g. v0.1.0 [SPACEMUX_VERSION] (default: latest release)
#   --dir DIR         install directory [SPACEMUX_INSTALL_DIR] (default: ~/.local/bin)
#   --desktop         also install the desktop app for this user (no sudo)
#   --from-dir DIR    read release files from a local directory instead of GitHub [SPACEMUX_FROM_DIR]
#   --repo OWNER/REPO GitHub repository [SPACEMUX_REPO] (default: ashark-ai-05/spacemux)
#   -h, --help        show this help
set -eu

repo=${SPACEMUX_REPO:-ashark-ai-05/spacemux}
version=${SPACEMUX_VERSION:-}
install_dir=${SPACEMUX_INSTALL_DIR:-}
from_dir=${SPACEMUX_FROM_DIR:-}
desktop=0

usage() {
  cat <<'EOF'
spacemux installer for macOS and Linux.

Usage: install.sh [--version TAG] [--dir DIR] [--desktop] [--from-dir DIR] [--repo OWNER/REPO]

  --version TAG     release tag to install, e.g. v0.1.0 (default: latest release)
  --dir DIR         install directory (default: ~/.local/bin)
  --desktop         also install the desktop app for this user (no sudo)
  --from-dir DIR    read release files from a local directory instead of GitHub
  --repo OWNER/REPO GitHub repository (default: ashark-ai-05/spacemux)
  -h, --help        show this help

Each option can also be set with SPACEMUX_VERSION, SPACEMUX_INSTALL_DIR,
SPACEMUX_FROM_DIR or SPACEMUX_REPO. Downloads are checked against SHA256SUMS.
EOF
}

die() {
  echo "install.sh: error: $*" >&2
  exit 1
}

need_value() {
  if [ "$#" -lt 2 ] || [ -z "$2" ]; then die "$1 needs a value"; fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version) need_value "$@"; version=$2; shift 2 ;;
    --version=*) version=${1#--version=}; shift ;;
    --dir) need_value "$@"; install_dir=$2; shift 2 ;;
    --dir=*) install_dir=${1#--dir=}; shift ;;
    --from-dir) need_value "$@"; from_dir=$2; shift 2 ;;
    --from-dir=*) from_dir=${1#--from-dir=}; shift ;;
    --repo) need_value "$@"; repo=$2; shift 2 ;;
    --repo=*) repo=${1#--repo=}; shift ;;
    --desktop) desktop=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

[ -n "$install_dir" ] || install_dir="${HOME:?HOME is not set}/.local/bin"

case "$version" in
  "") ;;
  v*) ;;
  *) version="v$version" ;;
esac
case "$version" in
  *[!A-Za-z0-9._+-]*) die "invalid version: $version" ;;
esac

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Linux) os_name=linux ;;
  Darwin) os_name=macos ;;
  *) die "unsupported OS: $os (on Windows use scripts/install.ps1)" ;;
esac
case "$arch" in
  x86_64|amd64) arch_name=x86_64 ;;
  arm64|aarch64) arch_name=aarch64 ;;
  *) die "unsupported CPU architecture: $arch" ;;
esac
if [ "$os_name" = linux ] && [ "$arch_name" = aarch64 ]; then
  die "no prebuilt Linux aarch64 binaries yet; build from source: cargo install --git https://github.com/$repo spacemux"
fi

if [ -n "$from_dir" ]; then
  [ -d "$from_dir" ] || die "--from-dir $from_dir is not a directory"
elif command -v curl >/dev/null 2>&1; then
  downloader=curl
elif command -v wget >/dev/null 2>&1; then
  downloader=wget
else
  die "curl or wget is required"
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha_tool=sha256sum
elif command -v shasum >/dev/null 2>&1; then
  sha_tool=shasum
else
  die "sha256sum or shasum is required to verify downloads"
fi

sha256_of() {
  if [ "$sha_tool" = sha256sum ]; then
    sha256sum "$1" | cut -d ' ' -f 1
  else
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/spacemux-install.XXXXXX")
mount_point=""
cleanup() {
  if [ -n "$mount_point" ] && [ -d "$mount_point" ]; then
    hdiutil detach -quiet "$mount_point" >/dev/null 2>&1 || true
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# fetch NAME: copy NAME from --from-dir or download it into $tmp.
fetch() {
  if [ -n "$from_dir" ]; then
    [ -f "$from_dir/$1" ] || die "$1 not found in $from_dir"
    cp "$from_dir/$1" "$tmp/$1"
  else
    if [ -n "$version" ]; then
      url="https://github.com/$repo/releases/download/$version/$1"
    else
      url="https://github.com/$repo/releases/latest/download/$1"
    fi
    if [ "$downloader" = curl ]; then
      curl -fsSL --retry 3 --proto '=https' --tlsv1.2 -o "$tmp/$1" "$url" \
        || die "download failed: $url (is there a published release?)"
    else
      wget -q -O "$tmp/$1" "$url" \
        || die "download failed: $url (is there a published release?)"
    fi
  fi
}

# find_asset REGEX: print the single SHA256SUMS entry name matching REGEX.
find_asset() {
  matches=$(awk '{ name=$2; sub(/^\*/, "", name); print name }' "$tmp/SHA256SUMS" | grep -E "$1" || true)
  count=$(printf '%s' "$matches" | grep -c . || true)
  [ "$count" = 1 ] || die "expected one release file matching $1, found $count"
  printf '%s\n' "$matches"
}

# verify NAME: compare NAME's SHA256 with its SHA256SUMS entry.
verify() {
  expected=$(awk -v want="$1" '{ name=$2; sub(/^\*/, "", name); if (name == want) print tolower($1) }' "$tmp/SHA256SUMS")
  case "$expected" in
    *[!0-9a-f]*|"") die "no valid SHA256 entry for $1 in SHA256SUMS" ;;
  esac
  [ "${#expected}" -eq 64 ] || die "no valid SHA256 entry for $1 in SHA256SUMS"
  actual=$(sha256_of "$tmp/$1" | tr 'A-F' 'a-f')
  if [ "$actual" != "$expected" ]; then
    die "SHA256 mismatch for $1: expected $expected, got $actual. Refusing to install."
  fi
  echo "verified $1 (sha256 $actual)"
}

fetch SHA256SUMS

cli_asset=$(find_asset "^spacemux-cli-[A-Za-z0-9._+-]+-$os_name-$arch_name\.tar\.gz$")
fetch "$cli_asset"
verify "$cli_asset"

mkdir -p "$tmp/cli"
tar -xzf "$tmp/$cli_asset" -C "$tmp/cli"
cli_bin=$(find "$tmp/cli" -type f -name spacemux | head -n 1)
[ -n "$cli_bin" ] || die "spacemux binary not found inside $cli_asset"

mkdir -p "$install_dir"
cp "$cli_bin" "$install_dir/.spacemux.new.$$"
chmod 755 "$install_dir/.spacemux.new.$$"
mv -f "$install_dir/.spacemux.new.$$" "$install_dir/spacemux"
echo "installed $install_dir/spacemux"
"$install_dir/spacemux" --version || true

if [ "$desktop" = 1 ]; then
  if [ "$os_name" = macos ]; then
    app_asset=$(find_asset "^spacemux-desktop-[A-Za-z0-9._+-]+-macos-$arch_name\.dmg$")
    fetch "$app_asset"
    verify "$app_asset"
    mount_point="$tmp/dmg"
    mkdir -p "$mount_point"
    hdiutil attach -nobrowse -readonly -quiet -mountpoint "$mount_point" "$tmp/$app_asset"
    app_src=$(find "$mount_point" -maxdepth 1 -name '*.app' | head -n 1)
    [ -n "$app_src" ] || die "no .app found in $app_asset"
    apps_dir="${SPACEMUX_APPLICATIONS_DIR:-$HOME/Applications}"
    mkdir -p "$apps_dir"
    rm -rf "$apps_dir/spacemux.app"
    cp -R "$app_src" "$apps_dir/spacemux.app"
    hdiutil detach -quiet "$mount_point" >/dev/null 2>&1 || true
    mount_point=""
    echo "installed $apps_dir/spacemux.app"
  else
    app_asset=$(find_asset "^spacemux-desktop-[A-Za-z0-9._+-]+-linux-$arch_name\.AppImage$")
    fetch "$app_asset"
    verify "$app_asset"
    cp "$tmp/$app_asset" "$install_dir/.spacemux-desktop.new.$$"
    chmod 755 "$install_dir/.spacemux-desktop.new.$$"
    mv -f "$install_dir/.spacemux-desktop.new.$$" "$install_dir/spacemux-desktop"
    echo "installed $install_dir/spacemux-desktop (AppImage)"
  fi
fi

case ":$PATH:" in
  *":$install_dir:"*) ;;
  *)
    echo
    echo "$install_dir is not on your PATH. Add it, for example:"
    echo "  export PATH=\"$install_dir:\$PATH\""
    ;;
esac
