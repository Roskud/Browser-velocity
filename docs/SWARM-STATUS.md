# Velocity Browser — Swarm Status (`main`, v0.4.7 released)

Single source of truth for the active engineering state on **`main`**.
- **Official release `v0.4.7`**: **RELEASED & GREEN** — GitHub Actions run
  `51143267593` (baseline commit **`e79eb2c37e2d880517a347891bf78dc6850e7404`**),
  published `2026-12-22T19:41:53Z` (`5` release assets):
  - `Windows - clippy, unit tests` (`157944445493`): **PASS** (`3m20s`)
  - `Core (Linux) - fmt, clippy, tests` (`157944445900`): **PASS** (`1m22s`)
  - `UI (Chromium) - interface tests` (`157944446273`): **PASS** (`6m48s`)
  - `Windows - release build, CEF self-test, installer` (`157944446396`):
    **PASS** (`37m42s`; default self-test `86` steps `ok: true`, `0` stalls)
  - `Publish the release` (`157972860255`): **PASS** (`2m51s`)
- **Phase 2 Waves 1–3 landed on `main`** (verified by `@verifier`):
  - Wave 1: **`f439bb0`** (updates/delta/Ed25519 wiring, `TitleWriteDebouncer`
    timer/exit flush, `quarantine_corrupt_database` rollback, `is_terminal_interrupt`,
    `netrules`, `NetworkWatcher`, `perf-stress.yml` / `perf-bench.py`, UI a11y).
  - Wave 2: **`c5f9a0b`** (typed `IpHelper::NotifyIpInterfaceChange`,
    `history::delete_visits` set-based SQL, atomic `store::write_synced`,
    `PageMenu::to_overlay_json`, `reader.js` `CSSStyleSheet`, `surrogate.rs`,
    EN/RU/UK `set.customization` removal, `v0.4.7` docs update).
  - Wave 3: **`5952706`** (wired `menu.to_overlay_json` in `window.rs`,
    `detached_extension_popups`, `peek.rs`, `mozlz4`/`sessions`/`discover`
    hardening, `front.rs` duplicate auth + zeroization, `zip.rs`/`package.rs`/
    `engine.rs`, `proxy.js`/`profiles.js` a11y, Node.js 24 bumps in
    `ci.yml`/`pages.yml`/`platforms.yml`/`release-draft.yml`).
- **Live CI status on `main`** (checked during Wave 4):
  - **`5952706`**: CI (`51244496759`) `queued`, CEF (`51244496902`)
    `in_progress`, Site (`51244497034`) `queued` (`2026-12-23T04:10:54Z`).
  - **`c5f9a0b`**: CI (`51243926110`) & CEF (`51243926185`) `cancelled`
    (superseded by `5952706`).
  - **`f439bb0`**: CI (`51243380306`) & CEF (`51243380375`) `cancelled`
    (superseded by `c5f9a0b`).
- All work proceeds exclusively on `main` (no `swarm/*` branch references).

## Completed Fixes (in `main`: `v0.4.7` at `e79eb2c3` + Waves 1–3 up to `5952706`)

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
| `python scripts/test-release-packaging.py` | **PASS** | `25 tests OK` (incl. CRLF/LF parity test) |
| `python scripts/perf-bench.py --dry-run` | **Verified in Wave 1** | Validates CLI args, HTTP fixture, JSON schema |
| `cargo check --lib --no-default-features --tests` | **Waves 1–3 PASS** | 0 errors & 0 warnings in all Wave 1–3 files (exact baseline CEF-only errors remain without CEF) |
| Official `v0.4.7` Windows CEF 158 CI (run `51143267593`) | **PASS (5/5 GREEN)** | Published `2026-12-22T19:41:53Z`; default self-test `86` steps `ok: true`, `0` stalls |
| `5952706` + Wave 4 full CEF 158 CI | **In progress / Pending** | `51244496759` (CI) `queued`, `51244496902` (CEF) `in_progress`, `51244497034` (Site) `queued` |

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
5. **`v0.4.7` CI job `157944446396` `::notice::` (`with-extensions`)**:
   `real_sites_load_without_a_stall` failed solely on `news.ycombinator.com`
   (`expected page content missing`, `8237 ms` vs `208 ms` in `default`) while
   two `proxy:1` extensions logged `ERR_FILE_NOT_FOUND`
   (`fmmliiphiglhdmpjfebmbciodpjgdede`, `ibkahgjibcgblceeiaigjmlnfffighmj`).
   `the_browser_never_stood_still` **passed** in both runs; see
   `docs/TECHNICAL_DEBT.md` for Wave 3 action items.
6. **GitHub Actions Node.js 24 migration — DONE in Waves 3–4**: all
   `actions/*` refs across `ci.yml`, `pages.yml`, `platforms.yml`,
   `release-draft.yml`, `cef.yml`, and `perf-stress.yml` bumped to verified
   `node24` majors (`checkout@v7`, `upload-artifact@v7`, `download-artifact@v8`,
   `setup-node@v7`, `setup-dotnet@v6`, `cache@v6`, `configure-pages@v6`,
   `upload-pages-artifact@v5`, `deploy-pages@v5`), matching `cef-codecs.yml`.

## Next Concrete Tasks

1. Wait for / verify full Windows CEF 158 CI on `main` (`5952706` + Wave 4:
   `cargo clippy`, `cargo test`, `makensis`,
   `node --test tools/report-relay/worker.test.mjs`).
2. Land and verify Wave 4 fix for the `proxy:1` `ERR_FILE_NOT_FOUND` extension
   removal race (`src/extensions/commands.rs` / `src/webview/cef/extensions.rs`).
3. Dispatch `.github/workflows/perf-stress.yml` (`1,3,5,10,20,50,100`,
   10 cycles, 30–60m soak) and analyze retained private bytes / handles.
4. Add a controlled test-only tab-close hook (or self-test mode) so
   `scripts/perf-bench.py` can execute true open-20 / switch / close-19 cycles.
5. Provision Ed25519 release signing key in CI + populate
   `RELEASE_SIGNING_PUBLIC_KEY` in `src/update/mod.rs` (and Authenticode cert
   when available).
6. Design and test Windows CEF sandbox enablement (`no_sandbox: 0`).
