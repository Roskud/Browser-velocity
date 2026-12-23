#!/usr/bin/env python3
"""Reproducible performance, tab-scaling, cycle, and soak benchmark runner.

Starts a local HTTP server on 127.0.0.1 with deterministic test pages, drives
Velocity Browser using only its documented CLI flags (`--user-data-dir`,
`--log-level`, `--allow-extensions`, `-- <urls>`), and records process-tree
metrics (Working Set, Private Bytes, CPU ms, process/thread/handle counts)
into a JSON report.

Never trims working sets or kills browser child processes mid-benchmark to
hide leaks. Supports `--dry-run` to validate arguments, the local fixture
server, and the output JSON schema without launching `velocity.exe`.
"""

from __future__ import annotations

import argparse
import http.server
import json
import os
import pathlib
import platform
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any


SCHEMA_VERSION = 1
ALLOWED_TAB_COUNT_MIN = 1
ALLOWED_TAB_COUNT_MAX = 250


def parse_tab_counts(raw: str) -> list[int]:
    counts: list[int] = []
    for part in raw.split(","):
        token = part.strip()
        if not token:
            continue
        value = int(token)
        if value < ALLOWED_TAB_COUNT_MIN or value > ALLOWED_TAB_COUNT_MAX:
            raise ValueError(
                f"tab count {value} outside [{ALLOWED_TAB_COUNT_MIN}, {ALLOWED_TAB_COUNT_MAX}]"
            )
        counts.append(value)
    if not counts:
        raise ValueError("at least one tab count is required")
    return counts


class _QuietHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        page_id = self.path.lstrip("/") or "index"
        body = (
            "<!doctype html><html><head><meta charset='utf-8'>"
            f"<title>Velocity Bench {page_id}</title>"
            "<style>body{font-family:sans-serif;padding:24px}</style></head>"
            f"<body><h1>Page {page_id}</h1>"
            "<p>Deterministic local benchmark document.</p>"
            "<ul>"
            + "".join(f"<li>Row {i} for {page_id}</li>" for i in range(40))
            + "</ul></body></html>"
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return


class _LocalBenchServer:
    def __init__(self) -> None:
        self._server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), _QuietHandler)
        self._server.daemon_threads = True
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> "_LocalBenchServer":
        self._thread.start()
        return self

    def __exit__(self, *_: Any) -> None:
        self._server.shutdown()
        self._server.server_close()

    def url(self, name: str) -> str:
        return f"http://127.0.0.1:{self.port}/{name}"


def sample_process_tree(root_pid: int) -> dict[str, Any]:
    """Collect aggregate metrics for `root_pid` and all descendant processes."""
    if sys.platform == "win32":
        return _sample_windows_tree(root_pid)
    return _sample_posix_self(root_pid)


def _sample_windows_tree(root_pid: int) -> dict[str, Any]:
    script = f"""
$root = {root_pid}
$all = @(Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name)
$byParent = @{{}}
foreach ($p in $all) {{
  $pp = [int]$p.ParentProcessId
  if (-not $byParent.ContainsKey($pp)) {{ $byParent[$pp] = New-Object System.Collections.Generic.List[int] }}
  $byParent[$pp].Add([int]$p.ProcessId)
}}
$seen = New-Object 'System.Collections.Generic.HashSet[int]'
$queue = New-Object 'System.Collections.Generic.Queue[int]'
[void]$seen.Add($root)
$queue.Enqueue($root)
while ($queue.Count -gt 0) {{
  $cur = $queue.Dequeue()
  if ($byParent.ContainsKey($cur)) {{
    foreach ($child in $byParent[$cur]) {{
      if ($seen.Add($child)) {{ $queue.Enqueue($child) }}
    }}
  }}
}}
$ws = [int64]0; $priv = [int64]0; $cpu = [double]0; $threads = 0; $handles = 0; $count = 0
foreach ($id in $seen) {{
  $proc = Get-Process -Id $id -ErrorAction SilentlyContinue
  if ($proc) {{
    $count++
    $ws += [int64]$proc.WorkingSet64
    $priv += [int64]$proc.PrivateMemorySize64
    $cpu += [double]$proc.TotalProcessorTime.TotalMilliseconds
    $threads += [int]$proc.Threads.Count
    $handles += [int]$proc.HandleCount
  }}
}}
@{{
  process_count = $count
  working_set_bytes = $ws
  private_bytes = $priv
  cpu_ms = [math]::Round($cpu, 1)
  thread_count = $threads
  handle_count = $handles
}} | ConvertTo-Json -Compress
"""
    completed = subprocess.run(
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    if completed.returncode != 0 or not completed.stdout.strip():
        return {
            "ts": time.time(),
            "process_count": 0,
            "working_set_bytes": 0,
            "private_bytes": 0,
            "cpu_ms": 0.0,
            "thread_count": 0,
            "handle_count": 0,
            "error": completed.stderr.strip()[:200],
        }
    data = json.loads(completed.stdout.strip())
    data["ts"] = time.time()
    return data


def _sample_posix_self(root_pid: int) -> dict[str, Any]:
    # Lightweight non-Windows fallback (used primarily for local dry-run tests).
    status_path = pathlib.Path(f"/proc/{root_pid}/status")
    rss_bytes = 0
    threads = 0
    if status_path.is_file():
        for line in status_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.startswith("VmRSS:"):
                rss_bytes = int(line.split()[1]) * 1024
            elif line.startswith("Threads:"):
                threads = int(line.split()[1])
    fd_dir = pathlib.Path(f"/proc/{root_pid}/fd")
    handles = len(list(fd_dir.iterdir())) if fd_dir.is_dir() else 0
    return {
        "ts": time.time(),
        "process_count": 1 if status_path.is_file() else 0,
        "working_set_bytes": rss_bytes,
        "private_bytes": rss_bytes,
        "cpu_ms": 0.0,
        "thread_count": threads,
        "handle_count": handles,
    }


def _browser_cmd(
    binary: pathlib.Path,
    data_dir: pathlib.Path,
    urls: list[str],
    allow_extensions: bool,
) -> list[str]:
    cmd = [
        str(binary),
        "--user-data-dir",
        str(data_dir),
        "--log-level",
        "info",
    ]
    if allow_extensions:
        cmd.append("--allow-extensions")
    if urls:
        cmd.append("--")
        cmd.extend(urls)
    return cmd


def _stop_tree(proc: subprocess.Popen[Any]) -> None:
    if proc.poll() is not None:
        return
    if sys.platform == "win32":
        subprocess.run(
            ["powershell", "-NoProfile", "-Command", f"Stop-Process -Id {proc.pid} -Force -ErrorAction SilentlyContinue"],
            capture_output=True,
            timeout=15,
            check=False,
        )
        # Clean up any direct children that survived the root process.
        subprocess.run(
            [
                "powershell",
                "-NoProfile",
                "-Command",
                (
                    f"Get-CimInstance Win32_Process -Filter 'ParentProcessId = {proc.pid}' "
                    "| ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }"
                ),
            ],
            capture_output=True,
            timeout=15,
            check=False,
        )
    else:
        proc.terminate()
    try:
        proc.wait(timeout=15)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=10)


def _run_tab_scaling(
    binary: pathlib.Path,
    server: _LocalBenchServer,
    tab_counts: list[int],
    allow_extensions: bool,
    settle_seconds: float,
    dry_run: bool,
) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    for count in tab_counts:
        urls = [server.url(f"scale-{count}-tab-{i}") for i in range(count)]
        if dry_run:
            results.append(
                {
                    "tabs": count,
                    "dry_run": True,
                    "command_preview": _browser_cmd(binary, pathlib.Path("<temp>"), urls[:3], allow_extensions),
                    "sample": {
                        "ts": time.time(),
                        "process_count": 0,
                        "working_set_bytes": 0,
                        "private_bytes": 0,
                        "cpu_ms": 0.0,
                        "thread_count": 0,
                        "handle_count": 0,
                    },
                }
            )
            continue
        temp_dir = pathlib.Path(tempfile.mkdtemp(prefix=f"velocity-perf-scale-{count}-"))
        proc = subprocess.Popen(_browser_cmd(binary, temp_dir, urls, allow_extensions))
        try:
            time.sleep(max(settle_seconds, min(60.0, 4.0 + count * 0.25)))
            sample = sample_process_tree(proc.pid)
            results.append({"tabs": count, "sample": sample})
        finally:
            _stop_tree(proc)
            shutil.rmtree(temp_dir, ignore_errors=True)
    return results


def _run_cycles_and_soak(
    binary: pathlib.Path,
    server: _LocalBenchServer,
    cycles: int,
    cycle_tabs: int,
    soak_minutes: int,
    sample_interval: float,
    allow_extensions: bool,
    log_copy: pathlib.Path | None,
    dry_run: bool,
) -> dict[str, Any]:
    if cycles <= 0 and soak_minutes <= 0:
        return {"skipped": True, "samples": [], "retention": {}}
    if dry_run:
        return {
            "skipped": False,
            "dry_run": True,
            "cycles": cycles,
            "cycle_tabs": cycle_tabs,
            "soak_minutes": soak_minutes,
            "samples": [],
            "retention": {
                "private_bytes_delta": 0,
                "working_set_bytes_delta": 0,
                "handle_count_delta": 0,
                "thread_count_delta": 0,
                "process_count_delta": 0,
            },
        }
    temp_dir = pathlib.Path(tempfile.mkdtemp(prefix="velocity-perf-soak-"))
    proc = subprocess.Popen(
        _browser_cmd(binary, temp_dir, [server.url("baseline")], allow_extensions)
    )
    samples: list[dict[str, Any]] = []
    try:
        time.sleep(8.0)
        baseline = sample_process_tree(proc.pid)
        baseline["phase"] = "baseline"
        samples.append(baseline)

        for cycle in range(1, cycles + 1):
            urls = [server.url(f"cycle-{cycle}-tab-{i}") for i in range(cycle_tabs)]
            # Hand URLs to the already-running instance via single-instance IPC.
            for url in urls:
                subprocess.run(
                    _browser_cmd(binary, temp_dir, [url], allow_extensions),
                    capture_output=True,
                    timeout=30,
                    check=False,
                )
            time.sleep(4.0)
            loaded = sample_process_tree(proc.pid)
            loaded["phase"] = f"cycle_{cycle}_loaded"
            samples.append(loaded)
            # Settle period without trimming working set or killing processes.
            time.sleep(max(sample_interval, 5.0))
            settled = sample_process_tree(proc.pid)
            settled["phase"] = f"cycle_{cycle}_settled"
            samples.append(settled)

        soak_end = time.monotonic() + soak_minutes * 60.0
        while time.monotonic() < soak_end:
            time.sleep(sample_interval)
            point = sample_process_tree(proc.pid)
            point["phase"] = "soak"
            samples.append(point)

        final = sample_process_tree(proc.pid)
        final["phase"] = "final"
        samples.append(final)

        if log_copy is not None:
            src_log = temp_dir / "logs" / "velocity.log"
            if src_log.is_file():
                log_copy.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(src_log, log_copy)

        return {
            "skipped": False,
            "cycles": cycles,
            "cycle_tabs": cycle_tabs,
            "soak_minutes": soak_minutes,
            "note": "opens tabs via single-instance IPC and settles; closing 19 tabs programmatically requires a future automation hook",
            "samples": samples,
            "retention": {
                "private_bytes_delta": final["private_bytes"] - baseline["private_bytes"],
                "working_set_bytes_delta": final["working_set_bytes"] - baseline["working_set_bytes"],
                "handle_count_delta": final["handle_count"] - baseline["handle_count"],
                "thread_count_delta": final["thread_count"] - baseline["thread_count"],
                "process_count_delta": final["process_count"] - baseline["process_count"],
            },
        }
    finally:
        _stop_tree(proc)
        shutil.rmtree(temp_dir, ignore_errors=True)


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=pathlib.Path, help="Path to velocity.exe")
    parser.add_argument("--output", required=True, type=pathlib.Path, help="Output JSON report path")
    parser.add_argument(
        "--tab-counts",
        default="1,3,5,10,20,50,100",
        help="Comma-separated tab counts (default: 1,3,5,10,20,50,100)",
    )
    parser.add_argument("--cycles", type=int, default=10, help="Number of open-20/settle cycles")
    parser.add_argument("--cycle-tabs", type=int, default=20, help="Tabs opened per cycle")
    parser.add_argument("--soak-minutes", type=int, default=0, help="Soak duration in minutes")
    parser.add_argument("--sample-interval", type=float, default=5.0, help="Sampling interval (s)")
    parser.add_argument("--settle-seconds", type=float, default=6.0, help="Base settle wait (s)")
    parser.add_argument("--allow-extensions", action="store_true", help="Pass --allow-extensions")
    parser.add_argument("--log-file", type=pathlib.Path, default=None, help="Copy browser log here")
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate arguments, fixture server, and report schema without starting the browser",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    try:
        tab_counts = parse_tab_counts(args.tab_counts)
    except ValueError as err:
        parser.error(str(err))
    if args.cycles < 0 or args.cycle_tabs < 1 or args.soak_minutes < 0 or args.sample_interval <= 0:
        parser.error("cycles/soak-minutes must be >= 0; cycle-tabs >= 1; sample-interval > 0")
    if not args.dry_run and not args.binary.is_file():
        print(f"error: binary not found: {args.binary}", file=sys.stderr)
        return 2

    started = time.time()
    with _LocalBenchServer() as server:
        scaling = _run_tab_scaling(
            args.binary,
            server,
            tab_counts,
            args.allow_extensions,
            args.settle_seconds,
            args.dry_run,
        )
        soak = _run_cycles_and_soak(
            args.binary,
            server,
            args.cycles,
            args.cycle_tabs,
            args.soak_minutes,
            args.sample_interval,
            args.allow_extensions,
            args.log_file,
            args.dry_run,
        )

    report = {
        "schema_version": SCHEMA_VERSION,
        "dry_run": args.dry_run,
        "started_at": started,
        "finished_at": time.time(),
        "environment": {
            "platform": platform.platform(),
            "python": platform.python_version(),
            "binary": str(args.binary),
            "allow_extensions": args.allow_extensions,
        },
        "config": {
            "tab_counts": tab_counts,
            "cycles": args.cycles,
            "cycle_tabs": args.cycle_tabs,
            "soak_minutes": args.soak_minutes,
            "sample_interval": args.sample_interval,
        },
        "tab_scaling": scaling,
        "cycles_and_soak": soak,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"wrote perf report to {args.output} (dry_run={args.dry_run}, tab_counts={tab_counts})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
