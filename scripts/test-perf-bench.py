#!/usr/bin/env python3
"""Unit tests for scripts/perf-bench.py analytics, validation, and fixture server."""

from __future__ import annotations

import http.client
import importlib.util
import json
import pathlib
import sys
import tempfile
import unittest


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


if __name__ == "__main__":
    unittest.main()
