// velocity://privacy - protection, browsing data, permissions, leak checks.
//
// The diagnostics on this page are run by the page itself, inside the web
// engine, so they show what a web site would see from this browser - not
// what the host process could find out by other means.

import { call, on } from "../lib/bridge.js";
import { h, icon, mount } from "../lib/dom.js";
import { t, tn, has } from "../lib/i18n.js";
import { formatNumber, relativeTime } from "../lib/format.js";
import {
  initPage,
  sidebar,
  section,
  row,
  toggle,
  select,
  confirmDialog,
  emptyState,
  notice,
  showError,
  errorText,
  toast,
  openUrl,
} from "../lib/page.js";

const info = await initPage("page.privacy");

const SECTIONS = ["protection", "data", "permissions", "diagnostics"];
let current = SECTIONS.includes(info.section) ? info.section : "protection";
let state = null;
/** Results of the leak checks, kept while the page is open. */
const checks = { browser: null, direct: null, webrtc: null };
/** Permissions filter & quick-add state (actual filtering/sorting runs in Rust). */
const permUi = {
  query: "",
  kind: "",
  decision: "all",
  addSite: "",
  addKind: "microphone",
  filtered: null,
  reqSeq: 0,
};

const main = h("div.content");
const nav = sidebar(
  t("pv.sidebar"),
  [
    { id: "protection", icon: "shield", label: t("pv.nav.protection") },
    { id: "data", icon: "database", label: t("pv.nav.data") },
    { id: "permissions", icon: "lock", label: t("pv.nav.permissions") },
    { id: "diagnostics", icon: "activity", label: t("pv.nav.diagnostics") },
  ],
  current,
  (id) => {
    current = id;
    render();
  }
);
mount(document.getElementById("app"), nav.node, h("div.main", main));

async function setSetting(key, value) {
  try {
    await call("settings.set", { key, value });
  } catch (error) {
    showError(error);
  }
  await reload();
}

// ------------------------------------------------------------ filter lists --

/** What is known of one list, in words. */
let listsPollTimer = 0;
let listsLoading = false;
let reloadPromise = null;
let reloadDirty = false;
let webrtcSeq = 0;
let activeRtc = null;
let activeRtcTimer = 0;
let finishRtcWait = null;
const echoRequests = new Set();

function sameLists(a, b) {
  return a.fetching === b?.fetching && a.lists.length === b?.lists?.length &&
    a.lists.every((item, i) => {
      const old = b.lists[i];
      return item.id === old.id && item.name === old.name && item.enabled === old.enabled &&
        item.rules === old.rules && item.updated_ms === old.updated_ms && item.error === old.error;
    });
}

function stopListsPoll() {
  if (listsPollTimer) {
    clearTimeout(listsPollTimer);
    listsPollTimer = 0;
  }
}

function scheduleListsPoll() {
  stopListsPoll();
  if (document.hidden || listsLoading) return;
  listsPollTimer = setTimeout(async () => {
    listsPollTimer = 0;
    if (document.hidden || listsLoading || !state) return;
    const before = state.lists;
    listsLoading = true;
    try {
      const next = await call("privacy.lists");
      if (state.lists !== before || document.hidden) return;
      if (next && Array.isArray(next.lists) && !sameLists(next, before)) {
        state.lists = next;
        render();
      }
    } catch {
      // Background refresh failure keeps the current list state visible.
    } finally {
      listsLoading = false;
      if (state.lists?.fetching) scheduleListsPoll();
    }
  }, 4000);
}

function stopWebRtcProbe() {
  if (activeRtcTimer) {
    clearTimeout(activeRtcTimer);
    activeRtcTimer = 0;
    finishRtcWait?.();
    finishRtcWait = null;
  }
  if (activeRtc) {
    try {
      activeRtc.close();
    } catch {
      // Already closed.
    }
    activeRtc = null;
  }
}

function listNote(list) {
  if (!list.enabled) return t("pv.lists.off");
  if (list.error) return t("pv.lists.failed");
  if (!list.updated_ms) return t("pv.lists.pending");
  return t("pv.lists.state", { rules: formatNumber(list.rules), when: relativeTime(list.updated_ms) });
}

function listsSection() {
  const lists = state.lists;
  if (!lists) return null;
  // What the host answers is the lists as they are now; an answer without
  // them changes nothing shown.
  const apply = (answer) => {
    if (answer && Array.isArray(answer.lists)) state.lists = answer;
    render();
  };
  return section(
    t("pv.lists"),
    h("p.section-note", { text: t("pv.lists.note") }),
    h(
      "div.group",
      lists.lists.map((list) =>
        row(
          list.name,
          listNote(list),
          toggle(list.enabled, async (enabled) => {
            try {
              apply(await call("privacy.set_list", { id: list.id, enabled }));
            } catch (error) {
              showError(error);
            }
          })
        )
      )
    ),
    h(
      "div.tools",
      h("button.btn", {
        text: lists.fetching ? t("pv.lists.updating") : t("pv.lists.update"),
        disabled: lists.fetching,
        attrs: { "data-action": "update-lists" },
        onclick: async () => {
          try {
            apply(await call("privacy.update_lists"));
            // The fetch goes on in the host: its outcome is read again.
            scheduleListsPoll();
          } catch (error) {
            showError(error);
          }
        },
      })
    )
  );
}

// ------------------------------------------------------------- protection --

function protectionView() {
  const rules = h("textarea.textarea.mono", {
    rows: 7,
    spellcheck: false,
    placeholder: t("pv.rules.placeholder"),
    dataset: { keep: "rules" },
    attrs: { "aria-label": t("pv.rules") },
    value: state.filter.custom_rules,
  });
  const totalTile = h("div.tile-value", { text: formatNumber(state.filter.total) });
  const result = h("div.hint");
  let savingRules = false;
  return [
    h("div.page-header", h("h1", { text: t("pv.nav.protection") })),
    state.filter.active ? null : notice("", t("pv.filter.inactive")),
    h(
      "div.tiles",
      h("div.tile", h("div.tile-label", { text: t("pv.blocked_session") }), h("div.tile-value", { text: formatNumber(state.counters.blocked_requests || 0) })),
      h(
        "div.tile",
        h("div.tile-label", { text: t("pv.filter.size") }),
        totalTile,
        h("div.tile-note", { text: t("pv.filter.builtin", { n: state.filter.builtin }) })
      )
    ),
    section(
      t("pv.blocking"),
      h(
        "div.group",
        row(t("set.adblock"), t("set.adblock.desc"), toggle(state.adblock_enabled, (value) => setSetting("adblock_enabled", value))),
        row(
          t("set.tracking"),
          t("set.tracking.desc"),
          select(
            ["off", "basic", "balanced", "strict"].map((level) => [level, t(`set.tracking.${level}`)]),
            state.tracking_prevention,
            (value) => setSetting("tracking_prevention", value)
          )
        ),
        row(
          t("set.webrtc"),
          t("set.webrtc.desc"),
          select(
            [
              ["auto", t("set.webrtc.auto")],
              ["default", t("set.webrtc.default")],
              ["public_interface_only", t("set.webrtc.public")],
              ["disable_non_proxied_udp", t("set.webrtc.proxied")],
            ],
            state.webrtc_policy,
            (value) => setSetting("webrtc_policy", value)
          )
        ),
        row(t("set.notifications"), "", toggle(state.block_notification_requests, (value) => setSetting("block_notification_requests", value)))
      )
    ),
    listsSection(),
    section(
      t("pv.rules"),
      h("p.section-note", { text: t("pv.rules.note") }),
      rules,
      h(
        "div.tools",
        h("button.btn.primary", {
          text: t("common.save"),
          onclick: async (event) => {
            if (savingRules) return;
            const button = event.currentTarget;
            savingRules = true;
            button.disabled = true;
            try {
              const stats = await call("privacy.set_rules", { text: rules.value });
              result.textContent = t("pv.rules.saved", stats);
              state.filter.custom_rules = rules.value;
              state.filter.total = stats.total;
              totalTile.textContent = formatNumber(stats.total);
            } catch (error) {
              showError(error);
            } finally {
              savingRules = false;
              button.disabled = false;
            }
          },
        }),
        result
      )
    ),
    section(
      t("pv.sites_off"),
      state.sites_off.length
        ? h(
            "div.list",
            state.sites_off.map((host) =>
              h(
                "div.list-item",
                icon("globe"),
                h("div.grow", h("div.title", { text: host })),
                h("button.btn.small", {
                  text: t("pv.sites_off.on"),
                  onclick: async () => {
                    try {
                      await call("privacy.set_site_protection", { host, protect: true });
                    } catch (error) {
                      showError(error);
                    }
                    await reload();
                  },
                })
              )
            )
          )
        : h("p.section-note", { text: t("pv.sites_off.none") })
    ),
  ];
}

// ------------------------------------------------------------------- data --

const DATA_KINDS = ["history", "downloads", "cookies", "cache", "site_storage", "saved_passwords", "autofill"];
/** Kinds whose name needs a line of explanation under it. */
const DATA_HINTS = new Set(["downloads", "cookies", "site_storage"]);
// Tabs bound to a proxy keep their data in a store of their own. Stores that
// are open are cleared kind by kind like the main one; a store no tab uses
// can only be removed as a whole, which is a choice of its own.
const UNUSED_STORES = "proxy_stores";
const chosen = new Set(["cookies", "cache", UNUSED_STORES]);

/** A checkbox with a short name and, under it, a line of explanation. */
function checkRow(key, label, hint, onToggle) {
  return h(
    "label.check-row",
    h("input.check", {
      type: "checkbox",
      checked: chosen.has(key),
      onchange: (event) => {
        if (event.target.checked) chosen.add(key);
        else chosen.delete(key);
        if (onToggle) onToggle();
      },
    }),
    h("span.check-text", h("span.check-label", { text: label }), hint ? h("span.check-hint", { text: hint }) : null)
  );
}

/** What is deleted when Velocity closes, in words for a list. */
const EXIT_KINDS = { history: "pv.data.kind.history", downloads: "pv.data.kind.downloads", cookies: "pv.data.exit.cookies", cache: "pv.data.kind.cache" };

function dataView() {
  const exit = state.clear_on_exit;
  const onExit = Object.keys(EXIT_KINDS)
    .filter((key) => exit[key])
    .map((key) => t(EXIT_KINDS[key]));
  const available = state.private ? DATA_KINDS.filter(kind => kind !== "history") : DATA_KINDS;
  const unused = state.private ? 0 : state.stores.unused;
  const hasChoice = () => available.some((kind) => chosen.has(kind)) || (unused > 0 && chosen.has(UNUSED_STORES));
  const clearBtn = h("button.btn.danger", {
    text: t("pv.data.clear_now"),
    disabled: !hasChoice(),
    onclick: async () => {
      const kinds = available.filter((kind) => chosen.has(kind));
      const stores = unused > 0 && chosen.has(UNUSED_STORES);
      if (kinds.length === 0 && !stores) return;
      const names = kinds.map((kind) => t(`pv.data.kind.${kind}`));
      if (stores) names.push(t("pv.data.kind.proxy_stores", { n: unused }));
      const ok = await confirmDialog({
        title: t("pv.data.confirm.title"),
        text: t("pv.data.confirm.text", { list: names.join(", ") }),
        confirmLabel: t("pv.data.clear_now"),
        danger: true,
      });
      if (!ok) return;
      clearBtn.disabled = true;
      try {
        const request = Object.fromEntries(kinds.map((kind) => [kind, true]));
        if (stores) request[UNUSED_STORES] = true;
        const result = await call("privacy.clear_data", request);
        // A store the engine still holds open cannot be removed; say so
        // instead of reporting a clean sweep.
        if (result && result.stores_failed > 0) toast(tn("pv.data.cleared_partly", result.stores_failed), "danger");
        else toast(t("pv.data.cleared"), "ok");
      } catch (error) {
        showError(error);
      } finally {
        clearBtn.disabled = !hasChoice();
      }
      await reload();
    },
  });
  const syncClearBtn = () => {
    clearBtn.disabled = !hasChoice();
  };
  return [
    h("div.page-header", h("h1", { text: t("pv.nav.data") })),
    h("p.page-sub", { text: t("pv.data.intro") }),
    state.private ? notice("", t("pv.data.private")) : null,
    section(
      t("pv.data.clear"),
      h(
        "div.group",
        h(
          "div.row.stack",
          h(
            "div.checklist",
            available.map((kind) => checkRow(kind, t(`pv.data.${kind}`), DATA_HINTS.has(kind) ? t(`pv.data.${kind}.hint`) : "", syncClearBtn)),
            unused > 0 ? checkRow(UNUSED_STORES, tn("pv.data.unused_stores", unused), t("pv.data.unused_stores.hint"), syncClearBtn) : null
          )
        )
      ),
      state.stores.open > 0 && !state.private ? h("p.section-note", { text: tn("pv.data.open_stores", state.stores.open) }) : null,
      h("div.tools", clearBtn)
    ),
    section(
      t("set.clear.label"),
      h("p.section-note", { text: onExit.length ? t("pv.data.on_exit", { list: onExit.join(", ") }) : t("pv.data.on_exit_none") }),
      exit.cookies ? h("p.section-note", { text: t("pv.data.on_exit_stores") }) : null,
      h("button.linkish", { text: t("pv.data.open_settings"), onclick: (event) => openUrl("velocity://settings/privacy", event) })
    ),
  ];
}

// ------------------------------------------------------------ permissions --

const DEFAULT_MANAGEABLE_PERMS = [
  "microphone",
  "camera",
  "notifications",
  "geolocation",
  "clipboard_read",
  "automatic_downloads",
  "midi",
  "protected_media",
];

function permissionLabel(kind) {
  return t(has(`permission.kind.${kind}`) ? `permission.kind.${kind}` : "permission.kind.other");
}

let permFilterTimer = 0;

async function refreshFilteredPermissions() {
  const seq = ++permUi.reqSeq;
  const args = { query: permUi.query };
  if (permUi.kind) args.kind = permUi.kind;
  if (permUi.decision === "allow") args.allow = true;
  else if (permUi.decision === "block") args.allow = false;
  try {
    const res = await call("privacy.permissions_query", args);
    if (seq !== permUi.reqSeq) return;
    permUi.filtered = Array.isArray(res?.items) ? res.items : [];
    const holder = main.querySelector(".perm-results");
    if (holder) mount(holder, permissionsResultsNode());
    const live = main.querySelector(".perm-count");
    if (live) live.textContent = t("pv.perm.results", { count: permUi.filtered.length });
  } catch (error) {
    if (seq === permUi.reqSeq) showError(error);
  }
}

function schedulePermissionFilter() {
  ++permUi.reqSeq;
  clearTimeout(permFilterTimer);
  permFilterTimer = setTimeout(() => refreshFilteredPermissions(), 100);
}

let permissionSaving = false;
async function editDecision(trigger, item, forget) {
  if (permissionSaving) return;
  permissionSaving = true;
  const row = trigger.closest("tr");
  const index = row.sectionRowIndex;
  const { origin, kind } = item;
  try {
    if (forget) await call("privacy.permission_remove", { origin, kind });
    else await call("privacy.permission_set", { origin, kind, allow: !item.allow });
    const restore = row.contains(document.activeElement);
    await reload();
    if (!restore || current !== "permissions" || (document.activeElement !== document.body && document.activeElement !== trigger)) return;
    const rows = main.querySelectorAll(".perm-table tbody tr");
    const same = Array.from(rows).find(r => r.dataset.origin === origin && r.dataset.kind === kind);
    const target = same || rows[Math.min(index, rows.length - 1)];
    (target?.querySelector("button") || main.querySelector(".perm-search"))?.focus({ preventScroll: true });
  } catch (error) {
    showError(error);
  } finally {
    permissionSaving = false;
  }
}

function permissionsResultsNode() {
  if (state.private) return h("div");
  const all = state.permissions || [];
  const items = permUi.filtered ?? all;
  if (!all.length) {
    return emptyState("lock", t("pv.perm.empty.title"), t("pv.perm.empty.text"));
  }
  if (!items.length) {
    return h("p.section-note.perm-no-matches", { text: t("pv.perm.no_matches") });
  }
  return h(
    "div.table-wrap",
    h(
      "table.table.perm-table",
      h("thead", h("tr", h("th", { text: t("pv.perm.site") }), h("th", { text: t("pv.perm.what") }), h("th", { text: t("pv.perm.decision") }), h("th.tight"))),
      h(
        "tbody",
        items.map((item) =>
          h(
            "tr",
            { dataset: { origin: item.origin, kind: item.kind } },
            // A secure site is named without its scheme, like in the
            // address bar; "http://" stays as a warning.
            h("td.perm-site", { text: item.origin.replace(/^https:\/\//, ""), title: item.origin }),
            h("td", { text: permissionLabel(item.kind) }),
            h("td", h("span.badge", { class: item.allow ? "ok" : "danger", text: t(item.allow ? "pv.perm.allowed" : "pv.perm.blocked") })),
            h(
              "td.tight",
              h(
                "div.perm-actions",
                !state.private && item.kind !== "other" && !item.kind.startsWith("external:")
                  ? h("button.btn.small", {
                      text: t(item.allow ? "pv.perm.block" : "pv.perm.allow"),
                      attrs: { "aria-label": [t(item.allow ? "pv.perm.block" : "pv.perm.allow"), permissionLabel(item.kind), item.origin].join(" · ") },
                      onclick: event => editDecision(event.currentTarget, item, false),
                    })
                  : null,
                h("button.btn.small", {
                  text: t("pv.perm.forget"),
                  title: t("pv.perm.forget.hint"),
                  attrs: { "aria-label": [t("pv.perm.forget"), permissionLabel(item.kind), item.origin].join(" · ") },
                  onclick: event => editDecision(event.currentTarget, item, true),
                })
              )
            )
          )
        )
      )
    )
  );
}

function permissionsView() {
  const manageable = Array.isArray(state.manageable_permissions) && state.manageable_permissions.length
    ? state.manageable_permissions
    : DEFAULT_MANAGEABLE_PERMS;
  const total = state.private ? 0 : (state.permissions || []).length;
  const kindOptions = [["", t("pv.perm.filter.all_kinds")], ...manageable.map((k) => [k, permissionLabel(k)])];
  const decisionOptions = [
    ["all", t("pv.perm.filter.all_decisions")],
    ["allow", t("pv.perm.allowed")],
    ["block", t("pv.perm.blocked")],
  ];
  const addSite = async (allow) => {
    const raw = permUi.addSite.trim();
    if (!raw) return;
    try {
      await call("privacy.permission_set", { origin: raw, kind: permUi.addKind, allow });
      permUi.addSite = "";
      const input = main.querySelector('[data-keep="perm-add-site"]');
      if (input) input.value = "";
      await reload();
    } catch (error) {
      showError(error);
    }
  };
  return [
    h("div.page-header", h("h1", { text: t("pv.nav.permissions") })),
    h("p.page-sub", { text: t("pv.perm.intro") }),
    notice("", t("pv.perm.windows_hint")),
    state.private ? notice("warn", t("pv.perm.private_note")) : null,
    !state.private
      ? section(
          t("pv.perm.add.title"),
          h(
            "div.perm-add",
            h("input.input", {
              type: "text",
              placeholder: t("pv.perm.add.site"),
              value: permUi.addSite,
              dataset: { keep: "perm-add-site" },
              oninput: (event) => {
                permUi.addSite = event.target.value;
              },
              onkeydown: (event) => {
                if (event.key === "Enter") addSite(true);
              },
            }),
            select(manageable.map((k) => [k, permissionLabel(k)]), permUi.addKind, (val) => {
              permUi.addKind = val;
            }),
            h("button.btn.primary", { text: t("pv.perm.add.allow"), onclick: () => addSite(true) }),
            h("button.btn", { text: t("pv.perm.add.block"), onclick: () => addSite(false) })
          )
        )
      : null,
    h(
      "div.perm-toolbar",
      h("input.input.perm-search", {
        type: "search",
        attrs: { "aria-label": t("pv.perm.filter.placeholder") },
        placeholder: t("pv.perm.filter.placeholder"),
        value: permUi.query,
        dataset: { keep: "perm-query" },
        oninput: (event) => {
          permUi.query = event.target.value;
          schedulePermissionFilter();
        },
      }),
      select(kindOptions, permUi.kind, (val) => {
        permUi.kind = val;
        refreshFilteredPermissions();
      }),
      select(decisionOptions, permUi.decision, (val) => {
        permUi.decision = val;
        refreshFilteredPermissions();
      }),
      total && !state.private
        ? h("button.btn.danger", {
            text: t("pv.perm.clear_all"),
            onclick: async () => {
              const ok = await confirmDialog({
                title: t("pv.perm.clear_all"),
                text: t("pv.perm.clear_all.confirm"),
                danger: true,
              });
              if (!ok) return;
              try {
                await call("privacy.permissions_clear");
                await reload();
              } catch (error) {
                showError(error);
              }
            },
          })
        : null
    ),
    h("div.perm-count.section-note", {
      attrs: { role: "status", "aria-live": "polite" },
      text: t("pv.perm.results", { count: state.private ? 0 : (permUi.filtered?.length ?? total) }),
    }),
    h("div.perm-results", permissionsResultsNode()),
  ];
}

// ------------------------------------------------------------ diagnostics --

/** Asks an address-echo service from inside the engine. */
async function echo(url) {
  const controller = new AbortController();
  echoRequests.add(controller);
  const timer = setTimeout(() => controller.abort(), 12000);
  try {
    const response = await fetch(url, { cache: "no-store", credentials: "omit", referrerPolicy: "no-referrer", signal: controller.signal });
    if (!response.ok) return { error: t("pv.diag.http_error", { status: response.status }) };
    const body = await response.json();
    return typeof body.ip === "string" ? { ip: body.ip } : { error: t("pv.diag.unusable") };
  } catch (error) {
    return { error: error.name === "AbortError" ? t("pv.diag.timeout") : t("pv.diag.unreachable") };
  } finally {
    echoRequests.delete(controller);
    clearTimeout(timer);
  }
}

async function checkBrowserAddress() {
  if (checks.browser && checks.browser.running) return;
  const probe = { running: true };
  checks.browser = probe;
  render();
  // Two endpoints of the same public service: one reachable over IPv4 only,
  // one over either protocol - an IPv6 address showing up only on the second
  // reveals an IPv6 route next to the IPv4 one.
  const [v4, any] = await Promise.all([echo("https://api.ipify.org?format=json"), echo("https://api64.ipify.org?format=json")]);
  if (checks.browser !== probe) return;
  checks.browser = { v4, any, source: "api.ipify.org" };
  render();
}

let directProbe = null;
async function checkDirectAddress() {
  if (directProbe) return;
  const mine = {};
  directProbe = mine;
  try {
    if (state.diagnostics.kill_switch) {
      const ok = await confirmDialog({
        title: t("pm.tools.direct.confirm_title"),
        text: t("pm.tools.direct.confirm"),
        confirmLabel: t("pm.tools.direct.check"),
        danger: true,
      });
      if (!ok || directProbe !== mine) return;
    }
    checks.direct = { running: true };
    if (current === "diagnostics") render();
    try {
      const result = await call("privacy.check_direct");
      if (directProbe !== mine) return;
      checks.direct = { result };
    } catch (error) {
      if (directProbe !== mine) return;
      checks.direct = { error: errorText(error) };
    }
    if (current === "diagnostics") render();
  } finally {
    if (directProbe === mine) directProbe = null;
  }
}

/** Collects the addresses WebRTC would expose to a page. */
async function checkWebRtc() {
  stopWebRtcProbe();
  const mine = ++webrtcSeq;
  checks.webrtc = { running: true };
  render();
  const found = new Map();
  let connection = null;
  try {
    connection = new RTCPeerConnection({ iceServers: [{ urls: "stun:stun.cloudflare.com:3478" }] });
    activeRtc = connection;
    connection.createDataChannel("probe");
    connection.onicecandidate = (event) => {
      if (mine !== webrtcSeq || !event.candidate || !event.candidate.candidate) return;
      // candidate:<foundation> <component> <protocol> <priority> <address> <port> typ <type> ...
      const parts = event.candidate.candidate.split(" ");
      const address = parts[4];
      const type = parts[7];
      if (address && type) found.set(`${type} ${address}`, { type, address });
    };
    await connection.setLocalDescription(await connection.createOffer());
    if (mine !== webrtcSeq) return;
    await new Promise((resolve) => {
      finishRtcWait = resolve;
      activeRtcTimer = setTimeout(() => {
        finishRtcWait = null;
        activeRtcTimer = 0;
        resolve();
      }, 3500);
    });
    if (mine !== webrtcSeq) return;
    checks.webrtc = { candidates: [...found.values()] };
  } catch (error) {
    if (mine !== webrtcSeq) return;
    // The engine's own words for it are English and technical.
    console.warn("WebRTC check:", error);
    checks.webrtc = { error: t("pv.diag.webrtc.failed") };
  } finally {
    if (mine === webrtcSeq) {
      stopWebRtcProbe();
    } else if (connection) {
      try {
        connection.close();
      } catch {
        // Already closed.
      }
    }
  }
  render();
}

function spinner() {
  return h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") }));
}

function browserResult() {
  const check = checks.browser;
  if (!check) return null;
  if (check.running) return spinner();
  const line = (label, entry) =>
    h("div.diag-line", h("span.muted", { text: label }), h("span.mono", { text: entry.ip || entry.error }));
  const v6Leak = check.any.ip && check.any.ip.includes(":") && check.v4.ip;
  return [
    h("div.diag-box", line(t("pv.diag.ipv4"), check.v4), line(t("pv.diag.any"), check.any)),
    h("div.diag-source", { text: t("pv.diag.source", { source: check.source }) }),
    v6Leak ? notice("warn", t("pv.diag.dual_stack")) : null,
  ];
}

function directResult() {
  const check = checks.direct;
  if (!check) return null;
  if (check.running) return spinner();
  if (check.error) return notice("danger", check.error);
  const result = check.result;
  if (!result.ok) {
    // The check service could not be reached directly; the host's detail
    // is English and technical.
    console.warn("direct check:", result.status, result.error);
    return notice("danger", t("pv.diag.direct_failed"));
  }
  const direct = result.external_ip;
  const browser = checks.browser && checks.browser.v4 && checks.browser.v4.ip;
  const proxied = typeof state.diagnostics.is_proxied === "boolean"
    ? state.diagnostics.is_proxied
    : ["fixed", "rotation", "pac"].includes(state.diagnostics.proxy_mode);
  let verdict = null;
  if (direct && browser && proxied) {
    verdict = direct === browser ? notice("danger", t("pv.diag.same")) : notice("ok", t("pv.diag.different"));
  } else if (direct && !browser) {
    verdict = notice("", t("pv.diag.run_browser_first"));
  }
  return [h("div.diag-box", h("div.diag-line", h("span.muted", { text: t("pv.diag.direct_ip") }), h("span.mono", { text: direct || t("pm.result.not_reported") }))), verdict];
}

function webrtcResult() {
  const check = checks.webrtc;
  if (!check) return null;
  if (check.running) return spinner();
  if (check.error) return notice("danger", check.error);
  const publicOnes = check.candidates.filter((candidate) => candidate.type === "srflx" || candidate.type === "relay");
  const local = check.candidates.filter((candidate) => candidate.type === "host");
  return [
    check.candidates.length
      ? h(
          "div.diag-box",
          check.candidates.map((candidate) =>
            h("div.diag-line", h("span.muted", { text: t(`pv.diag.rtc.${candidate.type}`) === `pv.diag.rtc.${candidate.type}` ? candidate.type : t(`pv.diag.rtc.${candidate.type}`) }), h("span.mono", { text: candidate.address }))
          )
        )
      : null,
    publicOnes.length
      ? notice("warn", t("pv.diag.rtc.exposed", { list: publicOnes.map((candidate) => candidate.address).join(", ") }))
      : notice("ok", local.length ? t("pv.diag.rtc.local_only") : t("pv.diag.rtc.nothing")),
  ];
}

function diagnosticsView() {
  const diagnostics = state.diagnostics;
  return [
    h("div.page-header", h("h1", { text: t("pv.nav.diagnostics") })),
    h("p.page-sub", { text: t("pv.diag.intro") }),
    section(
      t("pv.diag.address"),
      h("p.section-note", { text: t("pv.diag.address.note") }),
      h("div.tools", h("button.btn.primary", { text: t("pv.diag.check_browser"), onclick: checkBrowserAddress }), h("button.btn", { text: t("pm.tools.direct.check"), onclick: checkDirectAddress })),
      browserResult(),
      directResult()
    ),
    section(
      t("pv.diag.webrtc"),
      h("p.section-note", { text: t("pv.diag.webrtc.note") }),
      h("div.tools", h("button.btn", { text: t("pv.diag.webrtc.check"), onclick: checkWebRtc })),
      webrtcResult()
    ),
    section(
      t("pv.diag.dns"),
      notice(diagnostics.dns === "proxy" ? "ok" : "", t(`pv.diag.dns.${diagnostics.dns}`)),
      h("p.section-note", { text: t("pv.diag.dns.note") })
    ),
    h("p.diag-limits", { text: t("pv.diag.limits_note") }),
  ];
}

// ----------------------------------------------------------------- render --

const views = { protection: protectionView, data: dataView, permissions: permissionsView, diagnostics: diagnosticsView };

function render() {
  if (!state) return;
  const scroll = document.querySelector(".main");
  const top = scroll ? scroll.scrollTop : 0;
  const kept = new Map();
  for (const node of main.querySelectorAll("[data-keep]")) {
    let selection = null;
    try {
      if (typeof node.selectionStart === "number") selection = [node.selectionStart, node.selectionEnd];
    } catch {
      selection = null;
    }
    kept.set(node.dataset.keep, { value: node.value, focused: node === document.activeElement, selection });
  }
  mount(main, views[current]());
  for (const node of main.querySelectorAll("[data-keep]")) {
    const before = kept.get(node.dataset.keep);
    if (!before) continue;
    node.value = before.value;
    if (before.focused) {
      node.focus({ preventScroll: true });
      if (before.selection) {
        try {
          node.setSelectionRange(before.selection[0], before.selection[1]);
        } catch {
          // Not a text field with a caret.
        }
      }
    }
  }
  if (scroll) scroll.scrollTop = top;
}

function reload() {
  if (reloadPromise) {
    reloadDirty = true;
    return reloadPromise;
  }
  reloadPromise = (async () => {
    do {
      reloadDirty = false;
      try {
        const [privacy, lists] = await Promise.all([call("privacy.state"), call("privacy.lists").catch(() => null)]);
        if (!reloadDirty) {
          state = privacy;
          state.lists = lists;
          if (lists?.fetching) scheduleListsPoll();
          else stopListsPoll();
          if (current === "permissions" && (permUi.query || permUi.kind || permUi.decision !== "all")) {
            await refreshFilteredPermissions();
          } else {
            permUi.filtered = null;
          }
          render();
        }
      } catch (error) {
        if (!reloadDirty) showError(error);
      }
    } while (reloadDirty);
  })().finally(() => {
    reloadPromise = null;
  });
  return reloadPromise;
}

document.addEventListener("visibilitychange", () => {
  if (document.hidden) stopListsPoll();
  else if (state?.lists?.fetching) scheduleListsPoll();
});

window.addEventListener("pagehide", () => {
  stopListsPoll();
  for (const controller of echoRequests) controller.abort();
  if (checks.browser?.running) checks.browser = null;
  if (checks.webrtc?.running) checks.webrtc = null;
  ++webrtcSeq;
  stopWebRtcProbe();
});

window.addEventListener("pageshow", event => { if (event.persisted) reload(); });

on("settings.changed", () => reload());
await reload();
