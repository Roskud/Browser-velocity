#!/usr/bin/env bash
# GStreamer for Velocity on Servo, Windows (docs/SERVO-PARITY.md, "Звук и
# видео"). Servo plays video and sound through GStreamer (feature
# `media-gstreamer` of engines/velocity-servo) and, on Windows, loads its
# plugins from the program's own folder.
#
#   scripts/gstreamer-windows.sh install
#       Installs GStreamer's MSVC runtime and development files (CI), checks
#       them against the checksums published beside them, and puts its
#       pkg-config and libraries where the build and the tests find them
#       ($GITHUB_ENV, $GITHUB_PATH).
#   scripts/gstreamer-windows.sh bundle <folder>
#       Copies the plugins Servo loads (the lists in
#       engines/patches/servo/gstreamer_plugin_lists) into <folder>, next to
#       velocity-servo.exe, and the libraries of GStreamer that they and the
#       program need (scripts/dll-closure.py).
#
# GStreamer is LGPL-2.1-or-later; its libraries are shipped unmodified, as
# separate DLLs (THIRD-PARTY-NOTICES).
set -euo pipefail

VERSION="${GSTREAMER_VERSION:-1.26.10}"
BASE="https://gstreamer.freedesktop.org/data/pkg/windows/$VERSION/msvc"
here="$(cd "$(dirname "$0")" && pwd)"
lists="$here/../engines/patches/servo/gstreamer_plugin_lists"

# Where the installer put GStreamer: the folder holding bin/gstreamer-1.0-0.dll.
root() {
    if [ -n "${GSTREAMER_1_0_ROOT_MSVC_X86_64:-}" ] && [ -f "${GSTREAMER_1_0_ROOT_MSVC_X86_64}/bin/gstreamer-1.0-0.dll" ]; then
        echo "${GSTREAMER_1_0_ROOT_MSVC_X86_64%/}"
        return
    fi
    for dir in "/c/Program Files/gstreamer/1.0/msvc_x86_64" "/c/gstreamer/1.0/msvc_x86_64"; do
        if [ -f "$dir/bin/gstreamer-1.0-0.dll" ]; then
            echo "$dir"
            return
        fi
    done
    echo "GStreamer is not installed" >&2
    return 1
}

install() {
    local work
    work="$(mktemp -d)"
    for kind in "" "devel-"; do
        local msi="gstreamer-1.0-${kind}msvc-x86_64-$VERSION.msi"
        curl -fsSL --retry 4 -o "$work/$msi" "$BASE/$msi"
        curl -fsSL --retry 4 -o "$work/$msi.sha256sum" "$BASE/$msi.sha256sum"
        (cd "$work" && sha256sum -c "$msi.sha256sum")
        # Every component: the plugins Servo loads come from several sets.
        MSYS_NO_PATHCONV=1 msiexec /i "$(cygpath -w "$work/$msi")" /qn ADDLOCAL=ALL
    done
    local dir
    dir="$(root)"
    local win
    win="$(cygpath -w "$dir")"
    echo "GStreamer $VERSION in $win"
    {
        echo "GSTREAMER_1_0_ROOT_MSVC_X86_64=$win\\"
        echo "PKG_CONFIG_PATH=$win\\lib\\pkgconfig"
        if [ -f "$dir/bin/pkg-config.exe" ]; then
            echo "PKG_CONFIG=$win\\bin\\pkg-config.exe"
        fi
    } >> "${GITHUB_ENV:-/dev/null}"
    # The tests' programs are linked to GStreamer's DLLs.
    echo "$win\\bin" >> "${GITHUB_PATH:-/dev/null}"
}

# The plugins' names, from Servo's lists (C-style comments and quotes off).
plugins() {
    cat "$lists/common.rs.in" "$lists/windows.rs.in" |
        sed -e 's#//.*##' | tr -d '[]", \r' | grep -v '^$'
}

bundle() {
    local into="$1"
    local dir
    dir="$(root)"
    mkdir -p "$into"
    local missing=0 roots=("$into/velocity-servo.exe")
    while read -r plugin; do
        if [ -f "$dir/lib/gstreamer-1.0/$plugin.dll" ]; then
            cp "$dir/lib/gstreamer-1.0/$plugin.dll" "$into/"
            roots+=("$into/$plugin.dll")
        else
            echo "::error::GStreamer plugin $plugin.dll is missing"
            missing=1
        fi
    done < <(plugins)
    [ "$missing" -eq 0 ]
    # Only the libraries the program and these plugins need: not the rest of
    # the installation (GPL plugins' libraries among it).
    local libraries
    # Python on Windows ends its lines with CR LF: the CR is no part of a name.
    libraries="$("$(command -v python3 || command -v python)" "$here/dll-closure.py" "$dir/bin" "${roots[@]}" | tr -d '\r')"
    for library in $libraries; do
        cp "$dir/bin/$library" "$into/"
    done
    echo "GStreamer: $(echo "$libraries" | wc -w) libraries and ${#roots[@]} plugins and program in $into"
    echo "$libraries"
}

case "${1:-}" in
    install) install ;;
    bundle) bundle "${2:?a folder to copy GStreamer into}" ;;
    plugins) plugins ;;
    *) echo "usage: $0 install | bundle <folder> | plugins" >&2; exit 2 ;;
esac
