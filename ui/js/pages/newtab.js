// velocity://newtab - search box, manual shortcuts, and first-run onboarding.

import { call, send, on } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce, queryParam } from "../lib/dom.js";
import { t, has, lang } from "../lib/i18n.js";
import { applyUi } from "../lib/appearance.js";
import { initPage, openUrl, dialog, toggle, select, notice, showError, errorText, toast, withContextMenu } from "../lib/page.js";

const info = await initPage("page.newtab");
const app = document.getElementById("app");
const initialTheme = (info.ui && info.ui.theme) || "system";

const input = h("input.nt-input", {
  type: "text",
  spellcheck: false,
  autocomplete: "off",
  placeholder: t("newtab.search_placeholder"),
  attrs: { "aria-label": t("newtab.search_placeholder") },
});
const suggestions = h("div.nt-suggestions.hidden");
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

// ------------------------------------------------------------- Shortcuts ----
// Only the sites the user added: nothing comes from the history, so a site
// deleted here never comes back by itself.

const WEB_URL = /^https?:\/\//i;
let siteList = [];
let dragged = null;

/** A hue of its own for a site without an icon, so letters are told apart. */
function hueOf(text) {
  let hash = 0;
  for (const char of text) hash = (hash * 31 + char.codePointAt(0)) >>> 0;
  return hash % 360;
}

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
    const after = event.clientX > box.left + box.width / 2;
    clearDropMarks();
    tile.classList.add(after ? "drop-after" : "drop-before");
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

async function loadSites() {
  if (info.private) {
    mount(sites);
    return;
  }
  const list = await call("newtab.sites");
  siteList = Array.isArray(list) ? list : [];
  // The "+" is always there, however many sites there are.
  mount(sites, ...siteList.map(siteTile), addSiteButton());
}

// Added, changed or deleted in another tab or window.
on("newtab.changed", () => loadSites().catch(() => {}));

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

async function launchOnboarding() {
  let state;
  try {
    state = await call("onboarding.state");
  } catch (error) {
    console.warn("onboarding.state failed", error);
    return;
  }
  const proxies = Array.isArray(state.proxies) ? state.proxies : [];
  let step = 0;
  const draft = {
    theme: state.theme || initialTheme || "system",
    proxy_mode: state.proxy_mode === "fixed" && proxies.length === 0 ? "direct" : state.proxy_mode || "direct",
    proxy_active_id: state.proxy_active_id || (proxies.length ? proxies[0].id : null),
    failurePolicy: failureChoiceFromSettings(
      state.proxy_kill_switch !== false,
      state.proxy_failover_enabled !== false
    ),
    proxy_engine: state.proxy_engine === "always" ? "always" : "auto",
    notify_proxy_issues: state.notify_proxy_issues !== false,
  };

  const overlay = h("div.ob-overlay", { attrs: { role: "dialog", "aria-modal": "true" } });
  const card = h("div.ob-card");
  overlay.appendChild(card);

  const finishWizard = async (applyChanges) => {
    const body = applyChanges
      ? {
          completed: true,
          theme: draft.theme,
          proxy_mode: draft.proxy_mode,
          proxy_active_id: draft.proxy_mode === "fixed" ? draft.proxy_active_id : null,
          ...settingsFromFailureChoice(draft.failurePolicy),
          proxy_engine: draft.proxy_engine,
          notify_proxy_issues: draft.notify_proxy_issues,
        }
      : { completed: true };
    try {
      await call("onboarding.apply", body);
    } catch (error) {
      showError(error);
      return;
    }
    if (!applyChanges) applyUi({ theme: initialTheme });
    if (queryParam("onboarding") === "1") {
      history.replaceState(null, "", location.pathname + location.search.replace(/([?&])onboarding=1(&?)/, (_, p1, p2) => (p1 === "?" && p2 ? "?" : "")));
    }
    overlay.remove();
    input.focus();
  };

  const renderWizard = () => {
    const progress = h(
      "div.ob-progress",
      h("span.ob-step-label", { text: t("onboarding.step_of", { step: step + 1, total: 4 }) }),
      h(
        "div.ob-dots",
        [0, 1, 2, 3].map((i) => h("span.ob-dot-step", { class: i <= step ? "active" : "" }))
      )
    );

    let bodyNode;
    let footerButtons;

    if (step === 0) {
      bodyNode = h(
        "div.ob-step",
        h("div.ob-brand", h("span.nt-mark", icon("zap")), h("span.ob-word", { text: "Velocity" })),
        h("h1.ob-title", { text: t("onboarding.welcome.title") }),
        h("p.ob-sub", { text: t("onboarding.welcome.subtitle") }),
        h(
          "div.ob-features",
          h("div.ob-feature", icon("proxy"), h("strong", { text: t("onboarding.welcome.proxy_title") }), h("p", { text: t("onboarding.welcome.proxy_desc") })),
          h("div.ob-feature", icon("shield-check"), h("strong", { text: t("onboarding.welcome.vpn_title") }), h("p", { text: t("onboarding.welcome.vpn_desc") })),
          h("div.ob-feature", icon("filter"), h("strong", { text: t("onboarding.welcome.rules_title") }), h("p", { text: t("onboarding.welcome.rules_desc") }))
        )
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", attrs: { "data-action": "ob-skip" }, text: t("onboarding.welcome.skip"), onclick: () => finishWizard(false) }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-start" }, text: t("onboarding.welcome.start"), onclick: () => { step = 1; renderWizard(); } }),
      ];
    } else if (step === 1) {
      const themes = [
        ["dark", "onboarding.theme.dark", "onboarding.theme.dark_desc"],
        ["light", "onboarding.theme.light", "onboarding.theme.light_desc"],
        ["system", "onboarding.theme.system", "onboarding.theme.system_desc"],
      ];
      bodyNode = h(
        "div.ob-step",
        h("h1.ob-title", { text: t("onboarding.theme.title") }),
        h("p.ob-sub", { text: t("onboarding.theme.subtitle") }),
        h(
          "div.ob-theme-grid",
          themes.map(([mode, titleKey, descKey]) =>
            h(
              "button.ob-theme-card",
              {
                type: "button",
                class: draft.theme === mode ? "selected" : "",
                dataset: { themeOption: mode },
                onclick: () => {
                  draft.theme = mode;
                  applyUi({ theme: mode });
                  renderWizard();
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
        h("button.btn.ghost", { type: "button", text: t("onboarding.back"), onclick: () => { step = 0; renderWizard(); } }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-next" }, text: t("onboarding.next"), onclick: () => { step = 2; renderWizard(); } }),
      ];
    } else if (step === 2) {
      const modeOptions = [
        ["direct", t("onboarding.conn.mode.direct")],
        ["system", t("onboarding.conn.mode.system")],
      ];
      if (proxies.length > 0) modeOptions.push(["fixed", t("onboarding.conn.mode.fixed")]);
      const proxyPicker =
        draft.proxy_mode === "fixed" && proxies.length > 0
          ? h(
              "label.field",
              h("span.field-label", { text: t("onboarding.conn.active_proxy") }),
              select(
                proxies.map((p) => [p.id, `${p.name} (${String(p.kind || "").toUpperCase()})`]),
                draft.proxy_active_id || proxies[0].id,
                (val) => {
                  draft.proxy_active_id = Number(val);
                }
              )
            )
          : null;
      bodyNode = h(
        "div.ob-step",
        h("h1.ob-title", { text: t("onboarding.conn.title") }),
        h("p.ob-sub", { text: t("onboarding.conn.subtitle") }),
        h(
          "div.form.ob-form",
          h(
            "label.field",
            h("span.field-label", { text: t("onboarding.conn.default_mode") }),
            select(modeOptions, draft.proxy_mode, (val) => {
              draft.proxy_mode = val;
              if (val === "fixed" && !draft.proxy_active_id && proxies.length > 0) {
                draft.proxy_active_id = proxies[0].id;
              }
              renderWizard();
            })
          ),
          proxyPicker,
          proxies.length === 0 ? notice("info", t("onboarding.conn.no_proxies_hint")) : null,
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
              (val) => {
                draft.failurePolicy = val;
              }
            )
          ),
          h(
            "div.ob-toggle-row",
            h("span", { text: t("onboarding.conn.startup_ready") }),
            toggle(draft.proxy_engine === "always", (checked) => {
              draft.proxy_engine = checked ? "always" : "auto";
            })
          ),
          h(
            "div.ob-toggle-row",
            h("span", { text: t("onboarding.conn.notify") }),
            toggle(draft.notify_proxy_issues, (checked) => {
              draft.notify_proxy_issues = checked;
            })
          )
        )
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", text: t("onboarding.back"), onclick: () => { step = 1; renderWizard(); } }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-next" }, text: t("onboarding.next"), onclick: () => { step = 3; renderWizard(); } }),
      ];
    } else {
      const selectedProxy = proxies.find((p) => p.id === draft.proxy_active_id);
      const modeSummary =
        draft.proxy_mode === "fixed" && selectedProxy
          ? `${t("onboarding.conn.mode.fixed")}: ${selectedProxy.name}`
          : t(`onboarding.conn.mode.${draft.proxy_mode}`);
      const summaryRows = [
        [t("onboarding.done.theme"), t(`onboarding.theme.${draft.theme}`)],
        [t("onboarding.done.connection"), modeSummary],
        [t("onboarding.done.failure"), t(`onboarding.conn.failure.${draft.failurePolicy}`)],
        [t("onboarding.done.startup"), t(draft.proxy_engine === "always" ? "onboarding.done.startup_always" : "onboarding.done.startup_auto")],
        [t("onboarding.done.notify"), t(draft.notify_proxy_issues ? "onboarding.done.yes" : "onboarding.done.no")],
      ];
      bodyNode = h(
        "div.ob-step",
        h("h1.ob-title", { text: t("onboarding.done.title") }),
        h("p.ob-sub", { text: t("onboarding.done.subtitle") }),
        h(
          "div.ob-summary",
          summaryRows.map(([k, v]) => h("div.ob-summary-row", h("span.ob-sum-k", { text: k }), h("strong.ob-sum-v", { text: v })))
        )
      );
      footerButtons = [
        h("button.btn.ghost", { type: "button", text: t("onboarding.back"), onclick: () => { step = 2; renderWizard(); } }),
        h("button.btn.primary", { type: "button", attrs: { "data-action": "ob-finish" }, text: t("onboarding.done.finish"), onclick: () => finishWizard(true) }),
      ];
    }

    mount(card, progress, bodyNode, h("div.ob-footer", footerButtons));
  };

  renderWizard();
  document.body.appendChild(overlay);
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
if ((info.onboarding_completed === false && !info.private) || queryParam("onboarding") === "1") {
  launchOnboarding();
} else {
  requestAnimationFrame(() => input.focus());
}
