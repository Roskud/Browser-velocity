"""Exercise an in-place Windows upgrade on a disposable GitHub runner."""
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time
from contextlib import closing, contextmanager, nullcontext


@contextmanager
def watch_profile(root):
    """Arm before launch so fast import commits cannot precede registration."""
    import ctypes
    from ctypes import wintypes as w

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    first = kernel.FindFirstChangeNotificationW
    first.argtypes = [w.LPCWSTR, w.BOOL, w.DWORD]
    first.restype = w.HANDLE
    advance = kernel.FindNextChangeNotification
    close = kernel.FindCloseChangeNotification
    for function in (advance, close):
        function.argtypes = [w.HANDLE]
        function.restype = w.BOOL
    wait = kernel.WaitForMultipleObjects
    wait.argtypes = [w.DWORD, ctypes.POINTER(w.HANDLE), w.BOOL, w.DWORD]
    wait.restype = w.DWORD
    directory = root / "profiles/default"
    directory.mkdir(parents=True, exist_ok=True)
    # FILE_NOTIFY_CHANGE_FILE_NAME | SIZE | LAST_WRITE, excluding CEF subtrees.
    handle = first(str(directory), False, 0x01 | 0x08 | 0x10)
    if handle == w.HANDLE(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())

    def changed(proc, deadline):
        handles = (w.HANDLE * 2)(int(proc._handle), handle)
        remaining = int((deadline - time.monotonic()) * 1000)
        if remaining <= 0:
            raise subprocess.TimeoutExpired(proc.args, 420)
        result = wait(2, handles, False, remaining)
        if result == 0:
            raise RuntimeError(f"previous browser exited before bookmark capture ({proc.wait()})")
        if result == 258:  # WAIT_TIMEOUT
            raise subprocess.TimeoutExpired(proc.args, 420)
        # Rearm before opening the read transaction, including during migrations.
        if result != 1 or not advance(handle):
            raise ctypes.WinError(ctypes.get_last_error())

    try:
        yield changed
    finally:
        close(handle)


def previous_release(releases, version):
    """Choose the closest lower stable version even after a backport."""
    current = tuple(map(int, version.split(".")))
    best = None
    selected = None
    for release in releases:
        tag = release["tag_name"]
        if release["draft"] or release["prerelease"] or not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
            continue
        candidate = tuple(map(int, tag[1:].split(".")))
        if candidate < current and (best is None or candidate > best):
            best, selected = candidate, release
    if selected is None:
        raise RuntimeError("no earlier stable release found")
    return selected


def previous_setup(directory, version):
    pages = json.loads(subprocess.check_output(
        ["gh", "api", "--paginate", "--slurp", "repos/{owner}/{repo}/releases?per_page=100"]))
    release = previous_release((item for page in pages for item in page), version)
    tag = release["tag_name"]
    old = tag[1:]
    name = f"VelocityBrowser-{old}-setup.exe"
    assets = [a for a in release["assets"] if a["name"] == name]
    if len(assets) != 1:
        raise RuntimeError(f"{tag}: expected exactly one {name}")
    subprocess.run(["gh", "release", "download", tag, "-p", name, "-D", directory], check=True)
    setup = directory / name
    with setup.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if assets[0].get("digest") != "sha256:" + digest:
        raise RuntimeError("previous installer SHA-256 mismatch")
    return old, setup


def snapshot(root, destination):
    # The import step removes its fixtures before exiting. Pin the WAL read
    # transaction that sees the bookmark, including its original id and date.
    relative = Path("profiles/default/velocity.db")
    source = root / relative
    if not source.exists():
        return False
    with closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        if not db.execute("SELECT 1 FROM sqlite_master WHERE name='bookmarks'").fetchone():
            return False
        if not db.execute("SELECT 1 FROM bookmarks WHERE title=? AND url=?",
                          ("Imported bar", "https://import-bar.velocity-selftest.invalid/")).fetchone():
            return False
        (destination / relative).parent.mkdir(parents=True)
        with closing(sqlite3.connect(destination / relative)) as target:
            db.backup(target)
        with closing(sqlite3.connect((root / "global.db").as_uri() + "?mode=ro", uri=True)) as registry:
            with closing(sqlite3.connect(destination / "global.db")) as target:
                registry.backup(target)
    return True


def exercise(exe, root, report, version, capture=None):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith("VELOCITY_SELFTEST_") and k != "GH_TOKEN"}
    if capture is None:
        env["VELOCITY_SELFTEST_UPGRADE_PROFILE"] = "default"
    watcher = watch_profile(root) if capture is not None else nullcontext()
    command = [exe, "--user-data-dir", root, "--self-test", report]
    with watcher as changed, subprocess.Popen(command, env=env) as proc:
        try:
            deadline = time.monotonic() + 420
            if changed is not None:
                while True:
                    changed(proc, deadline)
                    if snapshot(root, capture):
                        break
            if proc.wait(timeout=deadline - time.monotonic()) != 0:
                raise RuntimeError(f"{version} self-test failed; see {report}")
        finally:
            if proc.poll() is None:
                proc.kill()
    result = json.loads(report.read_bytes())
    step = "import_from_another_browser" if capture else "upgrade_preserves_bookmark"
    if result["version"] != version or not result["ok"] or not any(
        s["name"] == step and s["status"] == "pass" for s in result["steps"]
    ):
        raise RuntimeError(f"{version} did not confirm {step}")


@contextmanager
def cookie_probe():
    """Only a random, synthetic first-party cookie on a disposable loopback origin."""
    import secrets
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from queue import Queue
    from threading import Thread

    marker = "velocity_upgrade=" + secrets.token_hex(16)
    results = Queue()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            path = self.path
            present = marker in self.headers.get("Cookie", "").split("; ")
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Cache-Control", "no-store")
            if path == "/seed" and self.server.phase == "seed":
                self.send_header("Set-Cookie", marker + "; HttpOnly; SameSite=Lax; Path=/; Max-Age=3600")
            self.end_headers()
            if path == "/" + self.server.phase:
                self.wfile.write(b"<title>Velocity cookie check</title><img src='/confirm" + path.encode() + b"'>")
            elif path == "/confirm/" + self.server.phase:
                results.put((self.server.phase, present))

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.phase = "idle"
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server, results
        finally:
            server.shutdown()
            thread.join()


def end_test_session(proc):
    """Match the CI session-end check. WM_CLOSE may hide Velocity if the tray option is enabled."""
    import ctypes
    from ctypes import wintypes as w

    workers = subprocess.check_output([
        "pwsh", "-NoProfile", "-Command",
        f"""$ErrorActionPreference = 'Stop'
        Get-CimInstance Win32_Process -Filter "ParentProcessId = {proc.pid} AND Name = 'velocity.exe'" |
            Select-Object -ExpandProperty ProcessId"""
    ], text=True, timeout=30)
    owners = {proc.pid, *map(int, workers.split())}
    user = ctypes.WinDLL("user32", use_last_error=True)
    find = user.FindWindowExW
    find.argtypes = [w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR]
    find.restype = w.HWND
    owner = user.GetWindowThreadProcessId
    owner.argtypes = [w.HWND, ctypes.POINTER(w.DWORD)]
    owner.restype = w.DWORD
    send = user.SendMessageTimeoutW
    send.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT, ctypes.POINTER(ctypes.c_size_t)]
    send.restype = ctypes.c_ssize_t
    hwnd = None
    while hwnd := find(None, hwnd, "Tao Thread Event Target", None):
        pid = w.DWORD()
        owner(hwnd, ctypes.byref(pid))
        if pid.value in owners and proc.poll() is None:
            result = ctypes.c_size_t()
            send(hwnd, 0x0011, 0, 0, 2, 10000, ctypes.byref(result))  # WM_QUERYENDSESSION
            send(hwnd, 0x0016, 1, 0, 2, 30000, ctypes.byref(result))  # WM_ENDSESSION
            return
    raise RuntimeError("no event window for the disposable browser")


def check_cookie(exe, directory, probe, phase):
    server, results = probe
    server.phase = phase
    url = f"http://127.0.0.1:{server.server_port}/{phase}"
    with subprocess.Popen([exe, "--user-data-dir", directory, url]) as proc:
        try:
            if results.get(timeout=60) != (phase, True):
                raise RuntimeError(f"first-party cookie missing at {phase}")
            end_test_session(proc)
            if proc.wait(timeout=60) != 0:
                raise RuntimeError(f"browser failed to close at {phase}")
        finally:
            if proc.poll() is None:
                subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"], check=False)
    print(f"Persistent first-party cookie verified at {phase}")


def profile_hashes(root):
    """The installer must leave both databases intact until the first launch."""
    hashes = {}
    for relative in ("global.db", "profiles/default/velocity.db"):
        path = root / relative
        if not path.is_file() or not path.stat().st_size:
            raise RuntimeError(f"missing or empty upgrade database: {relative}")
        with path.open("rb") as stream:
            hashes[relative] = hashlib.file_digest(stream, "sha256").hexdigest()
    return hashes


def install_over_profile(setup, root):
    before = profile_hashes(root)
    subprocess.run([setup, "/S"], check=True, timeout=180)
    after = profile_hashes(root)
    for name, digest in before.items():
        if digest != after[name]:
            raise RuntimeError(f"installer changed the previous profile: {name}")


def verify_runtime(build, installed):
    # Check before launching: an old DLL may still load but fail only when
    # a particular codec, GPU backend or locale is used.
    script = Path(__file__).resolve().parents[1] / "installer/velocity.nsi"
    manifest = script.read_text(encoding="utf-8").split("!macro CefRuntimeFiles action", 1)[1]
    files = set(re.findall(r'!insertmacro \$\{action\} "([^"]+)"', manifest.split("!macroend", 1)[0]))
    if not {"libcef.dll", "chrome_elf.dll"} <= files:
        raise RuntimeError("CEF installer manifest is incomplete")
    files.update(("velocity.exe", "locales/en-US.pak", "locales/ru.pak", "locales/uk.pak"))
    if (build / "locales/en-GB.pak").is_file():
        files.add("locales/en-GB.pak")
    for name in sorted(files):
        with (build / name).open("rb") as source, (installed / name).open("rb") as target:
            if hashlib.file_digest(source, "sha256").digest() != hashlib.file_digest(target, "sha256").digest():
                raise RuntimeError(f"upgrade SHA-256 mismatch: {name}")
    print(f"Upgrade verified {len(files)} browser and runtime files")


def main(version):
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or sys.platform != "win32":
        raise RuntimeError("requires a disposable GitHub-hosted Windows runner")
    work = Path(os.environ["RUNNER_TEMP"]) / "velocity-upgrade"
    work.mkdir()
    exe = Path(os.environ["LOCALAPPDATA"]) / "Programs/Velocity Browser/velocity.exe"
    if exe.exists():
        raise RuntimeError("expected clean machine after uninstall test")
    old, setup = previous_setup(work, version)
    os.environ.pop("GH_TOKEN", None)
    subprocess.run([setup, "/S"], check=True, timeout=180)
    # Use the same path the installer and uninstaller know. Never populate
    # an existing profile, even on a hosted runner.
    profile = Path(os.environ["LOCALAPPDATA"]) / "Velocity Browser"
    profile.mkdir()
    exercise(exe, work / "original", Path("dist/upgrade-before.json").resolve(), old, profile)
    current = Path(f"dist/VelocityBrowser-{version}-setup.exe").resolve()
    cookie_profile = work / "cookie-profile"
    cookie_profile.mkdir()
    with cookie_probe() as probe:
        check_cookie(exe, cookie_profile, probe, "seed")
        install_over_profile(current, profile)
        verify_runtime(Path("target/release"), exe.parent)
        check_cookie(exe, cookie_profile, probe, "upgrade")
        check_cookie(exe, cookie_profile, probe, "restart")
    exercise(exe, profile, Path("dist/upgrade-after.json").resolve(), version)
    print(f"Upgrade {old} -> {version}: bookmark visible in the original profile")


if __name__ == "__main__":
    main(sys.argv[1])
