# Build a release Windows binary natively (recommended for a runnable exe).
#
# Cross-compiling the *release* profile from Linux is not possible today because
# gpui bakes its HLSL shaders with fxc.exe (Windows SDK) and that step only runs
# when the build script itself is compiled on a Windows host. Building on Windows
# with the Windows SDK installed produces a release exe with the shaders baked in,
# so it does not need the gpui source tree or d3dcompiler_47.dll at runtime.
#
# Prerequisites:
#   * Rust (rustup) with the default MSVC toolchain (x86_64-pc-windows-msvc)
#   * Visual Studio Build Tools with "Desktop development with C++"
#   * Windows 10/11 SDK (provides fxc.exe on PATH)
#
# Usage (from the repository root):
#   powershell -ExecutionPolicy Bypass -File scripts/windows/build-native-release.ps1
#
$ErrorActionPreference = "Stop"

if (-not (Get-Command fxc.exe -ErrorAction SilentlyContinue)) {
    Write-Warning "fxc.exe was not found on PATH. Install the Windows SDK or gpui's shader baking will fail."
}

cargo build --release --features desktop --bin jainam-inventory

$exe = "target\release\jainam-inventory.exe"
if (Test-Path $exe) {
    $hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
    $size = (Get-Item $exe).Length
    Write-Host "Built $exe"
    Write-Host "  sha256: $hash"
    Write-Host "  size:   $size bytes"
} else {
    throw "Build did not produce $exe"
}
