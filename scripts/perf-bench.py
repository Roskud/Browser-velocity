#!/usr/bin/env python3
"""Reproducible performance, tab-scaling, cycle, and soak benchmark runner.

Starts a local HTTP server on 127.0.0.1 with deterministic test pages, drives
Velocity Browser using guarded Windows shortcuts and its documented CLI flags (`--user-data-dir`,
`--log-level`, `--allow-extensions`, `-- <urls>`), and records process-tree
metrics (Working Set, Private Bytes, CPU ms, process/thread/handle counts)
into a JSON report.

Never trims working sets or kills browser child processes mid-benchmark to
hide leaks. Supports `--dry-run` to validate arguments, the local fixture
server, and the output JSON schema without launching `velocity.exe`.
"""

from __future__ import annotations

import argparse
import datetime
import html
import http.server
import json
import math
import os
import pathlib
import platform
import re
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any


SCHEMA_VERSION = 2
ALLOWED_TAB_COUNT_MIN = 1
ALLOWED_TAB_COUNT_MAX = 250
DEFAULT_LEAK_SLOPE_MB_PER_MIN = 1.0
TRACKED_METRICS = (
    "private_bytes",
    "working_set_bytes",
    "cpu_ms",
    "thread_count",
    "handle_count",
    "process_count",
)
LEAK_METRICS = (
    "private_bytes",
    "working_set_bytes",
    "handle_count",
    "thread_count",
    "process_count",
)


def _is_finite_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def compute_percentiles(values: list[float | int]) -> dict[str, Any]:
    """Compute min/max/mean/p50/p95/p99 using linear interpolation (pure stdlib)."""
    cleaned = sorted(float(v) for v in values if _is_finite_number(v))
    count = len(cleaned)
    if count == 0:
        return {
            "count": 0,
            "min": None,
            "max": None,
            "mean": None,
            "p50": None,
            "p95": None,
            "p99": None,
        }

    def _pct(p: float) -> float:
        if count == 1:
            return cleaned[0]
        rank = (p / 100.0) * (count - 1)
        lo = int(math.floor(rank))
        hi = int(math.ceil(rank))
        if lo == hi:
            return cleaned[lo]
        frac = rank - lo
        return cleaned[lo] + (cleaned[hi] - cleaned[lo]) * frac

    return {
        "count": count,
        "min": round(cleaned[0], 3),
        "max": round(cleaned[-1], 3),
        "mean": round(sum(cleaned) / count, 3),
        "p50": round(_pct(50.0), 3),
        "p95": round(_pct(95.0), 3),
        "p99": round(_pct(99.0), 3),
    }


def summarize_metric_series(samples: list[dict[str, Any]], field: str) -> dict[str, Any]:
    """Return percentile stats for a single numeric metric field across samples."""
    values = [s[field] for s in samples if isinstance(s, dict) and field in s and _is_finite_number(s[field])]
    return compute_percentiles(values)


def summarize_metrics(samples: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Summarize all tracked metrics across a sample series."""
    return {field: summarize_metric_series(samples, field) for field in TRACKED_METRICS}


def detect_leak_slope(
    samples: list[dict[str, Any]],
    field: str = "private_bytes",
    threshold_per_minute: float = 0.0,
) -> dict[str, Any]:
    """Fit an OLS linear slope for `field` over elapsed seconds in `samples`.

    Uses sample `ts` timestamps when they span a positive interval; falls back
    to uniform sample indices (1 s apart) only when timestamps are missing or
    all identical. Never hides negative or flat trends.
    """
    valid: list[tuple[float | None, float]] = []
    for sample in samples:
        if not isinstance(sample, dict) or field not in sample:
            continue
        raw_val = sample[field]
        if not _is_finite_number(raw_val):
            continue
        raw_ts = sample.get("ts")
        ts = float(raw_ts) if _is_finite_number(raw_ts) else None
        valid.append((ts, float(raw_val)))

    n = len(valid)
    if n < 2:
        return {
            "field": field,
            "sample_count": n,
            "duration_s": 0.0,
            "slope_per_second": 0.0,
            "slope_per_minute": 0.0,
            "r_squared": 0.0,
            "intercept": round(valid[0][1], 3) if n == 1 else None,
            "delta": 0.0,
            "threshold_per_minute": threshold_per_minute,
            "regressed": False,
        }

    all_ts = [t for t, _ in valid]
    if all(t is not None for t in all_ts):
        t0 = all_ts[0]
        assert t0 is not None
        xs = [t - t0 for t in all_ts if t is not None]
        # Degenerate timestamps -> fall back to sample indices.
        if max(xs) - min(xs) <= 0.0:
            xs = [float(i) for i in range(n)]
    else:
        xs = [float(i) for i in range(n)]
    ys = [y for _, y in valid]

    duration = max(xs) - min(xs)
    mean_x = sum(xs) / n
    mean_y = sum(ys) / n
    ss_xx = sum((x - mean_x) ** 2 for x in xs)
    ss_xy = sum((x - mean_x) * (y - mean_y) for x, y in zip(xs, ys))
    ss_yy = sum((y - mean_y) ** 2 for y in ys)

    slope_s = (ss_xy / ss_xx) if ss_xx > 0.0 else 0.0
    intercept = mean_y - slope_s * mean_x
    if ss_yy > 0.0:
        r_sq = ((ss_xy ** 2) / (ss_xx * ss_yy)) if ss_xx > 0.0 else 0.0
    else:
        r_sq = 1.0 if abs(slope_s) == 0.0 else 0.0
    slope_min = slope_s * 60.0
    delta = ys[-1] - ys[0]
    regressed = bool(threshold_per_minute > 0.0 and slope_min > threshold_per_minute)
    return {
        "field": field,
        "sample_count": n,
        "duration_s": round(duration, 3),
        "slope_per_second": round(slope_s, 6),
        "slope_per_minute": round(slope_min, 3),
        "r_squared": round(max(0.0, min(1.0, r_sq)), 4),
        "intercept": round(intercept, 3),
        "delta": round(delta, 3),
        "threshold_per_minute": threshold_per_minute,
        "regressed": regressed,
    }


def analyze_leaks(
    samples: list[dict[str, Any]],
    private_mb_per_min: float = DEFAULT_LEAK_SLOPE_MB_PER_MIN,
) -> dict[str, dict[str, Any]]:
    """Compute leak-slope diagnostics across memory, handle, thread, and process counts."""
    bytes_threshold = max(0.0, private_mb_per_min) * 1024.0 * 1024.0
    thresholds = {
        "private_bytes": bytes_threshold,
        "working_set_bytes": bytes_threshold * 2.0,
        "handle_count": 5.0,
        "thread_count": 1.0,
        "process_count": 0.25,
    }
    return {
        field: detect_leak_slope(samples, field=field, threshold_per_minute=thresholds[field])
        for field in LEAK_METRICS
    }


def summarize_startup_timings(selftest_report: dict[str, Any]) -> dict[str, Any]:
    """Summarize startup milestones from a Velocity `--self-test` JSON report.

    Supports both flat `{milestone: ms}` dicts and `{"milestones": [{"name": ..., "ms": ...}]}`
    shapes, plus derives `cef_init_ms` when both `cef_runtime_start` and
    `cef_runtime_ready` are present.
    """
    startup = selftest_report.get("startup") if isinstance(selftest_report, dict) else None
    milestones: dict[str, float] = {}
    if isinstance(startup, dict):
        nested = startup.get("milestones") or startup.get("marks")
        if isinstance(nested, list):
            for item in nested:
                if not isinstance(item, dict):
                    continue
                name = item.get("name") or item.get("mark")
                val = item.get("ms") if "ms" in item else item.get("elapsed_ms")
                if isinstance(name, str) and _is_finite_number(val) and float(val) >= 0.0:
                    milestones[name] = round(float(val), 3)
        else:
            for key, val in startup.items():
                if isinstance(key, str) and _is_finite_number(val) and float(val) >= 0.0:
                    milestones[key] = round(float(val), 3)

    ordered = sorted(milestones.items(), key=lambda kv: (kv[1], kv[0]))
    cef_init_ms: float | None = None
    if "cef_runtime_start" in milestones and "cef_runtime_ready" in milestones:
        diff = milestones["cef_runtime_ready"] - milestones["cef_runtime_start"]
        if diff >= 0.0:
            cef_init_ms = round(diff, 3)

    return {
        "count": len(ordered),
        "milestones": [{"name": name, "ms": ms} for name, ms in ordered],
        "cef_init_ms": cef_init_ms,
        "total_startup_ms": ordered[-1][1] if ordered else None,
    }


def compare_against_baseline(
    current: dict[str, Any],
    baseline: dict[str, Any],
    max_growth_pct: float = 15.0,
) -> dict[str, Any]:
    """Compare numeric metric maps against a baseline report, flagging growth above budget."""
    regressions: list[dict[str, Any]] = []
    comparisons: dict[str, dict[str, Any]] = {}
    for key, cur_val in current.items():
        base_val = baseline.get(key)
        if not (_is_finite_number(cur_val) and _is_finite_number(base_val)):
            continue
        cur_f = float(cur_val)
        base_f = float(base_val)
        delta = cur_f - base_f
        pct = (delta / base_f * 100.0) if base_f > 0.0 else None
        regressed = bool(pct is not None and pct > max_growth_pct)
        entry = {
            "baseline": round(base_f, 3),
            "current": round(cur_f, 3),
            "delta": round(delta, 3),
            "delta_pct": round(pct, 2) if pct is not None else None,
            "regressed": regressed,
        }
        comparisons[key] = entry
        if regressed:
            regressions.append({"metric": key, **entry})
    return {
        "max_growth_pct": max_growth_pct,
        "comparisons": comparisons,
        "regressions": regressions,
        "ok": len(regressions) == 0,
    }


_LOG_LINE_RE = re.compile(
    r"^(?P<ts>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)\s+(?P<rest>.*)$"
)
_STAGE_RE = re.compile(r'stage="([^"]+)"')


def parse_startup_phases_from_log(log_text: str) -> dict[str, Any]:
    """Extract startup `stage="..."` offsets (ms from first timestamped line) from velocity.log."""
    first_ts: datetime.datetime | None = None
    phases: list[dict[str, Any]] = []
    seen: set[str] = set()
    for line in log_text.splitlines():
        m = _LOG_LINE_RE.match(line.strip())
        if not m:
            continue
        raw_ts = m.group("ts").replace("Z", "+00:00")
        try:
            dt = datetime.datetime.fromisoformat(raw_ts)
        except ValueError:
            continue
        if first_ts is None:
            first_ts = dt
        sm = _STAGE_RE.search(m.group("rest"))
        if not sm:
            continue
        name = sm.group(1)
        if name in seen:
            continue
        seen.add(name)
        elapsed_ms = round(max(0.0, (dt - first_ts).total_seconds() * 1000.0), 1)
        phases.append({"name": name, "ms": elapsed_ms})
    return {
        "count": len(phases),
        "phases": phases,
        "last_stage_ms": phases[-1]["ms"] if phases else None,
    }


def format_summary_table(report: dict[str, Any]) -> str:
    """Format a compact Markdown/text summary table for CLI output."""
    lines: list[str] = [
        f"Velocity Perf Report (schema v{report.get('schema_version')}, dry_run={report.get('dry_run')})"
    ]
    scaling = report.get("tab_scaling") or []
    if scaling:
        lines.append("")
        lines.append("Tab Scaling:")
        lines.append("  Tabs | Procs | Private MB |   WS MB | Handles | Threads")
        lines.append("  ----:| -----:| ----------:| -------:| -------:| -------:")
        for row in scaling:
            s = row.get("sample") or {}
            priv_mb = float(s.get("private_bytes") or 0) / (1024 * 1024)
            ws_mb = float(s.get("working_set_bytes") or 0) / (1024 * 1024)
            lines.append(
                f"  {row.get('tabs', 0):4d} | {int(s.get('process_count') or 0):5d} | "
                f"{priv_mb:10.1f} | {ws_mb:7.1f} | {int(s.get('handle_count') or 0):7d} | "
                f"{int(s.get('thread_count') or 0):7d}"
            )
    soak = report.get("cycles_and_soak") or {}
    leaks = soak.get("leak_analysis") or {}
    metrics = soak.get("metrics_summary") or {}
    if leaks:
        lines.append("")
        lines.append("Cycles/Soak Metrics & Leak Slopes:")
        lines.append("  Metric            |      p50 |      p95 |      p99 | Slope/min | Status")
        lines.append("  ----------------- | --------:| --------:| --------:| ---------:| ------")
        for field in LEAK_METRICS:
            m = metrics.get(field) or {}
            l = leaks.get(field) or {}
            p50 = f"{m['p50']:.1f}" if m.get("p50") is not None else "-"
            p95 = f"{m['p95']:.1f}" if m.get("p95") is not None else "-"
            p99 = f"{m['p99']:.1f}" if m.get("p99") is not None else "-"
            slope = float(l.get("slope_per_minute") or 0.0)
            status = "REGRESSED" if l.get("regressed") else "OK"
            lines.append(f"  {field:17s} | {p50:>8s} | {p95:>8s} | {p99:>8s} | {slope:9.2f} | {status}")
    startup = report.get("startup_summary") or {}
    if startup and startup.get("milestones"):
        lines.append("")
        lines.append(
            f"Startup Milestones (cef_init_ms={startup.get('cef_init_ms')}, "
            f"total_ms={startup.get('total_startup_ms')}):"
        )
        for ms in startup["milestones"]:
            lines.append(f"  - {ms['name']}: {ms['ms']} ms")
    log_phases = report.get("log_startup_phases") or {}
    if log_phases and log_phases.get("phases"):
        lines.append("")
        lines.append(
            f"Log Startup Stages ({log_phases['count']} stages, last={log_phases.get('last_stage_ms')} ms):"
        )
        for p in log_phases["phases"][:15]:
            lines.append(f"  - {p['name']}: {p['ms']} ms")
    return "\n".join(lines)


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
        raw_page_id = self.path.lstrip("/") or "index"
        page_id = html.escape(raw_page_id, quote=True)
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
    """Close the measured window normally, after its final sample."""
    if proc.poll() is not None:
        raise BenchError("Browser exited before teardown")
    # Velocity may run the UI in the supervisor's immediate child.
    script = f"""
    $ids = @({proc.pid}) + @(Get-CimInstance Win32_Process -Filter 'ParentProcessId = {proc.pid}' |
        ForEach-Object {{ $_.ProcessId }})
    foreach ($id in $ids) {{
        $p = Get-Process -Id $id -ErrorAction SilentlyContinue
        if ($p -and $p.MainWindowHandle -ne 0) {{ [void]$p.CloseMainWindow() }}
    }}
    """
    subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
                   capture_output=True, timeout=20, check=True)
    if proc.wait(timeout=30) != 0:
        raise BenchError("Unclean exit")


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


class BenchError(RuntimeError):
    """Fixed diagnostic strings only: never copy logs or command lines into Markdown."""


def fault(err):
    return str(err) if isinstance(err, BenchError) else type(err).__name__


class _CycleWindow:
    """Interactive Windows runner only. Refuse input outside our fixture window."""
    def __init__(self, pid, prefix):
        import ctypes
        from ctypes import wintypes
        self.api = ctypes.windll.user32
        self.api.GetForegroundWindow.restype = wintypes.HWND
        self.api.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        self.hwnd = self.api.GetForegroundWindow()
        self.prefix = "Velocity Bench " + prefix
        self.title = ctypes.create_unicode_buffer(512)
        owner = wintypes.DWORD()
        self.api.GetWindowThreadProcessId(wintypes.HWND(self.hwnd), ctypes.byref(owner))
        # The launcher may be the supervisor, whose direct child owns the UI.
        if owner.value != pid:
            parent = subprocess.check_output([
                "powershell", "-NoProfile", "-Command",
                f"(Get-CimInstance Win32_Process -Filter 'ProcessId = {owner.value}').ParentProcessId"
            ], timeout=15, text=True)
            if parent.strip() != str(pid):
                raise BenchError("Unexpected foreground owner")
        self.last_key = "startup"
        self.wait({"baseline"})

    def active(self):
        if not self.hwnd or self.api.GetForegroundWindow() != self.hwnd:
            raise BenchError("Lost foreground window")
        self.api.GetWindowTextW(self.hwnd, self.title, len(self.title))
        return self.title.value.removeprefix(self.prefix).split(" - ", 1)[0] if self.title.value.startswith(self.prefix) else ""

    def wait(self, expected):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            name = self.active()
            if name in expected:
                return name
            time.sleep(0.01)
        # Do not log arbitrary window titles or profile data.
        raise BenchError(f"Tab transition not confirmed after {self.last_key} ({len(expected)} eligible tabs)")

    def ctrl(self, key, expected):
        if not expected or self.active() != expected or self.api.GetForegroundWindow() != self.hwnd:
            raise BenchError("Unexpected active tab")
        import ctypes
        from ctypes import wintypes

        # Send a complete chord in a single Windows input batch, so that
        # key-up cannot interleave with another shortcut or focus change.
        class Keyboard(ctypes.Structure):
            _fields_ = [("vk", wintypes.WORD), ("scan", wintypes.WORD),
                        ("flags", wintypes.DWORD), ("time", wintypes.DWORD),
                        ("extra", ctypes.c_size_t)]

        class Payload(ctypes.Union):
            # INPUT also carries MOUSEINPUT (32 bytes on Windows x64).
            _fields_ = [("keyboard", Keyboard), ("padding", ctypes.c_byte * 32)]

        class Input(ctypes.Structure):
            _fields_ = [("kind", wintypes.DWORD), ("payload", Payload)]

        events = (Input * 4)()
        for event, (vk, flag) in zip(events, [(17, 0), (ord(key), 0), (ord(key), 2), (17, 2)]):
            event.kind = 1
            event.payload.keyboard = Keyboard(vk, 0, flag, 0, 0)
        self.last_key = "Ctrl+" + key
        if self.api.GetForegroundWindow() != self.hwnd or self.api.SendInput(4, events, ctypes.sizeof(Input)) != 4:
            raise BenchError("Could not send shortcut to the fixture window")


def close_cycle(window, names, times=None):
    if times is None:
        times = []
    remaining = set(names)
    current = window.wait({names[-1]})
    window.ctrl("1", current)
    current = window.wait({"baseline"})
    for name in reversed(names):
        if current != name:
            time.sleep(0.1)
            window.ctrl("9", current)
            window.wait({name})
        remaining.remove(name)
        # Window titles precede deferred CEF focus and covered-view hiding
        # (4 ms and 60 ms). Pace input outside the measured response time.
        time.sleep(0.1)
        start = time.perf_counter()
        window.ctrl("W", name)
        current = window.wait(remaining | {"baseline"})
        times.append((time.perf_counter() - start) * 1000)
    return times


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
    leak_slope_mb_per_min: float = DEFAULT_LEAK_SLOPE_MB_PER_MIN,
) -> dict[str, Any]:
    if cycles <= 0 and soak_minutes <= 0:
        return {"skipped": True, "samples": [], "retention": {}, "metrics_summary": {}, "leak_analysis": {}}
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
            "metrics_summary": summarize_metrics([]),
            "leak_analysis": analyze_leaks([], private_mb_per_min=leak_slope_mb_per_min),
        }
    temp_dir = pathlib.Path(tempfile.mkdtemp(prefix="velocity-perf-soak-"))
    prefix = os.urandom(8).hex() + "-"
    proc = subprocess.Popen(
        _browser_cmd(binary, temp_dir, [server.url(prefix + "baseline")], allow_extensions)
    )
    samples: list[dict[str, Any]] = []
    close_ms = []
    partial: dict[str, Any] | None = None
    try:
        time.sleep(8.0)
        if cycles:
            window = _CycleWindow(proc.pid, prefix)
        baseline = sample_process_tree(proc.pid)
        baseline["phase"] = "baseline"
        samples.append(baseline)

        for cycle in range(1, cycles + 1):
            # Keep the original baseline alive: N-1 new tabs give N in total.
            names = [f"cycle-{cycle}-tab-{i}" for i in range(1, cycle_tabs)]
            urls = [server.url(prefix + name) for name in names]
            subprocess.run(_browser_cmd(binary, temp_dir, urls, allow_extensions),
                           capture_output=True, timeout=30, check=True)
            window.wait({names[-1]})
            time.sleep(4.0)
            loaded = sample_process_tree(proc.pid)
            loaded["phase"] = f"cycle_{cycle}_loaded"
            samples.append(loaded)
            close_cycle(window, names, close_ms)
            # Settle period without trimming working set or killing processes.
            time.sleep(max(sample_interval, 5.0))
            window.wait({"baseline"})
            settled = sample_process_tree(proc.pid)
            settled["phase"] = f"cycle_{cycle}_settled"
            samples.append(settled)

        soak_end = time.monotonic() + soak_minutes * 60.0
        while time.monotonic() < soak_end:
            time.sleep(max(0, min(sample_interval, soak_end - time.monotonic())))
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
            "close_ms": close_ms,
            "close_stats": compute_percentiles(close_ms),
            "samples": samples,
            "retention": {
                "private_bytes_delta": final["private_bytes"] - baseline["private_bytes"],
                "working_set_bytes_delta": final["working_set_bytes"] - baseline["working_set_bytes"],
                "handle_count_delta": final["handle_count"] - baseline["handle_count"],
                "thread_count_delta": final["thread_count"] - baseline["thread_count"],
                "process_count_delta": final["process_count"] - baseline["process_count"],
            },
            "metrics_summary": summarize_metrics(samples),
            "leak_analysis": analyze_leaks([s for s in samples if s["phase"] == "soak"], private_mb_per_min=leak_slope_mb_per_min),
        }
    except (RuntimeError, OSError, subprocess.SubprocessError, ValueError) as err:
        partial = {
            "error": "Cycle/soak interrupted: " + fault(err),
            "samples": samples,
            "close_ms": close_ms,
            "leak_analysis": {},
        }
    finally:
        try:
            _stop_tree(proc)
        except (RuntimeError, OSError, subprocess.SubprocessError) as teardown_err:
            if partial is None:
                raise
            partial["teardown_error"] = fault(teardown_err)
            if proc.poll() is None:
                try:
                    proc.kill()
                    proc.wait(timeout=5)
                except (OSError, subprocess.SubprocessError):
                    pass
        shutil.rmtree(temp_dir, ignore_errors=True)
    assert partial is not None
    return partial


def evaluate(report, args):
    """Only compare like-for-like snapshots. A missing measurement never passes."""
    if report["dry_run"]:
        return {"status": "DRY RUN", "checks": [], "errors": []}
    run = report["cycles_and_soak"]
    samples = run["samples"]
    checks, errors = [], []
    if [x["tabs"] for x in report["tab_scaling"]] != parse_tab_counts(args.tab_counts):
        errors.append("Incomplete tab scaling")
    if run.get("error"):
        errors.append(run["error"])
    if run.get("teardown_error"):
        errors.append("Teardown failed: " + run["teardown_error"])
    for row in [x["sample"] for x in report["tab_scaling"]] + samples:
        if row.get("error") or any(not _is_finite_number(row.get(k)) or row[k] <= 0
                                   for k in ("process_count", "private_bytes", "handle_count", "thread_count")):
            errors.append("Invalid process-tree sample: " + row.get("phase", "scaling"))
    def check(label, actual, limit):
        checks.append({"metric": label, "value": actual, "limit": limit, "passed": actual <= limit})

    if args.cycles:
        settled = [s for s in samples if s.get("phase", "").endswith("_settled")]
        times = run.get("close_ms", [])
        if ([s["phase"] for s in settled] != [f"cycle_{i}_settled" for i in range(1, args.cycles + 1)]
                or not samples or samples[0].get("phase") != "baseline"
                or len(times) != args.cycles * (args.cycle_tabs - 1)
                or any(not _is_finite_number(v) or v < 0 for v in times)):
            errors.append("Incomplete cycle or missing close timings")
        elif not errors:
            stats = compute_percentiles(times)
            for q in ("p95", "p99"):
                check("Close → title " + q + " (ms)", stats[q], getattr(args, q + "_ms"))
            for key, limit, unit in [
                ("private_bytes", args.growth_mib, 1024**2),
                ("handle_count", args.growth_handles, 1),
                ("thread_count", args.growth_threads, 1),
            ]:
                delta = (settled[-1][key] - samples[0][key]) / unit
                label = "private MiB" if unit > 1 else key
                check("Last settled − baseline: " + label, delta, limit)
                # Catch a sustained climb even after an unusually high cold baseline.
                if len(settled) >= 2:
                    check("Last − first settled: " + label,
                          (settled[-1][key] - settled[0][key]) / unit, limit)
    if args.soak_minutes:
        points = [s for s in samples if s.get("phase") == "soak"]
        leaks = run.get("leak_analysis") or {}
        if (len(points) < 3 or any(not _is_finite_number(p.get("ts")) for p in points)
                or any(b["ts"] <= a["ts"] for a, b in zip(points, points[1:]))):
            errors.append("Not enough timed soak samples")
        elif not errors:
            for field in ("private_bytes", "handle_count", "thread_count"):
                slope = leaks.get(field)
                if not slope:
                    errors.append("Missing soak leak analysis: " + field)
                    continue
                check("Soak " + field + "/min", slope["slope_per_minute"], slope["threshold_per_minute"])
    status = "INVALID" if errors else "FAIL" if any(not c["passed"] for c in checks) else "PASS" if checks else "MEASURE ONLY"
    return {"status": status, "checks": checks, "errors": errors}


def markdown(report):
    result = report["regression"]
    lines = ["## Velocity stress · " + result["status"], "",
             "Cycles: {} · soak: {} min · close samples: {}".format(
                 report["config"]["cycles"], report["config"]["soak_minutes"],
                 len(report["cycles_and_soak"].get("close_ms", []))), ""]
    lines += ["- " + e for e in result["errors"]]
    if result["checks"]:
        lines += ["", "| Check | Observed | Limit | Result |", "|---|---:|---:|---|"]
        for c in result["checks"]:
            lines.append("| {} | {:.3f} | {:g} | {} |".format(
                c["metric"], c["value"], c["limit"], "PASS" if c["passed"] else "FAIL"))
    if not report["dry_run"]:
        lines += ["", "| Phase | Private MiB | Handles | Threads | Processes |", "|---|---:|---:|---:|---:|"]
        rows = [(str(x["tabs"]) + " tabs", x["sample"]) for x in report["tab_scaling"]]
        rows.extend((s.get("phase", "unknown"), s) for s in report["cycles_and_soak"]["samples"] if s.get("phase") != "soak")
        for label, s in rows:
            priv = f"{s['private_bytes']/1024**2:.2f}" if _is_finite_number(s.get("private_bytes")) else "-"
            handles = str(s.get("handle_count", "-"))
            threads = str(s.get("thread_count", "-"))
            procs = str(s.get("process_count", "-"))
            lines.append(f"| {label} | {priv} | {handles} | {threads} | {procs} |")
    return "\n".join(lines) + "\n"


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--markdown", type=pathlib.Path)
    parser.add_argument("--p95-ms", type=float, default=500)
    parser.add_argument("--p99-ms", type=float, default=1000)
    parser.add_argument("--growth-mib", type=float, default=256)
    parser.add_argument("--growth-handles", type=int, default=500)
    parser.add_argument("--growth-threads", type=int, default=50)
    parser.add_argument("--binary", required=True, type=pathlib.Path, help="Path to velocity.exe")
    parser.add_argument("--output", required=True, type=pathlib.Path, help="Output JSON report path")
    parser.add_argument(
        "--tab-counts",
        default="1,3,5,10,20,50,100",
        help="Comma-separated tab counts (default: 1,3,5,10,20,50,100)",
    )
    parser.add_argument("--cycles", type=int, default=10, help="Number of open-20/settle cycles")
    parser.add_argument("--cycle-tabs", type=int, default=20, help="Total tabs including the baseline")
    parser.add_argument("--soak-minutes", type=int, default=0, help="Soak duration in minutes")
    parser.add_argument("--sample-interval", type=float, default=5.0, help="Sampling interval (s)")
    parser.add_argument("--settle-seconds", type=float, default=6.0, help="Base settle wait (s)")
    parser.add_argument("--allow-extensions", action="store_true", help="Pass --allow-extensions")
    parser.add_argument("--log-file", type=pathlib.Path, default=None, help="Copy browser log here")
    parser.add_argument(
        "--selftest-report",
        type=pathlib.Path,
        default=None,
        help="Optional Velocity --self-test JSON report to extract startup timing summary from",
    )
    parser.add_argument(
        "--leak-slope-mb-per-min",
        type=float,
        default=DEFAULT_LEAK_SLOPE_MB_PER_MIN,
        help="Linear private-bytes leak threshold in MB/min (default: 1.0)",
    )
    parser.add_argument(
        "--summary",
        action="store_true",
        help="Print a formatted summary table to stdout after writing the JSON report",
    )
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
    limits = (args.p95_ms, args.p99_ms, args.growth_mib, args.growth_handles, args.growth_threads,
              args.settle_seconds, args.leak_slope_mb_per_min, args.sample_interval)
    if any(not _is_finite_number(n) or n < 0 for n in limits) or args.p95_ms > args.p99_ms:
        parser.error("limits must be finite and non-negative; p95 <= p99")
    if not (0 <= args.cycles <= 1000 and 2 <= args.cycle_tabs <= 200 and
            0 <= args.soak_minutes <= 1440 and args.sample_interval > 0):
        parser.error("cycles 0..1000; cycle-tabs 2..200; soak 0..1440; sample interval > 0")
    if args.output.resolve() == (args.markdown or args.output.with_suffix(".md")).resolve():
        parser.error("JSON and Markdown must be distinct files")
    if not args.dry_run and not args.binary.is_file():
        print(f"error: binary not found: {args.binary}", file=sys.stderr)
        return 2

    if not args.dry_run and sys.platform != "win32":
        parser.error("real stress tests require a dedicated Windows desktop")
    started = time.time()
    scaling = []
    try:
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
                leak_slope_mb_per_min=args.leak_slope_mb_per_min,
            )

    except (RuntimeError, OSError, subprocess.SubprocessError, ValueError) as err:
        soak = {"error": "Benchmark interrupted: " + fault(err), "samples": [], "leak_analysis": {}}

    startup_summary = None
    if args.selftest_report is not None:
        raw_st = json.loads(args.selftest_report.read_text(encoding="utf-8"))
        startup_summary = summarize_startup_timings(raw_st)

    log_startup_phases = None
    if args.log_file is not None and args.log_file.is_file():
        log_startup_phases = parse_startup_phases_from_log(
            args.log_file.read_text(encoding="utf-8", errors="replace")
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
            "leak_slope_mb_per_min": args.leak_slope_mb_per_min,
        },
        "startup_summary": startup_summary,
        "log_startup_phases": log_startup_phases,
        "tab_scaling": scaling,
        "cycles_and_soak": soak,
    }
    report["config"]["budgets"] = {key: getattr(args, key) for key in
        ("p95_ms", "p99_ms", "growth_mib", "growth_handles", "growth_threads")}
    report["regression"] = evaluate(report, args)
    summary = args.markdown or args.output.with_suffix(".md")
    summary.parent.mkdir(parents=True, exist_ok=True)
    summary.write_text(markdown(report), encoding="utf-8")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report["regression"], ensure_ascii=True))
    print(f"wrote perf report to {args.output} (dry_run={args.dry_run}, tab_counts={tab_counts})")
    if args.summary:
        print(format_summary_table(report))
    return int(report["regression"]["status"] in ("FAIL", "INVALID"))


if __name__ == "__main__":
    raise SystemExit(main())
