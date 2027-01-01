# Velocity Browser — Engineering Handoff

## Snapshot
- **Repository:** `https://github.com/Roskud/Browser-velocity` (`main`)
- **Latest published stable release:** `v0.5.5` (`96657fa3`, published `2027-01-01T15:21:39Z`)
- **Starting HEAD (audited):** `b8d6bd48de7eb5bf8826bced0725317233754e33`
- **Current HEAD (CI fixes pushed):** `e2308d2a5f1330fb5789095b86cf4fa66b89a4ab`
- **Environment:** Windows x64, Rust `1.100.1`, Node `v26.15.1`, Python `3.12.10`, Playwright Chromium `153.0.8010.12`

## Baseline Audit Results (`b8d6bd48`)
- `python scripts/check-ipc-args.py`: **177 commands, 0 suspicious** (PASS)
- `python scripts/test-release-packaging.py`: **31 passed** (PASS)
- `python scripts/test-perf-bench.py`: **25 passed** (PASS)
- `python -I scripts/test-sign-release.py`: **3 passed** (PASS)
- GitHub Actions `CEF` (`53158538900`): **PASS** (`CEF probe` 6m54s, `Velocity on CEF - engine check` 7m44s)
- GitHub Actions `CI` (`53158538902`):
  - `Core (Linux)` fmt & clippy: **PASS**; tests: **1847 passed, 1 failed** (`ui::toolbar_tabs::tests::only_toolbar_fields_trigger_edits`)
  - `Windows - clippy, unit tests`: clippy **PASS**; tests: **2177 passed, 1 failed** (`ui::toolbar_tabs::tests::only_toolbar_fields_trigger_edits`)
  - `UI (Chromium)`: **944 passed, 1 failed** (`tests/pages-audit.spec.js:1372:1 › settings typing during registration shares the label upload`)

## Completed Fixes (`e2308d2a`)
| Component | Problem | Fix | Verification | SHA |
| --- | --- | --- | --- | --- |
| `src/ui/toolbar_tabs.rs:201` | Test still asserted 9 row fields after `93c28274` added `capture: u8` to `Flags` | Updated assertion to 10 fields | Pending CI `53160046064` (Linux + Windows) | `e2308d2a` |
| `ui/js/pages/settings.js` | `indexedSearch()` called `SEARCHED.map(sectionNodes)` which lazily triggered `loadSavedPasswords()` and `loadExtensions()`. Their completion called `render()` while the initial catalog upload was in flight, bumping `catalogRevision` from 1 → 2 → 3 and sending 3 full catalog uploads | Added `indexingCatalog` guard around `SEARCHED.map(sectionNodes)` so label scraping never fires unrelated lazy IPC fetches | Local Playwright: `pages-audit.spec.js:1372` PASS (826 ms); `chrome.spec.js` + `settings.spec.js` + `pages-audit.spec.js` **231/231 PASS** (35.2 s) | `e2308d2a` |

## P0 Technical Audit Findings
1. **Media permissions & `--enable-media-stream`** (`src/webview/cef/mod.rs:1085`, `src/webview/cef/permissions.rs`, `src/webview/cef/view.rs:1315,2742`):
   - `FORBIDDEN_MEDIA_SWITCHES` properly blocks `enable-media-stream`, `use-fake-ui-for-media-stream`, and `use-fake-device-for-media-stream`.
   - Camera, microphone, combined camera+mic, and camera+PTZ requests are explicitly mapped, scoped to the requesting frame/top-origin, and denied by default if unlabelled.
   - `combined_capture_permission` and private-window isolation are enforced in `src/browser/events.rs:1847-1920`.
2. **Screen sharing (`getDisplayMedia`) technical blocker in CEF 158.0.7 Alloy**:
   - Verified directly against `cef-dll-sys-158.1.0+158.0.7`: `_cef_media_access_callback_t` exposes only `cont(allowed_permissions: u32)` and `cancel()` — there is **no** desktop source ID parameter and **no** Alloy desktop media picker API in CEF 158's public C API.
   - `src/browser/events.rs:1847` immediately refuses `screen` / `screen_and_microphone` and shows the honest `permission.screen_unavailable` infobar; `src/webview/cef/view.rs:2742` refuses `Allow` as defense-in-depth. Never silently grant full-desktop capture.
3. **CEF Windows Sandbox (`docs/CEF-SANDBOX.md`)**:
   - Currently `no_sandbox: 1`. Enabling it requires splitting `velocity.exe` (matching Chromium 8127 `bootstrap.exe`) + `velocity.dll` (cdylib) built with the matching GN/Clang/LLVM/libc++ `cef_sandbox.lib`.
4. **Update Signing (`docs/UPDATE-SIGNING.md`, `src/update/mod.rs:756`)**:
   - Ed25519 verification infrastructure and `scripts/sign-release.py` (`test-sign-release.py` 3/3 OK) are ready, but `RELEASE_SIGNING_PUBLIC_KEY = None` because owner-provisioned GitHub Actions secrets (`VELOCITY_ED25519_SEED`, `VELOCITY_ED25519_PUBLIC`) are not yet configured. Releases remain **unsigned** (no Authenticode cert either).

- `src/app/shell/services.rs:408`: fixed `withdraw_permissions` so pending prompts in other windows are withdrawn only when `success` (DB write succeeded), avoiding silent dismissal on SQLite write errors.

## Next Concrete Steps
1. Confirm full local Playwright run (`945` tests) and GitHub Actions `CI` (`53160046064`) + `CEF` (`53160046238`) are 100% green on `e2308d2a`.
2. Continue deep audit of `src/proxy/`, `src/update/`, `src/storage/`, and `src/extensions/`.
3. Cut `v0.5.6` once a meaningful, fully green batch of fixes/improvements is verified on Windows x64 + CEF.
