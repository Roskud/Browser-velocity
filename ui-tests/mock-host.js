// A stand-in for the Rust host, installed into the page before its scripts
// run. It answers bridge requests with fixtures, records every call, and lets
// tests push host events:
//
//   await installMockHost(page, { "tabs.list": { tabs: [...] } });
//   await page.goto("/chrome.html");
//   await page.evaluate(() => window.__mock.emit("toast", { text: "hi" }));
//   const calls = await page.evaluate(() => window.__mock.calls);

// The picture of an extension, as the host sends it (a data: image).
const extensionIcon =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAAP0lEQVR42mNgoAZYICLyv4GBgSQM0jNcDSAEhoABZIUBqYZgaCbFEJyaiTGEoGZ8hhCtGZshJGtGNoRszcQCAPlMKg49LK99AAAAAElFTkSuQmCC";

const snapshot = {
  tabs: [
    { id: 1, title: "Velocity Browser", url: "https://velocity.example/", loading: false, pinned: true, audible: false, muted: false, state: "live", context: "default" },
    { id: 2, title: "Rust Programming Language", url: "https://www.rust-lang.org/learn", loading: false, pinned: false, audible: true, muted: false, state: "live", context: "default" },
    { id: 3, title: "Загрузка…", url: "https://пример.рф/", loading: true, pinned: false, audible: false, muted: false, state: "live", context: "proxy:7" },
    { id: 4, title: "Settings", url: "velocity://settings", loading: false, pinned: false, audible: false, muted: false, state: "unloaded", context: "default" },
  ],
  active: 2,
  nav: {
    can_back: true,
    can_forward: false,
    loading: false,
    display: { full: "https://www.rust-lang.org/learn", short: "www.rust-lang.org/learn", host_start: 0, host_end: 17, security: "secure" },
    zoom: 1,
    bookmarked: false,
    can_bookmark: true,
    blocked: 3,
    error: null,
  },
  window: { maximized: false, fullscreen: false, private: false },
  settings: { show_bookmarks_bar: true, show_home_button: false },
  // As the host sends them: the bar only when it changed, its sites' icons
  // apart from its items.
  bookmarks_bar: [
    { id: 10, title: "Docs", url: "https://docs.rs/", is_folder: false },
    { id: 11, title: "Work", url: null, is_folder: true },
  ],
  bookmarks_other: false,
  bookmark_icons: {},
  bookmarks_rev: 1,
  proxy: { label: "Frankfurt 1", label_kind: "proxy", pool_size: 0, mode: "fixed", proxied: true, status: "ok", kill_switch: true, country: "DE", tooltip: null },
  privacy: { protection: true },
  downloads: { active: 0, progress: null },
  profile: { name: "Personal", color: "#7c5cff" },
  infobars: [],
  find: { open: false, text: "", matches: 0, active: 0, counted: false },
  overlay: null,
  favicons: {},
  // The extensions that are turned on, by name; their icons come apart.
  extensions: {
    shown: true,
    running: true,
    held: false,
    items: [
      { id: "eimadpbcbfnmbkopoojfekhnkhdbieeh", name: "Dark Reader", pinned: false, popup: true, options: true, problem: false },
      { id: "ddkjiahejlhfcafbddmgiahcphecmpfh", name: "uBlock Origin Lite", pinned: true, popup: true, options: true, problem: false },
    ],
  },
};

// What the menu of the puzzle button is given (the host fills it).
const extensionsMenu = {
  state: { supported: true, running: true, held: false, restart_needed: false, private: false, page: "web" },
  items: [
    { id: "eimadpbcbfnmbkopoojfekhnkhdbieeh", name: "Dark Reader", icon: null, pinned: false, popup: true, options: true, problem: null },
    { id: "aaaabbbbccccddddeeeeffffgggghhhh", name: "Notes helper", icon: null, pinned: false, popup: false, options: false, problem: null },
    { id: "ddkjiahejlhfcafbddmgiahcphecmpfh", name: "uBlock Origin Lite", icon: extensionIcon, pinned: true, popup: true, options: true, problem: null },
  ],
  installed: 4,
};

const extensionList = {
  supported: true,
  running: true,
  restart_needed: false,
  held: false,
  piece_bytes: 1048576,
  max_bytes: 134217728,
  extensions: [
    {
      id: "ddkjiahejlhfcafbddmgiahcphecmpfh", name: "uBlock Origin Lite", version: "2026.1124.1811",
      description: "An efficient content blocker.", enabled: true, origin: "crx", source: "chrome_web_store", verified: true, manifest_version: 3,
      assessment: { blockers: [], sites: { kind: "all" }, files: false, warnings: ["web_request", "active_tab", "scripting"], other: ["alarms", "storage"], optional: [], old_manifest: false, overrides_pages: false },
      options_page: "dashboard.html", popup_page: "popup.html", icon: null, installed_at: 1, updated_at: 1, problem: null, pinned: true,
      store_url: "https://chromewebstore.google.com/detail/ddkjiahejlhfcafbddmgiahcphecmpfh", homepage_url: "https://github.com/uBlockOrigin/uBOL-home",
    },
    {
      id: "aaaabbbbccccddddeeeeffffgggghhhh", name: "Notes helper", version: "1.0",
      description: "", enabled: false, origin: "zip", source: "", verified: false, manifest_version: 3,
      assessment: { blockers: [], sites: { kind: "listed", hosts: ["*.example.com", "mail.example"] }, files: false, warnings: ["tabs"], other: ["storage"], optional: ["history"], optional_warnings: ["history"], old_manifest: false, overrides_pages: false },
      options_page: null, popup_page: null, icon: null, installed_at: 1, updated_at: 1, problem: null, pinned: false,
      store_url: null, homepage_url: null,
    },
  ],
};
const extensionOffer = {
  ticket: "feedfacefeedfacefeedfacefeedface", id: "eimadpbcbfnmbkopoojfekhnkhdbieeh", name: "Dark Reader", description: "Dark mode for every website.",
  version: "4.9.135", manifest_version: 3, origin: "crx", source: "chrome_web_store", verified: true, files: 88, bytes: 3217641, icon: null,
  assessment: { blockers: [], sites: { kind: "all" }, files: false, warnings: ["tabs", "scripting"], other: ["alarms", "storage"], optional: [], old_manifest: false, overrides_pages: false },
  replaces: null,
};

const defaults = {
  "chrome.ready": { ...snapshot, extension_icons: { ddkjiahejlhfcafbddmgiahcphecmpfh: extensionIcon } },
  "page.init": {
    ui: { theme: "dark", accent: "violet", density: "comfortable", lang: "en" },
    profile: { id: "default", name: "Personal", color: "#7c5cff" },
    version: "0.1.0",
    platform: "windows",
    private: false,
    section: "",
    tab: 1,
    onboarding_completed: true,
  },
  "omnibox.query": {
    items: [
      { type: "search", title: "rust", query: "rust", engine: "DuckDuckGo", detail: "" },
      { type: "history", title: "Rust Programming Language", url: "https://www.rust-lang.org/", detail: "www.rust-lang.org" },
      { type: "bookmark", title: "docs.rs", url: "https://docs.rs/", detail: "docs.rs" },
      { type: "tab", title: "Rust forum", detail: "users.rust-lang.org", tab_id: 9 },
    ],
    autocomplete: "rust-lang.org",
  },
  "tabs.list": { tabs: snapshot.tabs, active: 2, closed_count: 2, views: 3 },
  "tabs.zoom": { zoom: 1.1 },
  "tabs.bookmark": { id: 55, parent_id: 1, title: "Rust Programming Language", url: "https://www.rust-lang.org/learn", created: true },
  "bookmarks.folders": [
    { id: 1, title: "Bookmarks bar", depth: 0 },
    { id: 11, title: "Work", depth: 1 },
    { id: 2, title: "Other bookmarks", depth: 0 },
  ],
  "bookmarks.children": [
    { id: 20, title: "Tracker", url: "https://tracker.example/", is_folder: false, favicon: null },
    { id: 21, title: "Wiki", url: "https://wiki.example/", is_folder: false, favicon: null },
  ],
  "bookmarks.item": { id: 20, parent_id: 11, position: 0, is_folder: false, title: "Tracker", url: "https://tracker.example/", created_at: 1 },
  "proxy.state": {
    editor: {
      http: { port: 8080, anonymous: ["link_unencrypted", "operator_sees_destinations"], authenticated: ["link_unencrypted", "credentials_cleartext", "operator_sees_destinations"] },
      https: { port: 443, anonymous: ["link_encrypted", "operator_sees_destinations"], authenticated: ["link_encrypted", "operator_sees_destinations"] },
      socks5: { port: 1080, anonymous: ["link_unencrypted", "operator_sees_destinations"], authenticated: ["link_unencrypted", "credentials_cleartext", "operator_sees_destinations"] },
    },
    replacements: { ids: [7, 8, 9], usable: 2, recommended: 7 },
    mode: "fixed",
    active_id: 7,
    current_id: 7,
    kill_switch: true,
    engine: "auto",
    bypass_lan: true,
    pac_url: "",
    check_url: "https://www.cloudflare.com/cdn-cgi/trace",
    rotation: { pool: { kind: "all" }, strategy: "round_robin", interval_secs: 600, schedule: ["08:30"], on_failure: true, every_connections: 0, sticky_per_site: false, skip_unhealthy: true },
    failover: { enabled: true, backups: [8], use_group: true, failure_threshold: 2, retest_secs: 60, return_to_primary: true },
    label: "Frankfurt 1",
    label_kind: "proxy",
    pool_size: 0,
    status: "ok",
    failed_over: false,
    blocked: false,
    direct_fallback: false,
    pool: [7, 8, 9],
    open_connections: 4,
    direct_traffic: { connections: 2, failures: 0, bytes_up: 2048, bytes_down: 40960 },
    gateway: { running: true, wanted: true, port: 28884 },
    restart_pending: false,
    vault: { description: "Windows Data Protection API (DPAPI), bound to your Windows account", persistent: true },
    groups: ["EU"],
    proxies: [
      { id: 7, enabled: true, name: "Frankfurt 1", kind: "http", host: "203.0.113.10", port: 8080, username: "alice", has_password: true, favorite: true, group: "EU", notes: "", position: 1, created_at: 1, updated_at: 1, last_check: { checked_at: Date.now() - 120000, ok: true, status: "ok", connect_ms: 31, tunnel_ms: 62, latency_ms: 84, total_ms: 190, external_ip: "203.0.113.10", country: "DE", source: "www.cloudflare.com", error: null }, reliability: { ok: 19, total: 20 }, reliability_percent: 95, down: false, error: null, password_unreadable: false, checking: false, safety: ["link_unencrypted", "credentials_cleartext", "operator_sees_destinations"], is_key: false, detail: "", traffic: { connections: 12, failures: 0, bytes_up: 10240, bytes_down: 1048576 } },
      { id: 8, enabled: true, name: "Amsterdam SOCKS", kind: "socks5", host: "198.51.100.4", port: 1080, username: "", has_password: false, favorite: false, group: "EU", notes: "", position: 2, created_at: 1, updated_at: 1, last_check: { checked_at: Date.now() - 3600000, ok: true, status: "ok", connect_ms: 40, tunnel_ms: 90, latency_ms: 131, total_ms: 260, external_ip: "198.51.100.4", country: "NL", source: "www.cloudflare.com", error: null }, reliability: { ok: 12, total: 20 }, reliability_percent: 60, down: false, error: null, password_unreadable: false, checking: false, traffic: { connections: 0, failures: 0, bytes_up: 0, bytes_down: 0 } },
      { id: 9, enabled: true, name: "Backup", kind: "https", host: "proxy.example", port: 443, username: "bob", has_password: true, favorite: false, group: "", notes: "", position: 3, created_at: 1, updated_at: 1, last_check: { checked_at: Date.now() - 60000, ok: false, status: "auth_failed", connect_ms: null, tunnel_ms: null, latency_ms: null, total_ms: 80, external_ip: null, country: null, source: "www.cloudflare.com", error: "the proxy rejected the user name or password" }, reliability: { ok: 0, total: 4 }, reliability_percent: 0, down: true, error: "the proxy rejected the user name or password", password_unreadable: false, checking: false, traffic: { connections: 0, failures: 3, bytes_up: 0, bytes_down: 0 } },
    ],
    rules: [
      { id: 1, position: 1, pattern: "work.example", action: "proxy", proxy_id: 8, enabled: true, note: "office" },
      { id: 2, position: 2, pattern: "*.ads.example\ntracker.example", action: "block", proxy_id: null, enabled: true, note: "" },
      { id: 3, position: 3, pattern: "192.168.0.0/16", action: "direct", proxy_id: null, enabled: false, note: "" },
    ],
  },
  "proxy.key_preview": {
    subscription: false,
    total: 1,
    usable: 1,
    needs_consent: 0,
    keys: [
      { line: 1, ok: true, name: "Frankfurt", host: "198.51.100.7", port: 443, summary: "REALITY + Vision", notes: ["link_encrypted", "vless_tls_fingerprint", "operator_sees_destinations"] },
    ],
  },
  "proxy.key_add": { added: 1, updated: 0, existing: 0, rejected: 0, ids: [12] },
  "proxy.set_enabled": { changed: 1 },
  "proxy.key_fetch": { text: "dmxlc3M6Ly9h", unprotected: false },
  "downloads.list": [
    { id: 1, url: "https://example.com/setup.exe", path: "C:\\Users\\me\\Downloads\\setup.exe", mime: "", total_bytes: 1048576, received_bytes: 524288, state: "in_progress", danger: "executable", error: null, started_at: 1, ended_at: null },
    { id: 2, url: "https://example.com/report.pdf", path: "C:\\Users\\me\\Downloads\\report.pdf", mime: "application/pdf", total_bytes: 20480, received_bytes: 20480, state: "completed", danger: "safe", error: null, started_at: 1, ended_at: 2 },
  ],
  "privacy.lists": {
    fetching: false,
    lists: [
      { id: "easylist", name: "EasyList", url: "https://easylist.to/easylist/easylist.txt", enabled: true, updated_ms: Date.now() - 3600000, rules: 71234, error: null },
      { id: "ruadlist", name: "RuAdList", url: "https://easylist-downloads.adblockplus.org/advblock.txt", enabled: true, updated_ms: 0, rules: 0, error: "the server answered with status 503" },
      { id: "easyprivacy", name: "EasyPrivacy", url: "https://easylist.to/easylist/easyprivacy.txt", enabled: false, updated_ms: 0, rules: 0, error: null },
    ],
  },
  "privacy.state": {
    adblock_enabled: true,
    tracking_prevention: "balanced",
    webrtc_policy: "auto",
    block_notification_requests: false,
    clear_on_exit: { history: false, downloads: false, cookies: true, cache: false },
    filter: { builtin: 125, total: 127, custom_rules: "ads.example.com\n||tracker.example^", active: true },
    counters: { webviews_created: 5, tabs_slept: 2, tabs_discarded: 1, blocked_requests: 14, tabs_created: 3 },
    diagnostics: { proxy_mode: "fixed", is_proxied: true, kill_switch: true, dns: "proxy", gateway: true },
    private: false,
    stores: { open: 1, unused: 2 },
    sites_off: ["news.example"],
    permissions: [
      { origin: "https://meet.example", kind: "camera", allow: true, updated_at: 1 },
      { origin: "https://maps.example", kind: "geolocation", allow: false, updated_at: 2 },
    ],
  },
  "privacy.site_state": { host: "www.rust-lang.org", origin: "https://www.rust-lang.org", private: false, permissions: [], security: "secure", protection: true, blocked: 3, tracking_level: "balanced", adblock_enabled: true, route: { kind: "proxy", why: null, name: "Frankfurt 1" } },
  "privacy.permissions_query": { items: [], total: 0, allowed: 0, blocked: 0 },
  "privacy.permission_set": { origin: "https://discord.com", kind: "microphone", allow: true },
  "privacy.permissions_clear": { removed: 0 },
  "profiles.list": {
    profiles: [
      { id: "default", name: "Personal", color: "#7c5cff", running: true },
      { id: "work-1a2b", name: "Work", color: "#3b82f6", running: false },
    ],
    current: "default",
    colors: ["#7c5cff", "#3b82f6"],
  },
  "history.top_sites": [
    { url: "https://github.com/", title: "GitHub", host: "github.com", visits: 42, favicon: null },
    { url: "https://docs.rs/", title: "Docs.rs", host: "docs.rs", visits: 17, favicon: null },
    { url: "https://пример.рф/", title: "Пример", host: "пример.рф", visits: 5, favicon: null },
  ],
  "newtab.sites": [
    { id: 1, title: "GitHub", url: "https://github.com/", host: "github.com", position: 1, favicon: null },
    { id: 2, title: "Docs.rs", url: "https://docs.rs/", host: "docs.rs", position: 2, favicon: null },
    { id: 3, title: "Пример", url: "https://пример.рф/", host: "пример.рф", position: 3, favicon: null },
  ],
  "newtab.widgets": { widgets: [], city: "" },
  "newtab.add_site": { id: 4, title: "Example", url: "https://example.com/", host: "example.com", position: 4, favicon: null },
  "newtab.update_site": { updated: true },
  "newtab.delete_site": { deleted: true },
  "onboarding.state": {
    completed: false,
    theme: "system",
    proxy_mode: "direct",
    proxy_active_id: null,
    proxy_kill_switch: true,
    proxy_failover_enabled: true,
    proxy_engine: "auto",
    notify_proxy_issues: true,
    proxy_connect_on_start: true,
    proxies: [
      { id: 7, name: "Frankfurt 1", kind: "http" },
      { id: 12, name: "Germany", kind: "vless" },
    ],
  },
  "onboarding.apply": { restart_required: false },
  "settings.get": {
    values: {
      link_peek: true, link_peek_key: "shift", smart_selection: true,
      onboarding_completed: true, notify_proxy_issues: true, proxy_connect_on_start: true,
      startup_mode: "restore_session", minimize_to_tray: false, homepage: "velocity://newtab", show_home_button: false, search_engine: "duckduckgo",
      custom_search_url: "", language: "auto", theme: "dark", website_theme: "native", accent: "violet", show_bookmarks_bar: true,
      native_window_frame: false, density: "comfortable",
      ui_animations: true, tab_animations: true, popup_animations: true, page_animations: true,
      floating_tabs: true, translucent_surfaces: true,
      ui_font_size: "medium", corner_style: "rounded", tinted_chrome: false, tab_close_buttons: "hover",
      thin_scrollbars: true, menu_icons: true, newtab_background: "glow", newtab_clock: true,
      tab_sleep_minutes: 15, tab_discard_minutes: 120,
      prefetch_site_icons: false, preload_new_tab: true, confirm_close_multiple: true, new_tab_next_to_current: true, download_dir: "",
      ask_download_location: false, tracking_prevention: "balanced", adblock_enabled: true, webrtc_policy: "auto",
      password_autosave: false, general_autofill: false, password_autofill: true, password_offer_save: true, password_suggest: true, password_never_save: ["http://old.example"], block_notification_requests: false,
      clear_on_exit: { history: false, downloads: false, cookies: false, cache: false },
      hardware_acceleration: true, devtools_enabled: false, file_urls_enabled: false,
      update_notifications_enabled: true,
      crash_reports_ask: true,
      default_browser_prompt: true,
      notify_on_download_start: true,
      translate_offer: true, translate_target: "", translate_never: ["de"],
    },
    defaults: {},
    restart_keys: ["native_window_frame", "hardware_acceleration"],
    restart_pending: false,
    accents: ["violet", "blue", "cyan", "emerald", "amber", "rose", "arctic"],
    languages: ["auto", "en", "ru"],
    search_engines: [{ id: "duckduckgo", name: "DuckDuckGo" }, { id: "google", name: "Google" }],
    download_dir: "C:\\Users\\me\\Downloads",
    language: "en",
    translate_system: "ru",
  },
  "update.state": { current: "0.1.6", latest: "0.1.6", newer: false, notes: "", url: "", installable: false, error: null },
  "update.check": { current: "0.1.6", latest: "0.1.6", newer: false, notes: "", url: "", installable: false, error: null },
  // As on a system where the default browser cannot be chosen: the section
  // is hidden. Tests of it override this.
  "settings.default_browser": { supported: false, is_default: null },
  "settings.make_default_browser": { opened: true },
  "migration.sources": {
    sources: [
      { id: "a1b2c3d4e5f60718", browser: "Google Chrome", profile: "Мария", sole: false, bookmarks: true, history: true, cookies: true },
      { id: "0f1e2d3c4b5a6978", browser: "Google Chrome", profile: "Work", sole: false, bookmarks: false, history: true, cookies: false },
      { id: "1122334455667788", browser: "Mozilla Firefox", profile: "default-release", sole: true, bookmarks: true, history: true, cookies: true },
    ],
  },
  "migration.run": {
    browser: "Google Chrome",
    profile: "Мария",
    bookmarks: { imported: 124, on_bar: 18, folders: 12, already_present: 3, skipped: 2, truncated: false, folder_id: 77, folder: "Imported from Chrome — Мария", folder_on_bar: false },
    history: { imported: 5310, already_present: 40, skipped: 7, truncated: true, limit: 20000 },
    cookies: { imported: 812, app_bound: 0, unreadable: 0, skipped: 3, truncated: false, error: null, unsupported: false },
  },
  "migration.import_cookies_file": { imported: 12, app_bound: 0, unreadable: 0, skipped: 1, truncated: false, error: null, unsupported: false },
  "extensions.take_offer": { id: null },
  "extensions.list": extensionList,
  "extensions.set_enabled": extensionList,
  "extensions.remove": extensionList,
  "extensions.install": { ...extensionList, installed: "ddkjiahejlhfcafbddmgiahcphecmpfh" },
  "extensions.fetch": extensionOffer,
  "extensions.upload_begin": { upload: "0123456789abcdef0123456789abcdef", piece_bytes: 1048576 },
  "extensions.upload_piece": { received: 1 },
  "extensions.upload_end": extensionOffer,
  // The window of an extension opens (the host answers null), or fails.
  "extensions.popup": null,
  "extensions.pin": { pinned: true },
  "history.stats": { urls: 2, visits: 3 },
  "history.query": [
    { visit_id: 31, stamp: "visit-31", url_id: 1, url: "https://www.rust-lang.org/learn", title: "Learn Rust", host: "www.rust-lang.org", visit_time: Date.now() - 60000, favicon: null },
    { visit_id: 30, stamp: "visit-30", url_id: 2, url: "https://docs.rs/", title: "Docs.rs", host: "docs.rs", visit_time: Date.now() - 3600000, favicon: null },
    { visit_id: 29, stamp: "visit-29", url_id: 1, url: "https://www.rust-lang.org/learn", title: "Learn Rust", host: "www.rust-lang.org", visit_time: Date.now() - 2 * 86400000, favicon: null },
  ],
  "bookmarks.tree": [
    { id: 1, parent_id: null, position: 0, is_folder: true, title: "Bookmarks bar", url: null, created_at: 1, children: [
      { id: 10, parent_id: 1, position: 0, is_folder: false, title: "Docs", url: "https://docs.rs/", created_at: 1, children: [] },
      { id: 11, parent_id: 1, position: 1, is_folder: true, title: "Work", url: null, created_at: 1, children: [
        { id: 20, parent_id: 11, position: 0, is_folder: false, title: "Tracker", url: "https://tracker.example/", created_at: 1, children: [] },
      ] },
    ] },
    { id: 2, parent_id: null, position: 1, is_folder: true, title: "Other bookmarks", url: null, created_at: 1, children: [] },
  ],
  "bookmarks.search": [{ id: 20, parent_id: 11, position: 0, is_folder: false, title: "Tracker", url: "https://tracker.example/", created_at: 1 }],
  "bookmarks.export": { html: "<!DOCTYPE NETSCAPE-Bookmark-file-1>" },
  "perf.snapshot": {
    tab_report: {
      live: 3, asleep: 0, unloaded: 1,
      rows: snapshot.tabs.map(({ id, title, url, state }) => ({ id, title, url, state, can_unload: id === 1 || id === 3 })),
    },
    uptime_ms: 754000,
    timeline: {
      revision: [5, 2],
      scale_ms: 644,
      startup: [
        { name: "storage_ready", at_ms: 11 }, { name: "window_visible", at_ms: 41 }, { name: "chrome_view_created", at_ms: 357 },
        { name: "first_tab_created", at_ms: 470 }, { name: "chrome_ready", at_ms: 644 },
      ],
      navigations: [{ host: "broken.example", duration_ms: 3000, success: false, finished_at: 2 }, { host: "www.rust-lang.org", duration_ms: 412, success: true, finished_at: 1 }],
    },
    counters: { webviews_created: 5, webview_create_avg_ms: 137.7, webview_create_max_ms: 320.7, prepared_views_used: 2, prepared_view_avg_ms: 3.4, tab_switches: 12, tab_switch_avg_ms: 6.2, tab_switch_max_ms: 14.8, tabs_slept: 2, tabs_discarded: 1, tabs_unloaded_for_memory: 0, blocked_requests: 14, tabs_created: 3 },
    process: { pid: 1380, cpu_ms: 406, private_bytes: 6807552, working_set: 31907840 },
    engine_summary: {
      working_set: 280748032, private_bytes: 107712512,
      roles: {
        browser: { count: 1, working_set: 162148352, private_bytes: 63889408 },
        renderer: { count: 1, working_set: 67207168, private_bytes: 27688960 },
        gpu: { count: 1, working_set: 51392512, private_bytes: 16134144 },
      },
    },
    engine_processes: [
      { pid: 6964, name: "velocity.exe", kind: "browser", cpu_ms: 1843, private_bytes: 63889408, working_set: 162148352 },
      { pid: 1680, name: "velocity.exe", kind: "renderer", cpu_ms: 171, private_bytes: 27688960, working_set: 67207168 },
      { pid: 8984, name: "velocity.exe", kind: "gpu", cpu_ms: 218, private_bytes: 16134144, working_set: 51392512 },
    ],
    database: { jobs: 124, busy_micros: 18430, max_micros: 2927, slow_jobs: 0 },
    tabs: 4,
    views: 3,
    system_memory: { total_mb: 16252, available_mb: 7311, short: false },
    // As a laptop's DXGI lists them: the integrated adapter first.
    gpu: {
      acceleration: true,
      engine_accelerated: true,
      failures: 0,
      adapters: [
        { name: "Intel(R) UHD Graphics 770", vendor: "intel", vendor_id: 32902, device_id: 18048, dedicated_memory: 134217728, shared_memory: 17045651456, software: false, primary: true },
        { name: "NVIDIA GeForce RTX 4060 Laptop GPU", vendor: "nvidia", vendor_id: 4318, device_id: 10400, dedicated_memory: 8321499136, shared_memory: 17045651456, software: false, primary: false },
        { name: "Microsoft Basic Render Driver", vendor: "microsoft", vendor_id: 5140, device_id: 140, dedicated_memory: 0, shared_memory: 17045651456, software: true, primary: false },
      ],
    },
  },
  // The error report as the host would send it (made from its log).
  "report.preview": {
    title: "Сбой Velocity 0.1.53: index out of bounds",
    text: "Отчёт об ошибке из Velocity Browser.\n\n| | |\n| --- | --- |\n| Версия | 0.1.53 |\n\n**Сбой**\n\n```text\nPANIC thread=main at src/browser/window.rs:1234:5: index out of bounds\n```\n",
    relay: true,
  },
  "report.send": { sent: true, issue: "https://github.com/Roskud/Browser-velocity/issues/7" },
  // Saved passwords, as the host lists them: never the password itself.
  "passwords.list": {
    passwords: [
      { id: 1, site: "https://forum.example:8443", username: "", created_ms: 1700000000000 },
      { id: 2, site: "https://shop.example", username: "carol", created_ms: 1700000000000 },
      { id: 3, site: "https://www.example.com", username: "alice", created_ms: 1700000000000 },
    ],
    persistent: true,
  },
  // What an import of a CSV export answers: counts, and the rows skipped with why.
  "passwords.import": {
    imported: 2,
    duplicates: 1,
    skipped: [
      { line: 4, reason: "bad_address" },
      { line: 9, reason: "empty_password" },
    ],
    not_read: 0,
  },
  "passwords.reveal": { password: "hunter2" },
  "passwords.delete": { deleted: true },
  "passwords.clear": { removed: 3 },
  "app.info": {
    name: "Velocity Browser", version: "0.1.0", engine: "Chromium (CEF)", engine_version: "158.0.8127.108",
    os: "Windows 11", os_build: 26100, profile: { id: "default", name: "Personal" }, data_dir: "C:\\Users\\me\\AppData\\Local\\Velocity Browser",
    profile_dir: "C:\\Users\\me\\AppData\\Local\\Velocity Browser\\profiles\\default",
    vault: "Windows Data Protection API (DPAPI), bound to your Windows account", vault_persistent: true,
    network: "gateway", restart_pending: false, build: "release", target: "x86_64",
  },
  "error.info": { route: { kind: "proxy", why: null, name: "Frankfurt 1" }, via_proxy: true, problem: null, kill_switch_active: true, restart_needed: false, http_fallback: null },
};

/**
 * Installs the mock host. `overrides` maps command names to fixture values
 * (JSON) that replace the defaults; `{ __error: {code, message} }` makes a
 * command fail.
 */
async function installMockHost(page, overrides = {}) {
  const table = { ...defaults, ...overrides };
  await page.addInitScript((fixtures) => {
    const mock = {
      calls: [],
      token: null,
      fixtures,
      emit(event, data) {
        if (!mock.token) throw new Error("the document has not contacted the host yet");
        window["__vb_" + mock.token]({ event, data });
      },
      count(cmd) {
        return mock.calls.filter((call) => call.cmd === cmd).length;
      },
      last(cmd) {
        const matches = mock.calls.filter((call) => call.cmd === cmd);
        return matches.length ? matches[matches.length - 1].args : undefined;
      },
    };
    window.__mock = mock;
    window.ipc = {
      postMessage(text) {
        const message = JSON.parse(text);
        mock.token = message.t;
        mock.calls.push({ cmd: message.cmd, args: message.args });
        let stored = mock.fixtures[message.cmd];
        if (message.cmd === "bookmarks.children" && Array.isArray(stored) && message.args.offset != null) {
          const from = message.args.offset;
          const end = from + 64;
          stored = { items: stored.slice(from, end), next_offset: end < stored.length ? end : null, icons: {} };
        }
        if (message.cmd === "proxy.state" && message.args.quick && stored?.proxies) {
          const s = stored;
          const all = s.proxies.map(p => ({ ...p, selected: s.mode === "fixed" && s.active_id === p.id,
            expire: (s.subscriptions || []).find(sub => sub.id === p.subscription_id)?.expire }));
          const choices = all.filter(p => p.enabled !== false).sort((a, b) => Number(b.favorite) - Number(a.favorite));
          const favorites = choices.filter(p => p.favorite);
          const others = choices.filter(p => !p.favorite).slice(0, Math.max(0, 12 - favorites.length));
          const active = all.find(p => p.selected);
          if (active && !favorites.includes(active) && !others.includes(active)) (active.favorite ? favorites : others).push(active);
          stored = {
            ...s, choices, favorites, others, current: all.find(p => p.id === s.current_id),
            can_rotate: all.length > 1, pool_count: s.pool?.length || 0,
            protected: s.kill_switch && ["fixed", "rotation"].includes(s.mode) && !["restart", "fallback"].includes(s.status),
            remaining: all.length - favorites.length - others.length,
            rule_name: all.find(p => p.id === s.site?.rule?.proxy_id)?.name,
          };
        }
        // Derive the visible folder and editor choices from the test library.
        if ((message.cmd === "bookmarks.view" && stored === undefined) ||
            (message.cmd === "bookmarks.folders" && "exclude" in message.args)) {
          const folders = [];
          const roots = mock.fixtures["bookmarks.tree"];
          const pages = new Map();
          const visit = (nodes, path) => {
            for (const node of nodes) {
              if (!node.is_folder || node.id === message.args.exclude) continue;
              const entry = { id: node.id, title: node.title, depth: path.length };
              folders.push(entry);
              const items = (node.children || []).map(({ children, ...row }) => ({ ...row, child_count: children?.length || 0 }));
              if (node.id === 1 && roots[1]?.children?.length) {
                items.push({ id: 2, is_folder: true, child_count: roots[1].children.length });
              }
              pages.set(node.id, { path: [...path, entry], items });
              visit(node.children || [], [...path, entry]);
            }
          };
          visit(roots, []);
          stored = message.cmd === "bookmarks.view" ? pages.get(message.args.id) || pages.get(1) : folders;
        }
        if (message.cmd === "bookmarks.search" && message.args.grouped && Array.isArray(stored)) {
          stored = { items: stored };
        }
        if ((message.cmd === "bookmarks.view" || message.cmd === "bookmarks.search") && stored?.items) {
          const icons = { ...stored.icons };
          const items = stored.items.map(row => {
            const host = row.host || (row.url ? new URL(row.url).hostname : "");
            if (host && row.favicon) icons[host] = row.favicon;
            return { ...row, host };
          });
          stored = { ...stored, items, icons };
        }
        if (message.cmd === "proxy.parse_line" && stored === undefined) {
          import("/js/lib/proxy-line.js")
            .then((mod) => {
              const receive = window["__vb_" + message.t];
              if (typeof receive === "function") {
                receive({ id: message.id, ok: true, data: { proxy: mod.parseProxyLine(message.args?.text || "") } });
              }
            })
            .catch(() => {
              const receive = window["__vb_" + message.t];
              if (typeof receive === "function") receive({ id: message.id, ok: true, data: { proxy: null } });
            });
          return;
        }
        // `{ __delay: ms, __data: answer }` answers later, like a long
        // operation of the host.
        const delay = stored && typeof stored.__delay === "number" ? stored.__delay : 0;
        const fixture = stored && stored.__delay !== undefined ? stored.__data : stored;
        // Reply asynchronously, like the real host.
        setTimeout(() => {
          const receive = window["__vb_" + message.t];
          if (typeof receive !== "function") return;
          if (fixture && fixture.__error) {
            receive({ id: message.id, ok: false, error: fixture.__error });
          } else {
            receive({ id: message.id, ok: true, data: fixture === undefined ? null : fixture });
          }
        }, delay);
      },
    };
  }, table);
}

/** Collects console errors and CSP / page errors of a page. */
function collectErrors(page) {
  const errors = [];
  page.on("pageerror", (error) => errors.push(`pageerror: ${error.message}`));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`console: ${message.text()}`);
  });
  return errors;
}

module.exports = { installMockHost, collectErrors, snapshot, defaults, extensionList, extensionOffer, extensionIcon, extensionsMenu };
