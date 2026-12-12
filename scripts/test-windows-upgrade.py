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
from contextlib import closing


def previous_setup(directory, version):
    releases = json.loads(subprocess.check_output(
        ["gh", "api", "repos/{owner}/{repo}/releases?per_page=100"]))
    for release in releases:
        tag = release["tag_name"]
        if release["draft"] or release["prerelease"] or not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
            continue
        old = tag[1:]
        if tuple(map(int, old.split("."))) >= tuple(map(int, version.split("."))):
            continue
        name = f"VelocityBrowser-{old}-setup.exe"
        asset = next(a for a in release["assets"] if a["name"] == name)
        subprocess.run(["gh", "release", "download", tag, "-p", name, "-D", directory], check=True)
        setup = directory / name
        with setup.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        if asset["digest"] != "sha256:" + digest:
            raise RuntimeError("previous installer SHA-256 mismatch")
        return old, setup
    raise RuntimeError("no earlier stable release found")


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
    with subprocess.Popen([exe, "--user-data-dir", root, "--self-test", report], env=env) as proc:
        try:
            deadline = time.monotonic() + 420
            if capture is not None:
                while not snapshot(root, capture):
                    try:
                        proc.wait(timeout=min(0.05, max(0, deadline - time.monotonic())))
                    except subprocess.TimeoutExpired:
                        if time.monotonic() >= deadline:
                            raise
                        continue
                    raise RuntimeError("previous browser exited before bookmark capture")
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
    profile = work / "preserved"
    exercise(exe, work / "original", Path("dist/upgrade-before.json").resolve(), old, profile)
    current = Path(f"dist/VelocityBrowser-{version}-setup.exe").resolve()
    subprocess.run([current, "/S"], check=True, timeout=180)
    exercise(exe, profile, Path("dist/upgrade-after.json").resolve(), version)
    print(f"Upgrade {old} -> {version}: bookmark visible in the original profile")


if __name__ == "__main__":
    main(sys.argv[1])
