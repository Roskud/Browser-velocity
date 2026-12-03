// velocity://newtab - search box and most visited sites.

import { call, send } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce } from "../lib/dom.js";
import { t, has, lang } from "../lib/i18n.js";
import { initPage, openUrl } from "../lib/page.js";

const info = await initPage("page.newtab");
const app = document.getElementById("app");

const input = h("input.nt-input", {
  type: "text",
  spellcheck: false,
  autocomplete: "off",
  placeholder: t("newtab.search_placeholder"),
  attrs: { "aria-label": t("newtab.search_placeholder") },
});
const suggestions = h("div.nt-suggestions.hidden");
const sites = h("div.nt-sites");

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
  const icons = { nav: "globe", search: "search", history: "history", bookmark: "star", tab: "tab", page: "zap" };
  mount(
    suggestions,
    items.map((item, index) => {
      const row = h(
        "button.nt-suggestion",
        { class: index === selected ? "selected" : "", tabIndex: -1 },
        item.favicon ? favicon(item.favicon, item.title) : icon(icons[item.type] || "globe"),
        h("span.title", { text: item.title || item.url || "" }),
        item.detail ? h("span.detail", { text: item.detail }) : null,
        // As in the address bar: a row that switches to another tab says
        // so, and a search names its engine.
        item.type === "tab" ? h("span.kind", { text: t("omnibox.switch_tab") }) : null,
        item.type === "search" && item.engine ? h("span.kind", { text: engineName(item) }) : null
      );
      row.addEventListener("mousedown", (event) => {
        event.preventDefault();
        if (item.type === "tab") send("tabs.activate", { id: item.tab_id });
        else go(item.url || item.query, event);
      });
      return row;
    })
  );
}

const query = debounce(async () => {
  const mine = ++seq;
  const text = input.value;
  if (!text.trim()) {
    items = [];
    selected = -1;
    renderSuggestions();
    return;
  }
  const result = await call("omnibox.query", { text });
  if (mine !== seq) return;
  items = (result.items || []).slice(0, 7);
  selected = -1;
  renderSuggestions();
}, 60);

input.addEventListener("input", query);
input.addEventListener("keydown", (event) => {
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (items.length === 0) return;
    event.preventDefault();
    const step = event.key === "ArrowDown" ? 1 : -1;
    selected = (selected + step + items.length + (selected < 0 && step < 0 ? 1 : 0)) % items.length;
    renderSuggestions();
  } else if (event.key === "Enter") {
    event.preventDefault();
    const item = selected >= 0 ? items[selected] : null;
    if (item && item.type === "tab") send("tabs.activate", { id: item.tab_id });
    else go(item ? item.url || item.query : input.value, event);
  } else if (event.key === "Escape") {
    items = [];
    selected = -1;
    renderSuggestions();
  }
});
input.addEventListener("blur", () => {
  setTimeout(() => {
    items = [];
    renderSuggestions();
  }, 120);
});

// The time and a greeting above the search box (Settings - Appearance -
// Look; hidden by CSS when off). It turns with the minute, not on a timer
// that drifts.
const clockTime = h("div.nt-time");
const clockGreeting = h("div.nt-greeting");
const clock = h("div.nt-clock", { attrs: { "aria-hidden": "true" } }, clockTime, clockGreeting);
const timeFormat = new Intl.DateTimeFormat(lang, { hour: "2-digit", minute: "2-digit" });

function greeting(hour) {
  if (hour >= 5 && hour < 12) return t("newtab.greeting.morning");
  if (hour >= 12 && hour < 18) return t("newtab.greeting.day");
  if (hour >= 18 && hour < 23) return t("newtab.greeting.evening");
  return t("newtab.greeting.night");
}

function tick() {
  const now = new Date();
  clockTime.textContent = timeFormat.format(now);
  clockGreeting.textContent = greeting(now.getHours());
  setTimeout(tick, 60_000 - (now.getSeconds() * 1000 + now.getMilliseconds()) + 50);
}

function siteTile(site) {
  // Named by its title, like in other browsers; the address is on hover.
  const label = site.title || site.host.replace(/^www\./, "");
  const tile = h(
    "a.nt-site",
    { href: "#", title: `${label}\n${site.url}` },
    h("span.nt-site-icon", favicon(site.favicon, site.host)),
    h("span.nt-site-label", { text: label }),
    h(
      "button.nt-site-remove",
      {
        title: t("newtab.remove_site"),
        onclick: async (event) => {
          event.preventDefault();
          event.stopPropagation();
          await call("history.remove_site", { host: site.host });
          loadSites();
        },
      },
      icon("close")
    )
  );
  tile.addEventListener("click", (event) => {
    event.preventDefault();
    openUrl(site.url, event);
  });
  tile.addEventListener("auxclick", (event) => {
    if (event.button === 1) openUrl(site.url, event);
  });
  return tile;
}

async function loadSites() {
  if (info.private) {
    mount(sites);
    return;
  }
  const list = await call("history.top_sites", { limit: 8 });
  mount(sites, list.map(siteTile));
}

mount(
  app,
  h(
    "main.nt",
    h(
      "div.nt-hero",
      clock,
      h("div.nt-logo", h("span.nt-mark", icon("zap")), h("span.nt-word", { text: "Velocity" })),
      h("div.nt-search", h("div.nt-search-box", icon("search"), input), suggestions),
      // Under the search box, which stays where it is in every window.
      info.private
        ? h(
            "div.nt-private",
            icon("private"),
            h("div", h("strong", { text: t("newtab.private_title") }), h("p", { text: t("newtab.private_text") }))
          )
        : null
    ),
    sites
  )
);

tick();
loadSites().catch(() => {});
requestAnimationFrame(() => input.focus());
