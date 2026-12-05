#!/usr/bin/env bash
#
# Cross-build the Jainam inventory desktop binary for Windows from Linux
# using the rustup `x86_64-pc-windows-gnu` target and the mingw-w64 toolchain.
#
# This helper is intentionally read-only with respect to the repository: it only
# reads the project sources and writes build output to a separate CARGO_TARGET_DIR
# (so the owner's native Linux build/target is never locked or modified).
#
# Usage:
#   scripts/windows/build-windows-gnu.sh            # debug profile (default)
#   PROFILE=release scripts/windows/build-windows-gnu.sh
#
# Notes:
#   * `debug` is the only profile that cross-compiles from Linux today.
#     `release` requires fxc.exe (Windows SDK) to bake HLSL shaders and the gpui
#     build script only runs that step on a *Windows host*. See
#     docs/windows-build.md for the exact limitation.
#   * Requires: rustup target x86_64-pc-windows-gnu, x86_64-w64-mingw32-gcc/ar.
#
set -euo pipefail

TARGET="${TARGET:-x86_64-pc-windows-gnu}"
PROFILE="${PROFILE:-debug}"
: "${CARGO_TARGET_DIR:=/tmp/opencode/jainam-windows-target}"
export CARGO_TARGET_DIR

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

if ! rustup target list --installed | grep -qx "$TARGET"; then
  echo "Missing rust target $TARGET. Install it with:" >&2
  echo "  rustup target add $TARGET" >&2
  exit 1
fi

# rustc uses x86_64-w64-mingw32-gcc as the default linker for this target;
# make the requirement explicit so failures are readable.
command -v x86_64-w64-mingw32-gcc >/dev/null || {
  echo "Missing mingw-w64 compiler (x86_64-w64-mingw32-gcc)." >&2
  exit 1
}

args=(build --target "$TARGET" --features desktop --bin jainam-inventory)
if [[ "$PROFILE" == "release" ]]; then
  args+=(--release)
fi

echo "> cargo ${args[*]}"
echo "  CARGO_TARGET_DIR=$CARGO_TARGET_DIR"
cargo "${args[@]}"
