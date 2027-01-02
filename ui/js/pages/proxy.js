// velocity://proxy - Velocity Proxy Manager.
//
// Everything shown here comes from the host (`proxy.state`); the page keeps
// no copy of its own beyond the current filter and selection. Passwords are
// write-only: they go from an input field to the host and never come back.

import { call, on, send } from "../lib/bridge.js";
import { h, icon, mount, debounce, queryParam } from "../lib/dom.js";
import { t, tn, has } from "../lib/i18n.js";
import { formatBytes, formatDate, formatDateTime, formatMs, relativeTime } from "../lib/format.js";
import {
  initPage,
  sidebar,
  section,
  row,
  toggle,
  select,
  segmented,
  dialog,
  confirmDialog,
  notice,
  emptyState,
  toast,
  showError,
  errorText,
  menuButton,
  popupMenu,
  withContextMenu,
  saveTextFile,
  pickTextFile,
} from "../lib/page.js";
import { countryRows, ruleGroups } from "../lib/route.js";
import { parseProxyLine } from "../lib/proxy-line.js";
import { PRESET_GROUPS, presetName, appendDomains, geminiSharedHosts, rulesForPresets, mergePresets } from "../lib/presets.js";

const info = await initPage("page.proxy");

// The host supplies the protocol defaults, warnings and preset catalog on first load.
let editor = null;
let presetGroups = PRESET_GROUPS;
let geminiSharedList = null;
let presetsPromise = null;
function loadPresets() {
  if (!presetsPromise) {
    presetsPromise = call("proxy.presets")
      .then((catalog) => {
        if (Array.isArray(catalog?.groups) && catalog.groups.length) {
          presetGroups = catalog.groups;
        }
        if (Array.isArray(catalog?.gemini_shared)) {
          geminiSharedList = catalog.gemini_shared;
        }
      })
      .catch(() => {})
      .then(() => presetGroups);
  }
  return presetsPromise;
}
function activePresets() {
  return presetGroups.flatMap((group) => group.presets);
}
function activePresetById(id) {
  return activePresets().find((preset) => preset.id === id) || null;
}
function activeGeminiShared(text) {
  if (!geminiSharedList) return geminiSharedHosts(text);
  const sites = new Set(String(text || "").split(/[\s,;]+/).map((s) => s.trim().toLowerCase().replace(/\.$/, "")));
  if (!sites.has("gemini.google.com")) return null;
  return geminiSharedList.filter((h) => !sites.has(h) && !sites.has("=" + h)).map((h) => "=" + h);
}
const formKinds = () => Object.keys(editor).map(kind => [kind, kind.toUpperCase()]);

let state = null;
const profilesById = new Map();
const profilePositions = new Map();
const profileRows = new Map();
let rankingsDirty = false;
const subscriptionsById = new Map();
let current = ["proxies", "rules", "rotation", "safety", "tools"].includes(info.section)
  ? info.section
  : "proxies";
const filter = { text: "", group: "", favorites: false };
const selected = new Set();
const selectedRuleIds = new Set();
let deletingRules = false;
/** Result of the last route inspection, kept across re-renders. */
let explained = null;
let explainRevision = 0;
function invalidateExplanation() {
  explainRevision++;
  explained = null;
}

const main = h("div.content.wide");
const nav = sidebar(
  t("page.proxy"),
  [
    { id: "proxies", icon: "proxy", label: t("pm.nav.proxies") },
    { id: "rules", icon: "filter", label: t("pm.nav.rules") },
    { id: "rotation", icon: "shuffle", label: t("pm.nav.rotation") },
    { id: "safety", icon: "route-lock", label: t("pm.nav.safety") },
    { id: "tools", icon: "activity", label: t("pm.nav.tools") },
  ],
  current,
  (id) => {
    current = id;
    if (rankingsDirty) reload();
    else render();
  }
);
mount(document.getElementById("app"), nav.node, h("div.main", main));

// ---------------------------------------------------------------- helpers --

function proxyById(id) {
  return profilesById.get(id) || null;
}

function endpoint(proxy) {
  const host = proxy.host.includes(":") ? `[${proxy.host}]` : proxy.host;
  return `${host}:${proxy.port}`;
}

async function setSetting(key, value) {
  try {
    await call("settings.set", { key, value });
  } catch (error) {
    showError(error);
  }
  await reload();
}

function restartButton() {
  return h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") });
}

/**
 * Text for a check status code. The host's own error text is English and
 * can be an OS string, so it is never shown.
 */
function statusText(status) {
  const key = `pm.status.${status}`;
  return has(key) ? t(key) : t("pm.status.failed");
}

/** A time span, or a dash when it was not measured. */
function msOrDash(ms) {
  return ms === null || ms === undefined ? "–" : formatMs(ms);
}

/**
 * The words of a host message as part of a sentence: "Line 3: the port
 * must be…". A leading capital (not of an abbreviation) and the final
 * full stop go.
 */
function clause(text) {
  const plain = text.replace(/\.$/, "");
  const second = plain.charAt(1);
  return second && second === second.toLocaleLowerCase() ? plain.charAt(0).toLocaleLowerCase() + plain.slice(1) : plain;
}

/** The "last check" cell of a proxy: the verdict, then what was measured and when. */
function checkCell(proxy) {
  if (proxy.checking) {
    return h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") }));
  }
  if (proxy.password_unreadable) {
    return h("div.probe.bad", icon("alert"), h("span", { text: t("pm.password_unreadable") }));
  }
  const check = proxy.last_check;
  if (!check) return h("div.probe.none", { text: t("pm.never_checked") });
  const when = relativeTime(check.checked_at);
  const whenTitle = formatDateTime(check.checked_at);
  // The reliability column is left out of a narrow window: its share is
  // here too.
  const reliability =
    proxy.reliability && proxy.reliability.total
      ? `\n${t("pm.reliability_hint", { ok: proxy.reliability.ok, total: proxy.reliability.total })}`
      : "";
  if (!check.ok) {
    const verdict = statusText(check.status);
    return h(
      "div.probe.bad",
      { title: verdict + reliability },
      icon("alert"),
      h("div", h("div.verdict", { text: verdict }), h("span.when", { text: when, title: whenTitle }))
    );
  }
  // The country is quoted from the check service, never derived here.
  const facts = [check.external_ip, check.country, when].filter(Boolean).join(" · ");
  return h(
    "div.probe.good",
    {
      title:
        t("pm.check_detail", {
          connect: msOrDash(check.connect_ms),
          tunnel: msOrDash(check.tunnel_ms),
          latency: msOrDash(check.latency_ms),
          source: check.source || "–",
        }) + reliability,
    },
    icon("check"),
    h(
      "div",
      h("div.verdict", { text: check.latency_ms === null ? t("pm.status.ok") : formatMs(check.latency_ms) }),
      h("span.when", { text: facts })
    )
  );
}

function reliabilityCell(proxy) {
  const percent = proxy.reliability_percent;
  if (percent === null || percent === undefined) return h("span.muted", { text: "–" });
  const kind = percent >= 90 ? "good" : percent >= 50 ? "fair" : "bad";
  return h(
    "div.reliability",
    { class: kind, title: t("pm.reliability_hint", { ok: proxy.reliability.ok, total: proxy.reliability.total }) },
    h("div.bar", h("span", { style: { width: `${percent}%` } })),
    h("span", { text: `${percent}%` })
  );
}

// ------------------------------------------------------------- reordering --
//
// With no search or filter on, a row is dragged above or below another, or
// moved with Alt+Up/Down when it has the focus. Favorites stay first, so a
// row moves among the rows of its own kind (favorite or not).

let draggedProxy = null;

function sameKind(a, b) {
  return !!a.favorite === !!b.favorite;
}

/** The place in the whole list `proxy` takes when put before or after `target`. */
function placeFor(proxy, target, after) {
  const from = profilePositions.get(proxy.id) ?? -1;
  let to = (profilePositions.get(target.id) ?? -1) + (after ? 1 : 0);
  if (from < to) to -= 1;
  return { from, to };
}

function moveProxy(proxy, target, after) {
  if (!proxy || !target || proxy.id === target.id || !sameKind(proxy, target)) return;
  const { from, to } = placeFor(proxy, target, after);
  if (from < 0 || from === to) return;
  mutate("proxy.move", { id: proxy.id, index: to });
}

function reorderable(row, proxy) {
  row.draggable = true;
  row.tabIndex = 0;
  row.dataset.id = proxy.id;
  row.addEventListener("dragstart", (event) => {
    if (event.target !== row) return;
    draggedProxy = proxy;
    row.classList.add("dragging");
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", proxy.name);
  });
  row.addEventListener("dragend", () => {
    draggedProxy = null;
    row.classList.remove("dragging");
    for (const node of document.querySelectorAll(".proxy-table tr.drop-before, .proxy-table tr.drop-after")) node.classList.remove("drop-before", "drop-after");
  });
  const after = (event) => {
    const box = row.getBoundingClientRect();
    return event.clientY > box.top + box.height / 2;
  };
  row.addEventListener("dragover", (event) => {
    if (!draggedProxy || draggedProxy.id === proxy.id || !sameKind(draggedProxy, proxy)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    const below = after(event);
    row.classList.toggle("drop-after", below);
    row.classList.toggle("drop-before", !below);
  });
  row.addEventListener("dragleave", (event) => {
    if (!row.contains(event.relatedTarget)) row.classList.remove("drop-before", "drop-after");
  });
  row.addEventListener("drop", (event) => {
    event.preventDefault();
    row.classList.remove("drop-before", "drop-after");
    moveProxy(draggedProxy, proxy, after(event));
  });
  row.addEventListener("keydown", (event) => {
    if (!event.altKey || (event.key !== "ArrowUp" && event.key !== "ArrowDown") || event.target !== row) return;
    event.preventDefault();
    const shown = displayedProfiles;
    const index = shown.findIndex((entry) => entry.id === proxy.id);
    const neighbour = shown[event.key === "ArrowUp" ? index - 1 : index + 1];
    if (neighbour) moveProxy(proxy, neighbour, event.key === "ArrowDown");
  });
}

// ---------------------------------------------------------- check history --

/** The result of a check, or its reliability, opens the history of the proxy's checks. */
function historyButton(proxy, content) {
  if (!proxy.last_check || proxy.checking) return content;
  return h(
    "button.history-open",
    { attrs: { "aria-label": t("pm.history.open", { name: proxy.name }), "data-action": "history" }, onclick: () => showHistory(proxy) },
    content
  );
}

async function showHistory(proxy) {
  let report;
  try {
    report = await call("proxy.history", { id: proxy.id, summary: true });
  } catch (error) {
    showError(error);
    return;
  }
  const { checks, ok, average } = report;
  await dialog({
    title: t("pm.history.title", { name: proxy.name }),
    iconName: "history",
    large: true,
    build: () =>
      h(
        "div.check-history",
        h("p.muted", {
          text: checks.length
            ? t("pm.history.summary", { ok, total: checks.length, average: average === null ? "–" : formatMs(average) })
            : t("pm.history.empty"),
        }),
        checks.length
          ? h(
              "table.history-table",
              h(
                "thead",
                h(
                  "tr",
                  h("th", { text: t("pm.history.when") }),
                  h("th", { text: t("pm.history.result") }),
                  h("th", { text: t("pm.history.ip") })
                )
              ),
              h(
                "tbody",
                checks.map((check) =>
                  h(
                    "tr",
                    { class: check.ok ? "good" : "bad" },
                    h("td", { text: formatDateTime(check.checked_at), title: relativeTime(check.checked_at) }),
                    h(
                      "td",
                      icon(check.ok ? "check" : "alert"),
                      h("span", {
                        text: check.ok ? (check.latency_ms === null ? t("pm.status.ok") : formatMs(check.latency_ms)) : statusText(check.status),
                        title: check.ok ? "" : check.error || "",
                      })
                    ),
                    h("td", { text: [check.external_ip, check.country].filter(Boolean).join(" · ") || "–" })
                  )
                )
              )
            )
          : null
      ),
    buttons: [{ label: t("common.close"), kind: "primary", value: true }],
  });
}

// --------------------------------------------------------------- notices --

function statusNotices() {
  const out = [];
  const gateway = state.gateway;
  if (state.paused) {
    out.push(notice("danger", t("pm.notice.paused"), restartButton()));
  } else if (state.restart_pending || state.restart_needed || (gateway.wanted && !gateway.running)) {
    out.push(notice("warn", t("pm.notice.restart"), restartButton()));
  }
  if (state.blocked) {
    out.push(notice("danger", t("pm.notice.blocked")));
  } else if (state.direct_fallback) {
    out.push(notice("warn", t("pm.notice.direct_fallback")));
  } else if (state.failed_over) {
    const active = proxyById(state.active_id);
    const now = proxyById(state.current_id);
    out.push(
      notice("warn", t("pm.notice.failed_over", { primary: active ? active.name : "?", backup: now ? now.name : "?" }))
    );
  }
  // With no proxy at all there is nothing to choose: the blocked or direct
  // notice above says what happens to traffic.
  if (state.mode === "fixed" && !state.auto_country && state.active_id === null && state.proxies.length) {
    out.push(notice("", t(state.kill_switch ? "pm.notice.choose_proxy_blocked" : "pm.notice.choose_proxy")));
  }
  if (state.mode === "rotation" && state.pool.length === 0) {
    out.push(notice("warn", t("pm.notice.empty_pool")));
  }
  if (state.proxies.some((proxy) => proxy.password_unreadable)) {
    out.push(notice("warn", t("pm.notice.passwords_unreadable")));
  }
  if (!state.vault.persistent) {
    out.push(notice("", t("pm.notice.vault_session")));
  }
  return out;
}

/** The mode the description was last drawn for. */
let shownMode = null;
let showAdvancedModes = false;

function modeControl() {
  const modes = [
    ["direct", t("proxy.direct")],
    ["system", t("proxy.system")],
    ["fixed", t("pm.mode.fixed")],
    ["rotation", t("proxy.rotation")],
    ["pac", t("proxy.pac")],
  ];
  // The description fades in only when the mode changed to another one - not
  // on the first draw, nor on a redraw that leaves the mode as it was.
  const changed = shownMode !== null && shownMode !== state.mode;
  shownMode = state.mode;
  const everyday = state.mode === "direct" || state.mode === "fixed";
  const expanded = !everyday || showAdvancedModes;
  const choices = expanded ? modes : modes.filter(([id]) => id === "direct" || id === "fixed");
  const route = state.mode === "fixed" && !state.paused && !state.blocked && !state.direct_fallback &&
    !state.restart_pending && !state.restart_needed && (!state.gateway.wanted || state.gateway.running)
    ? proxyById(state.current_id) : null;
  const name = route && !route.down && route.enabled !== false && !route.password_unreadable ? route.name : "";
  const changeMode = async (mode) => {
    if (mode === "pac" && !state.pac_url) {
      toast(t("pm.pac_needs_url"), "danger");
      current = "safety";
      nav.select("safety");
      render();
      return;
    }
    try {
      await call("proxy.set_mode", { mode });
    } catch (error) {
      showError(error);
    }
    await reload();
  };
  return h(
    "div.mode-card",
    h(
      "div.mode-head",
      h("div.mode-identity",
        h("span.mode-symbol", icon(state.mode === "direct" ? "globe" : "proxy")),
        h("div.mode-copy",
          h(name ? "div.mode-title.mode-current" : "div.mode-title", { text: name || t("pm.mode.title"), title: name }),
          state.mode === "fixed" && !name ? null :
            h(changed ? "div.mode-desc.mode-enter" : "div.mode-desc", { text: t(`pm.mode.desc.${state.mode}`) })
        )
      ),
      h("div.mode-switch",
        segmented(choices, state.mode, changeMode),
        everyday ? h("button.btn.small.mode-options", {
          attrs: { "data-action": "mode-options", "aria-expanded": String(expanded) },
          onclick: () => {
            showAdvancedModes = !showAdvancedModes;
            render();
            main.querySelector('[data-action="mode-options"]')?.focus({ preventScroll: true });
          },
        }, t(expanded ? "pm.mode.less" : "pm.mode.more"), icon("chevron-down")) : null
      )
    ),
    statusNotices()
  );
}

// --------------------------------------------------------------- proxies --

let showServers = false;
let regionSearch = "";
let groupedIds = new Set();
const groupButtons = new Map();
const changedGroups = new Set();
let groupTimer = null;
let readingGroups = false;

function groupTime(group) {
  return group.checking ? h("span.spinner") : h("span.country-time", { text: group.ms == null ? "—" : formatMs(group.ms) });
}

function queueGroupStatus(id) {
  changedGroups.add(id);
  if (!readingGroups && groupTimer === null) groupTimer = setTimeout(refreshGroups, 120);
}

async function refreshGroups() {
  groupTimer = null;
  const snapshot = state;
  const ids = [...changedGroups];
  changedGroups.clear();
  readingGroups = true;
  try {
    const reply = await call("proxy.group_status", { revision: snapshot.filter_rev, ids });
    if (snapshot !== state || loading) return;
    if (reply.stale) return reload();
    for (const { at, ...patch } of reply.updates) {
      const group = state.countries[at];
      if (!group) return reload();
      Object.assign(group, patch);
      const button = groupButtons.get(at);
      if (button?.isConnected) {
        button.disabled = group.id == null;
        button.lastElementChild.replaceWith(groupTime(group));
      }
    }
  } catch (error) {
    if (snapshot === state && !loading) reload();
  } finally {
    readingGroups = false;
    if (changedGroups.size && groupTimer === null) groupTimer = setTimeout(refreshGroups, 120);
  }
}

function countryPicker() {
  groupButtons.clear();
  const regions = countryRows((state.countries || []).map((group, at) => ({ ...group, at })));
  if (!regions.length) return null;
  const canSearch = !showServers && regions.length > 6;
  const search = h("input.input", { type: "search", placeholder: t("pm.countries.search"),
    value: regionSearch, dataset: { keep: "region-search" }, attrs: { "aria-label": t("pm.countries.search") } });
  const picker = h("section.country-picker",
    h("div.mode-head",
      h("div", h("div.mode-title", { text: t(regions.some(region => region.provider_pool) ? "pm.countries_and_profiles" : "pm.countries") }), h("div.mode-desc", { text: t("pm.countries.hint") })),
      h("button.btn.small", {
        attrs: { "data-action": "countries-toggle", "aria-pressed": String(showServers) },
        onclick: () => { showServers = !showServers; if (rankingsDirty) reload(); else render(); },
      }, icon(showServers ? "globe" : "proxy"), t(showServers ? "pm.countries" : "pm.countries.manual"))
    ),
    canSearch ? h("div.search-box.country-search", icon("search"), search) : null,
    showServers ? null : h("div.country-grid", regions.map(region => h("button.country-row", {
      attrs: { "aria-pressed": String(region.selected), "data-country": region.code, "data-provider-pool": region.provider_pool ? "" : null },
      title: region.title || region.name,
      disabled: region.id == null,
      onclick: () => activate({ ...region, id: state.countries[region.at].id }),
    },
      h("span.country-emblem", region.provider_pool ? icon("proxy") : { text: region.code, dataset: { code: region.code } }),
      h("span.country-name", { text: region.name }),
      h("span.country-count", { text: String(region.count), title: tn("proxy.pool", region.count) }),
      region.selected ? icon("check") : null,
      groupTime(region)
    )))
  );
  const rows = [...picker.querySelectorAll(".country-row")];
  rows.forEach((row, i) => groupButtons.set(regions[i].at, row));
  if (canSearch) {
    const haystacks = regions.map((region) => [region.name, region.code, region.title].join(" ").toLowerCase());
    const empty = h("div.hint", { text: t("pm.no_match") });
    picker.append(empty);
    search.oninput = () => {
      regionSearch = search.value;
      const needle = regionSearch.trim().toLowerCase();
      let any = false;
      for (let i = 0; i < rows.length; i++) {
        const show = !needle || haystacks[i].includes(needle);
        rows[i].hidden = !show;
        if (show) any = true;
      }
      empty.hidden = any;
    };
    search.oninput();
  }
  return picker;
}

let displayedProfiles = [];
let selectionScope = [];
let selectionTotal = 0;
let filterRequest = 0;

// Compatibility with hosts predating proxy.filter.
function legacyVisibleProxies() {
  const needle = filter.text.trim().toLowerCase();
  const hasMatch = (value) => value != null && String(value).toLowerCase().includes(needle);
  return state.proxies
    .filter((proxy) => {
      if (!showServers && !needle && !filter.favorites && !filter.group && groupedIds.has(proxy.id)) return false;
      if (filter.favorites && !proxy.favorite) return false;
      if (filter.group && proxy.group !== filter.group) return false;
      if (!needle) return true;
      return (
        hasMatch(proxy.name) ||
        hasMatch(proxy.host) ||
        hasMatch(proxy.port) ||
        hasMatch(proxy.group) ||
        hasMatch(proxy.username) ||
        hasMatch(proxy.kind) ||
        hasMatch(proxy.notes)
      );
    })
    .sort((a, b) => Number(!!b.favorite) - Number(!!a.favorite));
}

function proxyRow(proxy) {
  const isCurrent = state.current_id === proxy.id && (state.mode === "fixed" || state.mode === "rotation");
  const isSelected = state.active_id === proxy.id && state.mode === "fixed" && !state.countries?.some(c => c.selected);
  // The selected proxy stood in for by a backup, or nothing at all.
  const selectedDown = isSelected && !isCurrent && (proxy.down || state.failed_over || state.blocked || state.direct_fallback);
  const failure = proxy.last_check && !proxy.last_check.ok ? statusText(proxy.last_check.status) : "";
  const badges = [];
  if (isCurrent) badges.push(h("span.badge.accent", { text: t("pm.badge.in_use"), title: t("pm.badge.in_use") }));
  else if (selectedDown) badges.push(h("span.badge.warn", { text: t("pm.badge.selected_down"), title: failure }));
  else if (isSelected) badges.push(h("span.badge", { text: t("pm.badge.selected"), title: t("pm.badge.selected") }));
  if (proxy.down && !selectedDown) badges.push(h("span.badge.danger", { text: t("pm.badge.down"), title: failure }));
  const off = proxy.enabled === false;
  if (off) badges.push(h("span.badge.off", { text: t("pm.badge.disabled"), title: t("pm.badge.disabled_hint") }));
  if (proxy.subscription_missing) badges.push(h("span.badge.warn", { text: t("pm.badge.not_in_subscription"), title: t("pm.badge.not_in_subscription_hint") }));
  const sub =
    endpoint(proxy) +
    (proxy.username ? ` · ${proxy.username}` : "") +
    (proxy.detail ? ` · ${keyDetail(proxy.detail)}` : "") +
    (proxy.group ? ` · ${proxy.group}` : "");
  const check = h("input.check", { type: "checkbox", checked: selected.has(proxy.id), attrs: { "aria-label": proxy.name } });
  check.addEventListener("change", () => {
    if (check.checked) selected.add(proxy.id);
    else selected.delete(proxy.id);
    syncProxySelectAll();
    renderBulkBar();
  });
  const tr = h(
    "tr",
    { class: [isCurrent ? "current" : "", off ? "off" : ""].join(" ").trim() },
    h("td.tight", check),
    h(
      "td.tight",
      h(
        "button.icon-btn.star",
        {
          class: proxy.favorite ? "on" : "",
          title: t(proxy.favorite ? "pm.unfavorite" : "pm.favorite"),
          attrs: { "aria-label": t(proxy.favorite ? "pm.unfavorite" : "pm.favorite"), "aria-pressed": String(!!proxy.favorite) },
          onclick: () => mutate("proxy.set_favorite", { ids: [proxy.id], favorite: !proxy.favorite }),
        },
        icon("star")
      )
    ),
    h(
      "td.name",
      h("div.cell-main", h("span.cell-name", { text: proxy.name, title: proxy.name }), badges),
      // In a narrow window the type column gives way: the type is then
      // the first thing below the name.
      h("div.cell-sub", { title: sub }, h("span.sub-kind", { text: `${kindLabel(proxy.kind)} · ` }), sub),
      keySubscriptionLine(proxy)
    ),
    h("td.tight.type", h("span.kind", { class: proxy.kind, text: kindLabel(proxy.kind) })),
    h("td.probe-cell", historyButton(proxy, checkCell(proxy))),
    h("td.tight.reliability-cell", historyButton(proxy, reliabilityCell(proxy))),
    h(
      "td.tight.actions",
      // The selected proxy is already chosen, working or not: choosing it
      // again would change nothing. (A backup standing in for it can be.)
      isSelected
        ? h("span.icon-btn-space")
        : h("button.icon-btn.use", { title: t("pm.use_hint"), attrs: { "aria-label": t("pm.use") }, onclick: () => activate(proxy) }, icon("plug")),
      h("button.icon-btn", { title: t("pm.test"), attrs: { "aria-label": t("pm.test") }, onclick: () => test([proxy.id]) }, icon("activity")),
      h(
        "button.icon-btn.power",
        {
          class: off ? "" : "on",
          title: t(off ? "pm.enable" : "pm.disable"),
          attrs: {
            "aria-label": t(off ? "pm.enable" : "pm.disable"),
            "aria-pressed": String(!off),
            "data-action": off ? "proxy-enable" : "proxy-disable",
          },
          onclick: () => setEnabled([proxy.id], off),
        },
        icon("power")
      ),
      h("button.icon-btn", { title: t("common.edit"), attrs: { "aria-label": t("common.edit") }, onclick: () => editProxy(proxy) }, icon("edit")),
      h("button.icon-btn", { title: t("common.delete"), attrs: { "aria-label": t("common.delete") }, onclick: () => removeProxies([proxy.id]) }, icon("trash"))
    )
  );
  // The same actions on a right-click on the row (fields, links and
  // selected text keep the engine's own menu).
  return withContextMenu(tr, () => [
    isSelected ? null : { label: t("pm.use"), icon: "plug", action: "row-use", onclick: () => activate(proxy) },
    { label: t("pm.test"), icon: "activity", action: "row-test", onclick: () => test([proxy.id]) },
    { label: t(off ? "pm.enable" : "pm.disable"), icon: "power", action: off ? "row-enable" : "row-disable", onclick: () => setEnabled([proxy.id], off) },
    {
      label: t(proxy.favorite ? "pm.unfavorite" : "pm.favorite"),
      icon: "star",
      action: "row-favorite",
      onclick: () => mutate("proxy.set_favorite", { ids: [proxy.id], favorite: !proxy.favorite }),
    },
    "-",
    { label: t("common.edit"), icon: "edit", action: "row-edit", onclick: () => editProxy(proxy) },
    {
      label: t("pm.copy_address"),
      icon: "copy",
      action: "row-copy",
      onclick: async () => {
        try {
          await navigator.clipboard.writeText(endpoint(proxy));
          toast(t("common.copied"), "ok");
        } catch {
          showError({ code: "clipboard_failed" });
        }
      },
    },
    "-",
    { label: t("common.delete"), icon: "trash", action: "row-delete", danger: true, onclick: () => removeProxies([proxy.id]) },
  ]);
}

const PROXY_RENDER_CHUNK = 120;
let proxyVisibleLimit = PROXY_RENDER_CHUNK;
let proxyFilterSignature = "";
let proxyMoreObserver = null;

function stopProxyMoreObserver() {
  if (proxyMoreObserver) {
    proxyMoreObserver.disconnect();
    proxyMoreObserver = null;
  }
}

function syncProxySelectAll() {
  const table = main.querySelector(".proxy-table");
  if (!table) return;
  const header = table.querySelector("thead input.check");
  if (!header) return;
  if (selectionScope.length) {
    let checked = 0;
    for (const proxy of selectionScope) if (selected.has(proxy.id)) checked++;
    header.checked = checked === selectionTotal;
    header.indeterminate = checked > 0 && checked < selectionTotal;
    return;
  }
  const boxes = table.querySelectorAll("tbody input.check");
  let checked = 0;
  for (const box of boxes) if (box.checked) checked++;
  header.checked = boxes.length > 0 && checked === boxes.length;
  header.indeterminate = checked > 0 && checked < boxes.length;
}

const bulkBar = h("div.bulk-bar");

function renderBulkBar() {
  const ids = [...selected].filter((id) => proxyById(id));
  if (ids.length === 0) {
    bulkBar.hidden = true;
    return;
  }
  bulkBar.hidden = false;
  mount(
    bulkBar,
    h("span", { text: tn("pm.selected", ids.length) }),
    h("button.btn.small", { text: t("pm.test"), onclick: () => test(ids) }),
    h("button.btn.small", {
      text: t("pm.favorite"),
      onclick: () => mutate("proxy.set_favorite", { ids, favorite: true }),
    }),
    h("button.btn.small", { text: t("pm.set_group"), onclick: () => setGroup(ids) }),
    h("button.btn.small", { text: t("pm.enable"), attrs: { "data-action": "bulk-enable" }, onclick: () => setEnabled(ids, true) }),
    h("button.btn.small", { text: t("pm.disable"), attrs: { "data-action": "bulk-disable" }, onclick: () => setEnabled(ids, false) }),
    h("button.btn.small", { text: t("common.export"), onclick: () => exportDialog(ids) }),
    h("button.btn.small.danger", { text: t("common.delete"), onclick: () => removeProxies(ids) }),
    h("button.linkish", {
      text: t("pm.clear_selection"),
      onclick: () => {
        selected.clear();
        const table = main.querySelector(".proxy-table");
        if (table) {
          for (const box of table.querySelectorAll("input.check")) {
            box.checked = false;
            box.indeterminate = false;
          }
        }
        renderBulkBar();
      },
    })
  );
}

// ---------------------------------------------------------- subscriptions --
// A VPN subscription keeps its keys up to date by itself: when the browser
// starts and as often as its panel asks. What the panel says about the
// allowance and the expiry is shown with it and beside each of its keys.

function subscriptionById(id) {
  return subscriptionsById.get(id) || null;
}

/** How long a subscription has left: `{ text, short, level }`, or null when it never runs out. */
function timeLeft(subscription) {
  const expire = subscription && subscription.expire;
  if (!expire) return null;
  const ms = expire * 1000 - Date.now();
  if (ms <= 0) return { text: t("pm.sub.expired"), short: t("pm.sub.expired"), level: "danger" };
  const day = 86_400_000;
  const days = Math.floor(ms / day);
  const hours = Math.floor((ms % day) / 3_600_000);
  const minutes = Math.max(1, Math.floor((ms % 3_600_000) / 60_000));
  const span =
    days >= 1
      ? hours
        ? t("pm.sub.span_dh", { d: days, h: hours })
        : t("pm.sub.span_d", { d: days })
      : hours >= 1
        ? t("pm.sub.span_hm", { h: hours, m: minutes })
        : t("pm.sub.span_m", { m: minutes });
  return {
    text: t("pm.sub.left", { span, date: formatDate(expire * 1000) }),
    short: span,
    level: ms < day ? "danger" : ms < 3 * day ? "warn" : "",
  };
}

/** "259 MB of ∞" / "1.2 GB of 50 GB", or "" when the panel did not say. */
function trafficText(subscription) {
  if (!subscription || (subscription.total == null && subscription.download == null && subscription.upload == null)) return "";
  const used = (subscription.upload || 0) + (subscription.download || 0);
  return t("pm.sub.traffic", { used: formatBytes(used), total: subscription.total ? formatBytes(subscription.total) : "∞" });
}

function subscriptionError(code) {
  const key = `pm.key.fetch_error.${code}`;
  return has(key) ? t(key) : t("pm.key.fetch_error.unknown");
}

/** The small line under a key: how long its subscription has left, and its traffic. */
function keySubscriptionLine(proxy) {
  const subscription = proxy.subscription_id == null ? null : subscriptionById(proxy.subscription_id);
  if (!subscription) return null;
  const left = timeLeft(subscription);
  const parts = [left ? left.text : t("pm.sub.no_expiry"), trafficText(subscription)].filter(Boolean);
  return h(
    "div.key-sub-line",
    { class: left ? left.level : "", title: `${t("pm.sub.from", { name: subscription.title || subscription.host })}` },
    icon("timer"),
    h("span", { text: parts.join(" · ") })
  );
}

async function refreshSubscription(subscription) {
  try {
    const result = await call("proxy.subscription_refresh", { id: subscription.id });
    const changes = result.added + result.updated;
    if (result.truncated) toast(t("pm.sub.partial"), "warn");
    else if (result.rejected) toast(t("pm.sub.invalid_keys"), "warn");
    else toast(
      changes || result.missing
        ? t("pm.sub.refreshed_changes", { added: result.added, updated: result.updated, missing: result.missing })
        : t("pm.sub.refreshed_same"),
      "ok"
    );
  } catch (error) {
    toast(t("pm.sub.refresh_failed", { reason: subscriptionError(error && error.code) }), "danger");
  }
  await reload();
}

async function deleteSubscription(subscription, withKeys) {
  const name = subscription.title || subscription.host;
  const keys = subscription.key_ids;
  if (withKeys && keys.length) {
    // Through the dialog that looks after the rules of the keys.
    // A concurrent refresh can add or remove other profiles. Use the
    // acknowledged deletion, never a change in the length of the list.
    if (!(await removeProxies(keys))) return;
  } else {
    const ok = await confirmDialog({
      title: t("pm.sub.delete_title"),
      text: t("pm.sub.delete_text", { name }),
      confirmLabel: t("pm.sub.delete_confirm"),
      danger: true,
    });
    if (!ok) return;
  }
  await mutate("proxy.subscription_delete", { id: subscription.id });
}

function subscriptionCard(subscription) {
  const name = subscription.title || subscription.host;
  const left = timeLeft(subscription);
  const traffic = trafficText(subscription);
  const facts = [left ? left.text : t("pm.sub.no_expiry"), traffic, tn("pm.sub.keys", subscription.keys)].filter(Boolean);
  if (subscription.vless_countries?.length) facts.push("VLESS · " + subscription.vless_countries.join(", "));
  const updated = subscription.updated_at
    ? t("pm.sub.updated", { when: relativeTime(subscription.updated_at) })
    : t("pm.sub.never_updated");
  const schedule = subscription.auto_update ? tn("pm.sub.every_hours", subscription.interval_hours) : t("pm.sub.manual_only");
  const refresh = h(
    "button.btn.small",
    {
      disabled: !!subscription.refreshing,
      attrs: { "data-action": "sub-refresh" },
      onclick: () => refreshSubscription(subscription),
    },
    subscription.refreshing ? h("span.spinner") : icon("reload"),
    t(subscription.refreshing ? "pm.sub.refreshing" : "pm.sub.refresh")
  );
  const more = menuButton(t("common.more"), () => [
    {
      label: t(subscription.auto_update ? "pm.sub.auto_off" : "pm.sub.auto_on"),
      icon: "timer",
      action: "sub-auto",
      onclick: () => mutate("proxy.subscription_auto", { id: subscription.id, enabled: !subscription.auto_update }),
    },
    { label: t("pm.sub.delete"), icon: "close", action: "sub-delete", onclick: () => deleteSubscription(subscription, false) },
    { label: t("pm.sub.delete_with_keys"), icon: "trash", action: "sub-delete-keys", onclick: () => deleteSubscription(subscription, true) },
  ]);
  const missing = subscription.missing_ids;
  return h(
    "div.sub-card",
    { class: left ? left.level : "", dataset: { subscriptionId: subscription.id } },
    h(
      "div.sub-head",
      icon("shield-check"),
      h("div.grow", h("div.sub-name", { text: name, title: subscription.host }), h("div.sub-facts", { text: facts.join(" · ") })),
      refresh,
      more
    ),
    h(
      "div.sub-status",
      subscription.last_error
        ? h("span.sub-error", icon("alert"), h("span", { text: t("pm.sub.failed", { reason: subscriptionError(subscription.last_error) }) }))
        : null,
      h("span.muted", { text: `${updated} · ${schedule}` })
    ),
    missing.length
      ? notice(
          "warn",
          tn("pm.sub.missing", missing.length),
          h("button.btn.small", { attrs: { "data-action": "sub-remove-missing" }, onclick: () => removeProxies(missing) }, t("pm.sub.remove_missing"))
        )
      : null
  );
}

function subscriptionsSection() {
  const list = state.subscriptions || [];
  if (list.length === 0) return null;
  return h("div.sub-list", list.map(subscriptionCard));
}

function listedRow(proxy) {
  const row = proxyRow(proxy);
  if ((!groupedIds.size || showServers) && !filter.text.trim() && !filter.group && !filter.favorites) reorderable(row, proxy);
  profileRows.set(proxy.id, row);
  return row;
}

function patchRow(proxy) {
  const row = profileRows.get(proxy.id);
  if (!row?.isConnected) return;
  const replacement = listedRow(proxy);
  if (row.hasAttribute("aria-rowindex")) replacement.setAttribute("aria-rowindex", row.getAttribute("aria-rowindex"));
  const active = document.activeElement;
  const index = row.contains(active) ? [...row.querySelectorAll("button,input")].indexOf(active) : -1;
  row.replaceWith(replacement);
  if (active === row) replacement.focus({ preventScroll: true });
  else if (index >= 0) {
    const target = replacement.querySelectorAll("button,input")[index];
    if (target?.getAttribute("aria-label") === active.getAttribute("aria-label")) target?.focus({ preventScroll: true });
  }
}

// A table can have variable-height rows (notes, long errors and wrapping).
// Measure whole row groups as they leave the viewport. Keep only a spacer
// in the DOM until the group comes back into the overscan area.
let proxyBlocks = null;
const BLOCK_SIZE = 40;
const blockHeights = new Map();

function proxyRowGroups(rows, total, root, table) {
  const virtual = state.wire === 1 && total > 3 * PROXY_RENDER_CHUNK &&
    typeof IntersectionObserver === "function";
  const blocks = new Map();
  function show(body) {
    const block = blocks.get(body);
    if (!block || block.live) return;
    const fragment = document.createDocumentFragment();
    for (let i = block.start; i < block.end; i++) {
      const row = listedRow(rows[i]);
      row.setAttribute("aria-rowindex", String(i + 2));
      fragment.appendChild(row);
    }
    block.live = true;
    body.removeAttribute("aria-hidden");
    body.replaceChildren(fragment);
  }
  function park(body, block, height) {
    if (!height || body.contains(document.activeElement) || draggedProxy) return;
    if (block.live) {
      for (let i = block.start; i < block.end; i++) profileRows.delete(rows[i].id);
    }
    block.live = false;
    if (block.end - block.start === BLOCK_SIZE) blockHeights.set(block.start, height);
    body.setAttribute("aria-hidden", "true");
    body.replaceChildren(h("tr", h("td", { colSpan: 7, style: {
      height: height + "px", padding: "0", border: "0", boxSizing: "border-box",
    } })));
  }
  const observer = virtual ? new IntersectionObserver(entries => {
    if (observer !== proxyBlocks) return;
    for (const entry of entries) {
      const body = entry.target;
      const block = blocks.get(body);
      if (!body.isConnected || !block) continue;
      if (entry.isIntersecting) show(body);
      else if (block.live) park(body, block, entry.boundingClientRect.height);
    }
  }, { root, rootMargin: "1200px 0px" }) : null;
  proxyBlocks = observer;
  if (observer) {
    // Capture Tab before the browser chooses the next focusable control.
    // Include entry from the header and the "more" button in either direction.
    table.onkeydown = event => {
      if (event.key !== "Tab" || observer !== proxyBlocks) return;
      const body = event.target.closest("tbody");
      if (body) show(event.shiftKey ? body.previousElementSibling : body.nextElementSibling);
      else if (!event.shiftKey && event.target.closest("thead")) show(table.querySelector("tbody"));
      else if (event.shiftKey && event.target.closest(".proxy-table-more")) show(table.querySelector("tbody:last-of-type"));
    };
  } else table.onkeydown = null;
  return (from, to) => {
    const fragment = document.createDocumentFragment();
    for (let start = from; start < to; start += BLOCK_SIZE) {
      const body = h("tbody");
      const block = { start, end: Math.min(start + BLOCK_SIZE, to), live: false };
      blocks.set(body, block);
      const measured = virtual && block.end - start === BLOCK_SIZE && blockHeights.get(start);
      if (measured && !draggedProxy) park(body, block, measured);
      else show(body);
      observer?.observe(body);
      fragment.appendChild(body);
    }
    return fragment;
  };
}

function stopProxyBlocks() {
  proxyBlocks?.disconnect();
  proxyBlocks = null;
}

function proxiesView() {
  groupedIds = new Set((state.countries || []).flatMap(group => group.ids));
  const indexed = Array.isArray(state.display_ids);
  const count = h("span.muted");
  const search = h("input.input", {
    type: "search",
    placeholder: t("pm.search"),
    dataset: { keep: "search" },
    attrs: { "aria-label": t("pm.search") },
    value: filter.text,
    oninput: () => {
      filter.text = search.value;
      ++filterRequest;
      scheduleFilter();
    },
  });
  const groups = [["", t("pm.all_groups")], ...state.groups.map(group => [group, state.group_counts?.[group] ? `${group} (${state.group_counts[group]})` : group])];
  const groupFilter = state.groups.length ? select(groups, filter.group, value => {
    filter.group = value;
    renderTable();
  }) : null;
  groupFilter?.setAttribute("aria-label", t("pm.field.group"));
  const favorites = h("input.check", {
    type: "checkbox",
    checked: filter.favorites,
    onchange: () => {
      filter.favorites = favorites.checked;
      renderTable();
    },
  });
  function resetFilters() {
    filter.text = search.value = "";
    filter.group = "";
    if (groupFilter) groupFilter.value = "";
    filter.favorites = favorites.checked = false;
    search.focus();
    renderTable();
  }
  const table = h("div.table-wrap");
  const scheduleFilter = debounce(() => {
    if (table.isConnected) renderTable();
  }, 120);
  const renderTable = async () => {
    const request = ++filterRequest;
    let rows;
    let matches;
    const getPage = (offset, limit) => call("proxy.filter", {
      revision: state.filter_rev, ...filter, ...(state.wire === 1 ? { offset, limit } : {}),
    });
    const stillCurrent = () => request === filterRequest && table.isConnected;
    if (!indexed) {
      rows = legacyVisibleProxies();
    } else if (filter.text.trim() || filter.group || filter.favorites) {
      try {
        const reply = await getPage(0, PROXY_RENDER_CHUNK);
        if (request !== filterRequest || !table.isConnected) return;
        if (reply.stale) return reload();
        rows = reply.ids.map(proxyById).filter(Boolean);
        matches = reply.total;
      } catch (error) {
        if (request === filterRequest && table.isConnected) showError(error);
        return;
      }
    } else {
      rows = [];
      for (const id of state.display_ids) {
        if (showServers || !groupedIds.has(id)) {
          const proxy = proxyById(id);
          if (proxy) rows.push(proxy);
        }
      }
    }
    const total = matches ?? rows.length;
    selectionTotal = total;
    selectionScope = displayedProfiles = rows;
    const nextFilterSig = `${showServers ? "1" : "0"}|${filter.text.trim()}|${filter.group}|${filter.favorites ? "1" : "0"}`;
    if (nextFilterSig !== proxyFilterSignature) {
      blockHeights.clear();
      proxyFilterSignature = nextFilterSig;
      proxyVisibleLimit = PROXY_RENDER_CHUNK;
    }
    count.textContent = tn("proxy.pool", total);
    stopProxyMoreObserver();
    stopProxyBlocks();
    profileRows.clear();
    if (state.proxies.length === 0) {
      const empty = emptyState("proxy", t("pm.empty.title"), t("pm.empty.text"));
      empty.append(
        h(
          "div.empty-actions",
          h("button.btn", { onclick: () => importDialog() }, icon("upload"), t("pm.import.open")),
          h("button.btn.primary", { onclick: () => editProxy(null) }, icon("plus"), t("pm.add"))
        )
      );
      mount(table, empty);
    } else if (!rows.length && groupedIds.size && !showServers && !filter.text.trim() && !filter.favorites && !filter.group) {
      mount(table, null);
    } else if (rows.length === 0) {
      const empty = emptyState("search", t("pm.no_match"), "");
      empty.append(h("button.btn.small", { text: t("common.reset_filters"), onclick: resetFilters }));
      mount(table, empty);
    } else {
      const picked = rows.reduce((total, proxy) => total + (selected.has(proxy.id) ? 1 : 0), 0);
      const all = h("input.check", {
        type: "checkbox",
        checked: picked === total,
        attrs: { "aria-label": t("edit.select_all") },
      });
      all.indeterminate = picked > 0 && picked < total;
      all.addEventListener("change", async () => {
        const checked = all.checked;
        if (total > selectionScope.length) {
          all.disabled = true;
          try {
            // Select all matches, not just the mounted part of the list.
            const page = await getPage(0, undefined);
            if (!stillCurrent()) return;
            if (page.stale) return reload();
            selectionScope = page.ids.map(proxyById).filter(Boolean);
          } catch (error) {
            if (stillCurrent()) { syncProxySelectAll(); showError(error); }
            return;
          } finally { all.disabled = false; }
        }
        for (const proxy of selectionScope) {
          if (checked) selected.add(proxy.id);
          else selected.delete(proxy.id);
        }
        all.checked = checked;
        all.indeterminate = false;
        for (const box of table.querySelectorAll("tbody input.check")) box.checked = all.checked;
        renderBulkBar();
      });
      let shown = Math.min(rows.length, proxyVisibleLimit);
      const groupsFor = proxyRowGroups(rows, total, document.querySelector(".main"), table);
      const grid = h("table.table.proxy-table", { attrs: { "aria-rowcount": total + 1 } });
      let footer = null;
      if (shown < total) {
        const counter = h("span.muted.proxy-more-count", { text: `${shown} / ${total}` });
        const moreBtn = h("button.btn.small", { type: "button", text: t("hist.more") });
        const appendMore = async () => {
          if (moreBtn.disabled || !stillCurrent()) return;
          if (!grid.isConnected || shown >= total) {
            stopProxyMoreObserver();
            return;
          }
          const nextEnd = Math.min(total, shown + PROXY_RENDER_CHUNK);
          if (nextEnd > rows.length) {
            moreBtn.disabled = true;
            try {
              const page = await getPage(rows.length, PROXY_RENDER_CHUNK);
              if (!stillCurrent()) return;
              if (page.stale || page.total !== total || page.offset !== rows.length || !page.ids.length) return reload();
              const batch = page.ids.map(proxyById);
              if (batch.some(row => !row)) return reload();
              rows.push(...batch);
              syncProxySelectAll();
            } catch (error) {
              if (stillCurrent()) showError(error);
              return;
            } finally { moreBtn.disabled = false; }
          }
          grid.appendChild(groupsFor(shown, nextEnd));
          shown = nextEnd;
          proxyVisibleLimit = Math.max(proxyVisibleLimit, shown);
          if (shown >= total) {
            stopProxyMoreObserver();
            footer.remove();
          } else {
            counter.textContent = `${shown} / ${total}`;
          }
        };
        moreBtn.addEventListener("click", appendMore);
        footer = h("div.proxy-table-more", counter, moreBtn);
        if (typeof IntersectionObserver === "function") {
          const root = document.querySelector(".main");
          proxyMoreObserver = new IntersectionObserver(
            (entries) => {
              if (!table.isConnected || !footer.isConnected) return;
              if (entries.some((entry) => entry.isIntersecting)) appendMore();
            },
            { root, rootMargin: "240px 0px" }
          );
          proxyMoreObserver.observe(footer);
        }
      }
      grid.append(
        h("thead", h("tr",
          h("th.tight", all),
          h("th.tight"),
          h("th", { text: t("pm.col.proxy") }),
          h("th.tight.type", { text: t("pm.col.type") }),
          h("th.probe-cell", { text: t("pm.col.check") }),
          h("th.tight.reliability-cell", { text: t("pm.col.reliability"), title: t("pm.col.reliability_hint") }),
          h("th.tight")
        )),
        groupsFor(0, shown)
      );
      mount(table, grid, footer);
    }
  };
  selectionScope = displayedProfiles = [];
  selectionTotal = 0;
  renderTable();
  renderBulkBar();
  // Only the main actions sit beside the title; the rest are in a menu.
  const more = menuButton(t("common.more"), () => [
    { label: t("pm.import.open"), icon: "upload", action: "import", onclick: () => importDialog() },
    ...(state.proxies.length || state.subscriptions?.length
      ? [{ label: t("pm.export.open"), icon: "download", action: "export", onclick: () => exportDialog([]) }]
      : []),
  ]);
  return [
    h(
      "div.page-header",
      h("h1", { text: t("pm.nav.proxies") }),
      h(
        "div.actions",
        state.proxies.length
          ? h(
              "button.btn",
              {
                // In a narrow window only its icon shows; its name stays
                // its accessible name and its tooltip.
                title: t("pm.test_all"),
                attrs: { "data-action": "test-all", "aria-label": t("pm.test_all") },
                disabled: !!startingChecks || !!(batch && !batchDone()),
                onclick: () => testAll(),
              },
              icon("activity"),
              h("span.btn-label", { text: t("pm.test_all") })
            )
          : null,
        h("button.btn", { onclick: () => keyDialog() }, icon("link"), t("pm.key.add")),
        h("button.btn.primary", { onclick: () => editProxy(null) }, icon("plus"), t("pm.add")),
        more
      )
    ),
    batchPanel(),
    modeControl(),
    subscriptionsSection(),
    countryPicker(),
    !showServers && groupedIds.size && !displayedProfiles.length && !filter.text && !filter.group && !filter.favorites ? null : h(
      "div.tools",
      h("div.search-box", icon("search"), search),
      groupFilter,
      h("label.check-row", favorites, h("span", { text: t("pm.only_favorites") })),
      h("div.spacer"),
      count
    ),
    bulkBar,
    table,
  ];
}

async function mutate(command, args) {
  try {
    const result = await call(command, args);
    // What was explained may no longer be true - the route, the rule
    // that decided it, or the proxy it named, could be exactly what this
    // edit just changed.
    invalidateExplanation();
    await reload();
    return result;
  } catch (error) {
    showError(error);
    return null;
  }
}

async function activate(proxy) {
  try {
    const result = await call("proxy.activate", { id: proxy.id, ...(proxy.country ? { country: proxy.country } : {}) });
    toast(result.restart ? t("proxy.restart_needed") : t("toast.proxy_switched", { name: proxy.name }), "ok");
  } catch (error) {
    showError(error);
  }
  await reload();
}

// ------------------------------------------------------- check all at once --

/**
 * The check of every proxy started with "Check all proxies": which proxies
 * it covers, and what each one's check came to. The host checks a few at a
 * time (the rest wait), each with a time limit, through the proxy itself;
 * the page stays usable meanwhile and follows the results as they come.
 * Nothing of the proxies' settings changes.
 */
let batch = null;
let startingChecks = null;
const earlyProgress = new Map();
let batchPaint = null;

function scheduleBatchPaint() {
  if (batchPaint !== null) return;
  batchPaint = setTimeout(() => {
    batchPaint = null;
    const panel = main.querySelector(".pm-batch");
    if (panel && batch) panel.replaceWith(batchPanel());
    else if (current === "proxies" && batch) main.querySelector(".page-header")?.after(batchPanel());
    const button = main.querySelector('[data-action="test-all"]');
    if (button) button.disabled = !!startingChecks || !!(batch && !batchDone());
  }, 120);
}

/** Failures that mean the proxy could not be reached at all. */
const UNREACHABLE = new Set(["dns_failure", "refused", "unreachable", "timeout"]);

function batchDone() {
  return !!batch && (batch.progress ? batch.progress.done >= batch.progress.total : batch.results.size >= batch.ids.length);
}

function batchCounts() {
  const counts = { ok: 0, unreachable: 0, failed: 0 };
  for (const result of batch.results.values()) {
    if (result.ok) counts.ok += 1;
    else if (UNREACHABLE.has(result.status)) counts.unreachable += 1;
    else counts.failed += 1;
  }
  return counts;
}

/** Checks every proxy, or only `ids` (those that did not work last time). */
async function testAll(ids = []) {
  if (startingChecks || (batch && !batchDone())) return;
  // A fast error can be delivered before the reply to proxy.test. Only
  // keep early results for IDs the host actually started in this batch.
  startingChecks = new Map();
  let patched = false;
  earlyProgress.clear();
  try {
    const result = await call("proxy.test", state.filter_rev == null ? { ids } : { ids, batch: true });
    if (!result.started.length) {
      toast(t("pm.nothing_to_test"));
      return;
    }
    if (result.batch != null) {
      batch = { progress: earlyProgress.get(result.batch) || {
        token: result.batch, total: result.started.length, done: 0, ok: 0, failed: 0, unreachable: 0,
      } };
      if (!loading && current === "proxies" && !state.auto_country) {
        for (const id of result.started) {
          const proxy = proxyById(id);
          if (!proxy || startingChecks.has(id)) continue;
          proxy.checking = true;
          const cell = profileRows.get(id)?.querySelector(".probe-cell");
          if (cell) mount(cell, historyButton(proxy, checkCell(proxy)));
          if (!showServers && groupedIds.has(id)) queueGroupStatus(id);
        }
        rankingsDirty = true;
        patched = true;
        scheduleBatchPaint();
      }
    } else {
      const started = new Set(result.started);
      const results = new Map([...startingChecks].filter(([id]) => started.has(id)));
      batch = { ids: [...started], started, results };
    }
  } catch (error) {
    showError(error);
  } finally {
    startingChecks = null;
    earlyProgress.clear();
    if (!patched) await reload();
  }
}

function batchPanel() {
  if (!batch) return null;
  const total = batch.progress?.total ?? batch.ids.length;
  const done = batch.progress?.done ?? Math.min(batch.results.size, total);
  const finished = done >= total;
  const counts = batch.progress || batchCounts();
  const failing = !finished ? [] : batch.progress?.retry ?? batch.ids.filter(id => !batch.results.get(id)?.ok);
  const serviceError = batch.progress?.service_error ?? failing.some(id =>
    ["timeout", "target_unreachable", "target_blocked", "bad_response"].includes(batch.results.get(id).status));
  return h(
    "div.pm-batch",
    { class: finished ? "done" : "", attrs: { role: "status", "aria-live": "polite" } },
    h(
      "div.pm-batch-head",
      h("strong", { text: finished ? t("pm.batch.done") : t("pm.batch.progress", { done, total }) }),
      finished
        ? h("button.icon-btn", { title: t("common.close"), attrs: { "aria-label": t("common.close"), "data-action": "batch-close" }, onclick: () => { batch = null; render(); } }, icon("close"))
        : null
    ),
    h("div.bar", h("span", { style: { transform: `scaleX(${total ? done / total : 0})` } })),
    h(
      "div.pm-batch-counts",
      h("span.ok", { text: t("pm.batch.ok", { count: counts.ok }) }),
      h("span.unreachable", { text: t("pm.batch.unreachable", { count: counts.unreachable }) }),
      h("span.failed", { text: t("pm.batch.failed", { count: counts.failed }) })
    ),
    finished && serviceError
      ? h("button.btn.small", {
          text: t("pm.safe.change_service"),
          attrs: { "data-action": "change-check-service" },
          onclick: () => {
            current = "safety";
            nav.select("safety");
            render();
            main.querySelector('[data-keep="check-url"]')?.focus();
          },
        })
      : null,
    finished && failing.length
      ? h("button.btn", { attrs: { "data-action": "batch-retry" }, onclick: () => testAll(failing) }, t("pm.batch.retry", { count: failing.length }))
      : null
  );
}

async function test(ids) {
  // A fast check may finish before the start acknowledgement.
  const before = new Map(ids.map(id => [id, proxyById(id)?.last_check]));
  try {
    const result = await call("proxy.test", { ids });
    if (result.started.length === 0) toast(t("pm.nothing_to_test"));
    if (result.check_deltas && current === "proxies" && !loading) {
      for (const id of result.started) {
        const proxy = proxyById(id);
        if (proxy && proxy.last_check === before.get(id)) {
          proxy.checking = true;
          patchRow(proxy);
        }
      }
      return;
    }
  } catch (error) {
    showError(error);
  }
  await reload();
}

// ------------------------------------------------- states and replacements --

/**
 * The state of a proxy as the rules, the quick switch and the delete dialog
 * show it. These are different situations and are never folded into one:
 * deleted (no proxy at all), switched off by the user, temporarily down
 * (the router saw it fail and keeps re-checking it), failed its last check,
 * working, or never checked.
 */
function proxyStatusMeta(proxy) {
  if (!proxy) return { state: "deleted", text: t("pm.state.deleted"), latency: null };
  if (proxy.enabled === false) return { state: "disabled", text: t("pm.state.disabled"), latency: null };
  if (proxy.password_unreadable) return { state: "failed", text: t("pm.password_unreadable"), latency: null };
  // Rechecking a known-down proxy does not make it a safe replacement.
  if (proxy.down) return { state: "down", text: t("pm.state.down"), latency: null };
  if (proxy.subscription_missing) return { state: "failed", text: t("pm.badge.not_in_subscription"), latency: null };
  if (proxy.checking) return { state: "checking", text: t("pm.checking"), latency: null };
  const check = proxy.last_check;
  if (check && !check.ok && ["bad_response", "target_unreachable", "target_blocked"].includes(check.status)) {
    return { state: "unknown", text: statusText(check.status), latency: null };
  }
  if (check && !check.ok) return { state: "failed", text: t("pm.state.failed", { reason: statusText(check.status) }), latency: null };
  if (check && check.ok) {
    const latency = check.latency_ms === null || check.latency_ms === undefined ? null : formatMs(check.latency_ms);
    return { state: "ok", text: t("pm.status.ok"), latency };
  }
  return { state: "unknown", text: t("pm.never_checked"), latency: null };
}

// The host ranks candidates once for this snapshot. Only the exclusion
// set depends on the dialog. A short menu needs at most twelve lookups.
function replacements(excluded = null, limit = Infinity) {
  const { ids, usable } = state.replacements;
  const ranked = [];
  let recommended = null;
  for (let i = 0; i < ids.length && ranked.length < limit; i++) {
    if (excluded?.has(ids[i])) continue;
    const proxy = proxyById(ids[i]);
    if (!proxy) continue;
    if (recommended === null && i < usable) recommended = proxy.id;
    ranked.push(proxy);
  }
  return { ranked, recommended };
}

/** "Frankfurt 1 · SOCKS5 · Works, 120 ms" */
function proxyOptionLabel(proxy) {
  const meta = proxyStatusMeta(proxy);
  const status = meta.latency ? `${meta.text}, ${meta.latency}` : meta.text;
  return `${proxy.name} · ${kindLabel(proxy.kind)} · ${status}`;
}

/** "example.com" or "example.com (+3)" for a rule listing several sites. */
function ruleLabel(rule) {
  const domains = rule.pattern.split("\n").filter(Boolean);
  if (domains.length <= 1) return domains[0] || `#${rule.id}`;
  return `${domains[0]} (+${domains.length - 1})`;
}

/**
 * A list to pick what takes the place of a proxy: the other proxies and the
 * VPN keys in groups, then the choices that use no proxy. Values:
 * `proxy:<id>`, `direct`, `disable` (or `none`, where `extra` offers it).
 */
function replacementSelect(ranked, value, onChange, { recommended = null, extra = null } = {}) {
  const option = (optionValue, text) => h("option", { value: optionValue, text, selected: optionValue === value });
  const proxyOption = (proxy) =>
    option(`proxy:${proxy.id}`, proxyOptionLabel(proxy) + (proxy.id === recommended ? ` — ${t("pm.delete.recommended")}` : ""));
  const proxies = ranked.filter((proxy) => !isKeyKind(proxy.kind));
  const keys = ranked.filter((proxy) => isKeyKind(proxy.kind));
  const node = h(
    "select.select",
    proxies.length ? h("optgroup", { attrs: { label: t("pm.delete.group.proxies") } }, proxies.map(proxyOption)) : null,
    keys.length ? h("optgroup", { attrs: { label: t("pm.delete.group.vpn") } }, keys.map(proxyOption)) : null,
    h(
      "optgroup",
      { attrs: { label: t("pm.delete.group.other") } },
      (extra || [
        ["direct", t("pm.delete.choice.direct")],
        ["disable", t("pm.delete.choice.disable")],
      ]).map(([optionValue, text]) => option(optionValue, text))
    )
  );
  node.addEventListener("change", () => onChange(node.value));
  return node;
}

/** The alternatives with what is known about each, for the delete dialog. */
function replacementTable(ranked, recommended) {
  const shown = ranked.slice(0, 6);
  return h(
    "div.replacement-list",
    shown.map((proxy) => {
      const meta = proxyStatusMeta(proxy);
      const check = proxy.last_check;
      const when = check ? relativeTime(check.checked_at) : "";
      return h(
        "div.replacement-row",
        { class: meta.state },
        h("span.status-dot", { class: meta.state }),
        h("span.replacement-name", { text: proxy.name, title: proxy.name }),
        h("span.kind", { class: proxy.kind, text: kindLabel(proxy.kind) }),
        h("span.replacement-state", { text: meta.latency ? `${meta.text} · ${meta.latency}` : meta.text, title: when }),
        proxy.id === recommended ? h("span.badge.ok", { text: t("pm.delete.recommended") }) : null
      );
    }),
    ranked.length > shown.length ? h("div.muted.replacement-more", { text: t("pm.delete.more_alternatives", { n: ranked.length - shown.length }) }) : null
  );
}

async function removeProxies(ids) {
  if (rankingsDirty) await reload();
  const names = ids.map((id) => proxyById(id)).filter(Boolean);
  if (names.length === 0) return;
  const one = names.length === 1;
  const whom = t(one ? "pm.delete.whom_one" : "pm.delete.whom_many");
  // Rules keep their place whatever happens here: each one either gets a
  // replacement, or the user's explicit "direct", or is switched off.
  const excluded = new Set(ids);
  const affectedRules = state.rules.filter((rule) => rule.action === "proxy" && excluded.has(rule.proxy_id));
  // The proxy every site goes through, when it is one of these.
  const auto = state.countries?.find(group => group.selected);
  const losesSelected = state.mode === "fixed" && (auto ? auto.ids.every(id => excluded.has(id)) : excluded.has(state.active_id));
  const baseText = [
    one ? t("pm.delete.one", { name: names[0].name }) : tn("pm.delete.many", names.length),
    t(one ? "pm.delete.stores_one" : "pm.delete.stores"),
  ].join(" ");

  if (affectedRules.length === 0 && !losesSelected) {
    const ok = await confirmDialog({ title: t("pm.delete.title"), text: baseText, confirmLabel: t("common.delete"), danger: true });
    if (!ok) return;
    for (const id of ids) selected.delete(id);
    const result = await mutate("proxy.delete", { ids });
    return result?.deleted === ids.length;
  }

  const { ranked, recommended } = replacements(excluded);
  // Nothing is chosen for the user that would not work: without a working
  // alternative the suggestion is to switch the rules off (never "direct").
  const fallback = recommended !== null ? `proxy:${recommended}` : "disable";

  let mode = "one";
  let shared = fallback;
  const perRule = new Map(affectedRules.map((rule) => [rule.id, fallback]));
  // What becomes of the connection for every site, when it was one of these.
  let nextSelected = recommended !== null ? `proxy:${recommended}` : "direct";

  const sharedBox = h(
    "label.field",
    h("span.field-label", { text: t("pm.delete.replacement_all") }),
    replacementSelect(ranked, shared, (value) => (shared = value), { recommended })
  );
  const perRuleBox = h(
    "div.delete-per-rule",
    affectedRules.map((rule) =>
      h(
        "div.delete-rule-row",
        h("span.mono.delete-rule-pattern", { text: ruleLabel(rule), title: rule.pattern }),
        replacementSelect(ranked, perRule.get(rule.id), (value) => perRule.set(rule.id, value), { recommended })
      )
    )
  );
  const syncMode = () => {
    sharedBox.hidden = mode !== "one";
    perRuleBox.hidden = mode !== "per_rule";
  };
  syncMode();

  const rulesPart = affectedRules.length
    ? [
        notice(
          "warn",
          h(
            "div",
            h("div", { text: tn("pm.delete.rules_kept", affectedRules.length, { whom }) }),
            h("div.delete-rule-list", affectedRules.slice(0, 8).map((rule) => h("span.delete-rule-chip.mono", { text: ruleLabel(rule) }))),
            ranked.length === 0 ? h("div", { text: t("pm.delete.no_alternatives") }) : null
          )
        ),
        ranked.length === 0
          ? // No other proxy or VPN: switched off (the default) or, only
            // when asked, direct. Nothing is decided for the user.
            h(
              "div.field",
              h("span.field-label", { text: t("pm.delete.no_alternatives_choice") }),
              segmented(
                [
                  ["disable", t("pm.delete.choice.disable")],
                  ["direct", t("pm.delete.choice.direct")],
                ],
                shared,
                (value) => (shared = value)
              )
            )
          : [
              affectedRules.length > 1
                ? h(
                    "div.field",
                    h("span.field-label", { text: t("pm.delete.apply_mode") }),
                    segmented(
                      [
                        ["one", t("pm.delete.mode.one")],
                        ["per_rule", t("pm.delete.mode.per_rule")],
                      ],
                      mode,
                      (next) => {
                        mode = next;
                        syncMode();
                      }
                    )
                  )
                : null,
              sharedBox,
              perRuleBox,
            ],
      ]
    : [];
  const selectedPart = losesSelected
    ? h(
        "label.field",
        h("span.field-label", { text: t("pm.delete.next_selected") }),
        replacementSelect(ranked, nextSelected, (value) => (nextSelected = value), {
          recommended,
          extra: [["direct", t("pm.delete.choice.direct_all")]],
        }),
        h("div.hint", { text: t("pm.delete.next_selected_hint") })
      )
    : null;

  const choice = await dialog({
    title: t(affectedRules.length ? "pm.delete.title_used" : "pm.delete.title"),
    iconName: "alert",
    large: affectedRules.length > 1,
    build: () =>
      h(
        "div.form.delete-dialog",
        h("p.dialog-text", { text: baseText }),
        ranked.length ? h("div.field", h("span.field-label", { text: t("pm.delete.alternatives") }), replacementTable(ranked, recommended)) : null,
        rulesPart,
        selectedPart
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: null },
      { label: t("pm.delete.action_apply"), kind: "danger", action: "apply", value: "apply" },
    ],
  });
  if (choice !== "apply") return;

  const resolve = (ruleId, raw) => {
    if (raw === "direct") return { rule_id: ruleId, action: "direct", proxy_id: null };
    if (typeof raw === "string" && raw.startsWith("proxy:")) {
      const proxyId = Number(raw.slice("proxy:".length));
      if (Number.isFinite(proxyId)) return { rule_id: ruleId, action: "proxy", proxy_id: proxyId };
    }
    return { rule_id: ruleId, action: "disable", proxy_id: null };
  };
  const resolutions = affectedRules.map((rule) => resolve(rule.id, mode === "one" || ranked.length === 0 ? shared : perRule.get(rule.id)));

  // The new connection for every site is chosen before the old one goes,
  // so there is no moment without one.
  if (losesSelected) {
    try {
      if (nextSelected.startsWith("proxy:")) await call("proxy.activate", { id: Number(nextSelected.slice("proxy:".length)) });
      else await call("proxy.set_mode", { mode: "direct" });
    } catch (error) {
      showError(error);
      await reload();
      return;
    }
  }
  for (const id of ids) selected.delete(id);
  const result = await mutate("proxy.delete", { ids, resolutions });
  if (result) {
    const moved = resolutions.filter((r) => r.action === "proxy").length;
    const off = resolutions.filter((r) => r.action === "disable").length;
    const direct = resolutions.filter((r) => r.action === "direct").length;
    const parts = [
      moved ? tn("pm.delete.done_moved", moved) : "",
      direct ? tn("pm.delete.done_direct", direct) : "",
      off ? tn("pm.delete.done_disabled", off) : "",
    ].filter(Boolean);
    if (parts.length) toast(parts.join(" "), off ? "warn" : "ok");
  }
  return result?.deleted === ids.length;
}

/**
 * Switches proxies on or off. A proxy switched off stays in the list with
 * its rules; the sites of those rules are refused while it is off (never
 * sent directly), which is said before it happens.
 */
async function setEnabled(ids, enabled) {
  const proxies = ids.map((id) => proxyById(id)).filter(Boolean);
  if (proxies.length === 0) return;
  if (!enabled) {
    if (state.mode === "fixed" && !state.auto_country && ids.includes(state.active_id)) {
      toast(t("error.proxy_selected"), "warn");
      return;
    }
    const used = state.rules.filter((rule) => rule.enabled && rule.action === "proxy" && ids.includes(rule.proxy_id));
    if (used.length) {
      const ok = await confirmDialog({
        title: t(proxies.length === 1 ? "pm.disable.title_one" : "pm.disable.title"),
        text: [
          proxies.length === 1 ? t("pm.disable.one", { name: proxies[0].name }) : tn("pm.disable.many", proxies.length),
          tn("pm.disable.rules", used.length, { list: used.slice(0, 3).map(ruleLabel).join(", ") }),
        ].join(" "),
        confirmLabel: t("pm.disable.confirm"),
        iconName: "power",
      });
      if (!ok) return;
    }
  }
  const result = await mutate("proxy.set_enabled", { ids, enabled });
  if (result) {
    toast(
      proxies.length === 1
        ? t(enabled ? "pm.enabled_one" : "pm.disabled_one", { name: proxies[0].name })
        : tn(enabled ? "pm.enabled_many" : "pm.disabled_many", proxies.length),
      "ok"
    );
  }
}

async function setGroup(ids) {
  const input = h("input.input", { type: "text", maxLength: 40, placeholder: t("pm.group_placeholder"), attrs: { list: "pm-groups" } });
  const ok = await dialog({
    title: t("pm.set_group"),
    iconName: "folder",
    build: () =>
      h(
        "div.form",
        h(
          "label.field",
          h("span.field-label", { text: t("pm.field.group") }),
          input,
          groupList(),
          h("div.hint", { text: t("pm.group_hint") })
        )
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      { label: t("common.apply"), kind: "primary", value: true },
    ],
  });
  if (ok === true) await mutate("proxy.set_group", { ids, group: input.value });
}

function groupList() {
  return h("datalist", { id: "pm-groups" }, state.groups.map((group) => h("option", { value: group })));
}

/** How each thing the host can say about a proxy's safety is shown. */
const NOTE_CLASS = {
  link_encrypted: "ok",
  link_unencrypted: "warn",
  credentials_cleartext: "warn",
  vless_unencrypted: "warn",
  vless_certificate_unverified: "warn",
  vless_tls_fingerprint: "",
  hysteria2_certificate_unverified: "warn",
  hysteria2_tls_fingerprint: "",
  operator_sees_destinations: "",
};

function safetyNotes(codes, isKey) {
  return codes.map((code) => {
    const kindClass = NOTE_CLASS[code] || "";
    // A key's server is a VPN server, not "the proxy".
    const text = t(isKey && code === "link_encrypted" ? "pm.note.key_encrypted" : `pm.note.${code}`);
    return h("div.safety-note", { class: kindClass }, icon(kindClass === "ok" ? "lock" : "info"), h("span", { text }));
  });
}

/** The subscription errors that come with the panel's own notice. */
const DEVICE_CODES = ["device_not_accepted", "device_limit"];

/** The kinds whose profile is a VPN key: its link is all there is to it. */
const KEY_KINDS = ["vless", "hysteria2"];
const isKeyKind = (kind) => KEY_KINDS.includes(kind);

/** "HTTP", "SOCKS5" - and "VPN" for a key. */
function kindLabel(kind) {
  return isKeyKind(kind) ? t("pm.key.kind") : kind.toUpperCase();
}

/** What protects a key's connection, in the user's language. */
function keyDetail(detail) {
  return detail
    .replace("TLS, certificate not verified", t("pm.key.detail.unverified"))
    .replace("no encryption", t("pm.key.detail.none"));
}

/**
 * What a check found. A `direct` check went around every proxy, so it has
 * no proxy timings to show.
 */
function checkSummary(result, direct) {
  if (!result.ok) return notice("danger", statusText(result.status));
  const found = [
    [t("pm.result.ip"), result.external_ip || t("pm.result.not_reported")],
    [
      t("pm.result.country"),
      result.country ? t("pm.result.country_by", { country: result.country, source: result.source || "" }) : t("pm.result.not_reported"),
    ],
  ];
  const lines = direct
    ? [...found, [t("pm.result.response"), msOrDash(result.latency_ms)]]
    : [
        [t("pm.result.connect"), msOrDash(result.connect_ms)],
        [t("pm.result.tunnel"), msOrDash(result.tunnel_ms)],
        [t("pm.result.latency"), msOrDash(result.latency_ms)],
        ...found,
      ];
  return notice(
    "ok",
    h("div.result-grid", lines.map(([label, value]) => [h("span.muted", { text: label }), h("span", { text: value })]))
  );
}

// ---------------------------------------------------------------- VPN keys --

/** Why a line of pasted keys cannot be used. */
function keyProblem(key) {
  const known = `pm.key.error.${key.code}`;
  return has(known) ? t(known, { what: key.subject || "" }) : t("pm.key.error.unknown");
}

/** What a text of keys holds, as the host read it. */
function keyPreview(preview) {
  if (!preview || preview.total === 0) return [];
  const rows = preview.keys.map((key) => {
    if (!key.ok) {
      return h("div.key-row.bad", icon("alert"), h("div.grow", { text: t("pm.key.line", { line: key.line, reason: keyProblem(key) }) }));
    }
    const address = endpoint(key);
    // A key without a name is listed by its address, which then is not
    // repeated below it.
    return h(
      "div.key-row.ok",
      icon("check"),
      h(
        "div.grow",
        h("div.key-name", { text: key.name || address }),
        h("div.key-sub", { text: key.name ? `${address} · ${keyDetail(key.summary)}` : keyDetail(key.summary) })
      )
    );
  });
  return [
    h("div.key-count", { text: t("pm.key.usable", { usable: preview.usable, total: preview.total }) }),
    ...(preview.truncated ? [notice("warn", t("pm.key.truncated", { limit: preview.limit || preview.total }))] : []),
    h("div.key-list", rows),
  ];
}

/**
 * Adds VPN keys: a `vless://` link, several of them, or a subscription
 * address the keys are fetched from. `initial` is text to start with.
 */
async function keyDialog(initial) {
  const text = h("textarea.textarea.mono", { rows: 4, spellcheck: false, placeholder: t("pm.key.placeholder") });
  text.value = initial || "";
  const group = h("input.input", { type: "text", maxLength: 40, attrs: { list: "pm-groups" } });
  const consent = h("input.check", { type: "checkbox" });
  const consentRow = h("label.check-row.hidden", consent, h("span", { text: t("pm.key.consent") }));
  // Some subscriptions count devices and give their keys only to the devices
  // they have counted: the fetch tells the server which device this is, unless
  // the user turns that off. On by default, since such keys need it.
  const device = h("input.check", { type: "checkbox", checked: true });
  const deviceRow = h("label.check-row.hidden", device, h("span", { text: t("pm.key.device") }));
  const status = h("div.key-status");
  const preview = h("div.key-preview");
  // Keys fetched from a subscription address, and the address they are
  // from: what is added is then the fetched text, not the address.
  let fetched = null;
  // Address whose status notice is currently owned by fetchKeys (pending,
  // untrusted certificate prompt, or fetch error) so a concurrent or later
  // preview refresh for that same address cannot overwrite it.
  let fetchOwner = null;
  let previewSeq = 0;
  let fetchSeq = 0;
  let usable = 0;
  let addButton = null;

  const source = () => (fetched && fetched.address === text.value.trim() ? fetched.text : text.value);
  const resetStaleFetch = (value) => {
    let changed = false;
    if (fetched && fetched.address !== value) {
      fetched = null;
      changed = true;
    }
    if (fetchOwner !== null && fetchOwner !== value) {
      fetchOwner = null;
      device.disabled = false;
      fetchSeq++;
      changed = true;
    }
    if (changed) previewSeq++;
  };
  const refresh = async () => {
    const value = text.value.trim();
    resetStaleFetch(value);
    const seq = ++previewSeq;
    if (!value) {
      mount(status, null);
      mount(preview, null);
      usable = 0;
    } else {
      let result;
      try {
        result = await call("proxy.key_preview", { text: source(), allow_insecure: consent.checked });
      } catch (error) {
        if (seq !== previewSeq || text.value.trim() !== value) return;
        // Not a fetch failure: the fetch (if any) already succeeded and
        // its own notice is still in status, untouched. This is reported
        // on its own, as the other two callers of refresh() already do,
        // leaving usable/the button exactly as they verifiably were.
        showError(error);
        if (addButton) addButton.disabled = usable === 0;
        return;
      }
      if (seq !== previewSeq || text.value.trim() !== value) return;
      usable = result.usable;
      consentRow.classList.toggle("hidden", result.needs_consent === 0 && !consent.checked);
      const canSendDevice =
        Boolean(result.subscription) &&
        (result.device_eligible !== undefined ? Boolean(result.device_eligible) : /^https:\/\//i.test(value));
      deviceRow.classList.toggle("hidden", !canSendDevice);
      const fetchedCurrent = Boolean(fetched && fetched.address === value);
      const fetchOwnsStatus = fetchOwner === value;
      if (result.subscription && !fetchedCurrent) {
        if (!fetchOwnsStatus) {
          mount(
            status,
            notice(
              "info",
              t("pm.key.subscription"),
              h("button.btn.small.primary", { attrs: { "data-action": "fetch" }, onclick: () => fetchKeys(value) }, t("pm.key.fetch"))
            )
          );
        }
        mount(preview, null);
      } else if (result.total === 0) {
        if (!fetchOwnsStatus) mount(status, notice("warn", t("pm.key.none")));
        mount(preview, null);
      } else {
        if (!fetchedCurrent && !fetchOwnsStatus) mount(status, null);
        mount(preview, keyPreview(result));
      }
    }
    if (addButton) addButton.disabled = usable === 0;
  };
  const fetchKeys = async (address, trusted) => {
    const seq = ++fetchSeq;
    const sendDevice = /^https:\/\//i.test(address) && device.checked;
    device.disabled = true;
    // Supersede any in-flight preview request before replacing status.
    previewSeq++;
    fetchOwner = address;
    mount(status, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.key.fetching") })));
    try {
      const answer = await call("proxy.key_fetch", {
        url: address,
        ...(trusted ? { trusted } : {}),
        device: sendDevice,
      });
      if (seq !== fetchSeq || text.value.trim() !== address) return;
      if (answer.untrusted) {
        // Not fetched: the user decides about exactly this certificate.
        mount(
          status,
          notice(
            "warn",
            h(
              "div",
              h("b", { text: t("pm.key.untrusted.title") }),
              h("div", { text: t("pm.key.untrusted.text") }),
              h("div.mono.fingerprint", { text: answer.untrusted.fingerprint }),
              h(
                "button.btn.small",
                { attrs: { "data-action": "trust" }, onclick: () => fetchKeys(address, answer.untrusted.fingerprint) },
                t("pm.key.untrusted.accept")
              )
            )
          )
        );
        return;
      }
      fetchOwner = null;
      previewSeq++;
      // What it takes to fetch it again by itself: kept with the keys.
      fetched = {
        address,
        text: answer.text,
        subscription: {
          url: address,
          device: sendDevice,
          ...(trusted ? { trusted } : {}),
          ...(answer.meta ? { meta: answer.meta } : {}),
        },
      };
      const title = answer.meta && answer.meta.title ? answer.meta.title : "";
      const okMsg = title ? t("pm.key.fetched_named", { title }) : t("pm.key.fetched");
      mount(status, answer.unprotected ? notice("warn", t("pm.key.unprotected")) : notice("ok", okMsg));
      await refresh();
    } catch (error) {
      if (seq !== fetchSeq || text.value.trim() !== address) return;
      const known = `pm.key.fetch_error.${error && error.code}`;
      if (!has(known)) console.warn("key fetch failed:", (error && error.message) || String(error));
      // The panel's own notice about the device is shown as it wrote it.
      const panelNotice = DEVICE_CODES.includes(error && error.code) && error.message ? error.message : "";
      mount(
        status,
        notice(
          "danger",
          h(
            "div",
            h("div", { text: t("pm.key.fetch_failed", { reason: t(has(known) ? known : "pm.key.fetch_error.unknown") }) }),
            ...(panelNotice ? [h("div.mono", { text: panelNotice })] : [])
          )
        ),
        h("button.btn.small", { attrs: { "data-action": "fetch" }, onclick: () => fetchKeys(address, trusted) }, t("pm.key.fetch"))
      );
    } finally {
      if (seq === fetchSeq) device.disabled = false;
    }
  };
  const later = debounce(() => refresh().catch(showError), 250);
  text.addEventListener("input", () => {
    resetStaleFetch(text.value.trim());
    later();
  });
  consent.addEventListener("change", () => refresh().catch(showError));

  const added = await dialog({
    title: t("pm.key.title"),
    iconName: "link",
    large: true,
    build: () => {
      setTimeout(() => {
        addButton = document.querySelector('.dialog [data-action="add-keys"]');
        refresh().catch(showError);
      }, 0);
      return h(
        "div.form",
        h(
          "label.field",
          h("span.field-label", { text: t("pm.key.field") }),
          text,
          h("div.hint", { text: t(state.vault.persistent ? "pm.key.hint" : "pm.key.hint_session") })
        ),
        status,
        preview,
        consentRow,
        deviceRow,
        h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList()),
        h("div.hint", { text: t("pm.key.supported") })
      );
    },
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("pm.key.add_button"),
        kind: "primary",
        action: "add-keys",
        onclick: async () => {
          const fromSubscription = fetched && fetched.address === text.value.trim() ? fetched.subscription : null;
          const report = await call("proxy.key_add", {
            text: source(),
            allow_insecure: consent.checked,
            group: group.value,
            ...(fromSubscription ? { subscription: fromSubscription } : {}),
          });
          const summary = t("pm.key.done", { added: report.added, updated: report.updated, existing: report.existing, rejected: report.rejected });
          toast(
            report.truncated ? `${summary} ${t("pm.key.truncated", { limit: report.limit || report.added })}` : summary,
            report.truncated ? "warn" : "ok"
          );
        },
      },
    ],
  });
  if (added) await reload();
}

/** A key is what its link says: only how it is listed can be changed. */
async function editKey(proxy) {
  const name = h("input.input", { type: "text", maxLength: 80, value: proxy.name });
  const group = h("input.input", { type: "text", maxLength: 40, value: proxy.group, attrs: { list: "pm-groups" } });
  const notes = h("input.input", { type: "text", maxLength: 500, value: proxy.notes || "" });
  const favorite = h("input.check", { type: "checkbox", checked: proxy.favorite });
  const result = h("div.test-result");
  await dialog({
    title: t("pm.key.edit"),
    iconName: "link",
    large: true,
    build: () =>
      h(
        "div.form",
        notice("info", h("div", h("b", { text: `${endpoint(proxy)} · ${keyDetail(proxy.detail || "")}` }), h("div", { text: t("pm.key.edit_hint") }))),
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.field.name") }), name),
          h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList())
        ),
        h("label.field", h("span.field-label", { text: t("pm.field.notes") }), notes),
        h("label.check-row", favorite, h("span", { text: t("pm.field.favorite") })),
        h("div.safety-notes", safetyNotes(proxy.safety || [], true)),
        result
      ),
    buttons: [
      {
        label: t("pm.test"),
        kind: "ghost",
        left: true,
        onclick: async () => {
          mount(result, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") })));
          try {
            const checked = await call("proxy.test_draft", {
              id: proxy.id,
              proxy: { name: proxy.name, kind: proxy.kind, host: proxy.host, port: proxy.port },
            });
            mount(result, checkSummary(checked));
          } catch (error) {
            mount(result, notice("danger", errorText(error)));
          }
          return false;
        },
      },
      { label: t("pm.key.replace"), kind: "ghost", value: "replace" },
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          await call("proxy.update", {
            id: proxy.id,
            proxy: { name: name.value, kind: proxy.kind, host: proxy.host, port: proxy.port, group: group.value, favorite: favorite.checked, notes: notes.value },
          });
        },
      },
    ],
  }).then((value) => (value === "replace" ? keyDialog() : null));
  await reload();
}

async function editProxy(proxy) {
  if (proxy && isKeyKind(proxy.kind)) return editKey(proxy);
  const editing = !!proxy;
  const name = h("input.input", { type: "text", maxLength: 80, value: proxy ? proxy.name : "", placeholder: t("pm.field.name_placeholder") });
  const host = h("input.input", { type: "text", value: proxy ? proxy.host : "", placeholder: "proxy.example.com", spellcheck: false });
  // A new proxy starts as HTTP, with the usual port of that type.
  const port = h("input.input", { type: "number", min: 1, max: 65535, value: proxy ? proxy.port : editor.http.port });
  const username = h("input.input", { type: "text", value: proxy ? proxy.username : "", autocomplete: "off", spellcheck: false });
  const kept = !!(proxy && proxy.has_password);
  const password = h("input.input", {
    type: "password",
    autocomplete: "new-password",
    placeholder: kept ? t("pm.field.password_kept") : "",
  });
  const clearPassword = h("input.check", { type: "checkbox" });
  const group = h("input.input", { type: "text", maxLength: 40, value: proxy ? proxy.group : "", attrs: { list: "pm-groups" } });
  const notes = h("input.input", { type: "text", maxLength: 500, value: proxy ? proxy.notes : "" });
  const favorite = h("input.check", { type: "checkbox", checked: proxy ? proxy.favorite : false });
  const safety = h("div.safety-notes");
  const result = h("div.test-result");
  // Once supplied by a user, saved profile or pasted address, a port is
  // explicit, even when it happens to be another protocol's default.
  let explicitPort = editing;
  port.addEventListener("input", () => { explicitPort = !!port.value; });
  const kind = select(formKinds(), proxy ? proxy.kind : "http", (value) => {
    if (!explicitPort) port.value = editor[value].port;
    refreshNotes();
  });
  const refreshNotes = () => {
    const options = editor[kind.value];
    mount(safety, safetyNotes(username.value.trim() ? options.authenticated : options.anonymous));
  };
  username.addEventListener("input", refreshNotes);
  refreshNotes();

  // A whole proxy pasted into the address - "login:password@host:port",
  // "socks5://…", "host:port:login:password" - fills the fields it names.
  // A line without a login keeps the login and password typed; anything
  // else is pasted as text.
  const pasteNote = h("div.paste-note", { attrs: { "aria-live": "polite" } });
  const applyParsedProxy = (parsed) => {
    if (parsed.kind && parsed.kind !== kind.value) kind.value = parsed.kind;
    host.value = parsed.host;
    port.value = String(parsed.port);
    explicitPort = true;
    if (parsed.username !== null && parsed.username !== undefined) {
      username.value = parsed.username;
      password.value = parsed.password || "";
      clearPassword.checked = false;
    }
    refreshNotes();
    pasteNote.textContent =
      parsed.scheme && !parsed.kind
        ? t("pm.paste.unsupported", { scheme: parsed.scheme.toUpperCase() })
        : t(parsed.username !== null && parsed.username !== undefined ? "pm.paste.filled_auth" : "pm.paste.filled");
    pasteNote.classList.toggle("warn", !!(parsed.scheme && !parsed.kind));
  };
  host.addEventListener("paste", (event) => {
    const text = event.clipboardData ? event.clipboardData.getData("text") : "";
    const trimmed = text.trim();
    if (!trimmed || /[\r\n]/.test(trimmed) || (!trimmed.includes(":") && !trimmed.includes("@"))) return;
    const start = host.selectionStart ?? host.value.length;
    const end = host.selectionEnd ?? host.value.length;
    event.preventDefault();
    const restorePlain = () => {
      if (!host.isConnected) return;
      host.setRangeText(text, start, end, "end");
      host.dispatchEvent(new Event("input", { bubbles: true }));
    };
    call("proxy.parse_line", { text })
      .then((res) => {
        if (res && res.proxy) applyParsedProxy(res.proxy);
        else restorePlain();
      })
      .catch((error) => {
        if (error?.code === "unknown_command") {
          const parsed = parseProxyLine(text);
          if (parsed) applyParsedProxy(parsed);
          else restorePlain();
        } else {
          restorePlain();
        }
      });
  });

  const collect = () => {
    const input = {
      name: name.value,
      kind: kind.value,
      host: host.value,
      port: Number(port.value) || 0,
      username: username.value,
      group: group.value,
      favorite: favorite.checked,
      notes: notes.value,
    };
    // Absent = keep the stored password; "" = remove it.
    if (clearPassword.checked) input.password = "";
    else if (password.value) input.password = password.value;
    else if (!editing) input.password = "";
    return input;
  };

  await dialog({
    title: t(editing ? "pm.edit" : "pm.add"),
    iconName: "proxy",
    large: true,
    build: () =>
      h(
        "div.form",
        h(
          "div.form-row",
          h("label.field.fixed", h("span.field-label", { text: t("pm.field.type") }), kind),
          h("label.field", h("span.field-label", { text: t("pm.field.host") }), host),
          h("label.field.fixed.port", h("span.field-label", { text: t("pm.field.port") }), port)
        ),
        h("div.paste-hint", { text: t("pm.paste.hint") }),
        pasteNote,
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.field.username") }), username),
          h(
            "label.field",
            h("span.field-label", { text: t("pm.field.password") }),
            password,
            kept ? h("div.hint", { text: t("pm.field.password_keep_hint") }) : null
          )
        ),
        h("div.hint", { text: t(state.vault.persistent ? "pm.field.password_hint" : "pm.field.password_hint_session") }),
        kept ? h("label.check-row", clearPassword, h("span", { text: t("pm.field.clear_password") })) : null,
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.field.name") }), name),
          h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList())
        ),
        h("label.field", h("span.field-label", { text: t("pm.field.notes") }), notes),
        h("label.check-row", favorite, h("span", { text: t("pm.field.favorite") })),
        safety,
        result
      ),
    buttons: [
      {
        label: t("pm.test"),
        kind: "ghost",
        left: true,
        onclick: async () => {
          mount(result, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") })));
          try {
            mount(result, checkSummary(await call("proxy.test_draft", { id: proxy ? proxy.id : null, proxy: collect() })));
          } catch (error) {
            mount(result, notice("danger", errorText(error)));
          }
          return false;
        },
      },
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          await call(editing ? "proxy.update" : "proxy.add", { id: proxy ? proxy.id : null, proxy: collect() });
        },
      },
    ],
  });
  await reload();
}

// --------------------------------------------------------- import/export --

const LIST_FORMATS = [
  ["host_port", "host:port"],
  ["host_port_user_pass", "host:port:user:password"],
  ["user_pass_at_host_port", "user:password@host:port"],
  ["url", "scheme://user:password@host:port"],
  ["json", "Velocity JSON"],
];

const archivePassword = (repeat = false, opening = false) => h("input.input", {
  type: "password", autocomplete: opening ? "current-password" : "new-password", maxLength: 256,
  placeholder: t(repeat ? "pm.archive.repeat" : "pm.archive.password"),
  attrs: { "aria-label": t(repeat ? "pm.archive.repeat" : "pm.archive.password") },
});

/** Keep each provider's country selection independent, including identical names. */
function archivePicker(links, scoped) {
  const regions = countryRows((state.countries || []).filter((group) => !group.provider_pool));
  const live = new Set(scoped.filter((p) => p.kind === "vless" && !p.subscription_missing).map((p) => p.id));
  const summaries = [];
  const nodes = links.map((sub) => {
    const whole = h("input.check", { type: "checkbox", dataset: { entire: sub.id } });
    const allText = t(sub.vless_countries ? "pm.archive.kept" : "pm.archive.all");
    const status = h("span.hint", { attrs: { "aria-live": "polite" } });
    const items = [];
    const update = () => {
      const picked = items.filter((item) => item.box.checked);
      status.textContent = whole.checked ? allText : t("pm.archive.count", {
        countries: picked.length, servers: picked.reduce((sum, item) => sum + item.count, 0),
      });
    };
    const byCode = new Map(regions.filter((r) => r.country[0] === sub.id).map((r) => [r.code, r.ids]));
    // Re-exporting a filtered subscription must also work before the first refresh.
    for (const code of sub.vless_countries || []) if (!byCode.has(code)) byCode.set(code, []);
    const places = countryRows([...byCode].map(([code, ids]) => ({ country: [sub.id, code], ids })));
    for (const place of places) {
      const count = place.ids.filter((id) => live.has(id)).length;
      if (!count && !sub.vless_countries?.includes(place.code)) continue;
      const box = h("input.check", { type: "checkbox", dataset: { region: place.code } });
      box.onchange = () => { whole.checked = false; update(); };
      const row = h("label.transfer-region", box,
        h("span.country-emblem", { text: place.code, dataset: { code: place.code } }),
        h("span.country-name", { text: place.name }),
        h("span.country-count", { text: String(count) })
      );
      items.push({ code: place.code, name: place.name, haystack: (place.name + " " + place.code).toLowerCase(), row, count, box });
    }
    whole.onchange = () => {
      for (const item of items) item.box.checked = false;
      update();
    };
    const title = sub.title ? sub.title + " · " + sub.host : sub.host;
    const search = h("input.input", { type: "search", placeholder: t("pm.countries.search"),
      attrs: { "aria-label": t("pm.countries.search") + " · " + title } });
    const empty = h("div.hint", { hidden: true, text: t("pm.no_match") });
    search.oninput = () => {
      const q = search.value.trim().toLowerCase();
      let any = false;
      for (const item of items) {
        const show = !q || item.haystack.includes(q);
        item.row.hidden = !show;
        if (show) any = true;
      }
      empty.hidden = any;
    };
    summaries.push(() => {
      if (whole.checked) return { id: sub.id, countries: null };
      const countries = items.filter((item) => item.box.checked).map((item) => item.code);
      return countries.length ? { id: sub.id, countries } : null;
    });
    update();
    return h("div.transfer-source", { dataset: { source: sub.id } },
      h("label.check-row", whole, h("span.grow", { text: title }), h("span.muted", { text: allText })),
      items.length ? h("div.transfer-list",
        h("div.transfer-heading", h("strong", { text: "VLESS" }), status),
        search, h("div.transfer-grid", items.map((item) => item.row)), empty
      ) : null
    );
  });
  return { nodes, selected: () => summaries.map((read) => read()).filter(Boolean) };
}


function archiveOptions(ids) {
  const selectedIds = new Set(ids);
  const scope = state.proxies.filter((p) => !ids.length || selectedIds.has(p.id));
  const manual = scope.filter((p) => p.subscription_id == null && Object.hasOwn(editor, p.kind)).map((p) => p.id);
  const links = (state.subscriptions || []).filter((s) => !ids.length || scope.some((p) => p.subscription_id === s.id));
  const include = h("input.check", { type: "checkbox", checked: !!ids.length });
  const picker = archivePicker(links, scope);
  const password = archivePassword();
  const repeat = archivePassword(true);
  const problem = h("div.hint.warn", { attrs: { role: "alert" } });
  const hint = h("div.hint");
  const node = h("div.field",
    hint,
    manual.length ? h("label.check-row", include, h("span", { text: t("pm.archive.manual", { count: manual.length }) })) : null,
    links.length ? h("div.field-label", { text: t("pm.archive.links") }) : null,
    picker.nodes,
    password, repeat, problem
  );
  return {
    node, available: !!(manual.length || links.length), withLinks: links.length > 0,
    clear() { password.value = repeat.value = problem.textContent = ""; },
    setFormat(format) {
      this.clear();
      password.hidden = repeat.hidden = format !== "protected";
      hint.classList.toggle("warn", format === "plain");
      hint.textContent = t(format === "plain" ? "pm.archive.plain_hint" : "pm.archive.hint");
    },
    async save(format) {
      const protectedFile = format === "protected";
      const proxies = include.checked ? manual : [];
      const subscriptions = picker.selected();
      if (!proxies.length && !subscriptions.length) problem.textContent = t("pm.archive.empty");
      else if (proxies.length > 2000) problem.textContent = t("pm.archive.limit");
      else if (protectedFile && [...password.value.trim()].length < 12) problem.textContent = t("pm.archive.password");
      else if (protectedFile && password.value !== repeat.value) problem.textContent = t("pm.archive.mismatch");
      else {
        await call("proxy.archive_export", { ids: proxies, subscriptions, password: protectedFile ? password.value : null });
        this.clear();
        toast(t("pm.export.confirm_in_bar"), "ok");
        return true;
      }
      return false;
    },
  };
}

async function importDialog() {
  const text = h("textarea.textarea.mono", { rows: 9, spellcheck: false, placeholder: t("pm.import.placeholder") });
  const group = h("input.input", { type: "text", maxLength: 40, attrs: { list: "pm-groups" } });
  const preview = h("div.import-preview");
  let archive = null;
  const filename = h("div.field-label", { style: { overflowWrap: "anywhere" } });
  const password = archivePassword(false, true);
  const device = h("input.check", { type: "checkbox" });
  const problem = h("div.hint.warn", { attrs: { role: "alert" } });
  const plainWarning = h("div.hint.warn", { text: t("pm.archive.plain_hint"), hidden: true });
  const transfer = h("div.field", { hidden: true }, filename, password, plainWarning,
    h("div.hint", { text: t("pm.archive.restore") }),
    h("label.check-row", device, h("span", { text: t("pm.archive.local") })), problem);
  let formatValue = "host_port";
  let kindValue = "http";
  const refresh = debounce(async () => {
    if (archive || !text.value.trim()) return mount(preview, null);
    try {
      const report = await call("proxy.import_preview", {
        text: text.value,
        format: formatValue,
        kind: kindValue,
        group: group.value,
      });
      mount(preview, importReport(report, formatValue));
    } catch (error) {
      mount(preview, notice("danger", errorText(error)));
    }
  }, 250);
  text.addEventListener("input", refresh);
  const format = select(LIST_FORMATS, formatValue, (value) => {
    formatValue = value;
    kind.disabled = value === "json";
    refresh();
  });
  const kind = select(formKinds(), kindValue, (value) => {
    kindValue = value;
    refresh();
  });
  const plain = h("div.field",
    h("div.form-row",
      h("label.field", h("span.field-label", { text: t("pm.import.format") }), format),
      h("label.field.fixed", h("span.field-label", { text: t("pm.import.kind") }), kind),
      h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList())
    ),
    h("div.hint", { text: t("pm.import.format_hint") }), text
  );
  await dialog({
    title: t("pm.import.title"),
    iconName: "upload",
    large: true,
    build: () =>
      h(
        "div.form", plain, transfer,
        h(
          "div.tools",
          h(
            "button.btn.small",
            {
              onclick: async () => {
                const file = await pickTextFile(".vproxy,.txt,.csv,.json,.list,text/plain,application/json");
                if (!file) return;
                archive = null;
                text.value = password.value = problem.textContent = "";
                device.checked = false;
                transfer.hidden = true;
                plain.hidden = preview.hidden = false;
                mount(preview, null);
                if (file.error) return toast(t("pm.import.too_large"), "danger");
                if (/\.vproxy$/i.test(file.name) || file.text.startsWith("VELOCITY-PROXY-")) {
                  if (file.text.length > 1500000) return toast(t("pm.import.too_large"), "danger");
                  archive = file;
                  password.hidden = file.text.startsWith("VELOCITY-PROXY-PLAIN-1:");
                  plainWarning.hidden = !password.hidden;
                  filename.textContent = file.name;
                  plain.hidden = preview.hidden = true;
                  transfer.hidden = false;
                  if (!password.hidden) password.focus();
                  return;
                }
                text.value = file.text;
                if (file.name.toLowerCase().endsWith(".json")) {
                  formatValue = "json";
                  format.value = "json";
                  kind.disabled = true;
                }
                refresh();
              },
            },
            icon("file"),
            t("pm.import.from_file")
          )
        ),
        preview
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.import"),
        kind: "primary",
        onclick: async () => {
          if (archive) {
            try {
              const result = await call("proxy.archive_import", { text: archive.text, password: password.hidden ? null : password.value, local_device: device.checked });
              password.value = "";
              toast(t("pm.archive.done", result), "ok");
              return true;
            } catch (error) {
              problem.textContent = t(error.code === "archive_busy" ? "pm.archive.busy" :
                error.code === "archive_restore" ? "pm.archive.failed" :
                password.hidden ? "pm.archive.corrupt" : "pm.archive.invalid");
              if (!password.hidden) {
                password.focus();
                password.select();
              }
              return false;
            }
          }
          if (!text.value.trim()) return false;
          const report = await call("proxy.import", {
            text: text.value,
            format: formatValue,
            kind: kindValue,
            group: group.value,
          });
          toast(
            t("pm.import.done", { added: report.added, existing: report.existing, rejected: report.rejected_count }),
            report.added ? "ok" : ""
          );
          return true;
        },
      },
    ],
  });
  await reload();
}

/** Why a line of an imported list was left out, in the user's language. */
function lineProblem(line, format) {
  if (line.code === "wrong_shape") {
    const shape = LIST_FORMATS.find(([value]) => value === format);
    return t("pm.import.error.wrong_shape", { format: shape ? shape[1] : format });
  }
  if (has(`pm.import.error.${line.code}`)) return t(`pm.import.error.${line.code}`);
  // The rest are the checks every proxy goes through, worded as sentences.
  if (has(`error.${line.code}`)) return clause(t(`error.${line.code}`));
  return t("pm.import.error.other");
}

function importReport(report, format) {
  const parts = [
    notice(
      report.accepted ? "ok" : "warn",
      t("pm.import.summary", {
        accepted: report.accepted,
        duplicates: report.duplicates,
        rejected: report.rejected_count,
      })
    ),
  ];
  if (report.truncated) parts.push(notice("warn", t("pm.import.truncated", { n: report.truncated })));
  if (report.sample.length) {
    parts.push(
      h(
        "div.sample",
        report.sample.map((item) =>
          h("div.mono", {
            text:
              `${item.kind}  ${item.host}:${item.port}` +
              (item.username ? `  ${item.username}` : "") +
              (item.has_password ? "  ••••••" : ""),
          })
        )
      )
    );
  }
  if (report.rejected.length) {
    parts.push(
      h(
        "div.rejected",
        report.rejected.map((line) => h("div", { text: t("pm.import.line", { line: line.line, message: lineProblem(line, format) }) }))
      )
    );
  }
  return parts;
}

async function exportDialog(ids) {
  const archive = archiveOptions(ids);
  let formatValue = archive.withLinks ? "plain" : "host_port";
  const formats = [
    ["host_port", "host:port"],
    ["host_port_user_pass", "host:port:user:password"],
    ["url", "scheme://user:password@host:port"],
    ["json", "Velocity JSON"],
  ];
  if (archive.available) formats.unshift(["plain", t("pm.archive.plain")], ["protected", t("pm.archive.format")]);
  const passwords = h("input.check", { type: "checkbox" });
  const row = h("label.check-row", passwords, h("span", { text: t("pm.export.include_passwords") }));
  const warning = h("div.export-warning");
  const isArchive = () => formatValue === "protected" || formatValue === "plain";
  function sync() {
    archive.node.hidden = !isArchive();
    row.hidden = isArchive();
    if (isArchive()) passwords.checked = false;
    archive.setFormat(formatValue);
    mount(warning, passwords.checked ? notice("danger", t("pm.export.password_warning")) : null);
    const copy = document.querySelector(".dialog [data-action='copy-export']");
    if (copy) copy.disabled = isArchive() || passwords.checked;
  }
  passwords.addEventListener("change", sync);
  sync();
  if (archive.withLinks) queueMicrotask(sync);
  const fetchText = async () =>
    call("proxy.export", { ids, format: formatValue, include_passwords: passwords.checked });
  await dialog({
    title: ids.length ? tn("pm.export.title_selected", ids.length) : t("pm.export.title"),
    iconName: "download",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("pm.export.format") }), select(formats, formatValue, (value) => { formatValue = value; sync(); })),
        archive.node, row,
        warning
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.copy"),
        kind: "ghost",
        action: "copy-export",
        onclick: async () => {
          if (isArchive() || passwords.checked) return;
          const result = await fetchText();
          await navigator.clipboard.writeText(result.text);
          toast(t("common.copied"), "ok");
        },
      },
      {
        label: t("pm.export.save"),
        kind: "primary",
        onclick: async () => {
          if (isArchive()) return archive.save(formatValue);
          const result = await fetchText();
          if (result.confirm) {
            // The browser took it from here.
            toast(t("pm.export.confirm_in_bar"), "ok");
            return;
          }
          saveTextFile(`velocity-proxies.${result.extension}`, result.text, result.extension === "json" ? "application/json" : "text/plain");
        },
      },
    ],
  });
}

// ------------------------------------------------------------------ rules --

const ACTIONS = () => [
  ["proxy", t("pm.rule.action.proxy")],
  ["direct", t("pm.rule.action.direct")],
  ["block", t("pm.rule.action.block")],
];

async function removeRule(rule) {
  const patterns = rule.pattern.split("\n").filter(Boolean);
  const first = patterns[0] || `#${rule.id}`;
  const ok = await confirmDialog({
    title: t("pm.rule.delete.title"),
    text: t("pm.rule.delete.text", { pattern: first }),
    confirmLabel: t("common.delete"),
    danger: true,
  });
  if (ok) await mutate("proxy.rule_delete", { id: rule.id });
}

function updateRuleBulkControls() {
  const count = main.querySelector("[data-rule-count]");
  if (!count) return;
  count.textContent = tn("pm.selected", selectedRuleIds.size);
  main.querySelector('[data-action="delete-selected-rules"]').disabled = deletingRules || !selectedRuleIds.size;
  main.querySelector('[data-action="delete-all-rules"]').disabled = deletingRules || !state.rules.length;
}

async function removeRules(all) {
  if (deletingRules) return;
  const ids = state.rules.filter(rule => all || selectedRuleIds.has(rule.id)).map(rule => rule.id);
  if (!ids.length) return;
  deletingRules = true;
  let removed = false;
  try {
    const ok = await confirmDialog({
      title: t(all ? "pm.rule.bulk.all" : "pm.rule.bulk.selected"),
      text: t("pm.rule.bulk.confirm", { count: ids.length }),
      confirmLabel: t("common.delete"),
      danger: true,
    });
    if (ok) {
      const result = await mutate("proxy.rules_delete", { ids });
      removed = !!result?.deleted;
    }
  } finally {
    deletingRules = false;
    updateRuleBulkControls();
    if (removed && current === "rules") main.querySelector('[data-action="add-rule"]')?.focus();
  }
}

function poolTargetKey(target) {
  return target ? `${target.subscription_id}:${target.code}` : null;
}

function ruleNeedsProxy(rule) {
  return rule.action === "proxy" && rule.proxy_id == null && !rule.proxy_pool;
}

/** Saves a rule with some of its fields changed. */
function updateRule(rule, changes) {
  return mutate("proxy.rule_update", {
    id: rule.id,
    rule: { pattern: rule.pattern, action: rule.action, proxy_id: rule.proxy_id, enabled: rule.enabled, note: rule.note,
      ...(rule.proxy_pool ? { proxy_pool: rule.proxy_pool } : {}), ...changes },
  });
}

// Keep a pinned server visible, but leave the other individual members
// to the explicit manual choice in the full editor.
function groupedRuleMembers(pools) {
  return new Set(pools.flatMap(pool => pool.ids || []));
}

function openRuleSwitch(anchor, rule) {
  const current = rule.action === "proxy" ? rule.proxy_id : null;
  const proxy = current === null ? null : proxyById(current);
  const currentPool = poolTargetKey(rule.proxy_pool);
  const items = [];
  if (proxy && proxy.enabled === false) {
    items.push({ label: t("pm.rule.switch_on", { name: proxy.name }), icon: "power", action: "proxy-on", onclick: () => setEnabled([proxy.id], true) });
  }
  const pools = ruleGroups(countryRows(state.countries));
  for (const pool of pools) {
    const selected = poolTargetKey(pool.target) === currentPool;
    items.push({
      label: pool.name,
      icon: selected ? "check" : "shield-check",
      action: selected ? "current" : "use-pool",
      onclick: () => {
        if (!selected) updateRule(rule, {
          action: "proxy", proxy_id: null, proxy_pool: pool.target, enabled: ruleNeedsProxy(rule) || rule.enabled,
        });
      },
    });
  }
  const omitted = groupedRuleMembers(pools);
  omitted.delete(current);
  for (const candidate of replacements(omitted, 12).ranked) {
    items.push({
      label: proxyOptionLabel(candidate),
      icon: candidate.id === current ? "check" : isKeyKind(candidate.kind) ? "shield-check" : "proxy",
      action: candidate.id === current ? "current" : "use-proxy",
      onclick: () => {
        if (candidate.id === current) return;
        updateRule(rule, { action: "proxy", proxy_id: candidate.id, enabled: ruleNeedsProxy(rule) || rule.enabled,
          ...(rule.proxy_pool ? { proxy_pool: null } : {}) });
      },
    });
  }
  if (rule.action !== "direct") {
    items.push({ label: t("pm.rule.switch_direct"), icon: "globe", action: "use-direct", onclick: () => updateRule(rule, { action: "direct", proxy_id: null, ...(rule.proxy_pool ? { proxy_pool: null } : {}) }) });
  }
  items.push({ label: t("pm.rule.edit_full"), icon: "edit", action: "edit-rule", onclick: () => editRule(rule) });
  popupMenu(anchor, items);
}

/** Where a rule sends its sites, with the state of its proxy. */
function ruleTarget(rule) {
  if (rule.action === "direct") return h("span.rule-target.direct", icon("globe"), h("span", { text: t("pm.rule.action.direct") }));
  if (rule.action === "block") return h("span.rule-target.block", icon("close"), h("span", { text: t("pm.rule.action.block") }));
  if (rule.proxy_pool) {
    const key = poolTargetKey(rule.proxy_pool);
    const pool = ruleGroups(countryRows(state.countries)).find((item) => poolTargetKey(item.target) === key);
    const name = pool?.name || t("pm.rule.pool_missing");
    const unavailable = !pool || pool.count === 0;
    const message = unavailable ? t("pm.rule.pool_unavailable") : "";
    const button = h(
      unavailable ? "button.rule-target.warn.interactive" : "button.rule-target.proxy.interactive",
      {
        title: [name, message, t("pm.rule.click_to_change")].filter(Boolean).join("\n"),
        attrs: { "aria-haspopup": "menu", "data-state": unavailable ? "unavailable" : "pool" },
      },
      icon(unavailable ? "alert" : "shield-check"),
      h("span.rule-proxy-name", { text: name }),
      message ? h("span.rule-latency", { text: message }) : null,
      icon("chevron-down", "rule-caret")
    );
    button.addEventListener("click", () => openRuleSwitch(button, rule));
    return button;
  }
  const proxy = rule.proxy_id === null ? null : proxyById(rule.proxy_id);
  if (!proxy) {
    // Its proxy was deleted: the rule was kept (switched off), and asks
    // for a new one.
    const button = h(
      "button.rule-target.warn.interactive",
      { title: t("pm.rule.reassign_hint"), attrs: { "aria-haspopup": "menu", "data-state": "deleted" } },
      icon("alert"),
      h("span", { text: t(rule.enabled ? "pm.rule.proxy_missing" : "pm.rule.proxy_deleted") }),
      h("span.rule-reassign", { text: t("pm.rule.reassign") })
    );
    button.addEventListener("click", () => (state.proxies.length ? openRuleSwitch(button, rule) : editRule(rule, { enableOnSave: true })));
    return button;
  }
  const meta = proxyStatusMeta(proxy);
  const warn = meta.state === "disabled" || meta.state === "down" || meta.state === "failed";
  const button = h(
    warn ? "button.rule-target.warn.interactive" : "button.rule-target.proxy.interactive",
    {
      title: `${proxyOptionLabel(proxy)}\n${t("pm.rule.click_to_change")}`,
      attrs: { "aria-haspopup": "menu", "data-state": meta.state },
    },
    h("span.status-dot", { class: meta.state }),
    h("span.rule-kind", { text: kindLabel(proxy.kind) }),
    h("span.rule-proxy-name", { text: proxy.name }),
    meta.state === "ok"
      ? meta.latency
        ? h("span.rule-latency", { text: meta.latency })
        : null
      : meta.state === "unknown"
        ? null
        : h("span.rule-latency", { class: meta.state, text: meta.text }),
    icon("chevron-down", "rule-caret")
  );
  button.addEventListener("click", () => openRuleSwitch(button, rule));
  return button;
}

function ruleRow(rule, index, count) {
  const target = ruleTarget(rule);
  // A rule may list many domains. Only the first few are shown; the rest
  // open on demand, so a long rule does not take over the list.
  const patterns = rule.pattern.split("\n").filter((p) => p);
  const checkbox = h("input.check", {
    type: "checkbox", checked: selectedRuleIds.has(rule.id),
    attrs: { "aria-label": t("pm.rule.bulk.select", { pattern: patterns[0] || `#${rule.id}` }), "data-rule-select": String(rule.id) },
  });
  checkbox.addEventListener("change", () => {
    if (checkbox.checked) selectedRuleIds.add(rule.id);
    else selectedRuleIds.delete(rule.id);
    updateRuleBulkControls();
  });
  const SHOWN = 3;
  const patternsBox = h("div.title.mono.rule-patterns");
  let expanded = false;
  const drawPatterns = () => {
    const nodes = (expanded ? patterns : patterns.slice(0, SHOWN)).map((p) => h("div.rule-pattern", { text: p }));
    if (patterns.length > SHOWN) {
      nodes.push(
        h("button.rule-more", {
          text: expanded ? t("pm.rule.collapse") : t("pm.rule.more", { count: patterns.length - SHOWN }),
          onclick: () => {
            expanded = !expanded;
            drawPatterns();
          },
        })
      );
    }
    mount(patternsBox, ...nodes);
  };
  drawPatterns();
  const item = h(
    "div.list-item.rule",
    { class: rule.enabled ? "" : "disabled", tabIndex: -1 },
    h("div.rule-order", checkbox, h("span.rule-index", { text: String(index + 1) })),
    // The note names the rule (a preset's rules are told apart by it, even
    // with their list of sites folded).
    h("div.grow", rule.note ? h("div.rule-note", { title: rule.note }, icon("bookmark"), h("span", { text: rule.note })) : null, patternsBox),
    target,
    toggle(rule.enabled, (enabled, input) => {
      if (enabled && ruleNeedsProxy(rule)) {
        // Nothing to switch on without a proxy: one is chosen first.
        input.checked = false;
        editRule(rule, { enableOnSave: true });
        return;
      }
      updateRule(rule, { enabled });
    }),
    h(
      "div.row-actions.always",
      h(
        "button.icon-btn",
        { title: t("pm.rule.up"), attrs: { "aria-label": t("pm.rule.up") }, disabled: index === 0, onclick: () => mutate("proxy.rule_move", { id: rule.id, index: index - 1 }) },
        icon("back", "rot90")
      ),
      h(
        "button.icon-btn",
        {
          title: t("pm.rule.down"),
          attrs: { "aria-label": t("pm.rule.down") },
          disabled: index === count - 1,
          onclick: () => mutate("proxy.rule_move", { id: rule.id, index: index + 1 }),
        },
        icon("forward", "rot90")
      ),
      h("button.icon-btn", { title: t("common.edit"), attrs: { "aria-label": t("common.edit") }, onclick: () => editRule(rule) }, icon("edit")),
      h("button.icon-btn", { title: t("common.delete"), attrs: { "aria-label": t("common.delete") }, onclick: () => removeRule(rule) }, icon("trash"))
    )
  );
  return withContextMenu(item, () => [
    target instanceof HTMLButtonElement
      ? { label: t("pm.rule.change_route"), icon: "proxy", action: "rule-switch", onclick: () => openRuleSwitch(target, rule) }
      : { label: t("pm.rule.change_route"), icon: "proxy", action: "rule-switch", onclick: () => editRule(rule) },
    rule.enabled
      ? { label: t("pm.rule.turn_off"), icon: "power", action: "rule-off", onclick: () => updateRule(rule, { enabled: false }) }
      : {
          label: t("pm.rule.turn_on"),
          icon: "power",
          action: "rule-on",
          onclick: () => (ruleNeedsProxy(rule) ? editRule(rule, { enableOnSave: true }) : updateRule(rule, { enabled: true })),
        },
    { label: t("pm.rule.up"), icon: "chevron-up", action: "rule-up", disabled: index === 0, onclick: () => mutate("proxy.rule_move", { id: rule.id, index: index - 1 }) },
    {
      label: t("pm.rule.down"),
      icon: "chevron-down",
      action: "rule-down",
      disabled: index === count - 1,
      onclick: () => mutate("proxy.rule_move", { id: rule.id, index: index + 1 }),
    },
    "-",
    { label: t("common.edit"), icon: "edit", action: "rule-edit", onclick: () => editRule(rule) },
    { label: t("common.delete"), icon: "trash", action: "rule-delete", danger: true, onclick: () => removeRule(rule) },
  ]);
}

// Keep the picker inside its modal, so focus never leaves the dialog and
// the list uses the browser's own page theme instead of the OS popup.
let ruleChoiceId = 0;
function ruleChoice({ label, action, groups, value, onPick }) {
  const panelId = `rule-choice-${++ruleChoiceId}`;
  const selectedLabel = h("span");
  const trigger = h("button.btn.rule-choice-trigger", {
    type: "button",
    attrs: { "aria-label": label, "aria-expanded": "false", "aria-controls": panelId, "data-action": action },
  }, selectedLabel, icon("chevron-down"));
  const panel = h("div.rule-choice-panel", { id: panelId, hidden: true });
  const control = h("div.rule-choice", { attrs: { "data-dialog-disclosure": true } }, trigger, panel);
  const options = groups.flatMap((group) => group.options);
  const search = h("input.input", {
    type: "search", placeholder: t("common.search"), attrs: { "aria-label": t("common.search") },
  });
  const searchable = options.length > 10;
  let manual = false;
  const list = h("div.rule-choice-results");
  const items = [];
  panel.append(list);
  const update = () => {
    const selected = options.find((option) => option.value === value);
    selectedLabel.textContent = selected ? selected.label : label;
    if (value !== undefined) trigger.setAttribute("aria-label", selected ? label + ": " + selected.label : label);
  };
  const close = (focus = false) => {
    panel.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    if (focus) trigger.focus();
  };
  // Build rows only for the open control. A subscription can have hundreds
  // of keys, and inserting a template doesn't need any of those buttons.
  const renderChoices = () => {
    const query = search.value.trim().toLowerCase();
    items.length = 0;
    const fragment = document.createDocumentFragment();
    const hasText = (text) => !!text && text.toLowerCase().includes(query);
    for (const { heading, options, automatic } of groups) {
      if (automatic && manual && !query) continue;
      const headingMatch = query && hasText(heading);
      const group = h("div.rule-choice-group", heading ? { attrs: { role: "group", "aria-label": heading } } : {});
      for (const option of options) {
        if (option.member && !manual && !query && option.value !== value) continue;
        if (query && !headingMatch && !hasText(option.label) && !hasText(option.keywords)) continue;
        if (!group.childElementCount && heading) group.append(h("div.preset-group-title", { text: heading, attrs: { "aria-hidden": "true" } }));
        const row = h("button.rule-choice-option", {
          type: "button",
          dataset: { value: option.value },
          onclick: () => {
            if (value !== undefined) value = option.value;
            update();
            close(true);
            onPick(option.value);
          },
        }, h("span", { text: option.label }), option.meta ? h("small", { text: option.meta }) : null);
        if (value !== undefined) row.setAttribute("aria-pressed", String(option.value === value));
        items.push(row);
        group.append(row);
      }
      if (group.childElementCount) fragment.append(group);
    }
    if (!items.length) fragment.append(h("div.hint", { text: t("tab_search.none"), attrs: { role: "status" } }));
    list.replaceChildren(fragment);
    list.scrollTop = 0;
  };
  if (options.some(option => option.member)) {
    const toggle = h("button.btn.small", {
      type: "button", text: t("pm.countries.manual"), attrs: { "aria-pressed": "false" },
      onclick: () => {
        manual = !manual;
        toggle.setAttribute("aria-pressed", String(manual));
        toggle.textContent = t(manual ? "pm.countries_and_profiles" : "pm.countries.manual");
        search.value = "";
        renderChoices();
        if (searchable) search.focus();
      },
    });
    panel.prepend(toggle);
  }
  const open = () => {
    if (!panel.hidden) return;
    search.value = "";
    if (searchable) panel.prepend(search);
    renderChoices();
    panel.hidden = false;
    trigger.setAttribute("aria-expanded", "true");
  };
  search.addEventListener("input", renderChoices);
  search.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.isComposing) return;
    event.preventDefault();
    if (!event.repeat) items[0]?.click();
  });
  trigger.disabled = !options.length;
  trigger.addEventListener("click", () => {
    if (!panel.hidden) return close();
    open();
    if (searchable) search.focus();
  });
  control.addEventListener("focusout", (event) => {
    if (!control.contains(event.relatedTarget)) close();
  });
  control.addEventListener("keydown", (event) => {
    if (event.isComposing || !["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    if (event.target === search && ["Home", "End"].includes(event.key)) return;
    if (panel.hidden && !["ArrowDown", "ArrowUp"].includes(event.key)) return;
    event.preventDefault();
    open();
    if (!items.length) return;
    const at = items.indexOf(event.target);
    const last = items.length - 1;
    const next = event.key === "Home" ? 0 : event.key === "End" ? last
      : event.key === "ArrowDown" ? Math.min(at + 1, last) : at < 0 ? last : Math.max(at - 1, 0);
    items[next].focus();
  });
  update();
  return control;
}

/** The action and route chosen in the rule editor and preset dialog. */
function routeFields(rule, proxyExtra = null) {
  const pools = ruleGroups(countryRows(state.countries));
  let action = rule?.action ?? (state.proxies.length || pools.length ? "proxy" : "direct");
  const { ranked } = replacements();
  const poolByKey = new Map(pools.map((pool) => [poolTargetKey(pool.target), pool.target]));
  const storedPool = poolTargetKey(rule?.proxy_pool);
  const members = groupedRuleMembers(pools);
  const recommended = state.replacements.recommended;
  // A member can belong to several special-purpose groups. Don't infer a
  // service from a shared endpoint when there is no unique recommendation.
  const matches = pools.filter(pool => pool.ids?.includes(recommended));
  let suggested = recommended ?? poolByKey.keys().next().value ?? null;
  if (matches.length) suggested = matches.length === 1 ? poolTargetKey(matches[0].target) : null;
  let selected = storedPool ?? proxyById(rule?.proxy_id)?.id ?? suggested;
  const options = ranked.map(proxy => ({
    value: proxy.id, label: proxyOptionLabel(proxy), keywords: proxy.host, member: members.has(proxy.id),
  }));
  const poolOptions = pools.map((pool) => ({
    value: poolTargetKey(pool.target), label: pool.name, keywords: [pool.code, pool.title].join(" "),
    meta: pool.count ? tn("proxy.pool", pool.count) : t("pm.rule.pool_unavailable"),
  }));
  if (storedPool && !poolByKey.has(storedPool)) {
    poolByKey.set(storedPool, rule.proxy_pool);
    poolOptions.unshift({ value: storedPool, label: t("pm.rule.pool_missing"), meta: t("pm.rule.pool_unavailable") });
  }
  if (selected === null) options.unshift({ value: null, label: t("pm.rule.reassign") });
  const label = t("pm.rule.proxy");
  const picker = ruleChoice({
    label,
    action: "rule-proxy",
    groups: poolOptions.length ? [{ heading: t("pm.countries_and_profiles"), options: poolOptions, automatic: true }, { options }] : [{ options }],
    value: selected,
    onPick: (value) => { selected = value; },
  });
  const proxyField = h("div.field", h("span.field-label", { text: label }), picker, proxyExtra);
  const sync = () => (proxyField.hidden = action !== "proxy");
  sync();
  const actionField = h(
    "div.field",
    h("span.field-label", { text: t("pm.rule.action") }),
    segmented(ACTIONS(), action, (value) => {
      action = value;
      sync();
    })
  );
  return {
    nodes: [actionField, proxyField],
    route: () => {
      const pool = action === "proxy" ? poolByKey.get(selected) : null;
      return {
        action,
        proxy_id: action === "proxy" && !pool ? selected : null,
        ...(pool || rule?.proxy_pool ? { proxy_pool: pool || null } : {}),
      };
    },
  };
}

/** A themed list of the preset categories, to insert sites into one rule. */
function presetPicker(onPick) {
  return ruleChoice({
    label: t("pm.preset.insert"),
    action: "preset-insert",
    groups: presetGroups.map((group) => ({
      heading: t(`pm.preset.cat.${group.id}`),
      options: group.presets.map((preset) => ({
        value: preset.id,
        label: presetName(preset, t),
        keywords: preset.domains.join(" "),
        meta: tn("pm.preset.sites", preset.domains.length),
      })),
    })),
    onPick: (value) => onPick(activePresetById(value)),
  });
}

async function editRule(rule, opts = {}) {
  await loadPresets();
  const pattern = h("textarea.textarea.mono", {
    id: "rule-pattern",
    rows: 3,
    value: rule ? rule.pattern : "",
    placeholder: "example.com\nyoutube.com\n*.googlevideo.com",
    spellcheck: false,
  });
  const note = h("input.input", { type: "text", maxLength: 200, value: rule ? rule.note : "" });
  const addShared = h("button.btn.small", {
    type: "button", dataset: { action: "gemini-shared" }, text: t("pm.rule.gemini_add"),
    onclick: () => {
      pattern.value = appendDomains(pattern.value, activeGeminiShared(pattern.value) || []).text;
      syncGemini();
      pattern.focus();
      pattern.setSelectionRange(pattern.value.length, pattern.value.length);
      pattern.scrollTop = pattern.scrollHeight;
    },
  });
  const sharedHint = h("div.hint");
  const gemini = h("div.field", h("div.hint", { text: t("pm.rule.gemini_auto") }), sharedHint, addShared);
  function syncGemini() {
    const hosts = activeGeminiShared(pattern.value);
    gemini.hidden = !hosts;
    addShared.hidden = !hosts?.length;
    addShared.title = hosts?.join("\n") || "";
    sharedHint.textContent = t(hosts?.length ? "pm.rule.gemini_offer" : "pm.rule.gemini_shared");
  }
  pattern.addEventListener("input", syncGemini);
  syncGemini();
  const route = routeFields(rule, gemini);
  // A preset's sites go after those written, without repeats; an empty
  // note takes the preset's name.
  const picker = presetPicker((preset) => {
    const { text, added } = appendDomains(pattern.value, preset.domains);
    pattern.value = text;
    syncGemini();
    if (!note.value.trim()) note.value = presetName(preset, t);
    toast(added ? tn("pm.preset.inserted", added, { name: presetName(preset, t) }) : t("pm.preset.nothing_new"));
    pattern.focus();
  });
  await dialog({
    title: t(rule ? "pm.rule.edit" : "pm.rule.add"),
    iconName: "filter",
    build: () =>
      h(
        "div.form",
        h(
          "div.field",
          h("label.field-label", { text: t("pm.rule.pattern"), attrs: { for: "rule-pattern" } }),
          picker,
          pattern,
          h("div.hint.pre", { text: t("pm.rule.syntax") })
        ),
        route.nodes,
        h("label.field", h("span.field-label", { text: t("pm.rule.note") }), note)
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          const body = {
            pattern: pattern.value,
            ...route.route(),
            enabled: opts.enableOnSave ? true : rule ? rule.enabled : true,
            note: note.value,
          };
          await call(rule ? "proxy.rule_update" : "proxy.rule_add", { id: rule ? rule.id : null, rule: body });
        },
      },
    ],
  });
  await reload();
}

/**
 * The presets: ready-made lists of sites by category, added as a rule of
 * each (noted with its name) or as one rule of them all.
 */
async function presetsDialog() {
  await loadPresets();
  const chosen = new Set();
  const route = routeFields(null);
  const summary = h("div.hint.preset-summary");
  const refresh = () => {
    const presets = activePresets().filter((preset) => chosen.has(preset.id));
    summary.textContent = presets.length
      ? t("pm.preset.summary", { presets: presets.length, sites: mergePresets(presets).length })
      : t("pm.preset.none_chosen");
  };
  const card = (preset) => {
    const box = h("input.check", { type: "checkbox", value: preset.id });
    box.addEventListener("change", () => {
      if (box.checked) chosen.add(preset.id);
      else chosen.delete(preset.id);
      item.classList.toggle("chosen", box.checked);
      refresh();
    });
    const item = h(
      "label.preset-card",
      { title: preset.domains.join("\n"), dataset: { preset: preset.id } },
      box,
      h(
        "span.preset-text",
        h("span.preset-name", { text: presetName(preset, t) }),
        preset.detail ? h("span.preset-detail", { text: preset.detail }) : null
      ),
      h("span.preset-count", { text: tn("pm.preset.sites", preset.domains.length) })
    );
    return item;
  };
  refresh();
  const add = (mode) => async () => {
    const presets = activePresets().filter((preset) => chosen.has(preset.id));
    if (!presets.length) {
      summary.classList.add("warn");
      return false;
    }
    const rules = rulesForPresets(presets, mode, t);
    const target = route.route();
    const result = await call("proxy.rules_add", {
      split: mode === "merge",
      rules: rules.map((rule) => ({ ...rule, ...target, enabled: true })),
    });
    toast(tn("pm.preset.added", result.added));
  };
  await dialog({
    title: t("pm.preset.title"),
    iconName: "filter",
    large: true,
    build: () =>
      h(
        "div.form.presets",
        h("p.hint", { text: t("pm.preset.intro") }),
        presetGroups.map((group) =>
          h(
            "div.preset-group",
            { dataset: { group: group.id } },
            h("div.preset-group-title", { text: t(`pm.preset.cat.${group.id}`) }),
            h("div.preset-grid", group.presets.map(card))
          )
        ),
        route.nodes,
        summary
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      { label: t("pm.preset.merge"), kind: "", action: "preset-merge", onclick: add("merge") },
      { label: t("pm.preset.separate"), kind: "primary", action: "preset-separate", onclick: add("separate") },
    ],
  });
  await reload();
}

function explainLine(result) {
  const why = t(`pm.why.${result.why}`) === `pm.why.${result.why}` ? result.why : t(`pm.why.${result.why}`);
  const route =
    result.route === "proxy"
      ? t("pm.explain.proxy", { name: result.proxy ? result.proxy.name : "?" })
      : result.route === "direct"
        ? t("pm.explain.direct")
        : t("pm.explain.block");
  const hasRustPattern = typeof result.pattern_first === "string" || typeof result.pattern_count === "number";
  const rule = result.rule_id === null ? null : state.rules.find((candidate) => candidate.id === result.rule_id);
  // Prefer Rust's canonical pattern summary; fall back to local lookup on older hosts.
  const firstPattern = hasRustPattern ? (result.pattern_first || "") : (rule ? (rule.pattern.split("\n").find(Boolean) || "") : "");
  const patternCount = hasRustPattern ? (result.pattern_count || 0) : (rule ? rule.pattern.split("\n").filter(Boolean).length : 0);
  const pattern =
    patternCount > 1 ? t("pm.explain.rule_many", { first: firstPattern, n: patternCount - 1 }) : firstPattern;
  return notice(
    result.route === "block" ? "danger" : result.route === "proxy" ? "ok" : "",
    h(
      "div",
      h("div", h("b.mono", { text: result.host }), " → ", h("b", { text: route })),
      h("div.muted", { text: (rule || result.rule_id !== null) ? t("pm.explain.by_rule", { why, pattern }) : why }),
      result.proxy_pool
        ? h("div.muted", { text: result.proxy_pool.label
          ? t("pm.explain.pool", { name: result.proxy_pool.label })
          : t("pm.rule.pool_unavailable") })
        : null,
      result.effective ? null : h("div.muted", { text: t("pm.explain.not_effective") })
    )
  );
}

function rulesView() {
  const hostInput = h("input.input.mono", {
    type: "text",
    placeholder: "www.example.com",
    spellcheck: false,
    dataset: { keep: "inspect" },
  });
  const output = h("div.explain-output");
  if (explained) mount(output, explainLine(explained));
  const inspect = async () => {
    const host = hostInput.value.trim();
    if (!host) return;
    const revision = ++explainRevision;
    try {
      const result = await call("proxy.explain", { host });
      if (revision !== explainRevision) return;
      explained = result;
      // The rules page may have been redrawn as check results arrived.
      const currentOutput = main.querySelector(".explain-output");
      if (currentOutput) mount(currentOutput, explainLine(result));
    } catch (error) {
      if (revision === explainRevision) showError(error);
    }
  };
  hostInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") inspect();
  });
  const native = state.mode === "system" || state.mode === "pac";
  return [
    h(
      "div.page-header",
      h("h1", { text: t("pm.nav.rules") }),
      h(
        "div.actions",
        h("button.btn", { attrs: { "data-action": "presets" }, onclick: () => presetsDialog() }, icon("star"), t("pm.preset.button")),
        h("button.btn.primary", { attrs: { "data-action": "add-rule" }, onclick: () => editRule(null) }, icon("plus"), t("pm.rule.add"))
      )
    ),
    h("p.page-sub", { text: t("pm.rule.intro") }),
    native ? notice("warn", t("pm.rule.native_mode")) : null,
    !native && state.rules.some((rule) => rule.enabled) && !state.gateway.running
      ? notice("warn", t("pm.notice.restart"), restartButton())
      : null,
    notice("", t("pm.rule.scope")),
    h("p.section-note", { text: t("pm.rule.whole_tab_hint") }),
    state.rules.length
      ? [
          h("div.bulk-bar",
            h("span", { text: tn("pm.selected", selectedRuleIds.size), attrs: { "data-rule-count": "", "aria-live": "polite" } }),
            h("button.btn.small.danger", { text: t("pm.rule.bulk.selected"), disabled: deletingRules || !selectedRuleIds.size, attrs: { "data-action": "delete-selected-rules" }, onclick: () => removeRules(false) }),
            h("button.btn.small.danger", { text: t("pm.rule.bulk.all"), disabled: deletingRules, attrs: { "data-action": "delete-all-rules" }, onclick: () => removeRules(true) })
          ),
          h("div.list", state.rules.map((rule, index) => ruleRow(rule, index, state.rules.length))),
        ]
      : emptyState("filter", t("pm.rule.empty.title"), t("pm.rule.empty.text")),
    section(
      t("pm.explain.title"),
      h("p.section-note", { text: t("pm.explain.intro") }),
      h("div.tools", h("div.search-box.grow", icon("search"), hostInput), h("button.btn", { text: t("pm.explain.check"), onclick: inspect })),
      output
    ),
  ];
}

// --------------------------------------------------------------- rotation --

function numberInput(value, min, max, onChange) {
  const input = h("input.input.number", { type: "number", min, max, value });
  input.addEventListener("change", () => {
    const number = Math.min(max, Math.max(min, Math.round(Number(input.value) || 0)));
    input.value = number;
    onChange(number);
  });
  return input;
}

/**
 * Proxies to tick, in the order of the list. `except` is left out of the
 * list (a proxy is no backup of itself); whether it was ticked is kept.
 */
function proxyChecklist(ids, onChange, except) {
  const shown = state.proxies.filter((proxy) => proxy.id !== except);
  if (shown.length === 0) return h("div.muted", { text: t("pm.empty.title") });
  const chosen = new Set(ids);
  return h(
    "div.checklist",
    shown.map((proxy) => {
      const input = h("input.check", { type: "checkbox", checked: chosen.has(proxy.id) });
      input.addEventListener("change", () => {
        if (input.checked) chosen.add(proxy.id);
        else chosen.delete(proxy.id);
        // Keep the list in display order.
        onChange(state.proxies.map((candidate) => candidate.id).filter((id) => chosen.has(id)));
      });
      return h(
        "label.check-row",
        input,
        h("span.check-name", { text: proxy.name, title: proxy.name }),
        h("span.muted", { text: endpoint(proxy), title: endpoint(proxy) })
      );
    })
  );
}

function rotationView() {
  const rotation = state.rotation;
  const update = (patch) => setSetting("proxy_rotation", { ...rotation, ...patch });
  const pool = rotation.pool;
  const poolKinds = [
    ["all", t("pm.rot.pool.all")],
    ["favorites", t("pm.rot.pool.favorites")],
    ["group", t("pm.rot.pool.group")],
    ["list", t("pm.rot.pool.list")],
  ];
  const times = h(
    "div.times",
    rotation.schedule.map((time, index) =>
      h(
        "span.chip",
        h("span", { text: time }),
        h(
          "button.icon-btn",
          {
            title: t("common.remove"),
            attrs: { "aria-label": `${t("common.remove")} ${time}` },
            onclick: () => update({ schedule: rotation.schedule.filter((_, other) => other !== index) }),
          },
          icon("close")
        )
      )
    )
  );
  const timeInput = h("input.input.time", { type: "time", attrs: { "aria-label": t("pm.rot.schedule") } });
  return [
    h(
      "div.page-header",
      h("h1", { text: t("pm.nav.rotation") }),
      h(
        "div.actions",
        h(
          "button.btn",
          {
            disabled: state.mode !== "rotation",
            onclick: async () => {
              try {
                const result = await call("proxy.rotate_now");
                toast(result.name ? t("toast.proxy_rotated", { name: result.name }) : t("pm.rot.nothing"), result.name ? "ok" : "");
              } catch (error) {
                showError(error);
              }
              await reload();
            },
          },
          icon("rotate"),
          t("proxy.rotate_now")
        )
      )
    ),
    h("p.page-sub", { text: t("pm.rot.intro") }),
    state.mode === "rotation"
      ? notice(
          "ok",
          t("pm.rot.active", {
            n: state.pool.length,
            current: proxyById(state.current_id) ? proxyById(state.current_id).name : "–",
          })
        )
      : notice(
          "",
          t("pm.rot.inactive"),
          h("button.btn", {
            text: t("pm.rot.enable"),
            onclick: async () => {
              await mutate("proxy.set_mode", { mode: "rotation" });
            },
          })
        ),
    section(
      t("pm.rot.pool"),
      h(
        "div.group",
        row(
          t("pm.rot.pool.label"),
          "",
          select(poolKinds, pool.kind, (kind) => {
            if (kind === "group") update({ pool: { kind, group: state.groups[0] || "" } });
            else if (kind === "list") update({ pool: { kind, ids: state.proxies.map((proxy) => proxy.id) } });
            else update({ pool: { kind } });
          })
        ),
        pool.kind === "group"
          ? row(
              t("pm.field.group"),
              "",
              select(
                state.groups.map((group) => [group, group]),
                pool.group,
                (group) => update({ pool: { kind: "group", group } })
              ),
              "sub"
            )
          : null,
        pool.kind === "list"
          ? h("div.row.stack.sub", proxyChecklist(pool.ids || [], (ids) => update({ pool: { kind: "list", ids } })))
          : null,
        row(
          t("pm.rot.strategy"),
          t(`pm.rot.strategy.desc.${rotation.strategy}`),
          select(
            [
              ["round_robin", t("pm.rot.strategy.round_robin")],
              ["random", t("pm.rot.strategy.random")],
              ["lowest_latency", t("pm.rot.strategy.lowest_latency")],
            ],
            rotation.strategy,
            (strategy) => update({ strategy })
          )
        ),
        row(t("pm.rot.skip_unhealthy"), t("pm.rot.skip_unhealthy.desc"), toggle(rotation.skip_unhealthy, (skip_unhealthy) => update({ skip_unhealthy })))
      )
    ),
    section(
      t("pm.rot.when"),
      h(
        "div.group",
        row(
          t("pm.rot.interval"),
          t("pm.rot.interval.desc"),
          [
            numberInput(Math.round(rotation.interval_secs / 60), 0, 1440, (minutes) => update({ interval_secs: minutes * 60 })),
            h("span.unit", { text: t("unit.min") }),
          ]
        ),
        h(
          "div.row",
          h("div.text", h("div.label", { text: t("pm.rot.schedule") }), h("div.desc", { text: t("pm.rot.schedule.desc") }), times),
          h(
            "div.control",
            timeInput,
            h("button.btn", {
              text: t("common.add"),
              onclick: () => {
                if (!timeInput.value || rotation.schedule.includes(timeInput.value)) return;
                update({ schedule: [...rotation.schedule, timeInput.value].sort() });
              },
            })
          )
        ),
        row(t("pm.rot.on_failure"), t("pm.rot.on_failure.desc"), toggle(rotation.on_failure, (on_failure) => update({ on_failure }))),
        row(
          t("pm.rot.connections"),
          t("pm.rot.connections.desc"),
          // An empty unit keeps the field in line with those that have one.
          [numberInput(rotation.every_connections, 0, 100000, (every_connections) => update({ every_connections })), h("span.unit")]
        ),
        row(t("pm.rot.per_site"), t("pm.rot.per_site.desc"), toggle(rotation.sticky_per_site, (sticky_per_site) => update({ sticky_per_site })))
      )
    ),
  ];
}

// ----------------------------------------------------------------- safety --

function safetyView() {
  const failover = state.failover;
  const updateFailover = (patch) => setSetting("proxy_failover", { ...failover, ...patch });
  const checkUrl = h("input.input.wide", { type: "url", value: state.check_url, spellcheck: false, dataset: { keep: "check-url" } });
  // Presets only populate the field. No third-party requests, route changes
  // or settings writes until the user explicitly saves and runs a check.
  const preset = (name, url) => h("button.btn.small", {
    text: name,
    title: url,
    onclick: () => { checkUrl.value = url; checkUrl.focus(); },
  });
  const pacUrl = h("input.input.wide", {
    type: "url",
    value: state.pac_url,
    placeholder: "https://example.com/proxy.pac",
    spellcheck: false,
    dataset: { keep: "pac-url" },
  });
  return [
    h("div.page-header", h("h1", { text: t("pm.nav.safety") })),
    section(
      t("pm.safe.kill"),
      h(
        "div.group",
        row(
          t("pm.safe.kill.label"),
          t("pm.safe.kill.desc"),
          toggle(state.kill_switch, (value) => setSetting("proxy_kill_switch", value))
        ),
        row(t("pm.safe.lan"), t("pm.safe.lan.desc"), toggle(state.bypass_lan, (value) => setSetting("proxy_bypass_lan", value))),
        row(
          t("pm.safe.connect_on_start"),
          t("pm.safe.connect_on_start.desc"),
          toggle(state.connect_on_start !== false, (value) => setSetting("proxy_connect_on_start", value))
        )
      ),
      state.kill_switch ? null : notice("warn", t("pm.safe.kill.off_warning"))
    ),
    section(
      t("pm.safe.failover"),
      h(
        "div.group",
        row(t("pm.safe.failover.label"), t("pm.safe.failover.desc"), toggle(failover.enabled, (enabled) => updateFailover({ enabled }))),
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("pm.safe.backups") }), h("div.desc", { text: t("pm.safe.backups.desc") })),
          proxyChecklist(failover.backups, (backups) => updateFailover({ backups }), state.active_id)
        ),
        row(t("pm.safe.use_group"), t("pm.safe.use_group.desc"), toggle(failover.use_group, (use_group) => updateFailover({ use_group }))),
        row(
          t("pm.safe.threshold"),
          t("pm.safe.threshold.desc"),
          [numberInput(failover.failure_threshold, 1, 10, (failure_threshold) => updateFailover({ failure_threshold })), h("span.unit")]
        ),
        row(
          t("pm.safe.retest"),
          t("pm.safe.retest.desc"),
          [numberInput(failover.retest_secs, 15, 3600, (retest_secs) => updateFailover({ retest_secs })), h("span.unit", { text: t("unit.s") })]
        ),
        row(
          t("pm.safe.return"),
          t("pm.safe.return.desc"),
          toggle(failover.return_to_primary, (return_to_primary) => updateFailover({ return_to_primary }))
        )
      )
    ),
    section(
      t("pm.safe.advanced"),
      h(
        "div.group",
        row(
          t("pm.safe.engine"),
          t("pm.safe.engine.desc"),
          select(
            [
              ["auto", t("pm.safe.engine.auto")],
              ["always", t("pm.safe.engine.always")],
            ],
            state.engine,
            (value) => setSetting("proxy_engine", value)
          )
        ),
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("pm.safe.check_url") }), h("div.desc", { text: t("pm.safe.check_url.desc") })),
          h(
            "div.tools",
            preset("Cloudflare", "https://www.cloudflare.com/cdn-cgi/trace"),
            preset("ipify", "https://api64.ipify.org?format=json")
          ),
          h("div.tools", checkUrl, h("button.btn", { text: t("common.save"), onclick: () => setSetting("proxy_check_url", checkUrl.value.trim()) }))
        ),
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("pm.safe.pac_url") }), h("div.desc", { text: t("pm.safe.pac_url.desc") })),
          h("div.tools", pacUrl, h("button.btn", { text: t("common.save"), onclick: () => setSetting("proxy_pac_url", pacUrl.value.trim()) }))
        )
      )
    ),
    section(
      t("pm.safe.facts"),
      h(
        "div.facts",
        // What a proxy does not do comes first; then what Velocity does to
        // keep traffic on it. (What site rules cover is said on their page.)
        notice("", t("pm.safe.fact.anonymity")),
        h(
          "ul.fact-list",
          // Without a lasting store the notice on the proxy list says how
          // passwords are kept.
          (state.vault.persistent ? ["credentials", "gateway", "tabs"] : ["gateway", "tabs"]).map((key) =>
            h("li", { text: t(`pm.safe.fact.${key}`) })
          )
        )
      )
    ),
  ];
}

// ------------------------------------------------------------------ tools --

function toolsView() {
  const directResult = h("div.test-result");
  const pacOutput = h("pre.pac", { hidden: true });
  const active = state.traffic_ids?.map(proxyById) ?? state.proxies
    .filter((proxy) => proxy.traffic.connections || proxy.traffic.failures);
  const rows = active.map((proxy) =>
      h(
        "tr",
        h("td", { text: proxy.name }),
        h("td.num", { text: String(proxy.traffic.connections) }),
        h("td.num", { text: String(proxy.traffic.failures) }),
        h("td.num", { text: formatBytes(proxy.traffic.bytes_up) }),
        h("td.num", { text: formatBytes(proxy.traffic.bytes_down) })
      )
    );
  const direct = state.direct_traffic;
  if (direct.connections || direct.failures) {
    rows.push(
      h(
        "tr",
        h("td", { text: t("proxy.direct") }),
        h("td.num", { text: String(direct.connections) }),
        h("td.num", { text: String(direct.failures) }),
        h("td.num", { text: formatBytes(direct.bytes_up) }),
        h("td.num", { text: formatBytes(direct.bytes_down) })
      )
    );
  }
  return [
    h("div.page-header", h("h1", { text: t("pm.nav.tools") })),
    section(
      t("pm.tools.traffic"),
      h("p.section-note", {
        text: state.gateway.running
          ? t("pm.tools.traffic.note", { n: state.open_connections, port: state.gateway.port })
          : t("pm.tools.traffic.native"),
      }),
      rows.length
        ? h(
            "div.table-wrap",
            h(
              "table.table",
              h(
                "thead",
                h(
                  "tr",
                  h("th", { text: t("pm.tools.route") }),
                  h("th.num", { text: t("pm.tools.connections") }),
                  h("th.num", { text: t("pm.tools.failures") }),
                  h("th.num", { text: t("pm.tools.sent") }),
                  h("th.num", { text: t("pm.tools.received") })
                )
              ),
              h("tbody", rows)
            )
          )
        : null
    ),
    section(
      t("pm.tools.direct"),
      h("p.section-note", { text: t("pm.tools.direct.note") }),
      h(
        "div.tools",
        h("button.btn", {
          text: t("pm.tools.direct.check"),
          onclick: async () => {
            const mandatory = state.kill_switch && ["fixed", "rotation", "pac"].includes(state.mode);
            if (mandatory) {
              const ok = await confirmDialog({
                title: t("pm.tools.direct.confirm_title"),
                text: t("pm.tools.direct.confirm"),
                confirmLabel: t("pm.tools.direct.check"),
                danger: true,
              });
              if (!ok) return;
            }
            mount(directResult, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") })));
            try {
              mount(directResult, checkSummary(await call("proxy.check_direct"), true));
            } catch (error) {
              mount(directResult, notice("danger", errorText(error)));
            }
          },
        })
      ),
      directResult
    ),
    section(
      t("pm.tools.pac"),
      h("p.section-note", { text: t("pm.tools.pac.note") }),
      h(
        "div.tools",
        h("button.btn", {
          text: t("pm.tools.pac.show"),
          onclick: async () => {
            try {
              pacOutput.textContent = (await call("proxy.pac")).text;
              pacOutput.hidden = false;
            } catch (error) {
              showError(error);
            }
          },
        }),
        h("button.btn", {
          text: t("pm.export.save"),
          onclick: async () => {
            try {
              saveTextFile("velocity-rules.pac", (await call("proxy.pac")).text, "application/x-ns-proxy-autoconfig");
            } catch (error) {
              showError(error);
            }
          },
        })
      ),
      pacOutput
    ),
  ];
}

// ----------------------------------------------------------------- render --

function render() {
  if (!state) return;
  const views = { proxies: proxiesView, rules: rulesView, rotation: rotationView, safety: safetyView, tools: toolsView };
  const scroll = document.querySelector(".main");
  const top = scroll ? scroll.scrollTop : 0;
  const ruleFocus = document.activeElement?.dataset.ruleSelect;
  // The host pushes updates at any time (a check finishing, a failover).
  // Re-rendering must not eat what the user is typing: fields marked
  // `data-keep` get their text, focus and caret back.
  const kept = new Map();
  for (const node of main.querySelectorAll("[data-keep]")) {
    kept.set(node.dataset.keep, {
      value: node.value,
      focused: node === document.activeElement,
      start: node.selectionStart,
      end: node.selectionEnd,
    });
  }
  stopProxyMoreObserver();
  stopProxyBlocks();
  profileRows.clear();
  mount(main, views[current]());
  if (ruleFocus) {
    const replacement = [...main.querySelectorAll("[data-rule-select]")].find(node => node.dataset.ruleSelect === ruleFocus);
    replacement?.focus();
  }
  for (const node of main.querySelectorAll("[data-keep]")) {
    const before = kept.get(node.dataset.keep);
    if (!before) continue;
    node.value = before.value;
    if (before.focused) {
      node.focus();
      try {
        node.setSelectionRange(before.start, before.end);
      } catch (error) {
        // Not a text field with a caret (number, time).
      }
    }
  }
  if (scroll) scroll.scrollTop = top;
}

// Keep the comparison base separate from live probe patches. A stale base
// (including one evicted by another window) gets a full response.
let wireBase = null;
const wireRows = new Map();
function decodeManager(reply) {
  if (reply.wire !== 1) {
    wireBase = null;
    return reply;
  }
  if (reply.base == null) {
    wireBase = reply;
    wireRows.clear();
    for (const row of reply.proxies) wireRows.set(row.id, row);
  }
  else {
    if (reply.base !== wireBase?.token) return null;
    const { upsert, order, flags, removed, base, ...fields } = reply;
    const byId = wireRows;
    for (const id of removed || []) byId.delete(id);
    for (const [id, bits] of flags || []) {
      const row = byId.get(id);
      if (!row) return null;
      byId.set(id, { ...row, enabled: !!(bits & 1), favorite: !!(bits & 2),
        checking: !!(bits & 4), down: !!(bits & 8) });
    }
    for (const row of upsert || []) byId.set(row.id, row);
    let proxies = wireBase.proxies;
    if (order) proxies = order.map(id => byId.get(id));
    else if (removed || flags || upsert?.length) {
      proxies = [];
      for (const row of wireBase.proxies) {
        const updated = byId.get(row.id);
        if (updated) proxies.push(updated);
      }
    }
    if (proxies.some(row => !row)) return null;
    wireBase = { ...wireBase, ...fields, proxies };
  }
  return wireBase;
}

let checkRefresh = null;
let loading = null;
let dirty = false;
function reload() {
  clearTimeout(checkRefresh);
  checkRefresh = null;
  // A notification during a request invalidates its snapshot. Coalesce
  // concurrent invalidations into one follow-up, including after a failure.
  if (loading) {
    dirty = true;
    return loading;
  }
  loading = (async () => {
    do {
      dirty = false;
      try {
        const reply = await call("proxy.state", { editor: !editor, indexed: true, wire: 1, base: wireBase?.token });
        let next = decodeManager(reply);
        if (!next) {
          wireBase = null;
          dirty = true;
          continue;
        }
        if (next.editor) editor = next.editor;
        if (!dirty) {
          // A health-only refresh cannot change membership, ordering or controls.
          const patchOnly = reply.base != null && reply.base === state?.token && current === "proxies" &&
            !rankingsDirty && !startingChecks && !batch && !groupTimer && !readingGroups &&
            Array.isArray(reply.upsert) &&
            Object.keys(reply).every(key => ["wire", "token", "base", "upsert", "replacements"].includes(key)) &&
            reply.upsert.every(row => row && proxyById(row.id));
          if (patchOnly) {
            state.token = next.token;
            state.replacements = next.replacements;
            for (const row of reply.upsert) {
              const old = proxyById(row.id);
              for (const key of Object.keys(old)) if (!(key in row)) delete old[key];
              Object.assign(old, row);
              patchRow(old);
            }
            continue;
          }
          if (next.wire === 1) {
            next = { ...next, proxies: next.proxies.map(row => ({ ...row })),
              countries: next.countries.map(group => ({ ...group })) };
          }
          profilesById.clear();
          profilePositions.clear();
          next.proxies.forEach((proxy, index) => {
            profilesById.set(proxy.id, proxy);
            profilePositions.set(proxy.id, index);
          });
          subscriptionsById.clear();
          for (const sub of next.subscriptions || []) subscriptionsById.set(sub.id, sub);
          for (const id of selected) if (!profilesById.has(id)) selected.delete(id);
          clearTimeout(groupTimer);
          groupTimer = null;
          changedGroups.clear();
          state = next;
          rankingsDirty = false;
          const ruleIds = new Set(next.rules.map(rule => rule.id));
          for (const id of selectedRuleIds) if (!ruleIds.has(id)) selectedRuleIds.delete(id);
          render();
        }
      } catch (error) {
        if (!dirty) showError(error);
      }
    } while (dirty);
  })().finally(() => { loading = null; });
  return loading;
}

on("proxy.changed", () => {
  // Proxies or rules changed, here or in another window - the same
  // reason mutate() clears it.
  invalidateExplanation();
  reload();
});
on("proxy.checked", ({ id, result, patch, progress }) => {
  if (progress && startingChecks) earlyProgress.set(progress.token, progress);
  if (progress && batch?.progress?.token === progress.token && progress.done > batch.progress.done) {
    batch.progress = progress;
    scheduleBatchPaint();
  }
  if (startingChecks && result) startingChecks.set(id, result);
  else if (batch?.started?.has(id) && result) batch.results.set(id, result);
  const proxy = state && proxyById(id);
  if (proxy) {
    proxy.checking = false;
    proxy.last_check = result;
    if (patch) {
      Object.assign(proxy, patch);
      // Refresh only the visible summaries containing a changed server.
      // Automatic routing can also change the selected row and mode card.
      const grouped = !showServers && groupedIds.has(id);
      if (!loading && current === "proxies" && (!startingChecks || progress) && (!batch || batch.progress) &&
          (!grouped || state.filter_rev != null) && !state.auto_country) {
        if (grouped) queueGroupStatus(id);
        rankingsDirty = true;
        patchRow(proxy);
        return;
      }
    }
  }
  // Account for every result above, but avoid rebuilding the whole table
  // for every server. A fixed window also makes progress during long checks.
  if (checkRefresh === null) checkRefresh = setTimeout(reload, 120);
});

window.addEventListener("pagehide", () => {
  stopProxyMoreObserver();
  stopProxyBlocks();
  clearTimeout(checkRefresh);
  checkRefresh = null;
  clearTimeout(groupTimer);
  groupTimer = null;
});

if (queryParam("section")) nav.select(current);
await reload();
