#!/bin/bash
# Runs the browser's self-test on Linux as CI does: on a virtual display
# with a window manager (minimizing needs one), in a D-Bus session, and with
# the browser's resolver pointed at a recording DNS server
# (scripts/dns-recorder.py) - inside a mount namespace of the browser's own,
# so nothing changes for the rest of the machine. The self-test reads which
# names were looked up there to tell whether a tab bound to a proxy had any
# looked up on this computer (docs/LINUX.md).
#
#   sudo scripts/linux-selftest.sh BINARY OUT_DIR
#
# Root is needed for the namespace and the DNS port; the browser itself runs
# as the user who called sudo (root if none). Writes OUT_DIR/report.json,
# OUT_DIR/data (the profile, its log in data/logs) and
# OUT_DIR/dns-queries.log, and exits with the self-test's exit code.
set -eu

if [ "$(id -u)" -ne 0 ]; then
  echo "run it with sudo: the namespace and the DNS port need root" >&2
  exit 2
fi
bin=$(realpath "$1")
out=$(realpath -m "$2")
user=${SUDO_USER:-root}
here=$(dirname "$(realpath "$0")")
display=":${VELOCITY_TEST_DISPLAY:-77}"

rm -rf "$out"
mkdir -p "$out/runtime"
chown -R "$user" "$out"
chmod 700 "$out/runtime"

dns_log="$out/dns-queries.log"
: > "$dns_log"
chmod 644 "$dns_log"
python3 "$here/dns-recorder.py" 127.0.0.2 53 "$dns_log" &
recorder=$!
Xvfb "$display" -screen 0 1400x900x24 -nolisten tcp >/dev/null 2>&1 &
xvfb=$!
trap 'kill "$recorder" "$xvfb" 2>/dev/null || true' EXIT
sleep 2

# The resolver of the browser's namespace: the recording server, and plain
# DNS for names (no systemd-resolved, which answers some names itself).
echo "nameserver 127.0.0.2" > "$out/resolv.conf"
sed -E 's/^hosts:.*/hosts: files dns/' /etc/nsswitch.conf > "$out/nsswitch.conf"

set +e
unshare --mount --propagation private -- bash -c '
  mount --bind "$1/resolv.conf" /etc/resolv.conf || exit 90
  mount --bind "$1/nsswitch.conf" /etc/nsswitch.conf || exit 90
  exec setpriv --reuid "$2" --regid "$2" --init-groups --reset-env \
    env DISPLAY="$3" XDG_RUNTIME_DIR="$1/runtime" VELOCITY_SELFTEST_DNS_LOG="$1/dns-queries.log" \
    bash -c "openbox >/dev/null 2>&1 & sleep 1
      exec timeout 400 dbus-run-session -- \"\$0\" --user-data-dir \"\$1/data\" \
        --self-test \"\$1/report.json\" --log-level debug" "$4" "$1"
' namespace "$out" "$user" "$display" "$bin"
code=$?
set -e
echo "===== self-test: exit code $code ====="
exit "$code"
