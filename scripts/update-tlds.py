#!/usr/bin/env python3
"""Regenerates src/navigation/tld_data.rs from the IANA TLD list.

Usage: python3 scripts/update-tlds.py [path-to-tlds-alpha-by-domain.txt]
Without an argument the list is downloaded from data.iana.org.
"""
import re
import sys
import urllib.request

URL = "https://data.iana.org/TLD/tlds-alpha-by-domain.txt"


def main() -> None:
    if len(sys.argv) > 1:
        text = open(sys.argv[1], encoding="ascii").read()
    else:
        with urllib.request.urlopen(URL, timeout=30) as response:
            text = response.read().decode("ascii")
    lines = text.splitlines()
    version = lines[0].lstrip("# ").strip()
    tlds = set()
    for line in lines[1:]:
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if not re.fullmatch(r"[A-Z0-9-]{2,63}", line):
            raise SystemExit(f"unexpected line in TLD list: {line!r}")
        tlds.add(line.lower())
    tlds = sorted(tlds)
    out = [
        "//! IANA top-level domains, used to tell a typed host name from a search query.",
        "//!",
        f"//! Generated from {URL}",
        f"//! ({version}). Sorted for binary search.",
        "//! Regenerate with `scripts/update-tlds.py`.",
        "",
        "#[rustfmt::skip]",
        f"pub static TLDS: [&str; {len(tlds)}] = [",
    ]
    row = "   "
    for tld in tlds:
        piece = f' "{tld}",'
        if len(row) + len(piece) > 98:
            out.append(row)
            row = "   "
        row += piece
    out.append(row)
    out.append("];")
    out.append("")
    with open("src/navigation/tld_data.rs", "w", encoding="ascii") as handle:
        handle.write("\n".join(out))
    print(f"wrote {len(tlds)} TLDs ({version})")


if __name__ == "__main__":
    main()
