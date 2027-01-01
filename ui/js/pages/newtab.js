// velocity://newtab - search box, manual shortcuts, and first-run onboarding.

import { call, send, on } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce, queryParam, brandLogo, hueOf } from "../lib/dom.js";
import { t, has, lang } from "../lib/i18n.js";
import { applyUi } from "../lib/appearance.js";
import { pollWhileVisible, initPage, openUrl, dialog, toggle, select, notice, showError, errorText, toast, withContextMenu } from "../lib/page.js";

const info = await initPage("page.newtab");
const app = document.getElementById("app");
const initialTheme = (info.ui && info.ui.theme) || "system";

const input = h("input.nt-input", {
  type: "text",
  spellcheck: false,
  autocomplete: "off",
  placeholder: t("newtab.search_placeholder"),
  attrs: { "aria-label": t("newtab.search_placeholder"), role: "combobox", "aria-expanded": "false",
    "aria-autocomplete": "list", "aria-controls": "nt-results" },
});
const suggestions = h("div.nt-suggestions.hidden", { id: "nt-results", attrs: { role: "listbox" } });
const submit = h("button.nt-submit", {
  title: t("common.open"), attrs: { "aria-label": t("common.open") }, disabled: true, onclick: event => go(input.value, event),
}, icon("forward"));
const sites = h("div.nt-sites", { attrs: { role: "list", "aria-label": t("newtab.sites_label") } });

let items = [];
let selected = -1;
let seq = 0;

/**
 * The engine of a search, under the name the settings give it in this
 * language (Яндекс); the host's own name otherwise (a brand, or the host of
 * a custom engine).
 */
const engineName = (item) => (has(`set.search.name.${item.engine_id}`) ? t(`set.search.name.${item.engine_id}`) : item.engine);

function go(text, event) {
  const value = (text || "").trim();
  if (!value) return;
  const newTab = event && (event.altKey || event.ctrlKey);
  send("nav.go", { input: value, disposition: newTab ? "foreground" : "current", typed: true });
}

function renderSuggestions() {
  suggestions.classList.toggle("hidden", items.length === 0);
  input.setAttribute("aria-expanded", String(items.length > 0));
  input.removeAttribute("aria-activedescendant");
  const icons = { nav: "globe", search: "search", history: "history", bookmark: "star", tab: "tab", page: "zap" };
  mount(
    suggestions,
    items.map((item, index) => {
      const row = h(
        "button.nt-suggestion",
        { id: `nt-result-${index}`, attrs: { role: "option", "aria-selected": "false" }, tabIndex: -1 },
        item.favicon ? favicon(item.favicon, item.title) : icon(icons[item.type] || "globe"),
        h("span.title", { text: item.title || item.url || "" }),
        item.detail ? h("span.detail", { text: item.detail }) : null,
        // As in the address bar: a row that switches to another tab says
        // so, and a search names its engine.
        item.type === "tab" ? h("span.kind", { text: t("omnibox.switch_tab") }) : null,
        item.type === "search" && item.engine ? h("span.kind", { text: engineName(item) }) : null
      );
      row.addEventListener("mousedown", (event) => {
        if (event.button !== 0) return;
        event.preventDefault();
        if (item.type === "tab") send("tabs.activate", { id: item.tab_id });
        else go(item.url || item.query, event);
      });
      return row;
    })
  );
}

function dismissSuggestions() {
  seq++;
  if (items.length === 0 && suggestions.childElementCount === 0) return;
  items = [];
  selected = -1;
  renderSuggestions();
}

const query = debounce(async (mine, text) => {
  if (mine !== seq || !text.trim()) return;
  try {
    const result = await call("omnibox.query", { text, grouped_icons: true });
    if (mine !== seq) return;
    items = result.items || [];
    if (result.icons && typeof result.icons === "object") {
      for (const item of items) {
        if (!item.favicon && item.icon_key && result.icons[item.icon_key]) {
          item.favicon = result.icons[item.icon_key];
        }
      }
    }
    renderSuggestions();
  } catch (error) {
    if (mine === seq) console.warn("Suggestions unavailable", error?.code);
  }
}, 60);

input.addEventListener("input", () => {
  dismissSuggestions();
  submit.disabled = !input.value.trim();
  query(seq, input.value);
});
input.addEventListener("keydown", (event) => {
  if (event.isComposing) return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (items.length === 0) return;
    event.preventDefault();
    const step = event.key === "ArrowDown" ? 1 : -1;
    const prev = suggestions.children[selected];
    if (prev) {
      prev.classList.remove("selected");
      prev.setAttribute("aria-selected", "false");
    }
    selected = (selected + step + items.length + (selected < 0 && step < 0 ? 1 : 0)) % items.length;
    const next = suggestions.children[selected];
    if (next) {
      next.classList.add("selected");
      next.setAttribute("aria-selected", "true");
      input.setAttribute("aria-activedescendant", next.id);
      next.scrollIntoView({ block: "nearest" });
    } else {
      input.removeAttribute("aria-activedescendant");
    }
  } else if (event.key === "Enter") {
    event.preventDefault();
    const item = selected >= 0 ? items[selected] : null;
    if (item && item.type === "tab") send("tabs.activate", { id: item.tab_id });
    else go(item ? item.url || item.query : input.value, event);
  } else if (event.key === "Escape") {
    dismissSuggestions();
  }
});
input.addEventListener("blur", dismissSuggestions);

// The time and a greeting above the search box (Settings - Appearance -
// Look; hidden by CSS when off). It turns with the minute, not on a timer
// that drifts.
const clockTime = h("div.nt-time");
const clockGreeting = h("div.nt-greeting");
const clockDate = h("span.nt-date");
const clock = h("div.nt-clock", clockTime, h("div.nt-caption", clockGreeting, clockDate));
const dateFormat = new Intl.DateTimeFormat(lang, { weekday: "long", day: "numeric", month: "long" });
const timeFormat = new Intl.DateTimeFormat(lang, { hour: "2-digit", minute: "2-digit" });

function greeting(hour) {
  if (hour >= 5 && hour < 12) return t("newtab.greeting.morning");
  if (hour >= 12 && hour < 18) return t("newtab.greeting.day");
  if (hour >= 18 && hour < 23) return t("newtab.greeting.evening");
  return t("newtab.greeting.night");
}

let clockTimer;
function tick() {
  clearTimeout(clockTimer);
  if (document.hidden || document.documentElement.dataset.ntClock === "off") return;
  const now = new Date();
  const time = timeFormat.format(now);
  if (clockTime.textContent !== time) clockTime.textContent = time;
  const hello = greeting(now.getHours());
  if (clockGreeting.textContent !== hello) clockGreeting.textContent = hello;
  const today = dateFormat.format(now);
  if (clockDate.textContent !== today) clockDate.textContent = today;
  clockTimer = setTimeout(tick, 60_000 - (now.getSeconds() * 1000 + now.getMilliseconds()) + 50);
}

// ------------------------------------------------------------- Shortcuts ----
// Only the sites the user added: nothing comes from the history, so a site
// deleted here never comes back by itself.

const WEB_URL = /^https?:\/\//i;
let siteList = [];
let siteRevision = null;
let dragged = null;

async function copyAddress(site) {
  try {
    await navigator.clipboard.writeText(site.url);
    toast(t("common.copied"), "ok");
  } catch {
    showError({ code: "clipboard_failed" });
  }
}

function siteMenu(site) {
  return [
    { label: t("newtab.menu_open"), icon: "external", action: "tile-open", onclick: () => openUrl(site.url) },
    { label: t("newtab.menu_open_tab"), icon: "tab", action: "tile-open-tab", onclick: () => send("tabs.open", { url: site.url, disposition: "background" }) },
    { label: t("newtab.menu_open_window"), icon: "window", action: "tile-open-window", onclick: () => send("tabs.open", { url: site.url, disposition: "new_window" }) },
    { label: t("newtab.menu_copy"), icon: "copy", action: "tile-copy", onclick: () => copyAddress(site) },
    "-",
    { label: t("newtab.menu_edit"), icon: "edit", action: "tile-edit", onclick: () => openSiteDialog(site) },
    { label: t("newtab.menu_delete"), icon: "trash", action: "tile-delete", danger: true, onclick: () => deleteSite(site) },
  ];
}

/** Deletes a shortcut, with "Undo" that puts it back where it was. */
async function deleteSite(site) {
  const index = siteList.findIndex((candidate) => candidate.id === site.id);
  try {
    await call("newtab.delete_site", { id: site.id });
  } catch (error) {
    showError(error);
    return;
  }
  await loadSites();
  toast(t("newtab.deleted", { name: site.title }), "ok", {
    label: t("newtab.undo"),
    onclick: async () => {
      try {
        const again = await call("newtab.add_site", { title: site.title, url: site.url });
        if (index >= 0) await call("newtab.move_site", { id: again.id, index });
      } catch (error) {
        showError(error);
      }
      await loadSites();
    },
  });
}

async function moveSite(site, index) {
  try {
    await call("newtab.move_site", { id: site.id, index });
  } catch (error) {
    showError(error);
  }
  await loadSites();
}

async function openSiteDialog(site) {
  const titleInput = h("input.input", {
    type: "text",
    maxLength: 120,
    placeholder: t("newtab.title_placeholder"),
    value: site ? site.title : "",
    attrs: { "data-field": "title" },
  });
  const urlInput = h("input.input", {
    type: "url",
    maxLength: 2048,
    placeholder: t("newtab.url_placeholder"),
    value: site ? site.url : "",
    spellcheck: false,
    attrs: { "data-field": "url", "aria-describedby": "nt-url-error" },
  });
  const problem = h("div.field-error", { hidden: true, attrs: { id: "nt-url-error", role: "alert" } });
  urlInput.addEventListener("input", () => (problem.hidden = true));
  const saved = await dialog({
    title: t(site ? "newtab.edit_title" : "newtab.add_title"),
    iconName: site ? "edit" : "plus",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("newtab.field_title") }), titleInput),
        h("label.field", h("span.field-label", { text: t("newtab.field_url") }), urlInput, problem),
        h("div.hint", { text: t("newtab.url_hint") })
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t(site ? "common.save" : "newtab.add_button"),
        kind: "primary",
        action: "save-site",
        onclick: async () => {
          if (!urlInput.value.trim()) {
            problem.textContent = t("newtab.url_required");
            problem.hidden = false;
            urlInput.focus();
            return false;
          }
          const payload = { title: titleInput.value, url: urlInput.value };
          try {
            if (site) await call("newtab.update_site", { id: site.id, ...payload });
            else await call("newtab.add_site", payload);
          } catch (error) {
            // Said where it is put right, not in a notice that goes away.
            problem.textContent = error && error.code === "url_not_allowed" ? t("newtab.url_invalid") : errorText(error);
            problem.hidden = false;
            urlInput.focus();
            return false;
          }
          return true;
        },
      },
    ],
  });
  if (saved) await loadSites();
}

function clearDropMarks() {
  for (const node of sites.querySelectorAll(".drop-before, .drop-after")) node.classList.remove("drop-before", "drop-after");
}

function siteTile(site, index) {
  const label = site.title || site.host.replace(/^www\./, "");
  const iconBox = h("span.nt-site-icon", favicon(site.favicon, site.host || label));
  if (!site.favicon) {
    iconBox.classList.add("lettered");
    iconBox.style.setProperty("--tile-hue", String(hueOf(site.host || label)));
  }
  // A real link: its address shows on hover and goes along when it is
  // dragged out; a click opens it through the browser.
  const tile = h(
    "a.nt-site",
    {
      href: WEB_URL.test(site.url) ? site.url : "#",
      title: `${label}\n${site.url}`,
      dataset: { siteId: site.id },
      attrs: { role: "listitem", "aria-keyshortcuts": "Alt+ArrowLeft Alt+ArrowRight" },
    },
    iconBox,
    h("span.nt-site-label", { text: label })
  );
  tile.addEventListener("click", (event) => {
    event.preventDefault();
    openUrl(site.url, event);
  });
  tile.addEventListener("auxclick", (event) => {
    if (event.button !== 1) return;
    event.preventDefault();
    openUrl(site.url, event);
  });
  // Its own menu even though it is a link: edit and delete are only here.
  withContextMenu(tile, () => siteMenu(site), true);
  // Alt+arrows move a shortcut, as dragging does.
  tile.addEventListener("keydown", (event) => {
    if (!event.altKey || (event.key !== "ArrowLeft" && event.key !== "ArrowRight")) return;
    event.preventDefault();
    const to = index + (event.key === "ArrowLeft" ? -1 : 1);
    if (to < 0 || to >= siteList.length) return;
    moveSite(site, to).then(() => {
      const moved = sites.querySelector(`[data-site-id="${site.id}"]`);
      if (moved) moved.focus();
    });
  });
  tile.addEventListener("dragstart", (event) => {
    dragged = site;
    tile.classList.add("dragging");
    event.dataTransfer.effectAllowed = "copyMove";
    event.dataTransfer.setData("text/uri-list", site.url);
    event.dataTransfer.setData("text/plain", site.url);
  });
  tile.addEventListener("dragend", () => {
    dragged = null;
    tile.classList.remove("dragging");
    clearDropMarks();
  });
  tile.addEventListener("dragover", (event) => {
    if (!dragged || dragged.id === site.id) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    const box = tile.getBoundingClientRect();
    const cls = event.clientX > box.left + box.width / 2 ? "drop-after" : "drop-before";
    if (tile.classList.contains(cls)) return;
    clearDropMarks();
    tile.classList.add(cls);
  });
  tile.addEventListener("dragleave", () => tile.classList.remove("drop-before", "drop-after"));
  tile.addEventListener("drop", (event) => {
    if (!dragged || dragged.id === site.id) return;
    event.preventDefault();
    const box = tile.getBoundingClientRect();
    const after = event.clientX > box.left + box.width / 2;
    const from = siteList.findIndex((candidate) => candidate.id === dragged.id);
    let to = index + (after ? 1 : 0);
    if (from < to) to -= 1;
    const moving = dragged;
    clearDropMarks();
    if (from !== to) moveSite(moving, to);
  });
  return tile;
}

function addSiteButton() {
  return h(
    "button.nt-site.nt-site-add",
    {
      type: "button",
      title: t("newtab.add_site"),
      attrs: { "data-action": "add-site", "aria-label": t("newtab.add_site") },
      onclick: () => openSiteDialog(null),
    },
    h("span.nt-site-icon.add", icon("plus")),
    h("span.nt-site-label", { text: t("newtab.add_site") })
  );
}

let sitesRequest = 0;
let sitesFrame = 0;
function scheduleSites() {
  if (info.private || sitesFrame) return;
  sitesFrame = requestAnimationFrame(() => {
    sitesFrame = 0;
    loadSites().catch(() => {});
  });
}
async function loadSites(full = false) {
  if (info.private) {
    mount(sites);
    return;
  }
  if (sitesFrame) cancelAnimationFrame(sitesFrame);
  sitesFrame = 0;
  const request = ++sitesRequest;
  const args = { grouped_icons: true };
  if (!full && siteRevision !== null) args.base = siteRevision;
  else if (!full && siteList.some(site => site.cache_key)) {
    args.known = Object.fromEntries(siteList.filter(site => site.cache_key).map(site => [site.id, site.cache_key]));
  }
  const list = await call("newtab.sites", args);
  if (request !== sitesRequest) return;
  if (list?.unchanged && args.base != null && args.base === list.revision) return;
  const focused = sites.contains(document.activeElement) ? document.activeElement : null;
  const previous = siteList;
  const rows = Array.isArray(list) ? list : list?.items;
  if (!Array.isArray(rows)) {
    if (!full) return loadSites(true);
    throw new Error("Missing shortcut baseline");
  }
  let byId, byHost;
  const next = [];
  for (const row of rows) {
    let site = row;
    if (typeof row === "number") {
      byId ??= new Map(previous.map(s => [s.id, s]));
      site = byId.get(row);
    } else if (row.reuse_icon) {
      byHost ??= new Map(previous.map(s => [s.host, s.favicon]));
      site.favicon = byHost.get(site.host);
    } else if (list.icons) {
      site.favicon = Object.hasOwn(list.icons, site.host) ? list.icons[site.host] : null;
    }
    if (!site || (row.reuse_icon && !site.favicon)) {
      if (!full) return loadSites(true);
      throw new Error("Invalid shortcut reference");
    }
    next.push(site);
  }
  siteRevision = Number.isSafeInteger(list.revision) ? list.revision : null;
  siteList = next;
  // Event handlers capture the index. Reuse tiles only while the same
  // shortcut occupies the same slot, and leave the add button in place.
  if (previous.length === siteList.length && sites.childElementCount === siteList.length + 1) {
    for (const [i, site] of siteList.entries()) {
      const old = previous[i];
      if (site.id === old.id && site.title === old.title && site.url === old.url &&
          site.host === old.host && site.favicon === old.favicon) continue;
      sites.children[i].replaceWith(siteTile(site, i));
    }
  } else {
    mount(sites, ...siteList.map(siteTile), addSiteButton());
  }
  if (focused && !focused.isConnected) {
    // Match by identity, not position, after a reorder or favicon update.
    const target = focused.dataset?.siteId
      ? sites.querySelector(`[data-site-id="${CSS.escape(focused.dataset.siteId)}"]`)
      : null;
    target?.focus({ preventScroll: true });
  }
}

// Added, changed or deleted in another tab or window.
on("newtab.changed", () => loadSites().catch(() => {}));
on("favicons.changed", (payload) => {
  const changed =
    payload && typeof payload.site_key === "string" && payload.site_key
      ? payload.site_key
      : payload && typeof payload.host === "string"
        ? payload.host.toLowerCase().replace(/^www\./, "")
        : "";
  if (!changed) return;
  if (siteList.some((site) => String(site.host || "").toLowerCase().replace(/^www\./, "") === changed)) {
    scheduleSites();
  }
});

// --------------------------------------------------------------- Widgets ----
// Cards under the sites, none until the user adds one ("Widgets" in the
// corner): the weather of a place the user names, and how busy the
// computer is. Not in a private window.

const WIDGETS = ["weather", "rates", "system", "note"];
/** The most a note holds (settings: NEWTAB_NOTE_MAX_CHARS). */
const NOTE_MAX = 2000;
const widgetsRow = h("div.nt-widgets", { attrs: { "aria-label": t("widgets.label") } });
let widgetConfig = { widgets: [], city: "", note: "", currency: "USD", currencies: [] };
let systemPoll = null;

/** The look and words of a WMO weather code. */
function weatherKind(code, day) {
  if (code === 0) return [day ? "sun" : "moon", "clear"];
  if (code <= 2) return [day ? "cloud-sun" : "cloud", "partly"];
  if (code === 3) return ["cloud", "overcast"];
  if (code === 45 || code === 48) return ["fog", "fog"];
  if ((code >= 51 && code <= 67) || (code >= 80 && code <= 82)) return ["rain", "rain"];
  if ((code >= 71 && code <= 77) || code === 85 || code === 86) return ["snow", "snow"];
  if (code >= 95) return ["storm", "storm"];
  return ["cloud", "overcast"];
}

const degrees = (value) => `${Math.round(value) < 0 ? "−" : ""}${Math.abs(Math.round(value))}°`;

function weatherCard() {
  const card = h("section.nt-widget.nt-weather", { attrs: { "data-widget": "weather", "aria-busy": "true" } });
  const head = h("div.nt-widget-head", icon("sun"), h("span", { text: t("widgets.weather") }));
  mount(card, head, h("div.nt-widget-body.muted", { text: t("widgets.loading") }));
  const fail = (text, action) =>
    mount(
      card,
      head,
      h(
        "div.nt-widget-body.muted",
        h("span", { text }),
        action ? h("button.btn.ghost.small", { type: "button", text: action[0], onclick: action[1] }) : null
      )
    );
  if (!widgetConfig.city) {
    fail(t("widgets.weather_no_city"), [t("widgets.weather_set_city"), () => openWidgetsDialog()]);
    card.removeAttribute("aria-busy");
    return card;
  }
  call("newtab.weather")
    .then((weather) => {
      const [glyph, kind] = weatherKind(weather.code, weather.is_day);
      const details = [];
      if (typeof weather.feels_like === "number") details.push(t("widgets.feels_like", { value: degrees(weather.feels_like) }));
      if (typeof weather.wind === "number") details.push(t("widgets.wind", { value: Math.round(weather.wind) }));
      mount(
        card,
        h("div.nt-widget-head", icon(glyph), h("span", { text: weather.place.name, title: weather.place.country || "" })),
        h(
          "div.nt-weather-now",
          h("span.nt-weather-icon", icon(glyph)),
          h("strong.nt-weather-temp", { text: degrees(weather.temperature) }),
          h("span.nt-weather-kind", { text: t(`widgets.sky.${kind}`) })
        ),
        details.length ? h("div.nt-widget-foot", { text: details.join(" · ") }) : null
      );
    })
    .catch((error) => {
      const code = error && error.code;
      if (code === "place_not_found") fail(t("widgets.weather_not_found", { city: widgetConfig.city }), [t("widgets.weather_set_city"), () => openWidgetsDialog()]);
      else fail(t("widgets.weather_unreachable"), [t("widgets.retry"), () => renderWidgets()]);
    })
    .finally(() => card.removeAttribute("aria-busy"));
  return card;
}

function meter(label, percent, text) {
  const value = Math.max(0, Math.min(100, percent || 0));
  return h(
    "div.nt-meter",
    { class: value >= 85 ? "high" : value >= 60 ? "mid" : "" },
    h("div.nt-meter-row", h("span", { text: label }), h("strong", { text })),
    h(
      "div.nt-meter-bar",
      { attrs: { role: "meter", "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(Math.round(value)), "aria-label": label } },
      h("span", { style: { width: `${value}%` } })
    )
  );
}

function systemCard() {
  const card = h("section.nt-widget.nt-system", { attrs: { "data-widget": "system" } });
  const head = h("div.nt-widget-head", icon("cpu"), h("span", { text: t("widgets.system") }));
  const body = h("div.nt-widget-body");
  mount(card, head, body);
  // In the interface's language: 9,6 in Russian, 9.6 in English.
  const gbFormat = new Intl.NumberFormat(lang, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  const gb = (mb) => gbFormat.format(mb / 1024);
  let lastSig = "";
  const update = async () => {
    let load;
    try {
      load = await call("newtab.system");
    } catch (error) {
      load = null;
    }
    if (!load) {
      if (lastSig === "unavailable") return;
      lastSig = "unavailable";
      mount(body, h("span.muted", { text: t("widgets.system_unavailable") }));
      return;
    }
    const cpu = typeof load.cpu_percent === "number" ? load.cpu_percent : null;
    const cpuPct = cpu === null ? null : Math.round(cpu);
    const total = load.memory_total_mb || 0;
    const used = load.memory_used_mb || 0;
    const usedGb = total ? gb(used) : "";
    const totalGb = total ? gb(total) : "";
    const memPct = total ? Math.round((used / total) * 100) : 0;
    const sig = `${cpuPct}|${memPct}|${usedGb}|${totalGb}`;
    if (sig === lastSig) return;
    lastSig = sig;
    mount(
      body,
      meter(t("widgets.cpu"), cpu ?? 0, cpuPct === null ? "…" : `${cpuPct}%`),
      total ? meter(t("widgets.memory"), (used / total) * 100, t("widgets.memory_value", { used: usedGb, total: totalGb })) : null
    );
  };
  systemPoll = pollWhileVisible(update, 2000);
  return card;
}

function ratesCard() {
  const card = h("section.nt-widget.nt-rates", { attrs: { "data-widget": "rates", "aria-busy": "true" } });
  const head = () => h("div.nt-widget-head", icon("activity"), h("span", { text: t("widgets.rates") }));
  mount(card, head(), h("div.nt-widget-body.muted", { text: t("widgets.loading") }));
  const moneyFormats = new Map();
  const money = (value, currency) => {
    try {
      const digits = value < 10 ? 3 : 2;
      const key = `${currency}:${digits}`;
      let format = moneyFormats.get(key);
      if (!format) {
        format = new Intl.NumberFormat(lang, { style: "currency", currency, maximumFractionDigits: digits });
        moneyFormats.set(key, format);
      }
      return format.format(value);
    } catch (error) {
      return `${value.toFixed(2)} ${currency}`;
    }
  };
  call("newtab.rates")
    .then((answer) => {
      mount(
        card,
        head(),
        h(
          "div.nt-rates-list",
          answer.rates.map(([code, value]) => h("div.nt-rate", h("span.nt-rate-code", { text: code }), h("strong", { text: money(value, answer.base) })))
        ),
        h("div.nt-widget-foot", { text: t("widgets.rates_source") })
      );
    })
    .catch(() => {
      mount(
        card,
        head(),
        h(
          "div.nt-widget-body.muted",
          h("span", { text: t("widgets.rates_unreachable") }),
          h("button.btn.ghost.small", { type: "button", text: t("widgets.retry"), onclick: () => renderWidgets() })
        )
      );
    })
    .finally(() => card.removeAttribute("aria-busy"));
  return card;
}

// Keep a single editor across redraws, including its undo stack and selection.
let noteEditor;
let widgetsRequest = 0;
function noteCard() {
  if (noteEditor) return noteEditor.card;
  const card = h("section.nt-widget.nt-note", { attrs: { "data-widget": "note" } });
  const state = h("span.nt-note-state", { attrs: { "aria-live": "polite" } });
  const area = h("textarea.nt-note-text", {
    maxLength: NOTE_MAX,
    spellcheck: true,
    placeholder: t("widgets.note_placeholder"),
    value: widgetConfig.note,
    attrs: { "aria-label": t("widgets.note"), rows: "4" },
  });
  const count = h("small.nt-note-count");
  function showCount() {
    count.textContent = area.value.length + " / " + NOTE_MAX;
    count.classList.toggle("near-limit", area.value.length >= NOTE_MAX - 100);
  }
  showCount();
  let timer;
  let revision = 0;
  let dirty = false;
  let base = area.value;
  let sending = false;
  let deferred = null;
  let conflict = null;
  const retry = h("button.btn.small", {
    hidden: true, text: t("dl.retry"), attrs: { "data-action": "retry-note" }, onclick: () => save(),
  });
  const alternate = h("div.nt-note-other", { attrs: { dir: "auto" } });
  const choices = h("div.nt-note-conflict", { hidden: true },
    h("strong", { text: t("widgets.note_conflict") }), alternate,
    h("div.nt-note-actions",
      h("button.btn.small", {
        text: t("widgets.note_use_other"), attrs: { "data-action": "use-saved" },
        onclick: () => {
          area.value = base = conflict;
          dirty = false;
          revision++;
          conflict = null;
          choices.hidden = true;
          state.textContent = "";
          showCount();
          area.focus();
        },
      }),
      h("button.btn.small", {
        text: t("widgets.note_keep"), attrs: { "data-action": "keep-draft" },
        onclick: () => {
          // A further edit in the other tab still has to pass the DB check.
          base = conflict;
          conflict = null;
          choices.hidden = true;
          save();
        },
      })
    )
  );
  async function save() {
    clearTimeout(timer);
    if (!dirty || sending || conflict !== null) return;
    const mine = revision;
    sending = true;
    retry.hidden = true;
    const text = area.value;
    try {
      const result = await call("newtab.set_note", { text, expected: base });
      if (typeof result?.conflict === "string") {
        conflict = result.conflict;
        alternate.textContent = conflict || t("widgets.note_blank");
        choices.hidden = false;
        state.textContent = "";
        return;
      }
      base = text;
      widgetConfig.note = text;
      if (mine !== revision) return;
      dirty = false;
      state.textContent = t("widgets.note_saved");
    } catch (error) {
      if (mine === revision) {
        state.textContent = errorText(error);
        retry.hidden = false;
      }
    } finally {
      sending = false;
      // Preserve the order of writes even when a save outlives the debounce.
      if (mine !== revision && dirty && conflict === null) save();
    }
  }
  area.addEventListener("input", () => {
    revision++;
    dirty = true;
    deferred = null;
    retry.hidden = true;
    showCount();
    state.textContent = "";
    clearTimeout(timer);
    if (conflict === null) timer = setTimeout(save, 600);
  });
  area.addEventListener("blur", () => {
    if (deferred !== null && !dirty) noteEditor.sync(deferred, revision);
    if (retry.hidden) save();
  });
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) save();
  });
  window.addEventListener("pagehide", save);
  mount(card, h("div.nt-widget-head", icon("edit"), h("span", { text: t("widgets.note") }), state), area, count, retry, choices);
  noteEditor = {
    card, save,
    snapshot: () => dirty ? null : revision,
    sync(text, snapshot) {
      if (dirty || snapshot !== revision) return;
      if (document.activeElement === area) {
        deferred = text;
        return;
      }
      deferred = null;
      if (base === text) return;
      revision++;
      area.value = base = text;
      state.textContent = "";
      showCount();
    },
  };
  return card;
}

function renderWidgets() {
  systemPoll?.stop();
  systemPoll = null;
  const cards = { weather: weatherCard, rates: ratesCard, system: systemCard, note: noteCard };
  const shown = widgetConfig.widgets.filter((id) => cards[id]);
  widgetsRow.classList.toggle("hidden", shown.length === 0);
  const note = noteEditor?.card;
  if (note && note.isConnected && shown.includes("note")) {
    // Removing and reattaching a focused textarea would cancel composition.
    for (const child of [...widgetsRow.children]) if (child !== note) child.remove();
    const at = shown.indexOf("note");
    note.before(...shown.slice(0, at).map(id => cards[id]()));
    note.after(...shown.slice(at + 1).map(id => cards[id]()));
  } else {
    if (note?.isConnected) noteEditor.save();
    mount(widgetsRow, shown.map((id) => cards[id]()));
  }
}

async function loadWidgets() {
  if (info.private) return;
  const request = ++widgetsRequest;
  const snapshot = noteEditor?.snapshot();
  const config = await call("newtab.widgets");
  if (request !== widgetsRequest) return;
  widgetConfig = {
    available: Array.isArray(config?.available) ? config.available : WIDGETS,
    widgets: Array.isArray(config && config.widgets) ? config.widgets : [],
    city: (config && config.city) || "",
    note: (config && config.note) || "",
    currency: (config && config.currency) || "USD",
    currencies: Array.isArray(config && config.currencies) ? config.currencies : [],
  };
  noteEditor?.sync(widgetConfig.note, snapshot);
  renderWidgets();
}

async function openWidgetsDialog() {
  const chosen = new Set(widgetConfig.widgets);
  const cityInput = h("input.input", {
    type: "text",
    maxLength: 100,
    value: widgetConfig.city,
    placeholder: t("widgets.city_placeholder"),
    spellcheck: false,
    attrs: { "data-field": "city" },
  });
  const available = widgetConfig.available || WIDGETS;
  const rows = available.map((id) =>
    h(
      "div.nt-widget-option",
      { attrs: { "data-widget-option": id } },
      h("span.nt-widget-option-icon", icon({ weather: "cloud-sun", rates: "activity", system: "cpu", note: "edit" }[id])),
      h("span.nt-widget-option-text", h("strong", { text: t(`widgets.${id}`) }), h("span", { text: t(`widgets.${id}_about`) })),
      toggle(chosen.has(id), (on) => {
        if (on) chosen.add(id);
        else chosen.delete(id);
        cityField.hidden = !chosen.has("weather");
        currencyField.hidden = !chosen.has("rates");
      })
    )
  );
  const cityField = h("label.field", h("span.field-label", { text: t("widgets.city") }), cityInput, h("div.hint", { text: t("widgets.city_hint") }));
  cityField.hidden = !chosen.has("weather");
  let currency = widgetConfig.currency;
  const currencyField = h(
    "label.field",
    h("span.field-label", { text: t("widgets.currency") }),
    select(
      (widgetConfig.currencies.length ? widgetConfig.currencies : [currency]).map((code) => [code, code]),
      currency,
      (value) => (currency = value)
    )
  );
  currencyField.hidden = !chosen.has("rates");
  const saved = await dialog({
    title: t("widgets.title"),
    iconName: "settings",
    build: () => h("div.form", rows, cityField, currencyField),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        action: "save-widgets",
        onclick: async () => {
          // In the order they are offered.
          const widgets = available.filter((id) => chosen.has(id));
          try {
            await call("newtab.set_widgets", { widgets, city: cityInput.value.trim() });
            if (currency !== widgetConfig.currency) await call("newtab.set_currency", { currency });
          } catch (error) {
            showError(error);
            return false;
          }
          return true;
        },
      },
    ],
  });
  if (saved) await loadWidgets();
}

// Changed in another tab or window.
on("newtab.widgets_changed", debounce(() => loadWidgets().catch(showError), 80));
let noteRequest = 0;
on("newtab.note_changed", async () => {
  if (info.private || !noteEditor) return;
  const snapshot = noteEditor.snapshot();
  if (snapshot === null) return;
  const request = ++noteRequest;
  try {
    const config = await call("newtab.widgets");
    if (request === noteRequest) noteEditor.sync(config.note || "", snapshot);
  } catch (error) {
    if (request === noteRequest) showError(error);
  }
});

const customize = info.private
  ? null
  : h(
      "button.nt-customize",
      { type: "button", title: t("widgets.title"), attrs: { "data-action": "widgets" }, onclick: () => openWidgetsDialog() },
      icon("settings"),
      h("span", { text: t("widgets.button") })
    );

// ------------------------------------------------------------ Onboarding ----

function themePreviewBox(mode) {
  return h(
    "div.ob-preview",
    { class: `theme-${mode}` },
    h("div.ob-preview-bar", h("span.ob-dot"), h("span.ob-pill")),
    h("div.ob-preview-body", h("div.ob-preview-card"), h("div.ob-preview-line"))
  );
}

function failureChoiceFromSettings(killSwitch, failoverEnabled) {
  if (!killSwitch) return "direct";
  return failoverEnabled ? "failover_block" : "block";
}

function settingsFromFailureChoice(choice) {
  if (choice === "direct") return { proxy_failover_enabled: true, proxy_kill_switch: false };
  if (choice === "block") return { proxy_failover_enabled: false, proxy_kill_switch: true };
  return { proxy_failover_enabled: true, proxy_kill_switch: true };
}

const KEY_KINDS = ["vless", "hysteria2"];
let onboardingOverlay = null;

// Finished or skipped in another tab: not asked here again.
on("onboarding.completed", () => {
  if (onboardingOverlay) {
    onboardingOverlay.remove();
    onboardingOverlay = null;
  }
});

async function launchOnboarding() {
  if (onboardingOverlay) return;
  let state;
  try {
    state = await call("onboarding.state");
  } catch (error) {
    console.warn("onboarding.state failed", error);
    return;
  }
  const proxies = Array.isArray(state.proxies) ? state.proxies : [];
  const keys = proxies.filter((p) => KEY_KINDS.includes(p.kind));
  const plain = proxies.filter((p) => !KEY_KINDS.includes(p.kind));
  // "Through a proxy" and "through a VPN" are two choices for a newcomer,
  // even though both are a saved server to the browser.
  const activeIsKey = keys.some((p) => p.id === state.proxy_active_id);
  let step = 0;
  const draft = {
    theme: state.theme || initialTheme || "system",
    connection:
      state.proxy_mode === "fixed" && proxies.some((p) => p.id === state.proxy_active_id)
        ? activeIsKey
          ? "vpn"
          : "proxy"
        : state.proxy_mode === "system"
          ? "system"
          : "direct",
    proxy_active_id: state.proxy_active_id,
    failurePolicy: failureChoiceFromSettings(state.proxy_kill_switch !== false, state.proxy_failover_enabled !== false),
    connect_on_start: state.proxy_connect_on_start !== false,
    notify_proxy_issues: state.notify_proxy_issues !== false,
    // With no server saved yet: the Proxy Manager opens afterwards, to add one.
    open_manager: proxies.length === 0,
  };
  const serversFor = (connection) => (connection === "vpn" ? keys : connection === "proxy" ? plain : []);
  const pickServer = () => {
    const list = serversFor(draft.connection);
    if (list.length && !list.some((p) => p.id === draft.proxy_active_id)) draft.proxy_active_id = list[0].id;
  };
  pickServer();

  const overlay = h("div.ob-overlay", { attrs: { role: "dialog", "aria-modal": "true", "aria-labelledby": "ob-title" } });
  const card = h("div.ob-card");
  overlay.appendChild(card);
  onboardingOverlay = overlay;

  // The keyboard stays in the wizard: Tab goes round its controls.
  overlay.addEventListener("keydown", (event) => {
    if (event.key !== "Tab") return;
    const items = [...card.querySelectorAll('button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex="0"]')].filter(
      (node) => node.getClientRects().length > 0
    );
    if (items.length === 0) return;
    const first = items[0];
    const last = items[items.length - 1];
    if (event.shiftKey && (document.activeElement === first || !card.contains(document.activeElement))) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (document.activeElement === last || !card.contains(document.activeElement))) {
      event.preventDefault();
      first.focus();
    }
  });

  const finishWizard = async (applyChanges) => {
    const fixed = draft.connection === "proxy" || draft.connection === "vpn";
    const body = applyChanges
      ? {
          completed: true,
          theme: draft.theme,
          proxy_mode: fixed ? "fixed" : draft.connection,
          proxy_active_id: fixed ? draft.proxy_active_id : null,
          ...settingsFromFailureChoice(draft.failurePolicy),
          proxy_connect_on_start: draft.connect_on_start,
          notify_proxy_issues: draft.notify_proxy_issues,
        }
      : { completed: true };
    let result = null;
    try {
      result = await call("onboarding.apply", body);
    } catch (error) {
      showError(error);
      return;
    }
    if (!applyChanges) applyUi({ theme: initialTheme });
    if (queryParam("onboarding") === "1") history.replaceState(null, "", location.pathname + location.search.replace(/[?&]onboarding=1/, "").replace(/^&/, "?"));
    overlay.remove();
    onboardingOverlay = null;
    if (applyChanges && result && result.restart) toast(t("onboarding.restart_needed"), "warn");
    if (applyChanges && draft.open_manager) send("tabs.open", { url: "velocity://proxy", disposition: "foreground" });
    else input.focus();
  };

  const go = (next) => {
    step = next;
    renderWizard();
  };

  const renderWizard = () => {
    const progress = h(
      "div.ob-progress",
      h("span.ob-step-label", { text: t("onboarding.step_of", { step: step + 1, total: 4 }) }),
      h(
        "div.ob-dots",
        { attrs: { "aria-hidden": "true" } },
        [0, 1, 2, 3].map((i) => h("span.ob-dot-step", { class: i <= step ? "active" : "" }))
      )
    );

    let bodyNode;
    let footerButtons;

    if (step === 0) {
      bodyNode = h(
        "div.ob-step",
        h("div.ob-brand", h("span.nt-mark", brandLogo()), h("span.ob-word", { text: "Velocity" })),
        h("h1.ob-title", { text: t("onboarding.welcome.title"), attrs: { id: "ob-title" } }),
        h("p.ob-sub", { text: t("onboarding.welcome.subtitle") }),
        h(
          "div.ob-features",
          h("div.ob-feature", icon("proxy"), h("strong", { text: t("onboarding.welcome.proxy_title") }), h("p", { text: t("onboarding.welcome.proxy_desc") })),
          h("div.ob-feature", icon("shield-check"), h("strong", { text: t("onboarding.welcome.vpn_title") }), h("p", { text: t("onboarding.welcome.vpn_desc") })),
          h("div.ob-feature", icon("filter"), h("strong", { text: t("onboarding.welcome.rules_title") }), h("p", { text: t("onboarding.welcome.rules_desc") }))
        ),
        h("p.ob-later", { text: t("onboarding.welcome.later") })
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", attrs: { "data-action": "ob-skip" }, text: t("onboarding.welcome.skip"), onclick: () => finishWizard(false) }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-start" }, text: t("onboarding.welcome.start"), onclick: () => go(1) }),
      ];
    } else if (step === 1) {
      const themes = [
        ["dark", "onboarding.theme.dark", "onboarding.theme.dark_desc"],
        ["light", "onboarding.theme.light", "onboarding.theme.light_desc"],
        ["system", "onboarding.theme.system", "onboarding.theme.system_desc"],
      ];
      bodyNode = h(
        "div.ob-step",
        h("h1.ob-title", { text: t("onboarding.theme.title"), attrs: { id: "ob-title" } }),
        h("p.ob-sub", { text: t("onboarding.theme.subtitle") }),
        h(
          "div.ob-theme-grid",
          { attrs: { role: "radiogroup", "aria-labelledby": "ob-title" } },
          themes.map(([mode, titleKey, descKey]) =>
            h(
              "button.ob-theme-card",
              {
                type: "button",
                class: draft.theme === mode ? "selected" : "",
                dataset: { themeOption: mode },
                attrs: { role: "radio", "aria-checked": String(draft.theme === mode) },
                onclick: () => {
                  draft.theme = mode;
                  // Shown at once, on this page: what it will look like.
                  applyUi({ theme: mode });
                  renderWizard();
                  const chosen = card.querySelector(`[data-theme-option="${mode}"]`);
                  if (chosen) chosen.focus();
                },
              },
              themePreviewBox(mode),
              h("strong", { text: t(titleKey) }),
              h("span.ob-theme-desc", { text: t(descKey) })
            )
          )
        )
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", text: t("onboarding.back"), onclick: () => go(0) }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-next" }, text: t("onboarding.next"), onclick: () => go(2) }),
      ];
    } else if (step === 2) {
      // Only what this version can do: a proxy or a VPN is offered once
      // one is saved; until then, the Proxy Manager is a click away.
      const connections = [
        ["direct", t("onboarding.conn.mode.direct")],
        ["system", t("onboarding.conn.mode.system")],
      ];
      if (plain.length) connections.push(["proxy", t("onboarding.conn.mode.proxy")]);
      if (keys.length) connections.push(["vpn", t("onboarding.conn.mode.vpn")]);
      const servers = serversFor(draft.connection);
      const fixed = draft.connection === "proxy" || draft.connection === "vpn";
      bodyNode = h(
        "div.ob-step",
        h("h1.ob-title", { text: t("onboarding.conn.title"), attrs: { id: "ob-title" } }),
        h("p.ob-sub", { text: t("onboarding.conn.subtitle") }),
        h(
          "div.form.ob-form",
          h(
            "label.field",
            h("span.field-label", { text: t("onboarding.conn.default_mode") }),
            select(connections, draft.connection, (value) => {
              draft.connection = value;
              pickServer();
              renderWizard();
            }),
            h("div.hint", { text: t(`onboarding.conn.mode_hint.${draft.connection}`) })
          ),
          fixed && servers.length
            ? h(
                "label.field",
                h("span.field-label", { text: t(draft.connection === "vpn" ? "onboarding.conn.active_vpn" : "onboarding.conn.active_proxy") }),
                select(
                  servers.map((p) => [p.id, `${p.name} (${KEY_KINDS.includes(p.kind) ? "VPN" : String(p.kind || "").toUpperCase()})`]),
                  draft.proxy_active_id,
                  (value) => {
                    draft.proxy_active_id = Number(value);
                  }
                )
              )
            : null,
          proxies.length === 0
            ? h(
                "div.ob-empty",
                notice("info", t("onboarding.conn.no_proxies_hint")),
                h(
                  "label.check-row",
                  h("input.check", {
                    type: "checkbox",
                    checked: draft.open_manager,
                    attrs: { "data-field": "open-manager" },
                    onchange: (event) => {
                      draft.open_manager = event.target.checked;
                    },
                  }),
                  h("span", { text: t("onboarding.conn.open_manager") })
                )
              )
            : null,
          h(
            "label.field",
            h("span.field-label", { text: t("onboarding.conn.failure") }),
            select(
              [
                ["failover_block", t("onboarding.conn.failure.failover_block")],
                ["block", t("onboarding.conn.failure.block")],
                ["direct", t("onboarding.conn.failure.direct")],
              ],
              draft.failurePolicy,
              (value) => {
                draft.failurePolicy = value;
                renderWizard();
              }
            ),
            h("div.hint", { text: t(`onboarding.conn.failure_hint.${draft.failurePolicy}`) })
          ),
          h(
            "div.ob-toggle-row",
            h("span", h("span", { text: t("onboarding.conn.connect_on_start") }), h("span.ob-toggle-hint", { text: t("onboarding.conn.connect_on_start_hint") })),
            toggle(draft.connect_on_start, (checked) => {
              draft.connect_on_start = checked;
            })
          ),
          h(
            "div.ob-toggle-row",
            h("span", h("span", { text: t("onboarding.conn.notify") }), h("span.ob-toggle-hint", { text: t("onboarding.conn.notify_hint") })),
            toggle(draft.notify_proxy_issues, (checked) => {
              draft.notify_proxy_issues = checked;
            })
          )
        )
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", text: t("onboarding.back"), onclick: () => go(1) }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-next" }, text: t("onboarding.next"), onclick: () => go(3) }),
      ];
    } else {
      const fixed = draft.connection === "proxy" || draft.connection === "vpn";
      const server = proxies.find((p) => p.id === draft.proxy_active_id);
      const connection = t(`onboarding.conn.mode.${draft.connection}`) + (fixed && server ? `: ${server.name}` : "");
      const summaryRows = [
        [t("onboarding.done.theme"), t(`onboarding.theme.${draft.theme}`)],
        [t("onboarding.done.connection"), connection],
        [t("onboarding.done.failure"), t(`onboarding.conn.failure.${draft.failurePolicy}`)],
        [t("onboarding.done.connect_on_start"), t(draft.connect_on_start ? "onboarding.done.yes" : "onboarding.done.no")],
        [t("onboarding.done.notify"), t(draft.notify_proxy_issues ? "onboarding.done.yes" : "onboarding.done.no")],
      ];
      bodyNode = h(
        "div.ob-step",
        h("h1.ob-title", { text: t("onboarding.done.title"), attrs: { id: "ob-title" } }),
        h("p.ob-sub", { text: t("onboarding.done.subtitle") }),
        h(
          "div.ob-summary",
          summaryRows.map(([k, v]) => h("div.ob-summary-row", h("span.ob-sum-k", { text: k }), h("strong.ob-sum-v", { text: v })))
        ),
        draft.open_manager ? h("p.ob-later", { text: t("onboarding.done.manager_next") }) : null
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", text: t("onboarding.back"), onclick: () => go(2) }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-finish" }, text: t("onboarding.done.finish"), onclick: () => finishWizard(true) }),
      ];
    }

    mount(card, progress, bodyNode, h("div.ob-footer", footerButtons));
    const primary = card.querySelector(".ob-footer .btn.primary");
    if (primary && !card.contains(document.activeElement)) primary.focus();
  };

  document.body.appendChild(overlay);
  renderWizard();
}

function horizon() {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("class", "nt-horizon");
  svg.setAttribute("viewBox", "0 0 1440 800");
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("aria-hidden", "true");
  for (let i = 0; i < 18; i++) {
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", `M0 ${280 + i * 14} C300 ${610 - i * 11} 410 315 720 380 S1160 ${620 - i * 22} 1440 ${290 + i * 13}`);
    path.setAttribute("fill", "none");
    path.setAttribute("stroke", "currentColor");
    svg.append(path);
  }
  return svg;
}

mount(
  app,
  h(
    "main.nt",
    horizon(),
    h(
      "div.nt-hero",
      clock,
      h("div.nt-logo", h("span.nt-mark", brandLogo()), h("span.nt-word", { text: "Velocity" })),
      h("div.nt-search", h("div.nt-search-box", icon("search"), input, submit), suggestions),
      // Under the search box, which stays where it is in every window.
      info.private
        ? h(
            "div.nt-private",
            icon("private"),
            h("div", h("strong", { text: t("newtab.private_title") }), h("p", { text: t("newtab.private_text") }))
          )
        : null
    ),
    sites,
    widgetsRow
  ),
  customize
);

document.addEventListener("visibilitychange", tick);
window.addEventListener("pagehide", () => {
  clearTimeout(clockTimer);
  if (sitesFrame) {
    cancelAnimationFrame(sitesFrame);
    sitesFrame = 0;
  }
});
on("ui.config", (ui) => {
  if (typeof ui?.newtab_clock === "boolean") tick();
});
tick();
loadSites().catch(() => {});
loadWidgets().catch(() => {});
if ((info.onboarding_completed === false && !info.private) || queryParam("onboarding") === "1") {
  launchOnboarding();
} else {
  requestAnimationFrame(() => input.focus());
}
