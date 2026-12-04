#!/usr/bin/env python3
"""How the browser's last run stands, read from its data folder.

    python scripts/session-state.py DATA_DIR --running [SECONDS]
        waits (60 seconds unless told otherwise) until a run has saved its
        session as going on
    python scripts/session-state.py DATA_DIR --ended-in-order
        the last run ended in order

The session is in the profile's database (`profiles/<id>/velocity.db`,
table `sessions`, kind `current`). Its `clean_exit` is false while a run
goes on and true once the run has ended in order; found false at the next
start, it says the run crashed, and the browser offers an error report and
to restore the tabs. CI uses this to check that the end of the Windows
session closes the browser in order. Exits with 1 when the state is not the
one asked for, with 2 when asked wrongly.
"""
import glob
import json
import os
import sqlite3
import sys
import time


def clean_exit(root):
    """`clean_exit` of the saved session, or None while there is none."""
    for path in sorted(glob.glob(os.path.join(root, "profiles", "*", "velocity.db"))):
        try:
            connection = sqlite3.connect(path, timeout=5)
            try:
                row = connection.execute(
                    "SELECT data FROM sessions WHERE kind = 'current'"
                ).fetchone()
            finally:
                connection.close()
        except sqlite3.Error as error:
            # The table is made at the first start: not there yet.
            print(f"{path}: {error}")
            continue
        if row:
            return bool(json.loads(row[0]).get("clean_exit", False))
    return None


def main(argv):
    if len(argv) < 3 or argv[2] not in ("--running", "--ended-in-order"):
        print(__doc__)
        return 2
    root = argv[1]
    if argv[2] == "--running":
        limit = float(argv[3]) if len(argv) > 3 else 60.0
        deadline = time.monotonic() + limit
        while True:
            state = clean_exit(root)
            if state is False:
                print("the run has saved its session as going on")
                return 0
            if time.monotonic() >= deadline:
                print(f"no session saved as going on within {limit:.0f} s (clean_exit: {state})")
                return 1
            time.sleep(1)
    state = clean_exit(root)
    print(f"the last run ended in order: {state}")
    return 0 if state is True else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
