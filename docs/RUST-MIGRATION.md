# Rust vs JS Architecture & Migration Inventory

Historical inventory snapshot: `main` @ `6dc1977` (preparing Velocity Browser `v0.4.9`; base inventory measured at `v0.4.7` `e79eb2c37e2d880517a347891bf78dc6850e7404`).
The file and line counts in section 1 describe that snapshot. Section 6 records the later Windows measurements.

## 1. Codebase Layer Inventory

| Layer | Files | Lines | Role |
| --- | ---: | ---: | --- |
| Rust core & shell (`src/**/*.rs`) | 207 | 149,389 | State, SQLite, tabs, navigation, proxy/VPN gateway & router, adblock/privacy, security/IPC gate, updates, Win32 integration, self-test |
| CEF 158 engine glue (`src/webview/cef/*.rs`) | 10 | 7,714 | External message pump, request contexts, scheme handlers, permissions, downloads, extension install bridge, Widevine |
| Injected page/extension scripts (`src/**/*.js`) | 11 | 2,145 | `page_tools.js`, `pip.js`, `reader.js`, `volume.js`, `unsaved_input.js`, `webrtc_guard.js`, `youtube.js`, `rutube.js`, `find.js`, `windows_bridge.js`, `windows_shim.js` |
| Trusted UI JS (`ui/js/**/*.js`) | 31 | 18,232 | Toolbar (`chrome/main.js` 1,976), popups (`overlay/main.js` 2,615), settings (`pages/settings.js` 3,023), proxy manager (`pages/proxy.js` 3,443), extensions (`pages/extensions.js` 1,050), new tab (`pages/newtab.js` 1,143), shared helpers (`ui/js/lib/`) |
| UI i18n dictionaries (`ui/i18n/*.js`) | 3 | 7,044 | `en.js`, `ru.js`, `uk.js` |
| UI styles (`ui/css/*.css`) | 13 | 8,030 | Tokens, liquid-glass surfaces, toolbar, overlay, internal pages |

### Largest UI JS Modules
- `ui/js/pages/proxy.js` (3,443 LOC) — view/editor over Rust-ranked proxy state.
- `ui/js/pages/settings.js` (3,023 LOC) — settings forms & disclosure groups.
- `ui/js/overlay/main.js` (2,615 LOC) — menus, omnibox, tab search, bookmark editor, shield, downloads popover.
- `ui/js/chrome/main.js` (1,976 LOC) — tab strip DOM diffing, drag/reorder, toolbar layout, toast placement.
- `ui/js/pages/newtab.js` (1,143 LOC) — shortcuts, search box, weather/rates/system widgets.
- `ui/js/pages/extensions.js` (1,050 LOC) — package install/update UI.

### Win32 & Platform Integration (Already Rust)
- Event loop & windows (`tao` + `src/app/shell/mod.rs`, `src/browser/window.rs`)
- Tray icon, Jump List, folder/save pickers, external URI launch (`src/app/shell/{tray,jump_list,platform}.rs`)
- Native status bubble (`src/browser/window/status_bubble.rs`)
- Single-instance lock & bounded loopback IPC (`src/app/instance.rs`)
- Crash supervisor & startup/stall watchdogs (`src/app/supervisor/`, `src/app/shell/watchdog.rs`)
- Process memory/CPU/DXGI GPU inspection (`src/performance/{mod,engine,gpu,memory,cpu}.rs`)
- DPAPI secret vault (`src/security/vault.rs`)

## 2. Already-Optimized Rust Paths

Do **not** re-invest here without fresh measurements showing regressions:
- **Toolbar tab diffing (`src/ui/toolbar_tabs.rs`)**: incremental `tab_changes` / `tab_order` / `{id, at, flags}` patches with deduplicated `tab_icons`. Measured `252 µs` at 256 tabs (`ui-tests/benchmark-toolbar.js`, `docs/PERFORMANCE.md`).
- **Tab search & menu (`src/ui/tab_popup.rs`, `src/tabs/mod.rs`)**: `tabs.list({ for_search: true })` and `TabStrip::duplicate_ids` iterator shared between menu count and close command. Non-search `tabs.list` now omits `favicon` via `ListTab<'a>`.
- **Performance dashboard (`src/performance/tabs.rs`, `src/performance/mod.rs`)**: borrowed `TabReport<'a>` without favicons; revision-cursor `Timeline`; single-`HANDLE` process inspection on Windows (`engine.rs`).
- **Bookmarks & proxy projections**: `bookmarks.view` / `bookmarks.folders` pagination; `proxy.state({ quick: true })`, `proxy.history({ summary: true })`, Rust-side `replacements` ranking.
- **Downloads progress**: throttled SQLite writes (250 ms) and delta `downloads.progress` events avoiding `downloads.list` polling.
- **Session & background tab maintenance**: atomic `save_current_with_closed_tabs`, `Maintenance` 8-tab/500 ms batching, `PressureBatch` fixed 8-entry selection without sorting.
- **Watchdog & startup**: `view_event_label` `&'static str` labels, thread-local `Tally`, `Condvar` idle parking on `velocity-stall-watch`, batched startup SQLite services read, `AbortQueue` replacing `thread::spawn`+`sleep`, `TitleWriteDebouncer` (2 s coalescing with `pump`/`control_flow`/exit flush).

> **Honest note on startup `ShowWindow` deferral (`src/browser/window.rs:470-507`):**
> Moving `window.set_visible(true)` after `chrome_view_created` stops the empty graphite window from painting/triggering WM_PAINT/DWM composition while CEF creates the toolbar WebView. It **does not** reduce CEF initialization latency itself; if `chrome_ready` or first navigation is slow, the underlying cost remains in CEF/renderer startup.

## 3. IPC Payload Audit (Hot Endpoints)

`scripts/check-ipc-args.py` reports **171** commands used by the UI and zero suspicious calls.

| Command | Payload Strategy | Favicon Handling | Risk / Notes |
| --- | --- | --- | --- |
| `chrome.ready` / `state` push | Incremental (`ToolbarTabs`, `bookmarks_rev`, `extension_rev`) | Grouped once in `tab_icons` / `bookmark_icons` | Low; already optimized |
| `tabs.list({ for_search: true })` | Compact search projection (`tab_popup::search`) | Omitted | Low |
| `tabs.list` (non-search) | `ListTab<'a>` projection | Omitted (v0.4.7) | Low; no UI caller currently uses this path |
| `omnibox.query` | Up to ~15 items per keystroke | Deduplicated host icons (`a729562`) | Low |
| `perf.snapshot` | Revisioned `timeline` + borrowed `TabReport<'a>` | Omitted | Low |
| `bookmarks.view` | Folder page | Always grouped by host | Low |
| `newtab.sites`, `bookmarks.tree`, `bookmarks.children` | Optional `grouped_icons: true` | One value per host | Children with an offset already use a dictionary |
| `passwords.list` | Optional `query` returns up to 200 rows with counts | N/A | Linear metadata scan on DB worker |
| `history.query` | Cursor-paginated (`before`, `before_id`) | Deduplicated host icons (`a729562`) | Low |
| `downloads.list` + `downloads.progress` | Full list on state change; delta on progress | N/A | Low |
| `proxy.state` | `quick: true` for menu; manager snapshot plus `proxy.checked` patches | N/A | Aggregate changes still require snapshots |
| `extensions.list` | Full list on change | Icon payload separated on toolbar | Low-Medium for many large extension icons |

## 4. What IS Worth Moving to Rust vs Keeping in JS

### Keep in JS (Do NOT Rewrite in Rust/WASM)
- **`ui/js/` rendering & layout**: Direct DOM diffing via `h()` (no framework, strict CSP/Trusted Types) already updates 256 tabs in `~252 µs`. Rewriting `ui/` into Rust/WASM would add binary size, build complexity, and binding overhead with no meaningful win.
- **Form state, inline animations, keyboard/focus management**: Browser layout engine handles CSS transitions, FLIP, IME, RTL, and accessibility natively.
- **`ui/i18n/*.js`**: Static lookup tables; checked in CI for EN/RU/UK parity.
- **Injected page scripts (`src/**/*.js`)**: Must execute inside the target renderer/DOM world (`reader.js`, `volume.js`, `unsaved_input.js`, `webrtc_guard.js`, `youtube.js`, `rutube.js`, `find.js`). Keep them small, throttled, and observer-bounded.

### Worth Moving / Tightening in Rust
- **Cross-request icon caching**: Each grouped response still includes its own dictionary. A persistent cache would need invalidation and private-window isolation.
- **Large dataset filtering/grouping**: Any remaining client-side sorting/filtering over unbounded proxy keys, history rows, or extension lists should stay in Rust (SQLite indexed queries / borrowed projections).
- **Proxy/VPN config parsing & validation**: Keep all subscription/YAML/link parsing off the UI thread in Rust (`src/proxy/subformat.rs`, `src/app/shell/subscriptions.rs`).
- **Debounced persistence & deadline queues**: Keep timers in Rust event loop queues (`AbortQueue`, `TitleWriteDebouncer`, `Maintenance`) instead of ad-hoc OS threads or JS polling timers.

## 5. Migration targets and follow-up benchmarks

1. **Shared favicon storage (implemented, see section 6)**
   Measure process memory and p95 latency across 50 rapid omnibox requests in a real browser session.

2. **50–100+ real-tab soak benchmark & memory/CPU telemetry harness**
   - *Files*: `src/app/shell/selftest.rs` (new optional scenario) or standalone bench script.
   - *Why*: Current self-test covers 20 tiny local pages briefly (`docs/TECHNICAL_DEBT.md`). Real bottlenecks (renderer RSS, background `TitleChanged`/DOM observers, `list_windows()`, session snapshot cost) only show up at 50–100 tabs.
   - *Benchmark*: Track working set, private bytes, browser-process idle CPU over 60 s, `pump()` count/10 s, and max UI stall duration across 20 / 50 / 100 tabs (active, sleeping, discarded).

3. **Proxy manager (single-check patches implemented, see section 6)**
   Measure bulk subscription refreshes, table rendering time and search latency with large key sets. The text/group filters and favorites-first display order still run in JS when the table is rebuilt.

4. **Bound `capture_png` / `print_pdf` / `profiles.list` worker usage via shared thread pool**
   - *Files*: `src/browser/events.rs`, `src/app/shell/platform.rs`, `src/app/shell/data.rs`.
   - *Why*: Eliminates remaining raw `std::thread::spawn` calls during bursts of saves/cleanups.
   - *Benchmark*: Trigger 20 concurrent saves/deletes and verify peak thread count and UI-thread max stall stay flat.

5. *(Partially done in `a729562` / `c2faad8` / `6dc1977`)* **Icon deduplication, single-pass `history::fold()`, `Settings::save_all()`, zero-clone `args<T>()`, and `engine::descendants()`**
   - `history.query` and `omnibox.query` deduplicate host icons, `history::fold()` runs in a single pass, `Settings::save_all()` prepares once per save, `ui::ipc::args<T>()` deserializes directly from `&Value`, and `performance::engine::descendants()` uses a single-pass parent index.
   - *Remaining*: benchmark `history.query(limit=150)` and `proxy.state` at 500+ profiles on real Windows CEF.

## 6. Windows x64 verification on CEF 158.0.7

### Favicon storage and IPC

The host cache, tabs, restored sessions and previews now share `Arc<str>` values. Identical cache updates preserve allocation identity. A changed image can coexist with an older one while a tab references it. Private fetches do not write to the profile cache.

- `two_hundred_tabs_share_ten_cached_images` checks pointer identity for all 200 tabs across ten hosts. Ten 32 KiB buffers contain 327,680 bytes of icon data. Independent tab strings alone would contain 6,553,600 bytes. This counts payload bytes and excludes allocator overhead, temporary serialization and renderer memory.
- `shortcuts_group_icons_only_when_requested` checks 100 same-host rows. The legacy JSON contains 100 copies of the data URL and the grouped reply contains one. Nested bookmarks share one dictionary across folders. The tab search overlay now requests grouped history results. Older clients can still request inline icons.
- Omnibox suggestions resolve icons after promotion and truncation. Grouping by borrowed image content also handles different hosts with identical images. `tabs.list` already omits icons and `bookmarks.view` already groups them.

### Proxy check updates

A Rust ID-to-index map is rebuilt when profiles are replaced. Starting and completing an individual check use this index. The host builds one `proxy.checked` event for all windows, retaining `id` and `result` and adding health and reliability in `patch`. The manager replaces the affected row and refreshes replacement rankings when needed. Old hosts, bulk checks, visible group summaries, automatic country selection and structural changes retain the snapshot path.

`cargo test --lib one_check_has_constant_wire_size -- --nocapture` measures serialized JSON for the same failed check on profile 499 in two synthetic lists. The snapshot is the service state before command-specific fields. The event size excludes the IPC envelope.

| Profiles | Full state (bytes) | One check event (bytes) |
| ---: | ---: | ---: |
| 500 | 296,926 | 317 |
| 2,000 | 1,186,929 | 317 |

The Playwright row test verifies that another row retains its DOM identity and that the manager does not request another snapshot. These measurements do not cover CEF transport latency or process RSS.

### Settings

With `query` present, the database worker streams saved site and username metadata in existing SQL order, matches all whitespace-separated lowercase terms and counts matches past the first 200. It never selects the secret column. The UI debounces input and rejects stale replies. Calls without `query` keep the legacy list. Settings section search still uses translated DOM labels. No comparable permission-list search was found in `settings.js`.

### Checks

Verified against main based on `aff6131` with the official Windows x64 CEF distribution.

- `cargo fmt --all -- --check` and `cargo clippy --all-targets -- -D warnings` passed.
- `cargo test --lib` passed 1,823 tests. The two ignored history timing tests also passed separately with `cargo test --lib -- --ignored`.
- `python scripts/check-ipc-args.py` found zero suspicious calls across 171 commands.
- `python scripts/test-release-packaging.py` passed 27 tests and `python scripts/test-perf-bench.py` passed 24.
- `npx playwright test --workers=4` in `ui-tests/` passed 902 tests with the mock host.
