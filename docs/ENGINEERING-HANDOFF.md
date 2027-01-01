# Velocity Browser — Engineering Handoff

## Snapshot
- **Repository:** `https://github.com/Roskud/Browser-velocity` (`main`)
- **Latest published stable release:** `v0.5.5` (`96657fa3`, published `2027-01-01T15:21:39Z`)
- **Starting HEAD (audited):** `b8d6bd48de7eb5bf8826bced0725317233754e33`
- **Previous green fast-CI HEAD:** `2158d8af` (`CI 53160437108`: Linux Core PASS, Windows clippy/unit PASS, UI Playwright PASS; `CEF 53160437189`: probe + engine check PASS)
- **Environment:** Windows x64, Rust `1.100.1`, Node `v26.15.1`, Python `3.12.10`, Playwright Chromium `153.0.8010.12`

## Completed Fixes
| Component | Problem | Fix | Verification | SHA |
| --- | --- | --- | --- | --- |
| `src/ui/toolbar_tabs.rs:201` | Test asserted 9 row fields after `93c28274` added `capture: u8` | Updated assertion to 10 fields | CI `53160437108` Linux + Windows: **PASS** | `e2308d2a` |
| `ui/js/pages/settings.js` | `indexedSearch()` triggered lazy `passwords.list`/`extensions.list`, bumping `catalogRevision` 1→2→3 and uploading catalog 3× | Guarded lazy loaders with `indexingCatalog` during catalog scraping | Local + CI `53160437108` UI: **PASS** | `e2308d2a` |
| `src/app/shell/services.rs:408` | `withdraw_permissions` dismissed prompts in other windows even when SQLite write failed | Added `if success && matches!(...)` | CI `53160437108` & CEF `53160437189`: **PASS** | `2158d8af` |
| `src/extensions/permissions.rs:172` | Trailing-dot wildcards (`*.com.`, `*.co.uk.`) bypassed `SiteAccess::All` warning | Normalized `host.trim_end_matches('.')` + regression test | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/extensions/package.rs:271,313,394` | Case-sensitive `"manifest.json"` let `MANIFEST.JSON` bypass 2 MiB guard | Used `eq_ignore_ascii_case("manifest.json")` in `from_bytes` & `from_folder` | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/extensions/manifest.rs`, `commands.rs`, `windows.rs` | Strict JSON parser rejected valid manifests with comments/trailing commas; `windows.rs` lacked size bound | Shared `pub(crate) fn parse_json` with BOM strip and `MAX_MANIFEST_BYTES` bound | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/extensions/commands.rs:426,574,600` | `reply_with_list` omitted `revision`; `checked_add(1)` diverged from `wrapping_add(1)` | Included `revision` in `ListState`/`reply_with_list`; switched to `wrapping_add(1)` | `cargo fmt` OK; pending push CI | Wave 2 |
| `ui/js/pages/extensions.js:17` | Stale default `max_bytes` (128 MiB vs 256 MiB) | Updated to `268435456` | Targeted Playwright **496/496 PASS** | Wave 2 |
| `src/proxy/vless/conn.rs:85` | `authority_or_host` bracketed `host:port` as `[example.com:8443]` | Bracket only `Ipv6Addr::is_ok()` + regression test | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/proxy/router.rs:958` | O(N²) `members.contains(id)` scan under router mutex | Iterate `members` directly and look up `health.get_mut(&id)` | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/proxy/service/countries.rs:493` | O(N²) `region(&p.name)` scan in `finish_country_check` | Reuse cached `region_members()` index | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/proxy/vless/subscription.rs:395` | Initial `"Velocity-Browser"` fetch had no per-agent timeout | Bounded with `FALLBACK_AGENT_TIMEOUT` | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/storage/migrations.rs:762` | `migrate_with_backup` wrapped SQLite corruption as `Error::Io` | Preserve `super::is_corruption_error(&err)` | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/storage/mod.rs:524` | `Db::spawn` dropped `done` callback when worker channel closed | Guarantee `done(Err(Error::Closed))` via `Arc<Mutex<Option<D>>>` | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/tabs/unsaved_input.js:118` | Large DOM (>5,000 elements) broke out and returned `false` | Fail safe (`return true`) at cap | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/history/mod.rs:682,1256` | Dynamic `VALUES` thrashed 64-slot `prepare_cached` LRU; `suggest` skipped `ё`→`е` folding on non-ASCII URLs | Single `json_each(?1)` query; use `folded(&url)` | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/update/mod.rs:312` | `fetch_delta` fetched ZIP tail/directory even when `planned.is_empty()` | Short-circuit with 0 fetched bytes | `cargo fmt` OK; pending push CI | Wave 2 |
| `src/webview/cef/view.rs:2455` | `preference_facts` dereferenced `raw` without null check | Added `if raw.is_null() { return None; }` | `cargo fmt` OK; pending push CI | Wave 2 |
| `ui/js/chrome/main.js`, `overlay/main.js`, `settings.js`, `privacy.js` | `fitToolbar`/`placeToast` cache keys, `"error"` toast alias, dangling `aria-activedescendant`, `reload()` race, `checkDirectAddress()` pre-confirm guard | Fixed all 5 UI bugs | Targeted Playwright **496/496 PASS**; Python gates **177/0, 31/31, 25/25** | Wave 2 |
| `scripts/media-qa/media.html` | Missing `getSupportedConstraints()` and PTZ checks | Added `Constraints` and `PTZ камеры` buttons | Ready for hardware QA | Wave 2 |

| `src/storage/mod.rs:524` | Reverted `spawn` callback-on-close after CI confirmed existing contract test `db_spawn_execute_and_flush_after_close_do_not_panic` forbids invoking `done` after `db.close()` | Restored original contract | Pending push CI | Wave 3 |
| `src/extensions/commands.rs:1440` | Test helper `state()` missed new `revision` field on Windows | Added `revision: 0` | Pending push CI | Wave 3 |
| `src/proxy/vless/h2link.rs:114,212` | Closed/cancelled gRPC/XHTTP tabs leaked `downlink` + `h2` driver up to 60s and fired false `on_fault` | Added `CancelOnDrop` + `tokio::select!` on `response` and `body.data()` | Pending push CI | Wave 3 |
| `src/proxy/hysteria2/client.rs:55,75,365` | Dead shared QUIC session stalled concurrent streams with no close/failover | Track `answer_timeouts` per session; close & report `Stage::Proxy` after 2 consecutive timeouts | Pending push CI | Wave 3 |
| `src/extensions/commands.rs:831` | `check_updates` aborted entire batch on first non-`NotInStore` error | Collect per-extension errors; fail only if all extensions fail | Pending push CI | Wave 3 |
| `ui/js/pages/extensions.js:320,395` | `switchExtension` stole focus to toggle switch; `<select>` lacked `data-action="site-mode"` | Preserve exact focused control + selection; added `data-action="site-mode"` | Local Playwright `121/121 PASS` | Wave 3 |
| `src/passwords/{store,mod,commands}.rs` | `passwords.add` decrypted existing secret just to check duplicate | Added `passwords::exists()` (`SELECT EXISTS(...)`) | Pending push CI | Wave 3 |

## Remaining High-Priority Queue (Batch 3 → `v0.5.6`)
1. `src/proxy/vless/h2link.rs`: cancel `downlink` on client EOF/error (prevent leaked tasks & false proxy faults).
2. `src/proxy/hysteria2/client.rs`: recover dead shared QUIC session after consecutive answer timeouts.
3. `src/proxy/commands.rs:703`: defer settings cleanup in `proxy.delete` until SQLite delete succeeds.
4. `src/extensions/commands.rs:825`: collect per-extension errors in `extensions.check_updates` instead of aborting batch.
5. `ui/js/pages/extensions.js`: fix `switchExtension` focus stealing, add `data-action="site-mode"` to `<select>`, skip redundant `reload(true)`.
6. `src/passwords/commands.rs:141`: `EXISTS` check instead of vault decrypt in `passwords.add`.
7. `src/webview/cef/view.rs:1351,2733`: store & re-check `top_origin` for `Waiting::Permission` capture/PTZ prompts.
8. Bump version to `0.5.6` and publish verified release via `ci.yml` (`publish_release=true`).

## Platform Blockers (Require Owner / Separate Build)
- **Screen sharing (`getDisplayMedia`) in CEF 158.0.7 Alloy**: `_cef_media_access_callback_t` exposes only `cont(u32)` / `cancel()`, no desktop source ID or Alloy picker API. Denied safely with `permission.screen_unavailable`.
- **CEF Windows Sandbox (`docs/CEF-SANDBOX.md`)**: Requires matching Chromium 8127 GN-built `bootstrap.exe` + `velocity.dll` (`cef_sandbox.lib`).
- **Update Signing (`docs/UPDATE-SIGNING.md`)**: `RELEASE_SIGNING_PUBLIC_KEY = None` pending owner GitHub secrets (`VELOCITY_ED25519_SEED`, `VELOCITY_ED25519_PUBLIC`) and Authenticode certificate.
