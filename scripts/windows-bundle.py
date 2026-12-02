#!/usr/bin/env python3
"""Puts the Windows build of tapust together with what it needs to run.

    windows-bundle.py --root SYSROOT --exe TAPUST_EXE --out DIR --zip FILE

SYSROOT is MSYS2's UCRT64 tree that tapust was built against (its
`ucrt64/` directory). DIR gets tapust.exe and the DLLs it loads, closed
over their imports, with GTK's runtime data beside them, as GLib and GTK
find it relative to their DLLs: share/glib-2.0/schemas (compiled here),
the icon themes, gdk-pixbuf's loaders (whose cache the install script
writes on Windows, where the query tool runs) and fontconfig's
configuration. A DLL that is neither in SYSROOT nor Windows' own fails
the bundle. install.ps1 installs DIR for the user.
"""

import argparse
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

OBJDUMP = "x86_64-w64-mingw32-objdump"
PIXBUF = "lib/gdk-pixbuf-2.0/2.10.0"
# Windows' own DLLs that tapust and GTK's DLLs import (lowercase).
SYSTEM = {
    "advapi32.dll", "bcrypt.dll", "bcryptprimitives.dll", "cfgmgr32.dll", "comctl32.dll", "comdlg32.dll",
    "crypt32.dll", "d2d1.dll", "d3d11.dll", "d3d12.dll", "d3dcompiler_47.dll", "dcomp.dll", "dnsapi.dll",
    "dwmapi.dll", "dwrite.dll", "dxgi.dll", "gdi32.dll", "gdiplus.dll", "hid.dll", "imm32.dll",
    "iphlpapi.dll", "kernel32.dll", "msimg32.dll", "msvcrt.dll", "ncrypt.dll", "netapi32.dll", "ntdll.dll",
    "ole32.dll", "oleaut32.dll", "opengl32.dll", "powrprof.dll", "propsys.dll", "rpcrt4.dll", "secur32.dll",
    "setupapi.dll", "shell32.dll", "shcore.dll", "shlwapi.dll", "ucrtbase.dll", "user32.dll", "userenv.dll",
    "usp10.dll", "uxtheme.dll", "version.dll", "winhttp.dll", "winmm.dll", "winspool.drv", "ws2_32.dll",
    "wsock32.dll", "windowscodecs.dll", "mfplat.dll", "mfreadwrite.dll", "mf.dll", "dxva2.dll", "ksuser.dll",
}

INSTALL = r"""# Installs tapust for this user: no administrator rights are needed.
$ErrorActionPreference = 'Stop'
$source = $PSScriptRoot
$dest = Join-Path $env:LOCALAPPDATA 'Programs\tapust'
if ((Resolve-Path $source).Path -ne $dest) {
    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
    New-Item -ItemType Directory -Force (Split-Path $dest) | Out-Null
    Copy-Item -Recurse $source $dest
}
# gdk-pixbuf's cache of its loaders, with this location's paths.
& (Join-Path $dest 'gdk-pixbuf-query-loaders.exe') --update-cache
# The Start menu's entry.
$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\tapust.lnk'
$link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
$link.TargetPath = Join-Path $dest 'tapust.exe'
$link.WorkingDirectory = $env:USERPROFILE
$link.Save()
Write-Output "tapust is installed in $dest"
"""


def imports(binary: Path) -> list[str]:
    out = subprocess.run([OBJDUMP, "-p", str(binary)], check=True, capture_output=True, text=True).stdout
    return re.findall(r"DLL Name: (\S+)", out)


def closure(binaries: list[Path], available: dict[str, Path]) -> set[Path]:
    """The DLLs of `available` that `binaries` need, directly or not."""
    needed: set[Path] = set()
    missing: set[str] = set()
    pending = list(binaries)
    while pending:
        for name in imports(pending.pop()):
            key = name.lower()
            if key in available:
                if available[key] not in needed:
                    needed.add(available[key])
                    pending.append(available[key])
            elif key not in SYSTEM and not key.startswith(("api-ms-win-", "ext-ms-")):
                missing.add(name)
    if missing:
        sys.exit(f"windows-bundle: no DLL for {', '.join(sorted(missing))}")
    return needed


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--zip", type=Path, required=True)
    args = parser.parse_args()
    root, out = args.root, args.out
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)

    available = {p.name.lower(): p for p in (root / "bin").glob("*.dll")}
    loaders = sorted((root / PIXBUF / "loaders").glob("*.dll"))
    query = root / "bin" / "gdk-pixbuf-query-loaders.exe"
    shutil.copy2(args.exe, out / "tapust.exe")
    shutil.copy2(query, out)
    for dll in closure([args.exe, query, *loaders], available):
        shutil.copy2(dll, out)
    (out / PIXBUF / "loaders").mkdir(parents=True)
    for loader in loaders:
        shutil.copy2(loader, out / PIXBUF / "loaders")

    schemas = out / "share/glib-2.0/schemas"
    schemas.mkdir(parents=True)
    subprocess.run(["glib-compile-schemas", "--targetdir", str(schemas), str(root / "share/glib-2.0/schemas")], check=True)
    for theme in ("Adwaita", "hicolor"):
        shutil.copytree(root / "share/icons" / theme, out / "share/icons" / theme)
    shutil.copytree(root / "etc/fonts", out / "etc/fonts")
    (out / "install.ps1").write_text(INSTALL.replace("\n", "\r\n"), encoding="utf-8-sig")

    args.zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(args.zip, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(out.rglob("*")):
            archive.write(path, Path(out.name) / path.relative_to(out))
    size = sum(p.stat().st_size for p in out.rglob("*") if p.is_file())
    print(f"{out}: {len(list(out.glob('*.dll')))} DLLs, {size / 2**20:.0f} MB; {args.zip}")


if __name__ == "__main__":
    main()
