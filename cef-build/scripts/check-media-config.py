"""Verify generated Windows CEF media settings before compiling Chromium."""
import re
import sys
from pathlib import Path


EXPECTED = {
    "proprietary_codecs": "true",
    "ffmpeg_branding": '"Chrome"',
    "enable_widevine": "true",
    "enable_cdm_host_verification": "true",
    "enable_cdm_storage_id": "true",
}


def verify(text):
    # Check the generated assignments, not defaults or commented examples.
    # Never echo unrelated args, which can include CDM keys.
    for name, value in EXPECTED.items():
        assignments = re.findall(
            rf"^[ \t]*{name}[ \t]*=[ \t]*([^#\r\n]*)", text, re.MULTILINE
        )
        if [item.strip() for item in assignments] != [value]:
            raise ValueError(f"expected exactly one {name} = {value} in args.gn")


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]).read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        sys.exit(f"::error::{error}")
