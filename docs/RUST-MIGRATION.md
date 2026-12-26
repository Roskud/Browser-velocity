# Rust vs JS Architecture & Migration Inventory

Snapshot: `main` @ `6dc1977` (preparing Velocity Browser `v0.4.9`; base inventory measured at `v0.4.7` `e79eb2c37e2d880517a347891bf78dc6850e7404`).
All counts below are measured directly from the repository source tree.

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

Total distinct `call("...")` commands from `ui/js/`: **131** (validated by `scripts/check-ipc-args.py`).

| Command | Payload Strategy | Favicon Handling | Risk / Notes |
| --- | --- | --- | --- |
| `chrome.ready` / `state` push | Incremental (`ToolbarTabs`, `bookmarks_rev`, `extension_rev`) | Grouped once in `tab_icons` / `bookmark_icons` | Low; already optimized |
| `tabs.list({ for_search: true })` | Compact search projection (`tab_popup::search`) | Omitted | Low |
| `tabs.list` (non-search) | `ListTab<'a>` projection | Omitted (v0.4.7) | Low; no UI caller currently uses this path |
| `omnibox.query` | Up to ~15 items per keystroke | Deduplicated host icons (`a729562`) | Low |
| `perf.snapshot` | Revisioned `timeline` + borrowed `TabReport<'a>` | Omitted | Low |
| `bookmarks.view` / `bookmarks.folders` | Paginated per folder | Visible hosts only | Low |
| `history.query` | Cursor-paginated (`before`, `before_id`) | Deduplicated host icons (`a729562`) | Low |
| `downloads.list` + `downloads.progress` | Full list on state change; delta on progress | N/A | Low |
| `proxy.state` | `quick: true` for menu; full state for manager | N/A | Low-Medium at hundreds of proxy keys |
| `extensions.list` | Full list on change | Icon payload separated on toolbar | Low-Medium for many large extension icons |

## 4. What IS Worth Moving to Rust vs Keeping in JS

### Keep in JS (Do NOT Rewrite in Rust/WASM)
- **`ui/js/` rendering & layout**: Direct DOM diffing via `h()` (no framework, strict CSP/Trusted Types) already updates 256 tabs in `~252 µs`. Rewriting `ui/` into Rust/WASM would add binary size, build complexity, and binding overhead with no meaningful win.
- **Form state, inline animations, keyboard/focus management**: Browser layout engine handles CSS transitions, FLIP, IME, RTL, and accessibility natively.
- **`ui/i18n/*.js`**: Static lookup tables; checked in CI for EN/RU/UK parity.
- **Injected page scripts (`src/**/*.js`)**: Must execute inside the target renderer/DOM world (`reader.js`, `volume.js`, `unsaved_input.js`, `webrtc_guard.js`, `youtube.js`, `rutube.js`, `find.js`). Keep them small, throttled, and observer-bounded.

### Worth Moving / Tightening in Rust
- **Shared favicon ownership (`Arc<str>` + compact ID/cache protocol)**: Removing duplicated `String` copies across `Tab::favicon` / `Core::favicons` and avoiding raw base64 re-sending in `omnibox.query` / `history.query`.
- **Large dataset filtering/grouping**: Any remaining client-side sorting/filtering over unbounded proxy keys, history rows, or extension lists should stay in Rust (SQLite indexed queries / borrowed projections).
- **Proxy/VPN config parsing & validation**: Keep all subscription/YAML/link parsing off the UI thread in Rust (`src/proxy/subformat.rs`, `src/app/shell/subscriptions.rs`).
- **Debounced persistence & deadline queues**: Keep timers in Rust event loop queues (`AbortQueue`, `TitleWriteDebouncer`, `Maintenance`) instead of ad-hoc OS threads or JS polling timers.

## 5. Top 5 Concrete Next Targets & Benchmarks

1. **Shared `Arc<str>` favicons across `Tab`, `Core::favicons`, and `omnibox.query` icon deduplication**
   - *Files*: `src/tabs/mod.rs`, `src/app/shell/state.rs`, `src/browser/handlers/tabs.rs`, `src/ui/suggestions.rs`, `ui/js/overlay/main.js` (+ favicon callers in `browser/`).
   - *Why*: Eliminates up to `N × icon_size` heap duplication at 50–100+ tabs and stops re-sending identical base64 strings on every keystroke in `omnibox.query`.
   - *Benchmark*: Measure Rust heap bytes for 100 tabs sharing 10 × 32 KiB favicons, plus JSON payload bytes and p95 latency of 50 rapid `omnibox.query` calls before vs after.

2. **50–100+ real-tab soak benchmark & memory/CPU telemetry harness**
   - *Files*: `src/app/shell/selftest.rs` (new optional scenario) or standalone bench script.
   - *Why*: Current self-test covers 20 tiny local pages briefly (`docs/TECHNICAL_DEBT.md`). Real bottlenecks (renderer RSS, background `TitleChanged`/DOM observers, `list_windows()`, session snapshot cost) only show up at 50–100 tabs.
   - *Benchmark*: Track working set, private bytes, browser-process idle CPU over 60 s, `pump()` count/10 s, and max UI stall duration across 20 / 50 / 100 tabs (active, sleeping, discarded).

3. **De-duplicate / virtualize `ui/js/pages/proxy.js` (3,443 LOC) and `proxy.state` delta updates**
   - *Files*: `src/proxy/commands.rs`, `ui/js/pages/proxy.js`.
   - *Why*: Subscription refreshes with hundreds of keys can rebuild large sections of the manager DOM and re-serialize full `proxy.state`.
   - *Benchmark*: Measure JSON size and DOM update time for 500 proxy profiles when 1 key's latency/health changes.

4. **Bound `capture_png` / `print_pdf` / `profiles.list` worker usage via shared thread pool**
   - *Files*: `src/browser/events.rs`, `src/app/shell/platform.rs`, `src/app/shell/data.rs`.
   - *Why*: Eliminates remaining raw `std::thread::spawn` calls during bursts of saves/cleanups.
   - *Benchmark*: Trigger 20 concurrent saves/deletes and verify peak thread count and UI-thread max stall stay flat.

5. *(Partially done in `a729562` / `c2faad8` / `6dc1977`)* **Icon deduplication, single-pass `history::fold()`, `Settings::save_all()`, zero-clone `args<T>()`, and `engine::descendants()`**
   - `history.query` and `omnibox.query` deduplicate host icons, `history::fold()` runs in a single pass, `Settings::save_all()` prepares once per save, `ui::ipc::args<T>()` deserializes directly from `&Value`, and `performance::engine::descendants()` uses a single-pass parent index.
   - *Remaining*: benchmark `history.query(limit=150)` and `proxy.state` at 500+ profiles on real Windows CEF.
