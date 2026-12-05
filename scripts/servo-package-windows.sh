#!/usr/bin/env bash
# The folder of Velocity on Servo for Windows, as it is shipped: everything
# the program needs, so that it runs where the archive is unpacked with
# nothing else to install (docs/SERVO.md).
#
#   scripts/servo-package-windows.sh <folder>
#
# Puts into <folder>: velocity-servo.exe; ANGLE's libEGL.dll and
# libGLESv2.dll (the `no-wgl` build draws through them); GStreamer's
# libraries and the plugins Servo loads (scripts/gstreamer-windows.sh); the
# Visual C++ runtime the program and GStreamer are built against, app-local
# from Visual Studio's redistributable folder (a clean Windows may not have
# it). Then checks that every library any of them imports is in the folder
# or a part of Windows (scripts/check-bundle.py), and fails otherwise.
# Run from the repository's root after `cargo build --release` in
# engines/velocity-servo.
set -euo pipefail

into="${1:?a folder to put the program in}"
here="$(cd "$(dirname "$0")" && pwd)"
release="$here/../engines/velocity-servo/target/release"
python="$(command -v python3 || command -v python)"

mkdir -p "$into"
cp "$release/velocity-servo.exe" "$into/"
for dll in libEGL.dll libGLESv2.dll; do
    found=$(find "$release/build" -path '*mozangle*/out/*' -name "$dll" | head -n 1)
    test -n "$found" || { echo "::error::$dll was not built"; exit 1; }
    cp "$found" "$into/"
done
"$here/gstreamer-windows.sh" bundle "$into"
# The newest x64 runtime of the Visual Studio on the machine (not the
# "onecore" one, which is for other editions of Windows).
crt=$(ls -d "/c/Program Files/Microsoft Visual Studio/"*/*/VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT 2>/dev/null | sort -V | tail -n 1)
test -n "$crt" || { echo "::error::no Visual C++ redistributable folder"; exit 1; }
cp "$crt"/*.dll "$into/"
echo "Visual C++ runtime from $crt: $(cd "$crt" && ls ./*.dll | tr '\n' ' ')"
"$python" "$here/check-bundle.py" "$into"
