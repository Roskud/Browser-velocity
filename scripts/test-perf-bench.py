#!/usr/bin/env python3
"""Unit tests for scripts/perf-bench.py analytics, validation, and fixture server."""

from __future__ import annotations

import contextlib
import http.client
import importlib.util
import io
import json
import pathlib
import sys
import tempfile
import unittest
from unittest.mock import patch


SCRIPT_PATH = pathlib.Path(__file__).with_name("perf-bench.py")


def _load_perf_bench():
    spec = importlib.util.spec_from_file_location("perf_bench", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules["perf_bench"] = module
    spec.loader.exec_module(module)
    return module


pb = _load_perf_bench()


class ParseTabCountsTests(unittest.TestCase):
    def test_valid_lists(self) -> None:
        self.assertEqual(pb.parse_tab_counts("1, 3,5,  100 ,"), [1, 3, 5, 100])
        self.assertEqual(pb.parse_tab_counts("250"), [250])

    def test_rejects_invalid_and_out_of_range(self) -> None:
        for bad in ["", " , ", "0", "251", "-5", "abc", "1,foo"]:
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    pb.parse_tab_counts(bad)


class PercentileTests(unittest.TestCase):
    def test_empty_and_single(self) -> None:
        empty = pb.compute_percentiles([])
        self.assertEqual(empty["count"], 0)
        self.assertIsNone(empty["p50"])
        self.assertIsNone(empty["p95"])
        self.assertIsNone(empty["p99"])

        single = pb.compute_percentiles([42.5])
        self.assertEqual(single["count"], 1)
        self.assertEqual(single["min"], 42.5)
        self.assertEqual(single["max"], 42.5)
        self.assertEqual(single["mean"], 42.5)
        self.assertEqual(single["p50"], 42.5)
        self.assertEqual(single["p95"], 42.5)
        self.assertEqual(single["p99"], 42.5)

    def test_unsorted_interpolation_and_filtering(self) -> None:
        stats = pb.compute_percentiles([100, 10, 50, 20, 90, 30, 80, 40, 70, 60])
        self.assertEqual(stats["count"], 10)
        self.assertEqual(stats["min"], 10.0)
        self.assertEqual(stats["max"], 100.0)
        self.assertEqual(stats["mean"], 55.0)
        self.assertEqual(stats["p50"], 55.0)
        self.assertEqual(stats["p95"], 95.5)
        self.assertEqual(stats["p99"], 99.1)

        samples = [
            {"private_bytes": 100, "handle_count": 5},
            {"private_bytes": None, "handle_count": True},
            {"private_bytes": "bad", "handle_count": float("nan")},
            {"private_bytes": 200, "handle_count": 15},
            {"other": 999},
        ]
        summary = pb.summarize_metrics(samples)
        self.assertEqual(summary["private_bytes"]["count"], 2)
        self.assertEqual(summary["private_bytes"]["p50"], 150.0)
        self.assertEqual(summary["handle_count"]["count"], 2)
        self.assertEqual(summary["handle_count"]["p50"], 10.0)
        self.assertEqual(summary["cpu_ms"]["count"], 0)


class LeakSlopeTests(unittest.TestCase):
    def test_detects_exact_linear_leak(self) -> None:
        mib = 1024 * 1024
        # +2 MiB every 60 s -> 2.0 MiB/min
        samples = [
            {"ts": 1000.0 + i * 60.0, "private_bytes": (100 + 2 * i) * mib}
            for i in range(6)
        ]
        res = pb.detect_leak_slope(samples, "private_bytes", threshold_per_minute=1.0 * mib)
        self.assertEqual(res["sample_count"], 6)
        self.assertEqual(res["duration_s"], 300.0)
        self.assertAlmostEqual(res["slope_per_minute"] / mib, 2.0, places=4)
        self.assertEqual(res["r_squared"], 1.0)
        self.assertEqual(res["delta"], 10 * mib)
        self.assertTrue(res["regressed"])

    def test_flat_and_shrinking_series_do_not_regress(self) -> None:
        flat = [{"ts": float(i * 10), "private_bytes": 5000} for i in range(5)]
        flat_res = pb.detect_leak_slope(flat, "private_bytes", threshold_per_minute=100.0)
        self.assertEqual(flat_res["slope_per_minute"], 0.0)
        self.assertEqual(flat_res["r_squared"], 1.0)
        self.assertFalse(flat_res["regressed"])

        shrinking = [{"ts": float(i * 60), "private_bytes": 5000 - i * 100} for i in range(5)]
        shrink_res = pb.detect_leak_slope(shrinking, "private_bytes", threshold_per_minute=10.0)
        self.assertLess(shrink_res["slope_per_minute"], 0.0)
        self.assertFalse(shrink_res["regressed"])

    def test_degenerate_and_short_series(self) -> None:
        self.assertEqual(pb.detect_leak_slope([])["sample_count"], 0)
        one = pb.detect_leak_slope([{"ts": 1.0, "private_bytes": 123}])
        self.assertEqual(one["sample_count"], 1)
        self.assertEqual(one["intercept"], 123.0)
        self.assertFalse(one["regressed"])

        # Identical timestamps fall back to 1 s spacing instead of dividing by zero.
        same_ts = [{"ts": 5.0, "handle_count": 10 + i} for i in range(4)]
        res = pb.detect_leak_slope(same_ts, "handle_count", threshold_per_minute=5.0)
        self.assertEqual(res["duration_s"], 3.0)
        self.assertAlmostEqual(res["slope_per_second"], 1.0, places=5)
        self.assertTrue(res["regressed"])

    def test_analyze_leaks_covers_all_leak_metrics(self) -> None:
        samples = [
            {
                "ts": float(i * 60),
                "private_bytes": (50 + i * 3) * 1024 * 1024,
                "working_set_bytes": (80 + i * 3) * 1024 * 1024,
                "handle_count": 200 + i * 10,
                "thread_count": 20,
                "process_count": 6,
            }
            for i in range(4)
        ]
        analysis = pb.analyze_leaks(samples, private_mb_per_min=1.0)
        self.assertEqual(set(analysis.keys()), set(pb.LEAK_METRICS))
        self.assertTrue(analysis["private_bytes"]["regressed"])
        self.assertTrue(analysis["working_set_bytes"]["regressed"])
        self.assertTrue(analysis["handle_count"]["regressed"])
        self.assertFalse(analysis["thread_count"]["regressed"])
        self.assertFalse(analysis["process_count"]["regressed"])


class StartupAndBaselineTests(unittest.TestCase):
    def test_summarize_startup_timings_flat_and_nested(self) -> None:
        flat = {
            "startup": {
                "storage_ready": 12.5,
                "cef_runtime_start": 40.0,
                "cef_runtime_ready": 340.0,
                "chrome_ready": 610.0,
                "bad": -5.0,
                "ignored": "text",
            }
        }
        s = pb.summarize_startup_timings(flat)
        self.assertEqual(s["count"], 4)
        self.assertEqual(s["cef_init_ms"], 300.0)
        self.assertEqual(s["total_startup_ms"], 610.0)
        self.assertEqual(s["milestones"][0], {"name": "storage_ready", "ms": 12.5})

        nested = {
            "startup": {
                "milestones": [
                    {"name": "chrome_ready", "ms": 500},
                    {"name": "storage_ready", "elapsed_ms": 15},
                    {"name": "skip_me", "ms": None},
                ]
            }
        }
        ns = pb.summarize_startup_timings(nested)
        self.assertEqual(ns["count"], 2)
        self.assertIsNone(ns["cef_init_ms"])
        self.assertEqual(ns["milestones"][0]["name"], "storage_ready")

        empty = pb.summarize_startup_timings({})
        self.assertEqual(empty["count"], 0)
        self.assertIsNone(empty["total_startup_ms"])

    def test_compare_against_baseline(self) -> None:
        ok = pb.compare_against_baseline(
            {"private_p95": 110.0, "startup_ms": 500.0, "zero_base": 5.0},
            {"private_p95": 100.0, "startup_ms": 480.0, "zero_base": 0.0},
            max_growth_pct=15.0,
        )
        self.assertTrue(ok["ok"])
        self.assertIsNone(ok["comparisons"]["zero_base"]["delta_pct"])

        bad = pb.compare_against_baseline(
            {"private_p95": 130.0, "startup_ms": 480.0},
            {"private_p95": 100.0, "startup_ms": 480.0},
            max_growth_pct=15.0,
        )
        self.assertFalse(bad["ok"])
        self.assertEqual(len(bad["regressions"]), 1)
        self.assertEqual(bad["regressions"][0]["metric"], "private_p95")
        self.assertEqual(bad["regressions"][0]["delta_pct"], 30.0)


class FixtureServerAndCliTests(unittest.TestCase):
    def test_local_server_serves_deterministic_escaped_html(self) -> None:
        with pb._LocalBenchServer() as server:
            conn = http.client.HTTPConnection("127.0.0.1", server.port, timeout=5)
            try:
                conn.request("GET", "/page<script>")
                resp = conn.getresponse()
                self.assertEqual(resp.status, 200)
                self.assertEqual(resp.getheader("Cache-Control"), "no-store")
                body = resp.read().decode("utf-8")
                self.assertIn("page&lt;script&gt;", body)
                self.assertNotIn("<script>", body)
            finally:
                conn.close()

    def test_cli_dry_run_writes_schema_v2_and_startup_summary(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            st_path = tmp_path / "selftest.json"
            out_path = tmp_path / "report.json"
            st_path.write_text(
                json.dumps(
                    {
                        "startup": {
                            "storage_ready": 10,
                            "cef_runtime_start": 25,
                            "cef_runtime_ready": 225,
                            "chrome_ready": 410,
                        }
                    }
                ),
                encoding="utf-8",
            )
            rc = pb.main(
                [
                    "--binary",
                    str(tmp_path / "velocity.exe"),
                    "--output",
                    str(out_path),
                    "--tab-counts",
                    "1,3,5",
                    "--cycles",
                    "2",
                    "--soak-minutes",
                    "0",
                    "--selftest-report",
                    str(st_path),
                    "--leak-slope-mb-per-min",
                    "2.5",
                    "--dry-run",
                ]
            )
            self.assertEqual(rc, 0)
            data = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(data["schema_version"], 2)
            self.assertTrue(data["dry_run"])
            self.assertEqual(data["config"]["leak_slope_mb_per_min"], 2.5)
            self.assertEqual(data["startup_summary"]["cef_init_ms"], 200.0)
            self.assertEqual(len(data["tab_scaling"]), 3)
            self.assertIn("metrics_summary", data["cycles_and_soak"])
            self.assertIn("leak_analysis", data["cycles_and_soak"])
            self.assertIn("private_bytes", data["cycles_and_soak"]["leak_analysis"])

    def test_cli_missing_binary_without_dry_run_exits_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            rc = pb.main(
                [
                    "--binary",
                    str(tmp_path / "does-not-exist.exe"),
                    "--output",
                    str(tmp_path / "out.json"),
                ]
            )
            self.assertEqual(rc, 2)


class StartupLogAndSummaryTests(unittest.TestCase):
    def test_parse_startup_phases_from_log_offsets_dedup_and_edge_cases(self) -> None:
        empty = pb.parse_startup_phases_from_log("")
        self.assertEqual(empty, {"count": 0, "phases": [], "last_stage_ms": None})

        log_text = "\n".join(
            [
                "not a timestamped line stage=\"ignored\"",
                "2026-12-27T10:00:00.000Z INFO startup begin",
                "2026-12-27T10:00:00.125Z INFO milestone stage=\"storage_ready\"",
                "2026-12-27T99:00:00.000Z INFO bad timestamp stage=\"bad_ts\"",
                "2026-12-27T10:00:00.375Z INFO milestone stage=\"cef_runtime_ready\"",
                # Duplicate stage name keeps first occurrence.
                "2026-12-27T10:00:05.000Z INFO duplicate stage=\"storage_ready\"",
                # Clock moving backwards clamps elapsed offset to 0.0 ms.
                "2026-12-26T23:59:59.000Z INFO skewed stage=\"clock_skew\"",
                "2026-12-27T10:00:01.000Z INFO milestone stage=\"chrome_ready\"",
            ]
        )
        parsed = pb.parse_startup_phases_from_log(log_text)
        self.assertEqual(parsed["count"], 4)
        self.assertEqual(parsed["last_stage_ms"], 1000.0)
        self.assertEqual(
            parsed["phases"],
            [
                {"name": "storage_ready", "ms": 125.0},
                {"name": "cef_runtime_ready", "ms": 375.0},
                {"name": "clock_skew", "ms": 0.0},
                {"name": "chrome_ready", "ms": 1000.0},
            ],
        )

    def test_format_summary_table_renders_all_sections_and_regression_flags(self) -> None:
        report = {
            "schema_version": 2,
            "dry_run": True,
            "tab_scaling": [
                {
                    "tabs": 3,
                    "sample": {
                        "process_count": 5,
                        "private_bytes": 150 * 1024 * 1024,
                        "working_set_bytes": 210 * 1024 * 1024,
                        "handle_count": 420,
                        "thread_count": 32,
                    },
                }
            ],
            "cycles_and_soak": {
                "metrics_summary": {
                    "private_bytes": {"p50": 100.0, "p95": 140.5, "p99": 155.2},
                    "handle_count": {"p50": None, "p95": None, "p99": None},
                },
                "leak_analysis": {
                    "private_bytes": {"slope_per_minute": 2.25, "regressed": True},
                    "working_set_bytes": {"slope_per_minute": 0.1, "regressed": False},
                    "handle_count": {"slope_per_minute": 0.0, "regressed": False},
                    "thread_count": {"slope_per_minute": 0.0, "regressed": False},
                    "process_count": {"slope_per_minute": 0.0, "regressed": False},
                },
            },
            "startup_summary": {
                "cef_init_ms": 200.0,
                "total_startup_ms": 450.0,
                "milestones": [{"name": "chrome_ready", "ms": 450.0}],
            },
            "log_startup_phases": {
                "count": 2,
                "last_stage_ms": 510.0,
                "phases": [
                    {"name": "storage_ready", "ms": 20.0},
                    {"name": "window_shown", "ms": 510.0},
                ],
            },
        }
        table = pb.format_summary_table(report)
        self.assertIn("Velocity Perf Report (schema v2, dry_run=True)", table)
        self.assertIn("Tab Scaling:", table)
        self.assertIn("150.0", table)
        self.assertIn("REGRESSED", table)
        self.assertIn("OK", table)
        self.assertIn("|        - |        - |        - |", table)
        self.assertIn("cef_init_ms=200.0, total_ms=450.0", table)
        self.assertIn("Log Startup Stages (2 stages, last=510.0 ms):", table)
        self.assertIn("window_shown: 510.0 ms", table)

    def test_cli_summary_and_log_file_flags_in_dry_run(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            log_path = tmp_path / "velocity.log"
            st_path = tmp_path / "selftest.json"
            out_path = tmp_path / "report.json"
            log_path.write_text(
                "2026-12-27T12:00:00.000Z INFO start stage=\"boot\"\n"
                "2026-12-27T12:00:00.420Z INFO ready stage=\"ui_ready\"\n",
                encoding="utf-8",
            )
            st_path.write_text(
                json.dumps({"startup": {"cef_runtime_start": 10, "cef_runtime_ready": 210}}),
                encoding="utf-8",
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = pb.main(
                    [
                        "--binary",
                        str(tmp_path / "velocity.exe"),
                        "--output",
                        str(out_path),
                        "--log-file",
                        str(log_path),
                        "--selftest-report",
                        str(st_path),
                        "--tab-counts",
                        "1",
                        "--cycles",
                        "0",
                        "--summary",
                        "--dry-run",
                    ]
                )
            self.assertEqual(rc, 0)
            data = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(data["log_startup_phases"]["count"], 2)
            self.assertEqual(data["log_startup_phases"]["last_stage_ms"], 420.0)
            stdout = buf.getvalue()
            self.assertIn("Tab Scaling:", stdout)
            self.assertIn("Log Startup Stages (2 stages, last=420.0 ms):", stdout)
            self.assertIn("ui_ready: 420.0 ms", stdout)


class RegressionTests(unittest.TestCase):
    def setUp(self):
        self.args = pb.build_arg_parser().parse_args([
            "--binary", "velocity.exe", "--output", "report.json", "--tab-counts", "50",
            "--cycles", "2", "--cycle-tabs", "2", "--p95-ms", "100", "--p99-ms", "120",
        ])
        self.samples = [
            dict(phase=phase, process_count=3, private_bytes=1024**2, handle_count=100, thread_count=12)
            for phase in ["baseline", "cycle_1_loaded", "cycle_1_settled", "cycle_2_loaded", "cycle_2_settled"]
        ]
        self.run = {"samples": self.samples, "close_ms": [100, 100]}
        self.report = {"dry_run": False, "tab_scaling": [{"tabs": 50, "sample": self.samples[0]}],
                       "config": vars(self.args), "cycles_and_soak": self.run}

    def status(self):
        result = pb.evaluate(self.report, self.args)
        self.report["regression"] = result
        return result["status"]

    def test_exact_limit_and_loaded_peak_are_allowed(self):
        self.samples[1]["private_bytes"] *= 10000
        self.samples[-1]["private_bytes"] += self.args.growth_mib * 1024**2
        self.assertEqual(self.status(), "PASS")
        self.assertIn("p99", pb.markdown(self.report))

    def test_p95_and_p99_are_independent(self):
        self.run["close_ms"] = [101, 101]
        self.assertEqual(self.status(), "FAIL")
        self.assertTrue(self.report["regression"]["checks"][1]["passed"])
        self.run["close_ms"] = [0, 100]
        self.args.p95_ms, self.args.p99_ms = 96, 98
        self.assertEqual(self.status(), "FAIL")
        self.assertTrue(self.report["regression"]["checks"][0]["passed"])

    def test_every_growth_budget_blocks(self):
        for key in ["private_bytes", "handle_count", "thread_count"]:
            with self.subTest(key=key):
                self.samples[-1][key] += 10**9
                self.assertEqual(self.status(), "FAIL")
                self.assertIn("FAIL", pb.markdown(self.report))
                self.samples[-1][key] -= 10**9

    def test_bad_samples_and_incomplete_cycles(self):
        for key, value in [("thread_count", float("nan")), ("process_count", 0), ("error", "bad")]:
            with self.subTest(key=key):
                old = dict(self.samples[2])
                self.samples[2][key] = value
                self.assertEqual(self.status(), "INVALID")
                self.samples[2] = old
        self.samples.pop()
        self.assertEqual(self.status(), "INVALID")

    def test_soak_slope_excludes_cycle_peaks(self):
        self.args.soak_minutes = 2
        self.assertEqual(self.status(), "INVALID")
        points = [dict(self.samples[0], phase="soak", ts=60*i, handle_count=100+6*i) for i in range(3)]
        self.samples.extend(points)
        self.run["leak_analysis"] = pb.analyze_leaks(points)
        self.assertEqual(self.status(), "FAIL")

    def test_dry_run_writes_both_files_and_invalid_bounds_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = pathlib.Path(tmp) / "report.json"
            args = ["--dry-run", "--binary", "velocity.exe", "--output", str(out), "--tab-counts", "50,100,200"]
            self.assertEqual(pb.main(args), 0)
            self.assertIn("DRY RUN", out.with_suffix(".md").read_text(encoding="utf-8"))
            self.assertEqual(json.loads(out.read_text())["regression"]["checks"], [])
            for invalid in [["--p95-ms", "nan"], ["--p99-ms", "1"], ["--growth-handles", "-1"],
                            ["--sample-interval", "inf"], ["--cycle-tabs", "1"]]:
                with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                    pb.main(args + invalid)

    def test_failed_gate_still_writes_both_reports(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = pathlib.Path(tmp) / "report.json"
            self.run["close_ms"] = [10, 3000]
            args = ["--binary", str(SCRIPT_PATH), "--output", str(out), "--cycles", "2",
                    "--cycle-tabs", "2", "--tab-counts", "50"]
            with patch.object(pb.sys, "platform", "win32"), \
                 patch.object(pb, "_run_tab_scaling", return_value=self.report["tab_scaling"]), \
                 patch.object(pb, "_run_cycles_and_soak", return_value=self.run):
                self.assertEqual(pb.main(args), 1)
            self.assertEqual(json.loads(out.read_text())["regression"]["status"], "FAIL")
            self.assertIn("FAIL", out.with_suffix(".md").read_text(encoding="utf-8"))

    def test_close_only_fixture_tabs_and_return_to_baseline(self):
        class Window:
            names = ["baseline", "a", "b", "c"]
            active = "c"

            def wait(self, expected):
                if self.active not in expected:
                    raise RuntimeError("unexpected title")
                return self.active

            def ctrl(self, key, expected):
                self.wait({expected})
                if key == "W":
                    self.names.remove(self.active)
                    self.active = "baseline"
                else:
                    self.active = self.names[0 if key == "1" else -1]

        window = Window()
        self.assertEqual(len(pb.close_cycle(window, ["a", "b", "c"])), 3)
        self.assertEqual(window.names, ["baseline"])
        with self.assertRaises(RuntimeError):
            pb.close_cycle(window, ["wrong"])

    def test_leak_analysis_empty_and_single_sample_and_markdown_handles_empty(self):
        empty_analysis = pb.analyze_leaks([])
        self.assertEqual(empty_analysis["private_bytes"]["sample_count"], 0)
        self.assertEqual(empty_analysis["private_bytes"]["slope_per_minute"], 0.0)
        single = [
            {"ts": 0, "private_bytes": 100 * 1024 * 1024, "handle_count": 100, "thread_count": 10},
        ]
        single_analysis = pb.analyze_leaks(single)
        self.assertEqual(single_analysis["private_bytes"]["sample_count"], 1)
        self.assertEqual(single_analysis["private_bytes"]["duration_s"], 0.0)
        # Non-finite values are skipped cleanly without poisoning slope.
        bad = [
            {"ts": 0, "private_bytes": float("nan"), "handle_count": 100},
            {"ts": 60, "private_bytes": float("inf"), "handle_count": 100},
        ]
        self.assertEqual(pb.analyze_leaks(bad)["private_bytes"]["sample_count"], 0)
        empty_report = {
            **self.report,
            "tab_scaling": [],
            "cycles_and_soak": {"samples": [], "close_ms": [], "errors": ["aborted"]},
            "regression": {"status": "INVALID", "checks": [], "errors": ["aborted"]},
        }
        md = pb.markdown(empty_report)
        self.assertIn("INVALID", md)
        self.assertIn("aborted", md)


if __name__ == "__main__":
    unittest.main()
