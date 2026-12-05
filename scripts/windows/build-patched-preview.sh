#!/usr/bin/env bash
#
# Reproducible build for the portable Windows *preview* of Jainam inventory.
#
# This performs the CONTAINED workaround agreed with the parent:
#   1. snapshot the stable working tree into a unique /tmp/opencode folder
#   2. clone crates.io gpui 0.2.2 into a separate temp path
#   3. apply scripts/windows/gpui-shader-path.patch (debug shader path only)
#   4. build against the temp gpui via the snapshot's [patch.crates-io]
#   5. assemble a portable folder + zip under dist/windows/
#
# It never edits the working tree: only the snapshot and the temp clone. The
# cargo target dir defaults to $HOME/.cache (NOT the tmpfs /tmp, which is small,
# and NOT the project target/ which the owner uses for the Linux preview).
#
# Usage:
#   scripts/windows/build-patched-preview.sh                 # debug (default)
#   PROFILE=release-opt PACKAGE_NAME=jainam-local-completion scripts/windows/build-patched-preview.sh
#
#   release-opt builds the app optimized but forces gpui to keep
#   debug-assertions so it takes the runtime-HLSL branch (avoids the missing
#   shaders_bytes.rs include that blocks a normal release cross-build).
#
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PATCH="$ROOT/scripts/windows/gpui-shader-path.patch"

WORK="${WORK:-$(mktemp -d /tmp/opencode/jainam-windows-build-XXXXXX)}"
SRC="$WORK/jainam-windows-preview-src"
GP_PARENT="$WORK/jainam-gpui-patched"
GP="$GP_PARENT/gpui-0.2.2"
TARGET="${CARGO_TARGET_DIR:-$HOME/.cache/jainam-windows-preview-target}"
TMP="${TMPDIR_OVERRIDE:-$HOME/.cache/jtmp}"
TRIPLE="${TARGET_TRIPLE:-x86_64-pc-windows-gnu}"
PROFILE="${PROFILE:-debug}"
PACKAGE_NAME="${PACKAGE_NAME:-jainam-windows-preview}"
case "$PACKAGE_NAME" in
  ''|.|..|*[!a-zA-Z0-9_.-]*) echo "unsafe PACKAGE_NAME" >&2; exit 2 ;;
esac
PKG="$ROOT/dist/windows/$PACKAGE_NAME"
ZIP="$ROOT/dist/windows/$PACKAGE_NAME.zip"
[ ! -e "$PKG" ] && [ ! -e "$ZIP" ] || { echo "output already exists; choose a new PACKAGE_NAME" >&2; exit 2; }
[ ! -e "$SRC" ] && [ ! -e "$GP_PARENT" ] || { echo "scratch paths already exist; choose a new WORK" >&2; exit 2; }

source_manifest() {
  (
    cd "$ROOT"
    find src migrations vendor tests -type f -print0 | sort -z | xargs -0 sha256sum
    sha256sum Cargo.toml Cargo.lock
  )
}

mkdir -p "$TMP" "$TARGET"

# Locate the registry copy of gpui 0.2.2.
REG_GPUI="$(find "$HOME/.cargo/registry/src" -maxdepth 2 -type d -name 'gpui-0.2.2' | head -1)"
[ -n "$REG_GPUI" ] || { echo "gpui-0.2.2 not found in the cargo registry; run 'cargo fetch' first." >&2; exit 1; }

echo "== snapshot stable tree -> $SRC"
mkdir -p "$SRC"
source_manifest > "$WORK/source-before.sha256"
cp -a "$ROOT"/src "$ROOT"/migrations "$ROOT"/Cargo.toml "$ROOT"/Cargo.lock "$ROOT"/vendor "$SRC"/

echo "== clone gpui 0.2.2 -> $GP"
mkdir -p "$GP_PARENT"
cp -a "$REG_GPUI" "$GP"

echo "== apply shader-path patch"
patch -p1 -d "$GP_PARENT" < "$PATCH"

echo "== add temp [patch.crates-io] gpui to snapshot Cargo.toml"
cat >> "$SRC/Cargo.toml" <<EOF

# TEMPORARY Windows-preview override; snapshot only, working tree untouched.
[patch.crates-io.gpui]
path = "$GP"
EOF

build_args=(build --target "$TRIPLE" --features desktop --bin jainam-inventory)
cfg_args=()
case "$PROFILE" in
  debug) : ;;
  release-opt)
    build_args+=(--release)
    cfg_args+=(--config 'profile.release.package.gpui.debug-assertions=true')
    cfg_args+=(--config 'profile.release.package.gpui-macros.debug-assertions=true')
    ;;
  *) echo "unknown PROFILE=$PROFILE" >&2; exit 2 ;;
esac

cd "$SRC"
echo "== building ($PROFILE)"
if [ "$PROFILE" = "release-opt" ]; then
  TMPDIR="$TMP" CARGO_TARGET_DIR="$TARGET" cargo "${build_args[@]}" "${cfg_args[@]}"
  OUT="$TARGET/$TRIPLE/release/jainam-inventory.exe"
else
  TMPDIR="$TMP" CARGO_TARGET_DIR="$TARGET" cargo "${build_args[@]}"
  OUT="$TARGET/$TRIPLE/debug/jainam-inventory.exe"
fi

[ -f "$OUT" ] || { echo "build produced no exe at $OUT" >&2; exit 1; }
source_manifest > "$WORK/source-after.sha256"
cmp -s "$WORK/source-before.sha256" "$WORK/source-after.sha256" || { echo "source changed during build; package not created" >&2; exit 1; }

echo "== assemble portable folder"
mkdir -p "$PKG/runtime-shaders"
cp "$OUT" "$PKG/jainam-inventory.exe"
cp "$GP"/src/platform/windows/shaders.hlsl \
   "$GP"/src/platform/windows/color_text_raster.hlsl \
   "$GP"/src/platform/windows/alpha_correction.hlsl "$PKG/runtime-shaders/"
cat > "$PKG/README-FIRST.txt" <<'EOF'
Jainam Book House — offline purchase completion preview

Extract the entire folder; keep runtime-shaders beside jainam-inventory.exe.
Run the executable manually. A console accompanies the native window.
The local SQLite database and directories are created on first launch under
%LOCALAPPDATA%\JainamBookHouse. JAINAM_DB_PATH selects an existing inventory file.
Use the same path to retain your previous catalog/drafts. Do not copy a live
SQLite database without its own safe backup procedure.

Add items explicitly. New suppliers are saved automatically on Complete bill;
select a dropdown suggestion to reuse an existing supplier identity.
Save bill draft does not post stock. Complete bill saves local purchase/stock,
supplier payable/payments, recoverable GST and current item defaults atomically.
Cash defaults fully paid; Credit unpaid. Partial/split payments are editable.
History preserves completed revisions; edits apply differences, not stock twice.
Duplicate invoice warning allows explicit Complete anyway.

Full accounting is pending. Supplier balances are purchase-only, excluding
opening balances/general-ledger accounts. Printing, login and remote sync are
deferred. Payment preparation in an unfinished bill is session-autosaved, not
included in named draft saves until completion.

If local database open fails, read the error/path and use Retry local database.
Existing files are never reset or silently replaced by another empty database.

Compile/PE/package verified only; NOT runtime-tested on Windows. No GUI, scanner
or printer automation was performed. GPUI uses a temporary dependency patch to
load the included HLSL files next to the executable. Not production-certified.
EOF
cp "$ROOT/scripts/windows/ATTRIBUTION.txt" "$PKG/ATTRIBUTION.txt"
{
  date -u '+Build UTC: %Y-%m-%dT%H:%M:%SZ'
  echo "Target: $TRIPLE; profile: $PROFILE"
  rustc --version
  cargo --version
  echo "Temporary GPUI shader-path patch: $PATCH"
  echo "Source manifest:"
  sha256sum "$WORK/source-before.sha256"
  echo "Executable:"
  sha256sum "$PKG/jainam-inventory.exe"
  echo "No Windows runtime test or GUI launch. Full accounting pending."
} > "$PKG/BUILD-INFO.txt"

echo "== zip"
( cd "$ROOT/dist/windows" && zip -qr "$PACKAGE_NAME.zip" "$PACKAGE_NAME" )

echo
echo "artifact: $PKG/jainam-inventory.exe"
sha256sum "$PKG/jainam-inventory.exe"
stat -c '%s bytes' "$PKG/jainam-inventory.exe"
echo "zip:      $ZIP"
