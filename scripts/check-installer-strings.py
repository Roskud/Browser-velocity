#!/usr/bin/env python3
"""Checks that a compiled installer carries its messages as they were written.

usage: check-installer-strings.py <installer.exe> <script.nsi> [<include.nsh> ...]

The installer's own messages (the `LangString` lines of the scripts) are
looked for in the compiled file, as UTF-16 text - which is how a Unicode
installer keeps its strings. The installer has to be compiled with
/DUNCOMPRESSED: a compressed one hides them.

Why this exists: makensis reads a script without a byte order mark in the
code page of the machine it runs on. UTF-8 Cyrillic read that way compiles
without a word of complaint and is then shown as garbage. Only a look at the
compiled file tells.

Exit code 1 if a message is missing or was stored misread.
"""

import argparse
import pathlib
import re
import sys

# `LangString Name ${LANG_X} "text"`
LANG_STRING = re.compile(r'^\s*LangString\s+(\w+)\s+\$\{LANG_(\w+)\}\s+"(.*)"\s*$')
# What the compiler replaces inside a text: escapes, defines, variables.
PLACEHOLDER = re.compile(r"\$\\[rnt]|\$\{[^}]*\}|\$\([^)]*\)|\$\$|\$[A-Za-z_0-9]+")
# Shorter pieces could be found by accident.
MIN_PIECE = 6


def messages(path: pathlib.Path):
    """(name, language, the literal pieces of the text) of every message."""
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        match = LANG_STRING.match(line)
        if not match:
            continue
        name, language, text = match.groups()
        pieces = [piece for piece in PLACEHOLDER.split(text) if len(piece.strip()) >= MIN_PIECE]
        yield name, language, pieces


def misread(piece: str):
    """`piece` as it comes out when its UTF-8 bytes are taken for a one-byte code page."""
    raw = piece.encode("utf-8")
    for codepage in ("cp1252", "latin-1", "cp1251", "cp866", "cp437"):
        try:
            wrong = raw.decode(codepage)
        except UnicodeDecodeError:
            # Windows maps bytes a code page leaves undefined to the control
            # characters of the same value.
            wrong = "".join(
                byte.to_bytes(1, "little").decode(codepage, errors="ignore") or chr(byte)
                for byte in raw
            )
        if wrong != piece:
            yield codepage, wrong


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", choices=("webview2", "cef"), default="webview2")
    parser.add_argument("installer", type=pathlib.Path)
    parser.add_argument("scripts", nargs="+", type=pathlib.Path)
    args = parser.parse_args()
    data = args.installer.read_bytes()
    failures, checked, languages = [], 0, set()
    for script in args.scripts:
        for name, language, pieces in messages(script):
            # /DCEF_ENGINE removes the WebView2 bootstrapper. NSIS also
            # removes these unreferenced strings from the compiled file.
            if args.engine == "cef" and name in {"MsgWv2Missing", "MsgWv2Failed"}:
                continue
            languages.add(language)
            if not pieces:
                failures.append(f"{script.name}: {name} ({language}) has no text to look for")
            for piece in pieces:
                checked += 1
                if piece.encode("utf-16-le") in data:
                    continue
                how = next(
                    (
                        f"it was stored as if its UTF-8 bytes were {codepage}"
                        for codepage, wrong in misread(piece)
                        if wrong.encode("utf-16-le") in data
                    ),
                    "it is not in the file (was the installer compiled with /DUNCOMPRESSED?)",
                )
                failures.append(f"{script.name}: {name} ({language}): {piece[:40]!r}: {how}")
    if checked == 0:
        failures.append("no messages found in the scripts")
    for failure in failures:
        print(f"::error::{failure}")
    if failures:
        return 1
    print(
        f"{checked} pieces of text of the installer's messages "
        f"({', '.join(sorted(languages))}) are stored as written"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
