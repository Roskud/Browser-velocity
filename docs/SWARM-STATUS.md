# Velocity Browser — Swarm Status (`main`, v0.4.9 released)

Single source of truth for the active engineering state on **`main`**.
- **Official release `v0.4.9`**: **RELEASED & GREEN** — GitHub Actions run
  `52019035161` (commit **`72405d3daf48ccd1b58f467dffc9b98fdd9a6216`**),
  published `2026-12-26T23:53:02Z` (`5` release assets, 5/5 GREEN):
  - `Core (Linux) - fmt, clippy, tests` (`160853355113`): **PASS** (`1m19s`)
  - `Windows - clippy, unit tests` (`160853314606`): **PASS** (`3m51s`)
  - `UI (Chromium) - interface tests` (`160853313639`): **PASS** (`4m03s`)
  - `Windows - release build, CEF self-test, installer` (`160853312052`):
    **PASS** (`35m51s`)
  - `Publish the release` (`160866109574`): **PASS** (`0m50s`)
- **Active branch head**: `cefd1c7` (`[wave-v050-1]` committed at `6bb0343` with
  `1,535 passed` unit tests; `[wave-v050-2]` committed at `cefd1c7`);
  `[wave-v050-3]` in progress targeting **`v0.4.10` / `v0.5.0`**.
- **Previous official releases**:
  - `v0.4.8`: run `51248545658` (`01bbfdc`), published `2026-12-23T05:20:19Z` (`5` assets, 5/5 GREEN).
  - `v0.4.7`: run `51143267593` (`e79eb2c`), published `2026-12-22T19:41:53Z` (`5` assets, 5/5 GREEN).
- All work proceeds exclusively on `main` (no `swarm/*` branch references).

## Completed Fixes (in `main`: `v0.4.9` at `72405d3` + `[wave-v050-1]`)

### Updates, Release Integrity & Packaging
- `scripts/prepare-release.py` extracts `LICENSES-THIRD-PARTY.txt` directly from
  the verified portable ZIP so standalone asset, `SHA256SUMS.txt`, and
  `update-manifest.json` match byte-for-byte (regression test in
  `scripts/test-release-packaging.py`).
- `.github/workflows/ci.yml`: NSIS 3.13 SHA-256 mismatch now fails closed
  instead of falling back to unpinned Chocolatey.
- `.github/workflows/platforms.yml`: explicit `permissions: contents: read`.
- `.github/workflows/cef-codecs.yml`: removed dead `inputs.variables` step.
- `installer/velocity.nsi`: recursive `un.RemoveOldFiles` cleanup of
  `*.velocity-old` up to depth 3 skipping reparse points (tested in
  `tests/release_metadata.rs`).
- `src/update/*` (Wave 1 audit fixes):
  - Streaming installer download (`fetch_update_to_file` / `download_to_file`)
    eliminating the 400 MB `Vec<u8>` buffer.
  - `undo()` in `src/update/delta.rs` now returns `bool`; the apply journal is
    retained on disk if rollback did not finish cleanly.
  - `recover_interrupted()` logs a warning, deletes corrupt JSON journals, and
    returns `false` instead of falsely reporting a rollback.
  - `src/update/commands.rs` no longer calls `remove_file(&dest)` unconditionally
    when `download_to_file` fails (avoids removing a pre-existing file).
  - `verify_release_signature_opt()` + `fetch_sums_signature_if_configured()`
    are now wired into `fetch_and_verify_installer`,
    `fetch_and_verify_installer_to_file`, and `fetch_delta` — **remaining a
    no-op while `RELEASE_SIGNING_PUBLIC_KEY` is `None`**.
  - Stability Sprint (`src/update/{delta,commands}.rs`): `cleanup()` now aborts
    when an unrecovered apply journal remains on disk (never deletes
    `.velocity-old` rollback backups); `recover_interrupted()` logs `warn!` and
    returns `false` on incomplete rollback; `free_old_name()` uses
    `symlink_metadata` and bounds numbered backups (`MAX_OLD_COPIES = 1024`);
    `mark_failed()` uses `write_synced_atomic`; `install_by_delta()` discards
    staging if `send_event` fails because the event loop closed.

### Security, Privacy & Reports
- `src/webview/cef/ipc.rs`: renderer-side `MAX_MESSAGE_BYTES` enforcement and
  `source_process == ProcessId::BROWSER` check.
- `src/security/vault.rs`: `u32::try_from(bytes.len())` in `dpapi::blob()`.
- `src/security/url_policy.rs` + `src/browser/events.rs`: `ExternalPromptLimiter`
  wired with sliding-window per-origin rate limiting.
- `src/report/{mod,commands}.rs`: multi-word username redaction,
  char-boundary-safe Unicode case folding, `Bearer` / secret field redaction,
  and background-thread log reading.
- `tools/report-relay/worker.mjs`: `Движок` header and streaming UTF-8 byte
  limit; `site/app.js`: `browser_download_url` prefix validation.
- Secret zeroization for `Secret`, VLESS keys, and Hysteria 2 auth.

### Performance & Stress Infrastructure (Wave 1)
- Added `.github/workflows/perf-stress.yml` (`workflow_dispatch` only) for
  tab scaling (`1..200`), cycle tests, and 30m/1h/3h+ soak runs without
  trimming working sets or killing processes mid-benchmark.
- Added `scripts/perf-bench.py` (stdlib-only, local deterministic HTTP server,
  process-tree RAM/CPU/process/thread/handle sampling, JSON report, `--dry-run`).

## Verification Status

| Check | Status | Notes |
| --- | --- | --- |
| `python scripts/check-ipc-args.py` | **PASS** | `171 commands used by the UI, 0 suspicious` |
| `python scripts/test-release-packaging.py` | **PASS** | `27 tests OK` (incl. CRLF/LF parity & `delta::safe_path()` parity) |
| `python scripts/test-perf-bench.py -v` | **PASS** | `16 tests OK` (schema v2, p50/p95/p99, OLS leak slope, startup log & `--summary`) |
| `cargo fmt --all -- --check` | **PASS** | Exit `0` across Waves 1–2 (`c2faad8`, `6dc1977`) |
| `cargo check --lib --no-default-features --tests` | **Waves 1–2 PASS** | 0 non-CEF errors & 0 new warnings (baseline CEF-only errors remain) |
| Official `v0.4.8` Windows CEF 158 CI (run `51248545658`) | **PASS (5/5 GREEN)** | Published `2026-12-23T05:20:19Z` (`01bbfdc`, `5` assets) |
| Stability & Event-Loop Sprint CI (`232f103`, runs `52011837188` + `52011837155`) | **PASS (6/6 GREEN)** | `idle (37 s)`: `0 ms`; `at rest after browsing`: `5,312 ms → 1,281 ms` (`browser 3,328 → 625 ms`, `utility 859 → 94 ms`, `extension 141 → 47 ms`, `gpu 0 ms`); `asked for`: `4,358 → 660 / 10 s`; `watchdog total`: `12,233 → 1,351`; `8/8` sites; `WM_CLOSE 466 ms`; step 20 `installed copy` (`ad_rules_block_paths_and_hide_elements`) **PASS** |
| Official `v0.4.9` Windows CEF 158 CI (run `52019035161`) | **PASS (5/5 GREEN)** | Published `2026-12-26T23:53:02Z` (`72405d3`, `5` assets) |
| `[wave-v050-1..3]` batches (`main` @ `cefd1c7`) | **In progress** | `6bb0343` (`1,535 passed`), `cefd1c7` (IPv6+port redaction, startup log/`--summary`, supervisor rotation guard), `[wave-v050-3]` (migration hardening + `test-perf-bench.py`) |

## Open Risks & Limitations

1. **Windows CEF sandbox disabled (`no_sandbox: 1`)** in
   `src/webview/cef/mod.rs` — needs sandbox helper / `cef_sandbox.lib`
   bootstrap design and Windows CI validation.
2. **Unsigned release binaries** — no Authenticode code-signing certificate
   configured in repository secrets (SmartScreen warns users).
3. **Ed25519 release signing not provisioned** — `RELEASE_SIGNING_PUBLIC_KEY`
   is `None` and CI does not yet generate/publish `SHA256SUMS.txt.sig`.
4. **Long-running 50–100+ tab / soak tests not yet executed** — workflow and
   script are ready for manual dispatch; note `perf-bench.py` currently opens
   tabs via single-instance IPC and settles without an automated close-tab CLI.
5. **Intermittent `ad_rules_block_paths_and_hide_elements` failure — FIXED & VERIFIED in `232f103` (`52011837188`)**:
   cache-busting `/ok`, gating `eval_with_result` to 1 in-flight, and waiting
   for `shield=off` landed in `4d71843`; step 20 (`Install, run the installed
   browser, uninstall`) passed on `232f103`.
6. **`v0.4.7` CI job `157944446396` `::notice::` (`with-extensions`)**:
   `real_sites_load_without_a_stall` failed solely on `news.ycombinator.com`
   (`8237 ms` vs `208 ms`); the `proxy:1` `ERR_FILE_NOT_FOUND` extension removal
   race was fixed in Wave 4 (`51bbb0b`, `v0.4.8`).
7. **GitHub Actions Node.js 24 migration — DONE in `v0.4.8` (`51bbb0b`)**: all
   `actions/*` refs across all 7 workflows use verified `node24` majors.

## Next Concrete Tasks

1. Integrate and verify `[wave-v050-1]` across full Windows CEF 158, Linux,
   and Chromium UI CI on `main` (unsigned — `RELEASE_SIGNING_PUBLIC_KEY` remains
   `None`).
2. Dispatch `.github/workflows/perf-stress.yml` (`1,3,5,10,20,50,100`,
   10 cycles, 30–60m soak) and analyze retained private bytes / handles.
3. Add a controlled test-only tab-close hook (or self-test mode) so
   `scripts/perf-bench.py` can execute true open-20 / switch / close-19 cycles.
4. Provision Ed25519 release signing key in CI + populate
   `RELEASE_SIGNING_PUBLIC_KEY` in `src/update/mod.rs` (and Authenticode cert
   when available).
5. Design and test Windows CEF sandbox enablement (`no_sandbox: 0`).
