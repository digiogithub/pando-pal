#!/usr/bin/env bash
# Builds the Linux packages of Pando Pal (ADR 0002): target/packages/*.deb and *.AppImage.
#
#   scripts/package.sh [--no-build] [--formats deb,appimage]
#
# Steps: release build of pal + pal-settings, licence gate + third-party notices
# (scripts/third_party.py), symbol gate (no voice-engine code linked into pal), staging of the
# legal files, cargo-packager, then the .deb control file gets `Recommends: pando-assistant`
# (cargo-packager has no field for it). Nothing is signed, uploaded or installed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
CARGO="${CARGO:-cargo}"
FORMATS="deb,appimage"
BUILD=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-build) BUILD=0 ;;
    --formats) FORMATS="$2"; shift ;;
    --formats=*) FORMATS="${1#*=}" ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

RECOMMENDS="pando-assistant (>= 0.1.0)"
STAGE="target/packaging/stage"
OUT="target/packages"

# Versions must agree.
ws_version="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"/\1/p}' Cargo.toml)"
pk_version="$(sed -n 's/^version = "\(.*\)"/\1/p' packaging/Packager.toml | head -n1)"
if [[ "$ws_version" != "$pk_version" ]]; then
  echo "version mismatch: Cargo.toml $ws_version, packaging/Packager.toml $pk_version" >&2
  exit 1
fi

if [[ $BUILD == 1 ]]; then
  "$CARGO" build --release --locked -p pal -p pal-settings
fi
for bin in pal pal-settings; do
  [[ -x target/release/$bin ]] || { echo "missing target/release/$bin" >&2; exit 1; }
done

# Licence gate (ADR 0002, proposal §3.4): pal must not link the voice engines. pando-stt
# (libneedle, closed) and pando-tts (espeak-ng / piper, GPL-3) stay separate processes.
for bin in pal pal-settings; do
  if nm -D --defined-only "target/release/$bin" 2>/dev/null | grep -qiE 'espeak_|needle_|sherpa'; then
    echo "target/release/$bin exports voice-engine symbols (GPL/closed code linked?)" >&2
    exit 1
  fi
  if nm "target/release/$bin" 2>/dev/null | grep -qiE 'espeak_|needle_|SherpaOnnx'; then
    echo "target/release/$bin contains voice-engine symbols (GPL/closed code linked?)" >&2
    exit 1
  fi
done

# Stripped copies for the packages (the gate above needs the symbols).
rm -rf target/packaging/bin
mkdir -p target/packaging/bin
for bin in pal pal-settings; do
  strip --strip-unneeded -o "target/packaging/bin/$bin" "target/release/$bin"
done

# Legal files: Debian copyright + third-party notices (fails on a non-allowed licence).
rm -rf "$STAGE"
mkdir -p "$STAGE/legal" "$OUT"
# third_party.py reads `cargo metadata --offline`, which also needs the dev-dependencies: a clean
# machine only has what the release build downloaded.
"$CARGO" fetch --locked --target x86_64-unknown-linux-gnu
CARGO="$CARGO" python3 scripts/third_party.py "$STAGE/legal" pal pal-settings
{
  cat <<HDR
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: pando-pal
Comment: Rust crates linked into pal and pal-settings are listed in THIRD-PARTY.md, with their
 licence texts in THIRD-PARTY-LICENSES.txt. The voice workers pando-stt / pando-tts are not
 part of this package (they come from pando-assistant).

Files: *
Copyright: 2026 Pando Pal contributors
License: MIT
HDR
  sed -e 's/^$/./' -e 's/^/ /' LICENSE
} > "$STAGE/legal/copyright"

# Leftovers from an earlier run would be confused with this one.
[[ ",$FORMATS," == *",deb,"* ]] && rm -f "$OUT"/*.deb
[[ ",$FORMATS," == *",appimage,"* ]] && rm -f "$OUT"/*.AppImage

# AppImageLauncher (binfmt) hijacks the linuxdeploy tools; cargo-packager zeroes the magic of
# linuxdeploy itself, we do the same for its appimage plugin (see pando-assistant notes).
tools="${XDG_CACHE_HOME:-$HOME/.cache}/.cargo-packager/AppImage"
plugin="$tools/linuxdeploy-plugin-appimage.AppImage"
if [[ -f "$plugin" ]] && [[ "$(od -An -tx1 -j8 -N3 "$plugin" | tr -d ' ')" == "414902" ]]; then
  dd if=/dev/zero bs=1 count=3 seek=8 conv=notrunc of="$plugin" status=none
fi
export APPIMAGELAUNCHER_DISABLE=1

# cargo-packager caches AppRun with mode 0764 and copies it as is; current appimagetool refuses
# an AppDir whose AppRun is not executable by everyone. Seed the cache ourselves (an existing
# file is kept by cargo-packager).
if [[ ",$FORMATS," == *",appimage,"* ]]; then
  apprun="$tools/AppRun-x86_64"
  if [[ ! -f "$apprun" ]]; then
    mkdir -p "$tools"
    curl -fsSL --retry 3 -o "$apprun.tmp" \
      https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64
    echo "f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f  $apprun.tmp" | sha256sum -c --quiet
    mv "$apprun.tmp" "$apprun"
  fi
  chmod 755 "$apprun"
fi

cargo-packager --config packaging/Packager.toml --formats "$FORMATS"

# Fix up the .deb (cargo-packager has no field for these): add Recommends, install the menu
# entry as pando-pal.desktop and drop the duplicate icons named after the binary (`pal.png`;
# the entries use the `pando-pal` icon), then rebuild md5sums / Installed-Size and rename the
# file after the Debian package.
for deb in "$OUT"/*.deb; do
  [[ -e "$deb" ]] || continue
  work="$(mktemp -d "target/packaging/deb.XXXXXX")"
  dpkg-deb -R "$deb" "$work/root"
  ctl="$work/root/DEBIAN/control"
  grep -q '^Recommends:' "$ctl" || sed -i "/^Depends:/a Recommends: $RECOMMENDS" "$ctl"
  apps="$work/root/usr/share/applications"
  [[ -f "$apps/pal.desktop" ]] && mv "$apps/pal.desktop" "$apps/pando-pal.desktop"
  find "$work/root/usr/share/icons" -name pal.png -delete
  (cd "$work/root" && find . -path ./DEBIAN -prune -o -type f -printf '%P\0' | sort -z \
    | xargs -0 md5sum > DEBIAN/md5sums)
  size_kb="$(du -sk --exclude=DEBIAN "$work/root" | cut -f1)"
  sed -i "s/^Installed-Size: .*/Installed-Size: $size_kb/" "$ctl"
  pkg="$(sed -n 's/^Package: //p' "$ctl")"
  ver="$(sed -n 's/^Version: //p' "$ctl")"
  arch="$(sed -n 's/^Architecture: //p' "$ctl")"
  rm -f "$deb"
  dpkg-deb --root-owner-group -Zxz -b "$work/root" "$OUT/${pkg}_${ver}_${arch}.deb" >/dev/null
  rm -rf "$work"
done

# cargo-packager names the AppImage after the main binary (`pal_<v>_x86_64.AppImage`).
for img in "$OUT"/pal_*.AppImage; do
  [[ -e "$img" ]] || continue
  mv -f "$img" "$OUT/pando-pal_${img#"$OUT"/pal_}"
done

echo
ls -l "$OUT"
