#!/usr/bin/env python3
"""Puts MSYS2 packages and everything they depend on into a directory.

    msys2-sysroot.py --cache DIR --root DIR PACKAGE...

The repository's database names each package's file, checksum, runtime
dependencies and what it provides; the closure of PACKAGE over those
dependencies is downloaded into the cache (kept between runs) and
extracted under the root, as pacman would install it under /. Only
Python's standard library is used (tarfile reads zstd from 3.14).
"""

import argparse
import hashlib
import io
import re
import sys
import tarfile
import urllib.request
from pathlib import Path

REPO = "https://repo.msys2.org/mingw/ucrt64"
DATABASE = "ucrt64.db"
# A plain client name: the repository asks nothing of its clients.
USER_AGENT = "tapust-build"


def fetch(url: str) -> bytes:
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=120) as response:
        return response.read()


def parse_desc(text: str) -> dict[str, list[str]]:
    """A desc file's %FIELD% sections, each a list of its lines."""
    fields: dict[str, list[str]] = {}
    current = None
    for line in text.splitlines():
        if line.startswith("%") and line.endswith("%"):
            current = line.strip("%")
            fields[current] = []
        elif current and line:
            fields[current].append(line)
    return fields


def read_database(data: bytes) -> tuple[dict[str, dict], dict[str, str]]:
    """The packages by name, and which package provides each other name."""
    packages: dict[str, dict] = {}
    provides: dict[str, str] = {}
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for member in archive:
            if not member.name.endswith("/desc"):
                continue
            fields = parse_desc(archive.extractfile(member).read().decode())
            name = fields["NAME"][0]
            packages[name] = {
                "file": fields["FILENAME"][0],
                "sha256": fields["SHA256SUM"][0],
                "version": fields["VERSION"][0],
                "depends": [bare(d) for d in fields.get("DEPENDS", [])],
            }
            for provided in fields.get("PROVIDES", []):
                provides.setdefault(bare(provided), name)
    return packages, provides


def bare(dependency: str) -> str:
    """A dependency's package name, without its version constraint."""
    return re.split(r"[<>=]", dependency, maxsplit=1)[0]


def closure(wanted: list[str], packages: dict, provides: dict) -> list[str]:
    """The packages `wanted` needs, dependencies first."""
    order: list[str] = []
    seen: set[str] = set()

    def visit(name: str) -> None:
        real = name if name in packages else provides.get(name)
        if real is None:
            sys.exit(f"msys2-sysroot: no package provides {name}")
        if real in seen:
            return
        seen.add(real)
        for dependency in packages[real]["depends"]:
            visit(dependency)
        order.append(real)

    for name in wanted:
        visit(name)
    return order


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("packages", nargs="+")
    args = parser.parse_args()
    args.cache.mkdir(parents=True, exist_ok=True)
    installed = args.root / ".installed"
    installed.mkdir(parents=True, exist_ok=True)

    packages, provides = read_database(fetch(f"{REPO}/{DATABASE}"))
    for name in closure(args.packages, packages, provides):
        package = packages[name]
        marker = installed / f"{name}-{package['version']}"
        if marker.exists():
            continue
        path = args.cache / package["file"]
        if not path.exists() or hashlib.sha256(path.read_bytes()).hexdigest() != package["sha256"]:
            data = fetch(f"{REPO}/{package['file']}")
            if hashlib.sha256(data).hexdigest() != package["sha256"]:
                sys.exit(f"msys2-sysroot: {package['file']} does not match its checksum")
            path.write_bytes(data)
        with tarfile.open(path) as archive:
            members = [m for m in archive if not m.name.startswith(".")]
            archive.extractall(args.root, members=members, filter="data")
        marker.touch()
        print(f"{name} {package['version']}")


if __name__ == "__main__":
    main()
