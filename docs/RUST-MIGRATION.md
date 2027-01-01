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

`scripts/check-ipc-args.py` reports **173** commands used by the UI and zero suspicious calls.

| Command | Payload Strategy | Favicon Handling | Risk / Notes |
| --- | --- | --- | --- |
| `chrome.ready` / `state` push | Incremental (`ToolbarTabs`, `bookmarks_rev`, `extension_rev`) | Grouped once in `tab_icons` / `bookmark_icons` | Low; already optimized |
| `tabs.list({ for_search: true })` | Popup snapshot followed by ranked open/closed IDs | Omitted | Low |
| `tabs.list` (non-search) | `ListTab<'a>` projection | Omitted (v0.4.7) | Low; no UI caller currently uses this path |
| `omnibox.query` | Up to ~15 items per keystroke | Deduplicated host icons (`a729562`) | Low |
| `perf.snapshot` | Revisioned `timeline` + borrowed `TabReport<'a>` | Omitted | Low |
| `bookmarks.view` | Folder page | Always grouped by host | Low |
| `newtab.sites`, `bookmarks.tree`, `bookmarks.children` | Optional `grouped_icons: true` | One value per host | Children with an offset already use a dictionary |
| `passwords.list` | Optional `query` returns up to 200 rows with counts | N/A | Linear metadata scan on DB worker |
| `history.query` | Cursor-paginated (`before`, `before_id`) | Deduplicated host icons (`a729562`) | Low |
| `downloads.list` + `downloads.progress` | Full list on state change; delta on progress | N/A | Low |
| `proxy.state` | `quick: true` for menu; optional indexed manager snapshot, ID filters and check patches | N/A | Aggregate changes still require snapshots |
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

3. **Proxy manager (indexed projection and patches implemented, see sections 6–7)**
   Measure bulk subscription refreshes, table rendering time and search latency with large key sets. Measure the memory cost of the Rust index and compare end-to-end search latency against the legacy JS fallback.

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

A Rust ID-to-index map is rebuilt when profiles are replaced. Starting and completing an individual check use this index. The host builds one `proxy.checked` event for all windows, retaining `id` and `result` and adding health and reliability in `patch`. The manager replaces the affected row and refreshes replacement rankings when needed. Section 7 extends this path to batch progress and group summaries. Old hosts, automatic routing changes and structural edits still require snapshots.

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

## 7. Indexed manager, tab ranking and import selection

### Proxy Manager

The manager requests `proxy.state({ indexed: true })`. The legacy projection remains available. Rust emits editable fields, non-default status values, active traffic IDs and stable favorites-first display IDs. Manual proxy editors use the existing protocol defaults. Key rows keep their safety notes. Prebuilt arrays move into the response without another serialization pass.

- `proxy.filter` searches a case-folded index over seven display fields. NUL separators keep matches within fields. Group equality is case-sensitive. The revision changes when profiles are replaced or enabled states change. A stale revision triggers a new snapshot. The UI discards late replies.
- `proxy.group_status` uses reverse membership to find affected countries and provider pools. It selects a winner per affected group without sorting the whole list. The UI merges check notifications for 120 ms and updates only the affected indicators. Quick provider menus now use a minimum scan and reuse the profile ID index.
- `proxy.test` with batch tracking counts successful, inaccessible and failed checks in Rust. Each started ID contributes once. The last event includes retry IDs in completion order and a flag for check-service failures. A manager with a stable manual route can start a batch and show progress without another snapshot. The original protocol remains available.
- Indexes trade memory for less repeated work. Each text search still scans the indexed fields, and large affected pools still require a scan of their members. Automatic country selection, routing transitions, old hosts and structural changes can still cause full refreshes.

Measured JSON bytes from `one_check_has_constant_wire_size_and_matches_full_state` and `manager_search_indexes_only_display_fields_and_preserves_stable_order`. The last column uses a text query matching ID 499 alone. Snapshot sizes include display IDs in indexed mode and exclude command-specific fields and transport framing.

| Synthetic profiles | Legacy snapshot | Indexed snapshot | Filter reply |
| ---: | ---: | ---: | ---: |
| 500 | 296,926 | 76,944 | 13 |
| 2,000 | 1,186,929 | 307,948 | 13 |

In `scaling_1000_profiles_with_provider_pools_apply_and_state`, one key belongs to a country and a provider pool. Both summaries together took 97 bytes. The test compares their winners, latency and pending flags against a fresh full snapshot.

### Tab search

Ctrl+Shift+A holds a Rust index for the lifetime of the popup. Each title and URL is folded once. The local and history rankers share the UTF-16 abbreviation scorer and stable tie ordering. Private snapshots exclude closed tabs. A single lazy worker uses an eight-job queue, and queued requests keep only a weak reference to the popup index. JavaScript coalesces requests and handles keyboard navigation, focus and DOM reuse. Immediate keyboard actions during a pending request, oversized inputs, queue saturation and old hosts retain local scoring.

The fixture with 244 open and 12 recently closed tabs includes 10 closed entries in the popup. The snapshot takes 15,525 bytes and the rank response for `page` takes 912 bytes. Ranking adds a local IPC round trip compared with purely client-side filtering. This measures message size only. The shared ranking fixtures also cover Cyrillic, ё/е, emoji, gaps and mixed title/URL queries.

### Extension migration

Rust projects counts and at most 32 positions per selection list for default and select-all choices. A 500-entry fixture checks policy exclusions, disabled items, software-installed extensions, existing versions and unpacked folders. The selection metadata stays below 256 bytes. The host deduplicates selected IDs, validates them against offered entries, preserves their requested order and separates store and unpacked positions. Paths remain host-only. A normal checkbox toggle updates the count without revisiting all boxes unless the selection crosses the limit.

### Verification

Windows x64, CEF 158.0.7, based on `b78b1c3`. Formatting and Clippy with warnings denied passed. The library suite passed 1,828 tests, and both ignored history timing tests passed separately. The IPC audit checked 173 commands with zero suspicious calls. Release packaging passed 27 tests and performance tooling passed 24. Playwright passed 909 tests with four workers and the mock host. End-to-end CEF latency, CPU and RSS were not measured in this run.

## 8. Post-v0.5.0 hardening & scaling (`[wave-v051-1..5]`, preparing `v0.5.1`)

- **Database & large profiles**: Migration 22 indexes (`favicons_updated`, partial `bookmarks_items_created`, rebuilt `history_visits_time`), `downloads::recent()` `json_each CROSS JOIN` PK seek, `notes::add()` `IN ... OFFSET 1000` retention prune (`2.3×` on Python `sqlite3 3.49.1`), streaming 5,000-row `passwords::store::search()`, slice-based `csv.rs`, zero-alloc `import.rs`, and incremental `bookmarks::move_to()`.
- **Chunked UI lists & thin JS**: `proxy.js` (`120`-row chunks, full-list `syncProxySelectAll()`) and `bookmarks.js` (`200`-row chunks) via `DocumentFragment` + `IntersectionObserver`, same-day `history.js` fragment append, plus `settings.js`/`extensions.js`/`newtab.js` allocation removals.
- **Zero-alloc Rust core & symlink/ZIP/update hardening**: `proxy/{router,gateway,front,rules,subformat,download}.rs`, `proxy/service/{manager,countries}.rs` (`track_checks()` leak fix, `O(Pools + M)` country recalculation, savepoint atomicity), `extensions/{package,windows}.rs` (`wants_windows()` skips non-regular files, `symlink_metadata` guards in `is_equipped()`/`wrapper_path()`, control-char rejection in `target_of()`), `privacy/plan.rs`, `handlers/{data,tabs}.rs`, `ui/suggestions.rs`, `update/delta.rs` (zero-alloc `safe_path()`/`safe_relative_in_dir()`, EOCD `comment_len` bounds, symlink-safe `is_real_dir()`/staging/journal checks, `pending()` version validation), `update/mod.rs` (zero-alloc `digest_to_hex()`), `browser/context_menu.rs` (bounded `single_line_capped()` pre-allocation, `copyLinkLocation` item-kind parity), and `app/shell/platform.rs` (`symlink_metadata` and `HashMap` PID lookup in `close_file_holders()`).
- **Release tooling & verification**: Waves 1–4 passed local `verifier` checks (`#223`, `#231`, `#241`, `#251`: `8da3eb9`, `check-ipc-args.py` `173/0`, `test-release-packaging.py` `29 OK` after ZIP symlink/streaming-SHA256/sign-release hardening, `test-perf-bench.py` `24 OK`). Wave 5 adds fault-injection and boundary unit tests across `update/{delta,mod}.rs`, `context_menu.rs`, `platform.rs`, and `extensions/windows.rs`. Full Windows CEF 158 CI and Playwright verification are still pending before tagging **`v0.5.1`**; binaries remain **unsigned** (`RELEASE_SIGNING_PUBLIC_KEY = None`, no Authenticode certificate).

## 9. Large profiles after 0.5.1

Base revision `9ed5d924d297552d0acde1fdad1df24a96aad0e9`. This section records implementation changes. The Windows measurements above predate this work. Tests, compilation, CI and live measurements are deferred to the verification wave.

### IPC contracts and ownership

| Surface | New client | Compatibility and limits |
| --- | --- | --- |
| Proxy manager | `proxy.state` with `indexed: true, wire: 1` returns the initial snapshot and a token. Subsequent requests send `base`. Rust compares display rows and top-level fields, returns changed fields, `upsert`, optional `flags`, `removed` or replacement `order`. | Four recent comparison bases per service. Missing or evicted tokens get a full snapshot. Quick and unversioned consumers retain their original responses. No persistent schema changes. |
| Proxy search | `proxy.filter` takes revision, offset and limit. The response includes total and ordered IDs. The page requests 120 matches at a time. Rust caps explicit windows at 500. | A revision mismatch returns `stale`. Unwindowed calls still get all matching IDs, including explicit select-all. The initial manager retains all profiles for rules, export and editing. |
| Downloads | `downloads.list` with `filter` returns items and local day boundaries. State, file extension, folded text and ascending or descending (start time, ID) cursors run on the database worker. | Without a filter the array and recent-download contracts remain unchanged. The page still requests 100 rows plus one lookahead. Privacy mode comes from the window. |
| History | `history.query` with grouped icons and a mode gets day boundaries and optional icon aliases. URL and host modes keep the newest matching visit per group before pagination. Fuzzy mode uses the tab picker's bounded gaps. | Ordinary history keeps every visit, deletion stamps and the time/ID cursor. The overlay retains its own scope and privacy checks. |
| Bookmarks | `bookmarks.view` with offset pages children in position/ID order. Grouped search with a mode uses a creation-time/ID cursor, optional URL deduplication or fuzzy matching. Both request 200 real rows plus lookahead. | Folder requests without offset still load the full folder. The other-root navigation row appears at the end. Legacy literal search and grouped or inline icons remain available. HTML import flushes every 512 links within the existing transaction. |
| Extensions | The installed list adds statistics and engine revision. Filter requests return ordered IDs from a narrow SQL query. `extensions.set_enabled` with a base returns a single state patch on the expected revision. | Legacy toggles return the list. An extra engine change invalidates the patch. A conditional list request checks the revision after notifications. The engine still performs its normal synchronization. |

### Implementation notes

- The proxy search revision is independent of the wire token. Membership and group counts are cached until structural invalidation. The default order and last bounded filter have separate caches. Country candidates still use current availability and latency. Each flag pair contains an ID and a bit mask (enabled 1, favorite 2, checking 4, down 8). The client keeps live check changes separate from its comparison base.
- Bulk enable, favorite and group edits bind the selected IDs to a single SQLite statement per action. Deletion retains transactional rule resolution and subscription tombstones.
- Download progress was already an ID event. The page merges repaints per ID per animation frame and reconciles structural changes separately. The producer's event frequency is unchanged.
- Local days are computed with SQLite local time on the worker. History reuses row nodes. Bookmark pages extend the current site index and append document fragments. Opt-in alias dictionaries map a host to another host with identical favicon data within one response.
- Tab ranking now stores compact score/index pairs with an explicit input-order tie-breaker. Lowercase ASCII can be borrowed. UTF-16 abbreviation matching uses iterators. Popup arrays move into JSON values directly. The omnibox deduplicates images in a fixed table sized to its display cap.

### Verification still required

1. On Windows x64 compare the base and candidate with 500 and 2,000 proxies. Record serialized bytes, UI-thread CPU and p95 input-to-paint for refreshes, probes, country changes, deletion and bulk flags. Compare reconstructed state to a fresh indexed snapshot across windows, including eviction and out-of-order replies.
2. With 10,000+ entries per collection, exercise tied timestamps, DST boundaries, private downloads, cancellation during pagination, repeated icons, folder moves and keyboard focus. Check rollback on a mid-import failure and stale selection after concurrent edits.
3. With 100+ extensions verify enabled, disabled and problem filters, simultaneous toggles, missing files, restart notices and toolbar pinning. Compare tab and omnibox ranking on ASCII, Cyrillic and surrogate pairs.
4. Run formatting, Clippy, IPC validation, Rust and Playwright suites after the parallel waves. Measure retained DOM nodes and peak allocations. Proxy comparison still builds a full Rust projection and uses process-local 64-bit fingerprints. Changed top-level arrays are sent whole. Incremental mounting does not recycle offscreen rows. Optional grouped and fuzzy searches can still scan a large profile.

## 10. Large profiles — follow-up on main

This pass builds on section 9. All new request fields are optional. No database or profile migration is required.

- **Downloads** (`7f07b979`). Filtered lists accept `known` hints. Rust considers up to 512 ID/fingerprint pairs and can return an ID in place of an unchanged terminal row. The page retries without hints if the local row is unavailable. Active and paused rows still carry fresh data. The process-local 64-bit fingerprint is a cache hint only. This saves repeated serialization but still reads the requested database window.
- **Proxy manager** (`cc91e3f7`). For wire 1 lists above 360 rows with IntersectionObserver, the page replaces distant groups of 40 rows with measured spacers. It keeps focused groups mounted and restores neighboring rows for keyboard navigation. Older hosts retain incremental rendering. This supersedes the proxy DOM limitation in section 9. Initial state and the Rust projection still cover the full manager.
- **Extensions** (`53d625a1`). With `expanded`, collapsed cards defer assessment and site decoding, manifest reads and permission panel construction. A `details` request loads a single panel. The page checks the card and revision before applying asynchronous results. Omitting both fields keeps the full list contract. Installation review is unchanged.
- **History** (`05d71213`). The database worker moves visit strings into response rows. The window still merges live icons. Ordinary deletion removes affected nodes and updates the row index in place. Grouped results can require a new query to reveal an older visit.
- **Bookmarks** (`f9c74420`). Paged folder requests can include `after` alongside `offset` for older hosts. Rust resolves the last sibling inside its parent and seeks by (position, ID). A missing anchor returns `stale` and triggers a reload. Offset-only and unpaged requests remain supported. These pages are not a transactional snapshot across concurrent reorders.

### Deferred validation

No tests, CI runs or live benchmarks were requested for this wave. After integration, run the checks in section 9 and compare IPC bytes, retained nodes and input latency against 417a989e on Windows x64. Exercise proxy scrolling at 100–200% scaling, resizing and reverse Tab traversal, download state changes across page boundaries, extension updates during panel loading, grouped history deletion and bookmark anchor deletion or reordering in another window. No performance numbers have been established for this pass.

A follow-up security/reliability audit (`[wave-v052-1]` over `9ed5d92..06759be`) tightened stack buffer zeroization and explicit zero-timeout checks in `src/app/instance.rs`, fixed JSON `cookie`/`set-cookie` over-redaction in `src/report/mod.rs`, added recovery diagnostics and regression tests in `src/update/delta.rs`, and verified `src/security/{url_policy,vault}.rs`, `src/privacy/{filter,plan}.rs`, and `src/update/mod.rs`. Waves `[wave-v052-2..3]` (`01a6307`, `bccb046`) completed zero-alloc/zeroization passes across Rust core, proxy transports, migration, CEF helpers, and `ui/js/lib/*`, preserved the owner's intentional context-menu removal (`5fbb2ee`), and added stress/regression suites (`check-ipc-args.py` `173/0`, `test-release-packaging.py` `31 OK`, `test-perf-bench.py` `25 OK`, plus 9 new Playwright specs). `v0.5.1` is published (`2026-12-27T20:40:00Z`); **`v0.5.2`** is still unreleased pending full Windows CEF CI and live benchmarks. Release binaries remain **unsigned** (`RELEASE_SIGNING_PUBLIC_KEY = None`, no Authenticode certificate).

## 11. Rust runtime hardening after 0.5.2

Base: `44729a2e8356cae9dc7aea0c509aab1e4c43ba1c` (tag `v0.5.2`). The release status in the preceding historical note predates this tag. This wave changes Rust internals. It does not replace CEF, change the public UI contracts or add a database migration.

### Network and proxy manager

- `ceccc792`, `0d69e5d9`, `aea77124` share a lazy health snapshot across pool resolutions, avoid copying QUIC configs for the active list, and keep the supervisor's parsed rotation minutes separate from the full pool. Default lists and group-only filtering skip construction of the text index. The toolbar reads compact route fields or an individual health bit. Full manager snapshots still allocate the complete projection.
- Subscription refresh binds chunked ID lists, updates changed subscription flags and counts missing entries even if already marked. Truncated feeds still skip missing-key reconciliation.
- `b4195048` borrows request header names, checks framing in one pass and honors multiple Connection headers. Hysteria 2 tracks stream lifetimes, cancels pending dials on reset, and uses the existing gateway timer to sweep idle slots every 30 seconds. A timeout on one stream avoids explicitly closing a shared session when other leases are observed. Network reset and explicit removal can still close live sessions.
- `33c027a0` reuses UTF-8 response storage, avoids compacting unwrapped base64, wipes selected temporary buffers and keeps fixed-size digests of canonical links during merge. Merge identity still includes fragments. Pool matching keeps its existing fragment-independent identity.
- `ce2be933` shares one literal-address parse across routing decisions, including bracketed IPv6 and mapped IPv4. Probe reads resume fragmented headers and chunk boundaries incrementally. Conflicting Transfer-Encoding and Content-Length cannot complete a successful fetch.

### Persistence and safety

- `139fd20c` recognizes migration-wrapped lock errors during open and checks database and sidecar file types. A required on-disk pre-migration backup failure now stops the upgrade before schema changes. An inaccessible or full disk may therefore prevent startup until repaired. Closed-tab checkpoints reuse a serialization buffer inside the transaction. Invalid or oversized cached icon pairs can be skipped individually.
- `a803e173` treats inaccessible instance locks as busy, requires a standalone profile deletion transaction and checks the deleted row count. The directory is moved back on a failed database operation when possible. A crash between rename and commit still requires inspection of the profile registry and .deleting-* directories. Duplicate progress writes are skipped.
- `f9518432` bounds extension directory enumeration, applies the nesting limit to archive paths and checks manifest size before extraction. Delta update planning, staging, apply and journal recovery check intermediate directories. Staged payloads require new files. Metadata checks cannot eliminate all concurrent filesystem substitution races. Release signature configuration and checksums are unchanged. RELEASE_SIGNING_PUBLIC_KEY remains None and Authenticode is absent.
- `d6a93a27` borrows protected SQLite rows during CSV export, rejects empty protected DPAPI output and avoids overwriting in-memory handles on collisions. Reports scan logs backwards, sanitize selected lines and recognize additional proxy, device and token fields. CSV exports still contain plaintext credentials.
- `0d69e5d9` indexes permissions by kind and origin, skips malformed site preferences individually, discards cut-off filter rules and defers wildcard pair creation while retaining catch-all coverage. No watchdog thresholds changed.

### Deferred verification

Six regression cases were added across `ce2be933`, `aea77124` and `0b678c9b`. No builds, tests, CI or live performance measurements were run for this wave. After SWARM integration run formatting checks, Clippy, Rust and UI suites and Windows x64 CEF CI. Compare CPU, private bytes, thread and handle counts against the base using 50–200 tabs and 500–2,000 proxy profiles. Test repeated sleep/wake and network changes, long multiplexed streams, cancellations, provider refreshes and partial responses. Use disposable profiles for disk-full and locked migrations, permissions, rollback, Windows junctions, CRX/ZIP limits, DPAPI, report redaction and interrupted updates. The nested update-link regression uses Unix symlinks and does not establish Windows behavior.

## 12. Proxy checks and Windows network changes

Follow-up to `622f8696` on main. These are Rust runtime changes. The UI event format, database schema, routing rules and concurrency setting are unchanged.

- `6f884ec7` scopes reliability reads for one profile to its latest 20 records. Only JSON boolean results count in the window. Malformed results no longer abort the list. A SQLite savepoint covers the cached result, history insert and pruning.
- `1517d472` replaces raw Windows callback storage with revocable, non-reused tokens. Late callbacks cannot recover a revoked registration. Failed OS cancellation is logged and may still leave an OS registration until exit.
- `9cb4ed69` reserves each saved proxy ID before queuing. Manual and automatic requests share reservations and use separate queues. The supervisor admits up to eight saved probe tasks. Queued entries hold no upstream or URL. Cancellation drops reservations. Memory for pending IDs still scales with distinct profiles. A background request joining a queued manual check retains its queue position.
- `ec65b04d` restarts active saved checks on network notifications, reading the route again within the original 15-second probe budget (excluding queue time). A timeout after a restart is inconclusive for router health but remains a failed check in history.

### Deferred verification

Regression cases cover malformed records and rollback, revoked tokens, cancellation of queued checks and network notifications. No builds, tests, CI or live measurements were run in this wave. After SWARM, run Rust and Windows x64 checks. Compare peak private bytes, CPU, task and handle counts at 500 and 2,000 profiles. Overlap manual scans with failover, editing, deletion, sleep/wake, adapter changes and shutdown. Check completion events, queue latency, repeated timeouts, SQLite rollback and history consistency. A notification test does not exercise a live Windows callback or a real tunnel.

A `[wave-v053-1]` audit over `44729a2..3201e17` hardened `src/update/delta.rs` directory containment on Windows by rejecting `FILE_ATTRIBUTE_REPARSE_POINT` (NTFS junctions as well as symlinks) in `is_real_dir()` and `check_parents()`, added regression tests for `excerpt()` backwards scanning and extended `SECRET_KEYS` in `src/report/mod.rs`, and verified `src/privacy/{filter,plan}.rs` and `src/security/vault.rs`. Waves `[wave-v053-2..5]` (`c9d2c95`, `357379f`, `2bb5e0d`, and final CI fixes) added zero-alloc `Cow` `scheme_of()`, single-pass `clip()`, single `filter.current()` snapshot, transition-gated `mark_dirty()`/`set_muted()`, cached `status_bubble`/`UiView` regions, `rAF`-coalesced tab-strip scroll, `json_each(?1)` in `proxy/subscriptions.rs`, `has_slots()` fast path in `hysteria2/client.rs`, MV3 `./bg.js` `strip_leading_root()`, `infobars.rs` duplicate input-clobber guard, `layout.rs` offscreen bottom anchor clamp, `safe_scale()` DPI handling, `vless/ws.rs` `Host:` validation and `proxy/front.rs` `MAX_HEAD`/5s connect timeout, `settings`/`passwords` WAL skips, `newtab`/`performance` `pagehide` cleanup, and drafted `CHANGELOG.md` `## 0.5.3` (fixing `report/mod.rs`, `extensions/package.rs`, and `tabs/session.rs` test failures from `357379f`). **`v0.5.3`** is still unreleased pending full Windows CEF CI and live benchmarks; release binaries remain **unsigned** (`RELEASE_SIGNING_PUBLIC_KEY = None`, no Authenticode certificate).

## 13. Velocity Core boundary at v0.5.5

Audit baseline `96657fa3f4a1f04c0fec0b942a68eb79a0daa21f`. Earlier measurements in this document apply to their original commits.

| Owner | Responsibilities | Remaining boundary work at baseline |
| --- | --- | --- |
| Chromium / CEF | Blink layout, painting and accessibility tree, V8 and page scripts, codecs, WebRTC devices, Widevine, GPU and renderer isolation, Chromium network stack and per-tab request contexts, extension runtime and MV3 APIs | Preserve the browser, frame and callback lifetimes, renderer IPC, close/reparent, eval completion, media gestures and permission callbacks. Network routing must follow the originating context. |
| Rust engine adapters | Translate CEF types, hold pending native callbacks, marshal work to the UI thread, interact with Windows | Pure popup eligibility, image filename and URL policy, interruption classification and event suppression in `cef/view.rs` and `host_cef.rs` can be shared. |
| Portable Rust | Profile data, navigation decisions, permission policy, extension assessment, proxy selection, SQL cursors and UI projections | History already computes local-day boundaries but needs a joint first-page summary. Settings still tokenizes and ranks mounted rows in JS. Bookmark paths and counts are native but host indexing is repeated by the page. Download deltas omit file presentation. Optional extension warning rules are duplicated. |
| Embedded UI | DOM, focus, IME, accessibility, animations, local translations, localized number and date display | Supply localized visible setting labels once per content revision. Consume row IDs and dictionaries. Keep legacy decoding available during mixed-version upgrades. |
| New tab | Explicit shortcuts and validated optional widgets | Do not reveal browsing history by implicitly adding frequently visited sites. Top sites belong to history queries. Preserve private-window isolation. |

### Portable page projections

* History uses the existing SQLite cursor, URL/host grouping and local calendar. The first unfiltered compact window includes global counts. A legacy response still triggers `history.stats`. Paging and filtering avoid recounting the database.
* Settings registers visible localized section names, headings, row text, keywords and cross-page links with `settings.search`. The current window retains one tab-scoped index, limited to a 256 KiB input budget. A different tab or revision causes re-registration. Rust folds words, stems Russian queries, matches prefixes across headings and rows, and returns ranked row positions. The UI still builds the initial catalog and renders highlights. Old hosts and out-of-budget queries use the fallback.
* Bookmarks keep the existing SQL ancestor paths, child counts and newest-matching URL mode. Paged folder and search results now include normalized host groups for favicon updates. Bookmarks in separate folders remain individually editable.
* Downloads expose a display badge and window counts (including the look-ahead row). Existing cursor order, live-ID deduplication and private filtering stay in the model. Completed rows can be numeric IDs. An active row with an echoed `progress_key` can become `{progress:[id,received,total]}`. State, path, error or other metadata changes force a full row. Missing local rows trigger a retry without hints. Safety decisions never use badges or cache keys. Localized rates, time and units stay in the UI.
* Extension offers, installed cards and details share the manifest warning order for optional permissions. Already granted warnings are omitted. The problem-first sort groups missing files, runtime errors and healthy cards in that order while preserving SQL order within each group.
* The new tab reads widget choices from the same allowlist as settings validation. Manual shortcuts use process-local fingerprints over visible fields and the host icon. A client with matching keys receives IDs in display order. A changed icon invalidates every affected row. The DB still reads the shortcut list and icon table for a request. No history-derived tiles are introduced.

### Reproducible payload samples

These are UTF-8 bytes from serialized JSON fixtures, excluding the bridge envelope. They do not measure end-to-end rendering speed or memory.

| Fixture | Initial | Subsequent |
| --- | ---: | ---: |
| `repeated_queries_do_not_resend_the_catalog`, 500 settings | 13,939 B catalog | 31 B query, 98 B answer |
| `shortcut_delta_reuses_only_unchanged_rows`, 100 shortcuts and one shared 4 KiB icon | 16,594 B grouped reply | 4,544 B after one rename, 310 B after one removal. The known-key map costs 2,391 B upstream. |
| First compact history page | 2 calls with legacy host | 1 call including counts |
| `active_download_delta_sends_only_bytes_until_metadata_changes`, single-row array | 279 B | 25 B progress patch |

### Adapter boundary after extraction

`navigation::policy` owns resource host normalization (borrowing canonical domains), same-origin address publication, navigation kind and mapping policy refusals to cancellations. `browser::engine_policy` owns popup eligibility, blob origin checks, image filenames, display URLs, interrupt labels and resumability. Consecutive identical title/status callbacks are suppressed per view. The cache resets on a main-frame address or load and visibility changes. Strings over 4 KiB bypass caching. CEF still supplies the transition bits, owns handles and completion callbacks, and applies the decisions in the correct browser context. Physical resize deduplication remains beside DPI conversion and layout epochs in the native host.

## 14. Major Rust migration wave (`v0.6.0`)

Builds directly on section 13 across proxy, settings, privacy, extensions, tab search, bookmarks and CEF media handling:

- **Proxy core & single source of truth (`src/proxy/`)**:
  - New module `src/proxy/presets.rs`: centralizes the full service preset catalog (`PRESET_GROUPS`), `GEMINI_SHARED` companion hosts, `site_key`, `split_sites`, `unique_domains`, `gemini_shared_hosts`, and `merge_ids` backed by `rules::parse_patterns`; exposed via `proxy.presets`.
  - `src/proxy/import.rs::parse_single_line`: canonical single-line proxy paste parser reusing `split_host_port`, `parse_port`, `decode`, `ProxyKind::parse`, and `model::normalize_host` (rejects `socks4`/`socks4a`, IPv6 zone IDs, and all-numeric hosts); exposed via `proxy.parse_line`.
  - `src/proxy/service.rs::explain`: returns `pattern_first` and `pattern_count` computed via `rules::rule_patterns`, removing client-side `state.rules.find(...)` + `.pattern.split("\n")` lookup in `ui/js/pages/proxy.js`.
  - `src/proxy/service/countries.rs::country_state`: emits structured `pool_target: { subscription_id, code }` on provider-pool rows.
  - `src/proxy/vless/h2link.rs`: fixed early server-rejection race (`CancelOnDrop.armed = false` on server-side `send_bytes` error) so `downlink` always reads HTTP 403/404/502 and reports `on_fault`.
- **Atomic settings batches & privacy/onboarding projections**:
  - `src/browser/handlers/data.rs` + `src/security/ipc.rs`: added `settings.set_many` backed by `Settings::with_many` and `commit_settings_batch` (single atomic SQLite savepoint, per-key capability guard); added `newtab_widgets` (`NEWTAB_WIDGETS`) to `settings_payload` and `is_vpn_key` (`kind.is_key()`) to `onboarding.state`.
  - `ui/js/pages/settings.js`: switched `resetLook()` (14 keys) and `setMemoryMode()` (3 keys) to atomic `saveMany()` with backward-compatible `unknown_command` fallback.
  - `src/privacy/commands.rs` + `ui/js/pages/privacy.js`: added `diagnostics.is_proxied` (`ProxyMode::is_proxied()`) instead of duplicating mode lists in JS.
- **UI/overlay deduplication & pre-parsed hosts**:
  - `src/ui/tab_popup.rs::search`: emits pre-parsed `host` (`navigation::host_of`) on open and closed tab rows, eliminating per-row `new URL()` calls in `overlay/main.js`.
  - `src/browser/events.rs`: `favicons.changed` emits pre-normalized `site_key` (lowercase, leading `www.` stripped) consumed directly by `bookmarks.js`.
  - `ui/js/pages/extensions.js`: deleted the 52-line duplicated `OPTIONAL_WARNINGS` JS fallback table (authoritative warnings come from `src/extensions/permissions.rs::project`).
- **Native Chrome-style screen sharing (`src/webview/cef/view.rs`, `host_cef.rs`)**:
  - Stored `chrome_style` on `Shared` (including popups via `set_chrome_style`). On `RuntimeStyle::CHROME` same-origin `http`/`https` tabs, `on_request_media_access_permission` returns `0` for `screen`/`screen_and_microphone` so Chromium opens its native `DesktopMediaPicker` (monitor / window / tab / system audio / cancel / stop). Alloy tabs and cross-origin iframes keep safe denial + `permission.screen_unavailable`.
- **Remaining future candidates (documented, not silently faked)**: native Rust file pickers for `extensions.upload_*` (256 MiB packages) and `bookmarks.import` (HTML icon stripping beyond 2 MiB IPC), plus Smart Selection (`smart.js`) math/unit parsing in `browser::selection`.

Windows x64 local verification used CEF 158. Workspace formatting and Clippy on all targets with warnings denied passed. Rust library tests passed (2,171 passed, two ignored), as did all 939 Playwright cases with four workers, including new mock-host coverage for settings registration, history counts, shortcut reuse and active download patches. IPC audit found zero suspicious commands among 177. Packaging and performance harness tests passed (31 and 25). No native long-session performance run, DRM playback, extension store or camera/microphone hardware test was performed.

### Follow-up on main after 1bf62484 (verification interrupted)

- CEF still owns rendering, network contexts, MV3, media, DRM, process and GPU lifecycles. The adapter translates native flags and executes commands. Rust engine_menu projects stable command IDs and shortcuts, engine_policy validates file filter patterns. See docs/TESTING.md for hardware checks.
- Rust caches one shortcut projection per window. On a stale revision the reply includes all rows. Missing references trigger one full retry in JS. The old array and known-key formats remain supported. In shortcut_delta_reuses_only_unchanged_rows, renaming one of 100 shortcuts changed request/response sizes from 2,422/4,544 to 31/432 JSON bytes. A stable reply was 31 bytes. No live speed measurement.
- History and bookmarks can opt in to page-local URL owners via url_refs, preserving each individual ID. Downloads omit inline payloads in display rows and expose retry eligibility. Collapsed extension cards skip permission projection. JS coalesces in-flight settings catalog registration, supplies translated labels, reconstructs references and renders rows. Legacy fallbacks remain.
- Full Rust and Playwright runs were stopped at the owner's request. Repeat on Windows x64 before release, including the new pages-audit tests and native CEF callbacks. Linux library checks do not compile all shell handlers.

## 15. Smart Selection, live proxy wiring, missing features & race fixes (`v0.7.0`)

- **Smart Selection engine moved to Rust (`src/browser/selection.rs`, `src/browser/window/peek.rs`)**: added full recursive-descent `evaluate()` (zero `eval`, precedence, implicit multiply, `a ± b%`, `MAX_EXPRESSION`/`MAX_DEPTH`, date/phone/range guards) and `convert()` across 8 unit categories (fixing mixed-case `Kb`/`Mb`/`Gb`/`Tb` bit-vs-byte detection). Both results travel directly in the `SELECTION_POPUP` snapshot (`math`, `units`); `overlay/main.js` keeps only `Intl.NumberFormat` display formatting.
- **Proxy catalog & line parser finally wired (`ui/js/pages/proxy.js`, `src/proxy/import.rs`)**: connected `proxy.presets` and `proxy.parse_line` (preserving `socks4`/`socks4a` with `kind: None` so `pm.paste.unsupported` works cleanly and restoring raw pasted text when `proxy === null`).
- **Downloads consolidation (`src/downloads/view.rs`, `src/downloads/mod.rs`, `src/browser/handlers/data.rs`, `downloads.js`, `overlay/main.js`)**: moved legacy WebView2 `interrupt_reason_<n>` translation into `view::normalize_error()`, routed non-filtered `downloads.list` through `view::row()` (with `file_name` and `source_hidden`), switched `overlay/main.js` and `downloads.js` to authoritative `item.retryable`, added DB-level `has_finished`, `clear_by_state_for_mode()`, `downloads.retry_failed`, and fixed `rates.track(item)` after `patchBytes()`.
- **Missing user features implemented**:
  - Bookmarks: `bookmarks.sort` (`SortOrder::NameAsc`/`NameDesc`/`Url`/`Newest`, folders first), `bookmarks.duplicates` (`keep_bar` option, root-safe), `bookmarks.remove_many` (atomic savepoint).
  - History: `history.delete_host` (atomic cascade delete), `history.top_sites` (wiring the previously unused `history::top_sites()` query into a `.top-sites-bar` chip strip).
  - Closed tabs: raised `tabs.list`, `tab_popup::search`, `TabSearchIndex::new` and history dedup from `10` to `CLOSED_TABS_LIMIT` (`25`), added `tabs.clear_closed` and popup button.
  - Settings: `settings.export` / `settings.import` JSON backup (excluding `proxy_*` and `newtab_note`, atomic savepoint via `Settings::with_many`).
- **Concurrency & correctness fixes**:
  - Profiles: added `Core::global_db_then()` so `profiles.rename`/`set_color` never mutate `core.profile` before SQLite `Ok`; added atomic `profiles.update` and `profiles.changed` event; fixed whitespace normalization and empty-palette guard in `profiles.js`.
  - Privacy: deleted stale 8-of-15 `DEFAULT_MANAGEABLE_PERMS` and `is_proxied` JS fallback; fixed `permUi.reqSeq`/timer reset, `current === "permissions"` guard, and post-`await` `reloadDirty` check.
  - Performance/History/Bookmarks: fixed identical multi-GPU row-key collision (`performance.js`), cancelled search debounce on `mode` change and guarded `deleteSelected` against `resetList()` (`history.js`), skipped redundant `bookmarks.view` when refreshing an active search (`bookmarks.js`).
- **Verification**: `check-ipc-args.py` reported `189 commands used by the UI, 0 suspicious`; `test-release-packaging.py` `31/31`, `test-perf-bench.py` `25/25`, `test-sign-release.py` `3/3`, i18n parity `en=2437 ru=2447 uk=2447 miss=0 bad_ph=0`, targeted Playwright `190/190 passed`. Full Linux, Windows, Playwright, CEF self-test, and upgrade checks run in GitHub Actions release CI. Binaries remain **unsigned** (`RELEASE_SIGNING_PUBLIC_KEY = None`, no Authenticode certificate).

## 16. Persistent site mute, bookmark undo, push lists, download filters & password audit (`v0.8.0`)

- **Persistent site mute (`SITE_MUTE_KEY`)**: added `SITE_MUTE_KEY` (`src/browser/commands.rs`, `src/browser/mod.rs`), `Core::site_muted` (`state.rs`), startup loading (`services.rs`), navigation/tab creation enforcement (`events.rs`, `window.rs`), `tabs.mute_site` (`handlers/tabs.rs`), tab context menu toggle (`handlers/ui.rs`, `ui/js/overlay/main.js`), and history-wipe clearing (`history/mod.rs`, `app/shell/mod.rs`).
- **Bookmarks subtree undo (`src/bookmarks/mod.rs`, `handlers/data.rs`, `bookmarks.js`)**: added `DeletedBookmark`, `remove_with_snapshot()`, `restore_snapshot()`, bounded undo buffer (`Core::bookmark_undo`, limit `10`), `bookmarks.restore`, and Undo toast in `bookmarks.js`.
- **Section-level settings reset (`src/settings/mod.rs`, `handlers/data.rs`, `settings.js`)**: added explicit `Settings::section_keys()` and `section_reset_values()` (excluding `proxy_*` and `newtab_note`), `settings.reset_section`, and per-section reset rows across `general`, `appearance`, `tabs`, `downloads`, and `privacy`.
- **Push filter lists & cross-window history sync (`src/privacy/commands.rs`, `privacy.js`, `handlers/data.rs`, `history.js`)**: embedded `lists` inside `privacy.state`, added `privacy.lists_changed` broadcast to remove the 4-second `scheduleListsPoll()` timer, and added `history.changed` broadcasts for partial range clears and item/URL/host deletions.
- **Downloads & performance & profiles & passwords**: fixed compound extension matching (e.g. `.tar.gz`) and added `clear_range_for_mode()` (`src/downloads/mod.rs`); exposed `copyable_url` and `finalizing` (`src/downloads/view.rs`) and replaced the single Clear button with a status/range dropdown menu (`downloads.js`); added `TabReport.crashed`, dropped unused `views`, and tagged host process `kind: "host"` (`src/performance/`); precomputed WCAG contrast palette in `src/profiles/mod.rs`; added `strength_score()`, `passwords.generate`, and zero-leak in-memory `passwords.audit` (`src/passwords/`).
- **Docs**: documented Alloy `getDisplayMedia` limitation in `docs/LIMITATIONS.md`, updated `docs/TECHNICAL_DEBT.md` baseline, and clarified hover Link Peek vs removed context menu items in `docs/FEATURES.md`. Binaries remain **unsigned** (`RELEASE_SIGNING_PUBLIC_KEY = None`, no Authenticode certificate).
