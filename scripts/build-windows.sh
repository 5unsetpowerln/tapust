#!/usr/bin/env bash
# Builds tapust for 64-bit Windows on Linux and puts it together with the
# GTK runtime it needs: target/windows/tapust, and target/windows/tapust.zip
# to copy to Windows and install there with its install.ps1.
#
# GTK and libadwaita come from MSYS2's UCRT64 packages, kept under
# target/windows-cache and extracted into target/windows-sysroot. Needs
# Rust's x86_64-pc-windows-gnu target, mingw-w64 (x86_64-w64-mingw32-gcc
# and objdump), pkg-config, glib-compile-schemas and Python 3.14.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 -I scripts/msys2-sysroot.py --cache target/windows-cache --root target/windows-sysroot \
  mingw-w64-ucrt-x86_64-gtk4 mingw-w64-ucrt-x86_64-libadwaita
sysroot=$(realpath target/windows-sysroot)
export PKG_CONFIG_SYSROOT_DIR="$sysroot"
export PKG_CONFIG_LIBDIR="$sysroot/ucrt64/lib/pkgconfig:$sysroot/ucrt64/share/pkgconfig"
export PKG_CONFIG_ALLOW_CROSS=1
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
cargo build --release --target x86_64-pc-windows-gnu -p tapust
python3 -I scripts/windows-bundle.py --root "$sysroot/ucrt64" \
  --exe target/x86_64-pc-windows-gnu/release/tapust.exe \
  --out target/windows/tapust --zip target/windows/tapust.zip
