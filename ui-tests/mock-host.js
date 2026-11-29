// A stand-in for the Rust host, installed into the page before its scripts
// run. It answers bridge requests with fixtures, records every call, and lets
// tests push host events:
//
//   await installMockHost(page, { "tabs.list": { tabs: [...] } });
//   await page.goto("/chrome.html");
//   await page.evaluate(() => window.__mock.emit("toast", { text: "hi" }));
//   const calls = await page.evaluate(() => window.__mock.calls);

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
  bookmarks_bar: [
    { id: 10, title: "Docs", url: "https://docs.rs/", is_folder: false, favicon: null },
    { id: 11, title: "Work", url: null, is_folder: true, favicon: null },
  ],
  proxy: { label: "Frankfurt 1", mode: "fixed", proxied: true, status: "ok", kill_switch: true, country: "DE", tooltip: null },
  privacy: { protection: true },
  downloads: { active: 0, progress: null },
  profile: { name: "Personal", color: "#7c5cff" },
  infobars: [],
  find: { open: false, text: "", matches: 0, active: 0, counted: false },
  overlay: null,
  favicons: {},
};

const defaults = {
  "chrome.ready": snapshot,
  "page.init": {
    ui: { theme: "dark", accent: "violet", density: "comfortable", lang: "en" },
    profile: { id: "default", name: "Personal", color: "#7c5cff" },
    version: "0.1.0",
    platform: "windows",
    private: false,
    section: "",
    tab: 1,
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
    { id: 20, title: "Tracker", url: "https://tracker.example/", is_folder: false },
    { id: 21, title: "Wiki", url: "https://wiki.example/", is_folder: false },
  ],
  "proxy.state": {
    mode: "fixed",
    active_id: 7,
    kill_switch: true,
    label: "Frankfurt 1",
    detail: "HTTP · 203.0.113.10:8080",
    status: "ok",
    rotation_pool_size: 3,
    proxies: [
      { id: 7, name: "Frankfurt 1", scheme: "http", host: "203.0.113.10", port: 8080, favorite: true, group: "EU", last_check: { ok: true, latency_ms: 84, country: "DE" } },
      { id: 8, name: "Amsterdam SOCKS", scheme: "socks5", host: "198.51.100.4", port: 1080, favorite: false, group: "EU", last_check: { ok: true, latency_ms: 131, country: "NL" } },
      { id: 9, name: "Backup", scheme: "https", host: "proxy.example", port: 443, favorite: false, group: "", last_check: { ok: false, latency_ms: 0, country: null } },
    ],
  },
  "downloads.list": [
    { id: 1, url: "https://example.com/setup.exe", path: "C:\\Users\\me\\Downloads\\setup.exe", mime: "", total_bytes: 1048576, received_bytes: 524288, state: "in_progress", danger: "executable", error: null, started_at: 1, ended_at: null },
    { id: 2, url: "https://example.com/report.pdf", path: "C:\\Users\\me\\Downloads\\report.pdf", mime: "application/pdf", total_bytes: 20480, received_bytes: 20480, state: "completed", danger: "safe", error: null, started_at: 1, ended_at: 2 },
  ],
  "privacy.site_state": { host: "www.rust-lang.org", security: "secure", protection: true, blocked: 3, tracking_level: "balanced", adblock_enabled: true, route: "Frankfurt 1" },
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
  "error.info": { route: "Frankfurt 1", via_proxy: true, proxy_error: "connection refused", kill_switch_active: true, http_fallback: null },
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
        const fixture = mock.fixtures[message.cmd];
        // Reply asynchronously, like the real host.
        setTimeout(() => {
          const receive = window["__vb_" + message.t];
          if (typeof receive !== "function") return;
          if (fixture && fixture.__error) {
            receive({ id: message.id, ok: false, error: fixture.__error });
          } else {
            receive({ id: message.id, ok: true, data: fixture === undefined ? null : fixture });
          }
        }, 0);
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

module.exports = { installMockHost, collectErrors, snapshot, defaults };
