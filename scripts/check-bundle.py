#!/usr/bin/env python3
"""Checks that a folder of a program carries every library it needs.

Usage: check-bundle.py <folder> [<system folder>]

Every .exe and .dll in <folder> is read (its PE import table), and every
library it imports must be either in <folder> or a part of Windows itself:
in <system folder> (default C:\\Windows\\System32) and not one of the
Visual C++ runtime's libraries (vcruntime*, msvcp*, concrt*, vccorlib*),
which a clean Windows does not have unless some other program installed
them. `api-ms-win-*` and `ext-ms-*` names are Windows' own API sets.

Exits 1 and names what is missing, so that the archive of the build on
Servo works where it is unpacked, with nothing else to install.
"""
import os
import pathlib
import re
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from importlib import import_module  # noqa: E402

imports = import_module("dll-closure").imports

NOT_WINDOWS = re.compile(r"^(vcruntime|msvcp|concrt|vccorlib)\d", re.IGNORECASE)
API_SET = re.compile(r"^(api|ext)-ms-", re.IGNORECASE)


def missing(folder: pathlib.Path, system: pathlib.Path) -> list[tuple[str, str]]:
    here = {p.name.lower() for p in folder.iterdir() if p.is_file()}
    windows = {p.name.lower() for p in system.iterdir()} if system.is_dir() else set()
    lacking = []
    for path in sorted(folder.iterdir()):
        if path.suffix.lower() not in (".exe", ".dll"):
            continue
        for name in imports(path):
            key = name.lower()
            if key in here or API_SET.match(key):
                continue
            if key in windows and not NOT_WINDOWS.match(key):
                continue
            lacking.append((path.name, name))
    return lacking


def main() -> None:
    folder = pathlib.Path(sys.argv[1])
    default = pathlib.Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32"
    system = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else default
    lacking = missing(folder, system)
    for user, name in lacking:
        print(f"::error::{user} needs {name}, which is neither in the folder nor a part of Windows")
    if lacking:
        sys.exit(1)
    count = sum(1 for p in folder.iterdir() if p.suffix.lower() in (".exe", ".dll"))
    print(f"{count} programs and libraries: everything they import is in the folder or Windows'")


if __name__ == "__main__":
    main()
