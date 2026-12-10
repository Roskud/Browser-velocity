#!/usr/bin/env python3
"""Makes the browser build on a CEF distribution of cef-codecs.yml.

usage: use-distrib.py <archive.tar.bz2> <sha256> <dir>

Checks the archive against its SHA-256, then unpacks it into <dir> the way the
`cef` crate's own download does (download-cef's extract_target_archive): the
contents of Release/ and Resources/, with CMakeLists.txt, cmake/, include/,
libcef_dll/ and CREDITS.html beside them, and archive.json naming the archive.
Pointed at <dir> by CEF_PATH, cef-dll-sys then builds on it instead of
downloading the official build. Prints the directory.
"""

import hashlib
import json
import pathlib
import shutil
import sys
import tarfile


def fail(message: str) -> None:
    print(f"::error::{message}")
    sys.exit(1)


def main() -> None:
    if len(sys.argv) != 4:
        fail(__doc__.strip().splitlines()[2])
    archive, expected, dest = pathlib.Path(sys.argv[1]), sys.argv[2].strip().lower(), pathlib.Path(sys.argv[3])
    digest = hashlib.sha256()
    with archive.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    if digest.hexdigest() != expected:
        fail(f"{archive.name} has SHA-256 {digest.hexdigest()}, not {expected}")
    name = archive.name
    if not (name.startswith("cef_binary_") and name.endswith("_windows64_minimal.tar.bz2")):
        fail(f"{name} is not a minimal Windows x64 distribution of CEF")
    top = name[: -len(".tar.bz2")]

    staging = dest.parent / f"{dest.name}.unpacking"
    shutil.rmtree(staging, ignore_errors=True)
    shutil.rmtree(dest, ignore_errors=True)
    staging.mkdir(parents=True)
    with tarfile.open(archive, "r:bz2") as tar:
        tar.extractall(staging, filter="data")
    unpacked = staging / top
    if not (unpacked / "Release" / "libcef.dll").is_file():
        fail(f"{name} has no Release/libcef.dll")
    shutil.move(str(unpacked / "Release"), str(dest))
    for entry in (unpacked / "Resources").iterdir():
        shutil.move(str(entry), str(dest / entry.name))
    for entry in ("CMakeLists.txt", "cmake", "include", "libcef_dll", "CREDITS.html"):
        if not (unpacked / entry).exists():
            fail(f"{name} has no {entry}")
        shutil.move(str(unpacked / entry), str(dest / entry))
    shutil.rmtree(staging)
    (dest / "archive.json").write_text(
        json.dumps({"type": "minimal", "name": name, "sha1": ""}, indent=2), encoding="utf-8"
    )
    print(dest)


if __name__ == "__main__":
    main()
