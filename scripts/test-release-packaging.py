"""Release gates, exercised with small synthetic artifacts, never published."""

import json
import pathlib
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
VERSION = "0.1.63"
RUNTIME = {
    "libcef.dll", "chrome_elf.dll", "resources.pak", "chrome_100_percent.pak",
    "chrome_200_percent.pak", "icudtl.dat", "v8_context_snapshot.bin",
    "vk_swiftshader_icd.json", "CREDITS.html", "LICENSES-THIRD-PARTY.txt",
    "d3dcompiler_47.dll", "dxcompiler.dll", "vk_swiftshader.dll", "vulkan-1.dll",
    "locales/ru.pak",
}


class ReleaseGates(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = pathlib.Path(self.temporary.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.out = self.root / "release"
        (self.dist / "velocity.exe").write_bytes(b"the tested executable")
        (self.dist / f"VelocityBrowser-{VERSION}-setup.exe").write_bytes(b"installer fixture")
        self.report("Chromium (CEF)")
        self.archive()

    def report(self, engine, *, installed_engine=None, ok=True, installed_codecs=True):
        for name, value in (("default", engine), ("installed", installed_engine or engine)):
            data = {"ok": ok, "failed": 0 if ok else 1, "passed": 1,
                    "version": VERSION, "environment": {"engine": value}}
            if name == "default" or installed_codecs:
                data["steps"] = [{"name": "a_video_is_recorded_and_played", "status": "pass",
                                  "detail": "formats through Media Source: h264+ aac+; MP4 H.264/AAC: decoded;"}]
            data.setdefault("steps", []).append({"name": "web_compat", "status": "pass"})
            data["passed"] = len(data["steps"])
            (self.dist / f"selftest-report-{name}.json").write_text(json.dumps(data))

    def archive(self, *, omit=None, executable=b"the tested executable", empty=None):
        with zipfile.ZipFile(self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip", "w") as archive:
            for name in RUNTIME - set(omit or ()):
                archive.writestr(name, b"" if name == empty else b"runtime fixture")
            archive.writestr("velocity.exe", executable)

    def run_prepare(self):
        return subprocess.run(
            [sys.executable, "-X", "utf8", str(ROOT / "scripts/prepare-release.py"),
             VERSION, "example/browser", "abc123", "https://example.test/ci", str(self.dist), str(self.out)],
            capture_output=True, text=True, encoding="utf-8", check=False,
        )

    def assert_refused(self, text):
        result = self.run_prepare()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(text, result.stdout)
        self.assertFalse(self.out.exists())

    def test_cef_publishes_zip_and_accurate_runtime_notes(self):
        result = self.run_prepare()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((self.out / "velocity.exe").exists())
        self.assertTrue((self.out / f"VelocityBrowser-{VERSION}-windows-x64.zip").is_file())
        notes = pathlib.Path(str(self.out) + ".notes.md").read_text(encoding="utf-8")
        self.assertIn("WebView2 Runtime не требуется", notes)
        self.assertIn("Chromium/CEF", notes)
        self.assertNotIn("Нужен Microsoft Edge WebView2 Runtime", notes)

    def test_an_update_manifest_lists_every_file_of_the_zip(self):
        import hashlib
        result = self.run_prepare()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        manifest = json.loads((self.out / "update-manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["version"], VERSION)
        self.assertEqual(manifest["archive"], f"VelocityBrowser-{VERSION}-windows-x64.zip")
        paths = {entry["path"]: entry for entry in manifest["files"]}
        self.assertEqual(set(paths), RUNTIME | {"velocity.exe"})
        exe = paths["velocity.exe"]
        self.assertEqual(exe["size"], len(b"the tested executable"))
        self.assertEqual(exe["sha256"], hashlib.sha256(b"the tested executable").hexdigest())
        sums = (self.out / "SHA256SUMS.txt").read_text(encoding="utf-8")
        self.assertIn("  update-manifest.json", sums)

    def test_a_zip_the_browser_cannot_read_by_parts_gets_no_manifest(self):
        with zipfile.ZipFile(self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip", "a") as archive:
            archive.writestr("odd name.txt", b"x")
        result = self.run_prepare()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((self.out / "update-manifest.json").exists())
        self.assertIn("no update manifest", result.stdout)

    def test_non_cef_engine_is_refused(self):
        self.report("WebView2")
        self.assert_refused("did not run on Chromium/CEF")

    def test_release_without_installed_codec_evidence_is_refused(self):
        self.report("Chromium (CEF)", installed_codecs=False)
        self.assert_refused("installed copy: the self-test did not confirm H.264 and AAC support")

    def test_reported_codec_support_without_decoding_is_refused(self):
        path = self.dist / "selftest-report-default.json"
        report = json.loads(path.read_text(encoding="utf-8"))
        report["steps"][0]["detail"] = "formats through Media Source: h264+ aac+; MP4 H.264/AAC: invalid output;"
        path.write_text(json.dumps(report), encoding="utf-8")
        self.assert_refused("built copy: the self-test did not confirm H.264 and AAC support")

    def test_missing_or_skipped_web_compat_blocks_release(self):
        for name, label in (("default", "built"), ("installed", "installed")):
            for statuses in ([], ["skip"], ["pass", "fail"]):
                with self.subTest(name=name, statuses=statuses):
                    self.report("Chromium (CEF)")
                    path = self.dist / f"selftest-report-{name}.json"
                    data = json.loads(path.read_text(encoding="utf-8"))
                    data["steps"][1:] = [{"name": "web_compat", "status": s} for s in statuses]
                    path.write_text(json.dumps(data), encoding="utf-8")
                    self.assert_refused(f"{label} copy: expected one passing web_compat step")

    def test_cef_without_a_zip_is_refused(self):
        (self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip").unlink()
        self.assert_refused("is not in the build")

    def test_incomplete_runtime_is_refused(self):
        self.archive(omit={"libcef.dll"})
        self.assert_refused("lacks runtime files")

    def test_missing_locales_are_refused(self):
        self.archive(omit={"locales/ru.pak"})
        self.assert_refused("lacks runtime files")

    def test_empty_runtime_file_is_refused(self):
        self.archive(empty="resources.pak")
        self.assert_refused("empty required file")

    def test_empty_locale_is_refused(self):
        self.archive(empty="locales/ru.pak")
        self.assert_refused("empty required file")

    def test_corrupt_runtime_data_is_refused(self):
        path = self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip"
        data = path.read_bytes()
        path.write_bytes(data.replace(b"runtime fixture", b"damaged fixture", 1))
        self.assert_refused("damaged file")

    def test_different_executable_is_refused(self):
        self.archive(executable=b"an untested executable")
        self.assert_refused("differs from the tested build")

    def test_different_engines_are_refused(self):
        self.report("Chromium (CEF)", installed_engine="Chromium (CEF) other")
        self.assert_refused("different engines")

    def test_failed_browser_report_is_refused(self):
        self.report("Chromium (CEF)", ok=False)
        self.assert_refused("self-test did not pass")


if __name__ == "__main__":
    unittest.main()
