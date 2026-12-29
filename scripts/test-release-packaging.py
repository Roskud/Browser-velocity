"""Release gates, exercised with small synthetic artifacts, never published."""

import json
import pathlib
import runpy
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
import zipfile
from contextlib import closing

ROOT = pathlib.Path(__file__).resolve().parent.parent
VERSION = "0.1.63"
RUNTIME = {
    "libcef.dll", "chrome_elf.dll", "resources.pak", "chrome_100_percent.pak",
    "chrome_200_percent.pak", "icudtl.dat", "v8_context_snapshot.bin",
    "vk_swiftshader_icd.json", "CREDITS.html", "LICENSES-THIRD-PARTY.txt",
    "d3dcompiler_47.dll", "dxcompiler.dll", "vk_swiftshader.dll", "vulkan-1.dll",
    "locales/ru.pak",
}


class MediaConfiguration(unittest.TestCase):
    def test_requires_decoder_and_cdm_settings_even_with_misleading_comments(self):
        config = runpy.run_path(str(ROOT / "cef-build/scripts/check-media-config.py"))
        verify = config["verify"]
        lines = [
            "enable_cdm_host_verification=true",
            "enable_cdm_storage_id=true",
            "enable_widevine=true",
            'ffmpeg_branding="Chrome"',
            "proprietary_codecs=true",
        ]
        verify("\r\n".join(lines))
        for line in lines:
            name = line.split("=")[0]
            with self.subTest(setting=name):
                other = "\n".join(item for item in lines if item != line)
                for replacement in ("# " + line, f"{name}=false", line + "\n" + line):
                    with self.assertRaisesRegex(ValueError, name):
                        verify(other + "\n" + replacement)


class CookieProbe(unittest.TestCase):
    def test_cookie_probe_detects_loss_and_never_reseeds_on_restore(self):
        import http.cookiejar
        import urllib.request
        probe = runpy.run_path(str(ROOT / "scripts/test-windows-upgrade.py"))["cookie_probe"]
        jar = http.cookiejar.CookieJar()
        client = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPCookieProcessor(jar))
        with probe() as (server, results):
            def get(path):
                with client.open(f"http://127.0.0.1:{server.server_port}/{path}", timeout=5) as response:
                    response.read()
            for phase in ("seed", "upgrade", "restart"):
                server.phase = phase
                get(phase)
                get("confirm/" + phase)
                self.assertEqual(results.get(timeout=5), (phase, True))
            jar.clear()
            get("seed")
            get("confirm/restart")
            self.assertEqual(results.get(timeout=5), ("restart", False))


@unittest.skipUnless(sys.platform == "win32", "Windows directory notifications")
class UpgradeCapture(unittest.TestCase):
    def test_committed_bookmark_survives_cleanup(self):
        upgrade = runpy.run_path(str(ROOT / "scripts/test-windows-upgrade.py"))
        with tempfile.TemporaryDirectory() as work:
            root = pathlib.Path(work).resolve()
            relative = "profiles/default/velocity.db"
            target = root / "copy"
            with upgrade["watch_profile"](root) as changed, closing(
                sqlite3.connect(root / relative)
            ) as db, closing(sqlite3.connect(root / "global.db")) as registry:
                registry.execute("CREATE TABLE profiles(id TEXT)")
                db.execute("PRAGMA journal_mode=WAL")
                db.execute("CREATE TABLE bookmarks(title TEXT, url TEXT)")
                bookmark = ("Imported bar", "https://import-bar.velocity-selftest.invalid/")
                with subprocess.Popen([sys.executable, "-c", "input()"], stdin=subprocess.PIPE) as proc:
                    try:
                        changed(proc, time.monotonic() + 5)
                        self.assertFalse(upgrade["snapshot"](root, target))
                        db.execute("INSERT INTO bookmarks VALUES (?, ?)", bookmark)
                        db.commit()
                        changed(proc, time.monotonic() + 5)
                        self.assertTrue(upgrade["snapshot"](root, target))
                    finally:
                        proc.communicate(b"done\\n")
                db.execute("DELETE FROM bookmarks")
                db.commit()
                with closing(sqlite3.connect(target / relative)) as saved:
                    self.assertEqual(saved.execute("SELECT * FROM bookmarks").fetchall(), [bookmark])


class UpgradeInstall(unittest.TestCase):
    def test_upgrade_rejects_stale_runtime_and_missing_locale(self):
        verify = runpy.run_path(str(ROOT / "scripts/test-windows-upgrade.py"))["verify_runtime"]
        with tempfile.TemporaryDirectory() as work:
            build = pathlib.Path(work) / "build"
            installed = pathlib.Path(work) / "installed"
            for root in (build, installed):
                (root / "locales").mkdir(parents=True)
                for name in RUNTIME | {"velocity.exe", "locales/en-US.pak", "locales/uk.pak"}:
                    (root / name).write_bytes(b"new")
            verify(build, installed)
            for name in ("velocity.exe", "libcef.dll", "chrome_elf.dll", "resources.pak"):
                with self.subTest(name=name):
                    (installed / name).write_bytes(b"old")
                    with self.assertRaisesRegex(RuntimeError, name):
                        verify(build, installed)
                    (installed / name).write_bytes(b"new")
            (installed / "locales/uk.pak").unlink()
            with self.assertRaises(FileNotFoundError):
                verify(build, installed)

    def test_previous_release_uses_numeric_order_across_pages(self):
        upgrade = runpy.run_path(str(ROOT / "scripts/test-windows-upgrade.py"))

        def release(tag, **extra):
            return {"tag_name": tag, "draft": False, "prerelease": False, "assets": [], **extra}

        pages = [[release("v0.1.99"), release("v0.2.9"), release("v0.3.0")],
                 [release("v0.2.11", draft=True), release("v0.2.12", prerelease=True),
                  release("v0.2.12-beta"), release("v0.2.10"), release("v0.2.13")]]
        with patch.object(subprocess, "check_output", return_value=json.dumps(pages)):
            # Missing assets on the immediate predecessor must not cause a fallback.
            with self.assertRaisesRegex(RuntimeError, "v0.2.10: expected exactly one"):
                upgrade["previous_setup"](pathlib.Path("."), "0.2.13")
        with self.assertRaisesRegex(RuntimeError, "no earlier stable"):
            upgrade["previous_release"](pages[0], "0.1.99")

    def test_installer_cannot_remove_or_replace_either_database(self):
        install = runpy.run_path(str(ROOT / "scripts/test-windows-upgrade.py"))["install_over_profile"]
        with tempfile.TemporaryDirectory() as work:
            root = pathlib.Path(work) / "Velocity Browser"
            (root / "profiles/default").mkdir(parents=True)
            files = [root / "global.db", root / "profiles/default/velocity.db"]
            for path in files:
                path.write_bytes(b"old")
            with patch.object(subprocess, "run") as run:
                install("setup.exe", root)
                run.assert_called_once_with(["setup.exe", "/S"], check=True, timeout=180)
                for path in files:
                    for action in (path.unlink, lambda: path.write_bytes(b"new")):
                        with self.subTest(path=path.name, action=action):
                            run.side_effect = lambda *args, **kwargs: action()
                            with self.assertRaisesRegex(RuntimeError, path.name):
                                install("setup.exe", root)
                            path.write_bytes(b"old")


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
            data = {"suite": "full", "ok": ok, "failed": 0 if ok else 1, "passed": 1,
                    "version": VERSION, "environment": {"engine": value}}
            if name == "default" or installed_codecs:
                data["steps"] = [{"name": "a_video_is_recorded_and_played", "status": "pass",
                                  "detail": ("formats through Media Source: h264+ aac+; MP4 H.264/AAC: decoded; "
                                             "ClearKey MP4: request generated; Widevine MP4: access: NotSupportedError; "
                                             "Widevine WebM: access: NotSupportedError")}]
            matrix = ROOT / "src/app/shell/web-compat-steps.txt"
            data.setdefault("steps", []).extend(
                {"name": step, "status": "pass"}
                for step in matrix.read_text(encoding="utf-8").splitlines()
                if step != "a_video_is_recorded_and_played"
            )
            data["steps"].extend([
                {"name": "program_download_finishes_under_its_own_name", "status": "pass"},
                {"name": "proxied_program_download_has_internet_zone", "status": "pass"},
            ])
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

    def test_missing_eme_evidence_blocks_release(self):
        for marker, reason in (("ClearKey MP4", "no working EME control request"),
                               ("Widevine MP4", "missing Widevine MP4 probe"),
                               ("Widevine WebM", "missing Widevine WebM probe")):
            with self.subTest(marker=marker):
                self.report("Chromium (CEF)")
                path = self.dist / "selftest-report-installed.json"
                data = json.loads(path.read_text(encoding="utf-8"))
                step = data["steps"][0]
                step["detail"] = step["detail"].replace(marker, "absent")
                path.write_text(json.dumps(data), encoding="utf-8")
                self.assert_refused(f"installed copy: {reason}")

    def test_partial_or_unmarked_reports_block_release(self):
        for copy in ("default", "installed"):
            for suite in ("upgrade", "web_compat", None):
                with self.subTest(copy=copy, suite=suite):
                    self.report("Chromium (CEF)")
                    path = self.dist / f"selftest-report-{copy}.json"
                    data = json.loads(path.read_text(encoding="utf-8"))
                    if suite is None:
                        del data["suite"]
                    else:
                        data["suite"] = suite
                    path.write_text(json.dumps(data), encoding="utf-8")
                    self.assert_refused("expected the full self-test suite")

    def test_missing_or_skipped_web_compat_blocks_release(self):
        for name, label in (("default", "built"), ("installed", "installed")):
            for step, statuses in (("web_compat", []), ("web_compat", ["skip"]),
                                   ("web_compat", ["pass", "fail"]), ("a_pdf_opens_in_its_tab", []),
                                   ("cut_short_download_can_be_resumed", ["skip"]),
                                   ("program_download_finishes_under_its_own_name", []),
                                   ("proxied_program_download_has_internet_zone", ["skip"]),
                                   ("proxied_program_download_has_internet_zone", ["pass", "pass"]),
                                   ("tray_hides_views_until_restore", ["pass", "pass"])):
                with self.subTest(name=name, step=step, statuses=statuses):
                    self.report("Chromium (CEF)")
                    path = self.dist / f"selftest-report-{name}.json"
                    data = json.loads(path.read_text(encoding="utf-8"))
                    data["steps"] = [s for s in data["steps"] if s["name"] != step]
                    data["steps"].extend({"name": step, "status": s} for s in statuses)
                    path.write_text(json.dumps(data), encoding="utf-8")
                    self.assert_refused(f"{label} copy: expected one passing {step} step")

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

    def test_licenses_asset_matches_update_manifest_bytes(self):
        import hashlib
        crlf_notices = b"Third-party notice line 1\r\nThird-party notice line 2\r\n"
        zip_path = self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip"
        with zipfile.ZipFile(zip_path, "w") as archive:
            for name in RUNTIME:
                data = crlf_notices if name == "LICENSES-THIRD-PARTY.txt" else b"runtime fixture"
                archive.writestr(name, data)
            archive.writestr("velocity.exe", b"the tested executable")
        result = self.run_prepare()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        expected_sha = hashlib.sha256(crlf_notices).hexdigest()
        self.assertEqual((self.out / "LICENSES-THIRD-PARTY.txt").read_bytes(), crlf_notices)
        manifest = json.loads((self.out / "update-manifest.json").read_text(encoding="utf-8"))
        entry = next(f for f in manifest["files"] if f["path"] == "LICENSES-THIRD-PARTY.txt")
        self.assertEqual(entry["size"], len(crlf_notices))
        self.assertEqual(entry["sha256"], expected_sha)
        sums = (self.out / "SHA256SUMS.txt").read_text(encoding="utf-8")
        self.assertIn(f"{expected_sha}  LICENSES-THIRD-PARTY.txt", sums)

    def test_duplicate_case_variant_zip_entry_is_refused(self):
        zip_path = self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip"
        with zipfile.ZipFile(zip_path, "w") as archive:
            for name in RUNTIME:
                archive.writestr(name, b"runtime fixture")
            archive.writestr("velocity.exe", b"the tested executable")
            archive.writestr("VELOCITY.EXE", b"shadow executable")
        self.assert_refused("duplicate entries")

    def test_update_manifest_rejects_delta_unsafe_entries(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "prepare_release", pathlib.Path(__file__).with_name("prepare-release.py")
        )
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        for bad_name in ("CON.dll", "a.dll.velocity-old", "a/" * 1 + "x" * 201):
            zip_path = self.dist / "bad-manifest.zip"
            with zipfile.ZipFile(zip_path, "w") as archive:
                archive.writestr("velocity.exe", b"exe")
                archive.writestr(bad_name, b"bad")
            self.assertIsNone(mod.update_manifest(VERSION, zip_path), bad_name)

        self.assertFalse(mod.is_safe_delta_path("com1.txt"))
        self.assertFalse(mod.is_safe_delta_path("locales/nul.pak"))
        self.assertTrue(mod.is_safe_delta_path("locales/ru.pak"))

    def test_symlink_entry_in_portable_zip_is_refused(self):
        zip_path = self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip"
        with zipfile.ZipFile(zip_path, "w") as archive:
            for name in RUNTIME:
                archive.writestr(name, b"runtime fixture")
            archive.writestr("velocity.exe", b"the tested executable")
            info = zipfile.ZipInfo("link.dll")
            info.external_attr = (0o120777) << 16
            archive.writestr(info, b"../../outside.dll")
        self.assert_refused("symbolic link")

    def test_release_notes_omit_update_manifest_row_when_manifest_skipped(self):
        zip_path = self.dist / f"VelocityBrowser-{VERSION}-windows-x64.zip"
        with zipfile.ZipFile(zip_path, "w") as archive:
            for name in RUNTIME:
                archive.writestr(name, b"runtime fixture")
            archive.writestr("velocity.exe", b"the tested executable")
            archive.writestr("CON.dll", b"unsafe for delta")
        result = self.run_prepare()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((self.out / "update-manifest.json").exists())
        sums = (self.out / "SHA256SUMS.txt").read_text(encoding="utf-8")
        notes = pathlib.Path(str(self.out) + ".notes.md").read_text(encoding="utf-8")
        self.assertNotIn("update-manifest.json", sums)
        self.assertNotIn("update-manifest.json", notes)

    def test_sign_release_rejects_partial_signing_env_without_writing_sig(self):
        import os
        sign_script = pathlib.Path(__file__).with_name("sign-release.py")
        release_dir = self.root / "sign-fixture"
        release_dir.mkdir()
        (release_dir / "SHA256SUMS.txt").write_text("0" * 64 + "  a.exe\n", encoding="utf-8")
        for extra_env in (
            {"VELOCITY_ED25519_SEED": "seed-only", "VELOCITY_ED25519_PUBLIC": ""},
            {"VELOCITY_ED25519_SEED": "", "VELOCITY_ED25519_PUBLIC": "pub-only"},
        ):
            env = {**os.environ, **extra_env}
            res = subprocess.run(
                [sys.executable, str(sign_script), "sign", str(release_dir)],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(res.returncode, 1, extra_env)
            self.assertFalse((release_dir / "SHA256SUMS.txt.sig").exists())
            self.assertNotIn("seed-only", res.stdout + res.stderr)
            self.assertNotIn("pub-only", res.stdout + res.stderr)


    def test_sign_release_noop_when_unprovisioned_and_refuses_preexisting_sig(self):
        import os
        sign_script = pathlib.Path(__file__).with_name("sign-release.py")
        release_dir = self.root / "sign-noop"
        release_dir.mkdir()
        (release_dir / "SHA256SUMS.txt").write_text("0" * 64 + "  a.exe\n", encoding="utf-8")
        env = {**os.environ, "VELOCITY_ED25519_SEED": "", "VELOCITY_ED25519_PUBLIC": ""}
        res = subprocess.run(
            [sys.executable, str(sign_script), "sign", str(release_dir)],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn("No signature generated", res.stdout)
        self.assertFalse((release_dir / "SHA256SUMS.txt.sig").exists())
        (release_dir / "SHA256SUMS.txt.sig").write_bytes(b"\x00" * 64)
        res2 = subprocess.run(
            [sys.executable, str(sign_script), "sign", str(release_dir)],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(res2.returncode, 1)


if __name__ == "__main__":
    unittest.main()
