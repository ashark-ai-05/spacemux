#!/bin/sh
# Test scripts/install.sh against a directory of release files (CLI archive,
# desktop bundles, SHA256SUMS). Builds a local CLI archive if none is given.
# Usage: sh scripts/test-install.sh [assets-dir]
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
work=$(mktemp -d "${TMPDIR:-/tmp}/spacemux-test-install.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM

assets=${1:-}
if [ -z "$assets" ]; then
  assets="$work/assets"
  mkdir -p "$assets"
  host=$(rustc -vV | awk '/^host:/{ print $2 }')
  sh scripts/package-cli.sh "$host" linux x86_64 "$assets" >/dev/null
  sh scripts/checksums.sh "$assets" >/dev/null
fi
assets=$(CDPATH='' cd -- "$assets" && pwd)

pass=0
ok() { pass=$((pass + 1)); echo "ok $pass - $1"; }
fail() { echo "not ok - $1" >&2; exit 1; }

# 1. Clean install into a custom directory.
sh scripts/install.sh --from-dir "$assets" --dir "$work/bin" > "$work/install.log" 2>&1 \
  || { cat "$work/install.log"; fail "install.sh succeeds with valid checksums"; }
[ -x "$work/bin/spacemux" ] || fail "spacemux installed and executable"
"$work/bin/spacemux" --version >/dev/null || fail "installed spacemux runs --version"
grep -q '^verified spacemux-cli-' "$work/install.log" || fail "install log reports checksum verification"
ok "installs the CLI into --dir after verifying SHA256"

# 2. Reinstall over an existing binary (upgrade path).
sh scripts/install.sh --from-dir "$assets" --dir "$work/bin" >/dev/null 2>&1 \
  || fail "reinstall over an existing binary succeeds"
ok "reinstall over an existing binary"

# 3. Tampered archive is rejected and nothing is installed.
mkdir -p "$work/bad"
cp "$assets"/* "$work/bad/"
archive=$(cd "$work/bad" && find . -maxdepth 1 -name 'spacemux-cli-*.tar.gz' | sed 's|^\./||' | sort | head -n 1)
[ -n "$archive" ] || fail "a CLI archive is present in the assets"
printf 'tampered' >> "$work/bad/$archive"
if sh scripts/install.sh --from-dir "$work/bad" --dir "$work/bad-bin" > "$work/bad.log" 2>&1; then
  fail "install.sh must fail when the archive does not match SHA256SUMS"
fi
grep -q 'SHA256 mismatch' "$work/bad.log" || { cat "$work/bad.log"; fail "failure mentions SHA256 mismatch"; }
[ ! -e "$work/bad-bin/spacemux" ] || fail "nothing installed after a checksum mismatch"
ok "rejects a tampered archive (bad hash) and installs nothing"

# 4. Wrong hash recorded in SHA256SUMS is rejected.
mkdir -p "$work/wrong"
cp "$assets"/* "$work/wrong/"
awk -v a="$archive" '{ if ($2 == a) $1 = "0000000000000000000000000000000000000000000000000000000000000000"; print }' \
  "$assets/SHA256SUMS" > "$work/wrong/SHA256SUMS"
if sh scripts/install.sh --from-dir "$work/wrong" --dir "$work/wrong-bin" > "$work/wrong.log" 2>&1; then
  fail "install.sh must fail when SHA256SUMS lists a different hash"
fi
[ ! -e "$work/wrong-bin/spacemux" ] || fail "nothing installed after a wrong recorded hash"
ok "rejects an archive whose recorded SHA256 differs"

# 5. Missing checksum entry is rejected.
mkdir -p "$work/noentry"
cp "$assets"/* "$work/noentry/"
grep -v "$archive" "$assets/SHA256SUMS" > "$work/noentry/SHA256SUMS" || true
if sh scripts/install.sh --from-dir "$work/noentry" --dir "$work/noentry-bin" > "$work/noentry.log" 2>&1; then
  fail "install.sh must fail when SHA256SUMS has no entry for the archive"
fi
[ ! -e "$work/noentry-bin/spacemux" ] || fail "nothing installed when checksum entry is missing"
ok "rejects an archive with no SHA256SUMS entry"

# 6. Missing SHA256SUMS is rejected.
mkdir -p "$work/nosums"
cp "$assets"/* "$work/nosums/"
rm -f "$work/nosums/SHA256SUMS"
if sh scripts/install.sh --from-dir "$work/nosums" --dir "$work/nosums-bin" >/dev/null 2>&1; then
  fail "install.sh must fail when SHA256SUMS is missing"
fi
ok "rejects a release without SHA256SUMS"

# 7. Unknown option fails.
if sh scripts/install.sh --bogus >/dev/null 2>&1; then
  fail "unknown options must fail"
fi
ok "rejects unknown options"

# 8. Desktop AppImage install on Linux, if the bundle is present.
if ls "$assets"/spacemux-desktop-*-linux-x86_64.AppImage >/dev/null 2>&1; then
  sh scripts/install.sh --from-dir "$assets" --dir "$work/desk" --desktop > "$work/desk.log" 2>&1 \
    || { cat "$work/desk.log"; fail "--desktop installs the AppImage"; }
  [ -x "$work/desk/spacemux-desktop" ] || fail "AppImage installed as spacemux-desktop"
  grep -q '^verified spacemux-desktop-' "$work/desk.log" || fail "AppImage checksum verified"
  ok "--desktop installs the verified Linux AppImage"
fi

echo "all $pass install tests passed"
