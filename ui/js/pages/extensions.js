// velocity://extensions
//
// The list of installed extensions, and installing one. Installing is two
// steps with the user between them: the host reads a package and says what
// it is and what it asks for; only the user's yes installs it.
import { call, on, send } from "../lib/bridge.js";
import { debounce, h, icon, initial, mount } from "../lib/dom.js";
import { t, has } from "../lib/i18n.js";
import { formatBytes } from "../lib/format.js";
import { RECOMMENDED } from "../lib/recommended.js";
import { initPage, confirmDialog, dialog, emptyState, errorText, notice, select, showError, toast, toggle } from "../lib/page.js";

// Extensions do not run in private windows: their pages cannot be opened
// from one.
const { private: inPrivate } = await initPage("page.extensions");

let data = { supported: true, running: false, restart_needed: false, held: false, extensions: [], piece_bytes: 1048576, max_bytes: 268435456 };
/**
 * Work in progress: `{text, id, inDialog, stop}`; `id` names the recommended
 * extension being fetched, `inDialog` says the dialog that started it shows
 * the progress itself, `stop` (another browser's extensions, fetched one
 * after another) stops before the next one. One package at a time.
 */
let busy = null;
/**
 * What came while the page was busy and is seen to once it is not: a store's
 * page asked for an extension (taking that offer hands it over, so it waits
 * with the host), or the list changed.
 */
let offerWaiting = false;
let changedWaiting = false;
/**
 * Extensions of another browser that settings handed over wait with the
 * host until this page takes them; it takes them when nothing else is under
 * way and extensions may be added.
 */
let importWaiting = false;
/** What the last import of another browser's extensions came to: `{browser, total, installed, off, kept, failed, skipped, cancelled}`. */
let importOutcome = null;
/** Cards whose details are open. */
const expanded = new Set();
const siteDrafts = new Map();

let listRevision = 0;
let filterRevision = 0;
let matches = null;
const byId = new Map();
const filterLater = debounce(filterCards, 140);
const search = h("input.input", { type: "search", placeholder: t("common.search"),
  attrs: { "aria-label": t("common.search") }, oninput: () => { filterRevision++; filterLater(); } });
const labels = [["all", "common.all"], ["enabled", "common.enabled"], ["disabled", "common.disabled"], ["problem", "extmenu.problem"]];
const statusFilter = select(labels.map(([value, key]) => [value, t(key)]), "all", filterCards);
statusFilter.setAttribute("aria-label", t("perf.col.state"));
const sortOrder = select([["name", "A → Z"], ["recent", "📅 ↓"], ["problems", t("extmenu.problem") + " ↑"]], "name", filterCards);
sortOrder.setAttribute("aria-label", t("page.extensions") + " A → Z");
const filters = h("div.tools", { hidden: true, style: { flexWrap: "wrap" } },
  h("div.search-box.grow", icon("search"), search), statusFilter, sortOrder);

function updateCounts() {
  filters.hidden = !data.stats || !data.stats.total;
  labels.forEach(([value, key], index) => {
    const n = data.stats?.[value === "all" ? "total" : value];
    statusFilter.options[index].textContent = n == null ? t(key) : t(key) + " (" + n + ")";
  });
}
function filtering() { return search.value.trim() || statusFilter.value !== "all" || sortOrder.value !== "name"; }
async function filterCards() {
  const request = ++filterRevision;
  if (!filtering()) {
    matches = null;
    render();
    return;
  }
  try {
    const answer = await call("extensions.list", { filter: {
      text: search.value.trim(), mode: statusFilter.value, recent: sortOrder.value === "recent",
      ...(sortOrder.value === "problems" ? { problems_first: true } : {}),
    } });
    if (request !== filterRevision || !answer?.ids) return;
    if (answer.revision !== data.revision) return reload();
    matches = answer.ids.map(id => byId.get(id)).filter(Boolean);
    render();
  } catch (error) {
    if (request === filterRevision) showError(error);
  }
}

function acceptList(next) {
  listRevision++;
  data = next;
  filterRevision++;
  matches = null;
  byId.clear();
  for (const item of data.extensions || []) byId.set(item.id, item);

  updateCounts();
  if (filtering()) {
    if (data.revision != null) filterCards();
    else if (data.stats) reload();
  }
  for (const id of siteDrafts.keys()) if (!byId.has(id)) siteDrafts.delete(id);
  for (const id of expanded) if (!byId.has(id)) expanded.delete(id);
}
// The versions of the store the extensions could be brought to (by id), as
// the last check found; none until the user asks.
const updates = new Map();
let checkingUpdates = false;

const content = h("div.ext-body");
const fromFile = h("button.btn", { attrs: { "data-action": "from-file" }, onclick: () => filePicker.click() }, icon("upload"), t("ext.add.file"));
const checkUpdates = h("button.btn", { attrs: { "data-action": "check-updates" }, onclick: () => checkForUpdates().catch(showError) }, icon("reload"), t("ext.updates.check"));
const fromStore = h("button.btn.primary", { attrs: { "data-action": "from-store" }, onclick: () => storeDialog().catch(showError) }, icon("plus"), t("ext.add.store"));
const filePicker = h("input.hidden", { type: "file", accept: ".crx,.zip,application/zip,application/x-chrome-extension" });
filePicker.addEventListener("change", () => {
  const file = filePicker.files && filePicker.files[0];
  filePicker.value = "";
  if (file) installFromFile(file).catch(showError);
});

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", { text: t("page.extensions") }),
        h("div.actions", checkUpdates, fromFile, fromStore)
      ),
      h("p.page-sub", { text: t("ext.intro") }),
      filters,
      content,
      filePicker
    )
  )
);

/** What an extension may do, as a list of lines: the gravest first. */
function accessList(assessment) {
  const lines = [];
  if (!assessment) return h("ul.ext-access");
  for (const blocker of assessment.blockers || []) {
    lines.push(h("li.blocker", { text: t(`ext.block.${blocker}`) }));
  }
  const sites = assessment.sites || { kind: "none" };
  if (sites.kind === "all") {
    lines.push(h("li.grave", { text: t("ext.sites.all") }));
  } else if (sites.kind === "listed") {
    const shown = sites.hosts.slice(0, 6).join(", ");
    const more = sites.hosts.length > 6 ? t("ext.sites.more", { n: sites.hosts.length - 6 }) : "";
    lines.push(h("li.grave", { text: t("ext.sites.listed", { hosts: shown }) + more }));
  } else {
    lines.push(h("li", { text: t("ext.sites.none") }));
  }
  if (assessment.files) lines.push(h("li.grave", { text: t("ext.files") }));
  for (const code of assessment.warnings || []) {
    const key = `ext.warn.${code}`;
    // A warning this page has no words for is still shown, by its code.
    lines.push(h("li.grave", { text: has(key) ? t(key) : code }));
  }
  const later = askedLater(assessment);
  if (later.length) {
    lines.push(h("li.later", h("span", { text: t("ext.optional") }), h("ul", later.map((text) => h("li", { text })))));
  } else if ((assessment.optional || []).length) {
    lines.push(h("li", { text: t("ext.optional.generic") }));
  }
  if (assessment.old_manifest) lines.push(h("li.grave", { text: t("ext.old_manifest") }));
  if (assessment.overrides_pages) lines.push(h("li", { text: t("ext.overrides_pages") }));
  return h("ul.ext-access", lines);
}

// What an optional permission would let the extension do, in the words of
// the warnings: the table of src/extensions/permissions.rs (WARNINGS).
const OPTIONAL_WARNINGS = {
  debugger: "debugger",
  nativeMessaging: "native_messaging",
  desktopCapture: "capture",
  tabCapture: "capture",
  pageCapture: "capture",
  contentSettings: "content_settings",
  privacy: "privacy",
  management: "management",
  webRequest: "web_request",
  webRequestBlocking: "web_request",
  declarativeNetRequest: "web_request",
  declarativeNetRequestWithHostAccess: "web_request",
  declarativeNetRequestFeedback: "web_request",
  declarativeWebRequest: "web_request",
  cookies: "cookies",
  history: "history",
  topSites: "history",
  sessions: "history",
  browsingData: "browsing_data",
  tabs: "tabs",
  webNavigation: "tabs",
  activeTab: "active_tab",
  scripting: "scripting",
  userScripts: "scripting",
  downloads: "downloads",
  "downloads.open": "downloads",
  clipboardRead: "clipboard",
  bookmarks: "bookmarks",
  geolocation: "geolocation",
  identity: "identity",
  "identity.email": "identity",
};

/**
 * What the extension may ask for while it runs, beyond what it already has,
 * as lines of the list. Permissions that need no warning are left out.
 * Which sites it may ask for later - a plain wildcard told apart from one
 * under a public suffix such as "*.co.uk" or "*.github.io", same as the
 * sites it already has are - is the host's own judgement
 * (`optional_sites`/`optional_files`, `src/extensions/permissions.rs`),
 * not read again here from the raw patterns.
 */
function askedLater(assessment) {
  const hadAll = assessment.sites && assessment.sites.kind === "all";
  const warnings = assessment.optional_warnings || [];
  if (!assessment.optional_warnings) {
    const granted = new Set(assessment.warnings || []);
    for (const entry of assessment.optional || []) {
      const code = Object.hasOwn(OPTIONAL_WARNINGS, entry) ? OPTIONAL_WARNINGS[entry] : null;
      if (code && !granted.has(code) && !warnings.includes(code)) warnings.push(code);
    }
  }
  const optionalSites = assessment.optional_sites || { kind: "none" };
  const lines = [];
  if (optionalSites.kind === "all" && !hadAll) {
    lines.push(t("ext.sites.all"));
  } else if (optionalSites.kind === "listed" && !hadAll) {
    const hosts = optionalSites.hosts || [];
    const more = hosts.length > 6 ? t("ext.sites.more", { n: hosts.length - 6 }) : "";
    lines.push(t("ext.sites.listed", { hosts: hosts.slice(0, 6).join(", ") }) + more);
  }
  if (assessment.optional_files && !assessment.files) lines.push(t("ext.files"));
  for (const code of warnings) lines.push(t(`ext.warn.${code}`));
  return lines;
}

function extensionIcon(extension) {
  return h(
    "div.ext-icon",
    extension.icon ? h("img", { src: extension.icon, alt: "", loading: "lazy", decoding: "async" }) : h("span", { text: (initial(extension.name) || "?").toUpperCase() })
  );
}

function badge(extension) {
  return extension.verified
    ? h("span.ext-badge.ok", { text: t("ext.badge.verified"), title: t("ext.badge.verified.title") })
    : h("span.ext-badge.warn", { text: t("ext.badge.unsigned"), title: t("ext.badge.unsigned.title") });
}

/** Where an extension came from: the store it was fetched from, or a file or a folder. */
function sourceText(extension) {
  const key = `ext.source.${extension.source}`;
  if (extension.source && has(key)) return t(key);
  return extension.origin === "folder" ? t("ext.source.folder") : t("ext.source.file");
}

/**
 * "Show on toolbar": the extension's own button next to the address bar
 * (else it is in the menu of the puzzle button). Only for one that is on.
 * The box follows the host's answer. It is not disabled while the host
 * answers (a disabled box loses the keyboard focus); a change meanwhile is
 * undone. The host's answer makes every page of extensions redraw, and the
 * redraw gives the focus back to the box (see render()).
 */
function pinBox(extension) {
  const input = h("input.check", {
    type: "checkbox",
    checked: !!extension.pinned,
    disabled: !extension.enabled,
    attrs: { "data-action": "pin" },
  });
  let pending = false;
  input.addEventListener("change", async () => {
    if (pending) {
      input.checked = !input.checked;
      return;
    }
    const pinned = input.checked;
    pending = true;
    input.setAttribute("aria-busy", "true");
    try {
      const answer = await call("extensions.pin", { id: extension.id, pinned });
      extension.pinned = answer && typeof answer.pinned === "boolean" ? answer.pinned : pinned;
    } catch (error) {
      showError(error);
    }
    pending = false;
    input.removeAttribute("aria-busy");
    input.checked = !!extension.pinned;
  });
  return h("label.ext-on-toolbar", input, h("span", { text: t("ext.pin.label") }));
}

let toggling = 0;
let notified = false;
async function switchExtension(extension, enabled) {
  const base = data.revision;
  if (base == null) return act(() => call("extensions.set_enabled", { id: extension.id, enabled }));
  toggling++;
  try {
    const result = await call("extensions.set_enabled", { id: extension.id, enabled, base });
    if (!result?.patch || result.base !== data.revision || byId.get(extension.id) !== extension) {
      notified = true;
      return;
    }
    const { patch, ...meta } = result;
    delete meta.base;
    const redraw = data.restart_needed !== meta.restart_needed || data.held !== meta.held || data.running !== meta.running;
    Object.assign(data, meta);
    Object.assign(extension, patch);
    updateCounts();
    if (filtering()) return filterCards();
    const before = content.querySelector(`.ext-card[data-id="${CSS.escape(extension.id)}"]`);
    if (redraw || !before) return render();
    const active = document.activeElement;
    const focused = before.contains(active);
    const focusKey = focused
      ? active.getAttribute("data-action") || (active.matches('input[role="switch"]') ? "__switch__" : active.matches("select") ? "select" : null)
      : null;
    const selection = focused && typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd] : null;
    const after = card(extension);
    before.replaceWith(after);
    if (focused) {
      const target =
        focusKey === "__switch__"
          ? after.querySelector('input[role="switch"]')
          : focusKey === "select"
          ? after.querySelector("select")
          : focusKey
          ? after.querySelector(`[data-action="${CSS.escape(focusKey)}"]`)
          : null;
      const el = target || after.querySelector('input[role="switch"]');
      el?.focus({ preventScroll: true });
      if (selection && el && typeof el.setSelectionRange === "function") {
        try { el.setSelectionRange(selection[0], selection[1]); } catch {}
      }
    }
  } catch (error) {
    showError(error);
    await reload();
  } finally {
    toggling--;
    if (!toggling && notified) {
      notified = false;
      await reload(true);
    }
  }
}

async function act(work) {
  try {
    const answer = await work();
    if (answer && answer.extensions) acceptList(answer);
  } catch (error) {
    showError(error);
    await reload();
    return;
  }
  render();
}

/**
 * Where the extension may run: on every site it asks for, or only on those
 * the user names (one per line). Offered where the engine can limit it -
 * for an extension that asks for sites.
 */
function siteChoice(extension) {
  const asks = extension.assessment && extension.assessment.sites && extension.assessment.sites.kind !== "none";
  if (!data.sites_supported || !asks) return null;
  const draft = siteDrafts.get(extension.id);
  const limited = !!draft || Array.isArray(extension.sites);
  const list = h("textarea.input.ext-where-list", {
    rows: 3,
    spellcheck: false,
    placeholder: t("ext.where.placeholder"),
    attrs: { "aria-label": t("ext.where.only"), "data-action": "edit-sites" },
    value: draft?.text ?? (extension.sites || []).join("\n"),
  });
  const remember = () => siteDrafts.set(extension.id, { text: list.value });
  list.addEventListener("input", remember);
  function setSites(sites) {
    const submitted = siteDrafts.get(extension.id);
    act(async () => {
      const result = await call("extensions.set_sites", { id: extension.id, sites });
      // Keep any edits made after the request was sent, including on failure.
      if (siteDrafts.get(extension.id) === submitted) siteDrafts.delete(extension.id);
      return result;
    });
  }
  const save = h("button.btn.small", {
    attrs: { "data-action": "save-sites" },
    text: t("ext.where.save"),
    onclick: () => {
      const sites = list.value.split(/[\s,]+/).map((site) => site.trim()).filter(Boolean);
      setSites(sites);
    },
  });
  const only = h("div.ext-where-only", { class: limited ? "" : "hidden" }, list, h("div.hint", { text: t("ext.where.hint") }), save);
  const choose = select(
    [
      ["all", t("ext.where.all")],
      ["only", t("ext.where.only")],
    ],
    limited ? "only" : "all",
    (value) => {
      if (value === "all") {
        setSites(null);
      } else {
        remember();
        only.classList.remove("hidden");
        list.focus();
      }
    }
  );
  choose.dataset.action = "site-mode";
  return h("div.ext-where", h("div.ext-where-head", h("span", { text: t("ext.where.title") }), choose), only);
}

/**
 * The pages about the extension that it and its install name: its page in
 * the store it came from, and its own site. They open in a new tab; this
 * page stays. None named: said so.
 */
function pageLinks(extension) {
  const links = [];
  const link = (url, label, action) =>
    h("button.linkish", {
      type: "button",
      text: label,
      title: url,
      attrs: { "data-action": action },
      onclick: () => send("tabs.open", { url, disposition: "foreground" }),
    });
  if (extension.store_url) links.push(link(extension.store_url, t("ext.page.store"), "open-store-page"));
  if (extension.homepage_url && extension.homepage_url !== extension.store_url) {
    links.push(link(extension.homepage_url, extension.store_url ? t("ext.page.site") : t("ext.page.open"), "open-homepage"));
  }
  if (!links.length) return h("div.ext-pages.hint", { text: t("ext.page.none") });
  return h("div.ext-pages", ...links);
}

function card(extension) {
  const usable = !extension.files_missing && data.running && !data.held && extension.enabled && !extension.problem && !inPrivate;
  const unusableWhy = inPrivate ? t("ext.private") : data.held ? t("error.extension_held") : "";
  const open = expanded.has(extension.id);
  const details = h("div.ext-details", { class: open ? "" : "hidden" });
  let generation = 0;
  async function populate() {
    const request = ++generation;
    if (extension.details_pending) {
      mount(details, h("span.hint", { text: t("common.loading") }));
      try {
        const reply = await call("extensions.list", { details: extension.id });
        if (generation !== request || !details.isConnected || byId.get(extension.id) !== extension) return;
        if (!reply || reply.revision !== data.revision || reply.id !== extension.id ||
            reply.version !== extension.version || reply.updated_at !== extension.updated_at) {
          return reload();
        }
        Object.assign(extension, { assessment: reply.assessment, sites: reply.sites,
          homepage_url: reply.homepage_url, store_url: reply.store_url, details_pending: false });
      } catch (error) {
        if (generation === request && details.isConnected) {
          mount(details, h("button.btn.small", { text: t("widgets.retry"), onclick: populate }));
          showError(error);
        }
        return;
      }
    }
    mount(details,
      accessList(extension.assessment),
      siteChoice(extension),
      h("div.ext-meta", h("span", { text: `${sourceText(extension)} · ` }), h("span.mono", { text: extension.id })),
      pageLinks(extension)
    );
  }
  if (open) populate();
  const more = h("button.btn.small", {
    class: open ? "active" : "",
    attrs: { "data-action": "details", "aria-expanded": String(open) },
    text: t("ext.details"),
    onclick: () => {
      const now = !expanded.has(extension.id);
      if (now) {
        expanded.add(extension.id);
        populate();
      } else {
        generation++;
        expanded.delete(extension.id);
        details.replaceChildren();
      }
      details.classList.toggle("hidden", !now);
      more.classList.toggle("active", now);
      more.setAttribute("aria-expanded", String(now));
    },
  });
  return h(
    "div.ext-card",
    { class: extension.enabled ? "" : "off", attrs: { "data-id": extension.id } },
    extensionIcon(extension),
    h(
      "div.grow",
      h("div.ext-head", h("span.ext-name", { text: extension.name }), h("span.ext-version", { text: extension.version }), badge(extension)),
      extension.description ? h("div.ext-description", { text: extension.description }) : null,
      // The engine's own words are English and go to the browser's log, not
      // to the page.
      extension.files_missing ? repairNotice(extension) :
        extension.problem ? notice("danger", h("span", { text: t("ext.problem") })) : null,
      updateNotice(extension),
      details,
      h(
        "div.ext-foot",
        more,
        extension.options_page
          ? h("button.btn.small", { disabled: !usable, title: unusableWhy, attrs: { "data-action": "options" }, text: t("ext.options"), onclick: () => send("extensions.open", { id: extension.id, page: "options" }) })
          : null,
        extension.popup_page
          ? h("button.btn.small", { disabled: !usable, title: unusableWhy, attrs: { "data-action": "popup" }, text: t("ext.popup"), onclick: () => send("extensions.open", { id: extension.id, page: "popup" }) })
          : null,
        h("button.btn.small", { attrs: { "data-action": "remove" }, text: t("ext.remove"), onclick: () => remove(extension) }),
        pinBox(extension)
      )
    ),
    h(
      "div.ext-actions",
      toggle(extension.enabled, enabled => switchExtension(extension, enabled))
    )
  );
}

/** Asks the store which of the extensions installed from it have updates. */
async function checkForUpdates() {
  if (checkingUpdates || busy) return;
  checkingUpdates = true;
  render();
  try {
    const answer = await call("extensions.check_updates");
    updates.clear();
    for (const { id, version } of answer.updates || []) updates.set(id, version);
    if (!answer.checked) toast(t("ext.updates.none_from_store"), "info");
    else if (!updates.size) toast(t("ext.updates.none"), "ok");
    else toast(t("ext.updates.found", { n: updates.size }), "info");
  } catch (error) {
    toast(errorText(error), "danger");
  } finally {
    checkingUpdates = false;
    render();
  }
}

/** The store's newer version of `extension`, fetched and offered as an update. */
function repairNotice(extension) {
  const store = ["chrome_web_store", "edge_addons"].includes(extension.source);
  return notice("danger", t("ext.missing_files"), h("button.btn.small", {
    attrs: { "data-action": "repair" },
    disabled: !!busy || !!data.held || inPrivate,
    title: inPrivate ? t("ext.private") : data.held ? t("error.extension_held") : "",
    text: t(store ? "ext.repair" : "ext.add.file"),
    onclick: async () => {
      if (!store) return filePicker.click();
      await fetchAndOffer(extension.id, extension.source, true);
      idle();
    },
  }));
}

function updateNotice(extension) {
  const version = updates.get(extension.id);
  if (!version || version === extension.version) return null;
  return h(
    "div.ext-update",
    icon("download"),
    h("span", { text: t("ext.update.available", { version }) }),
    h("button.btn.small.primary", {
      attrs: { "data-action": "update" },
      disabled: !!busy || !!data.held,
      title: data.held ? t("error.extension_held") : "",
      text: t("ext.update"),
      onclick: async () => {
        await fetchAndOffer(extension.id, extension.source || "chrome_web_store", true);
        idle();
      },
    })
  );
}

async function remove(extension) {
  const ok = await confirmDialog({
    title: t("ext.remove.title", { name: extension.name }),
    text: t("ext.remove.text"),
    confirmLabel: t("ext.remove"),
    danger: true,
  });
  if (ok) await act(() => call("extensions.remove", { id: extension.id }));
}


/**
 * Fetches an extension by its identifier from `store` ("chrome_web_store",
 * "edge_addons"; null: the Chrome Web Store first, then Edge Add-ons) and
 * offers it. `inline`: the button that asked for it shows the progress.
 */
async function fetchAndOffer(id, store, inline) {
  if (busy) return;
  setBusy({ text: t("ext.store.fetching"), id: inline ? id : null });
  let offer = null;
  try {
    offer = await call("extensions.fetch", { text: id, store: store || null });
  } catch (error) {
    setBusy(null);
    toast(errorText(error), "danger");
    return;
  }
  setBusy(null);
  if (offer) await offerDialog(offer);
}

// The recommended extensions are in the Chrome Web Store.
async function installRecommended(item) {
  await fetchAndOffer(item.id, "chrome_web_store", true);
  idle();
}

// A page of a store asked for an extension: offer it as if its address had
// been pasted here. Not while something else is under way, nor while the
// offer of another one is open: it waits with the host until then.
let offering = false;
let reviewingOffer = false;

function offerBusy() {
  return busy || offering || reviewingOffer;
}

async function takeStoreOffer() {
  if (data.held || !data.supported) return;
  if (offerBusy()) {
    offerWaiting = true;
    return;
  }
  offerWaiting = false;
  offering = true;
  try {
    const { id, store } = await call("extensions.take_offer");
    if (id) await fetchAndOffer(id, store, false);
  } catch (error) {
    showError(error);
  } finally {
    offering = false;
  }
  idle();
}

/** The work is done: what came meanwhile is seen to now. */
function idle() {
  if (offerBusy()) return;
  if (changedWaiting) {
    changedWaiting = false;
    reload();
  }
  if (offerWaiting) takeStoreOffer();
  else if (importWaiting) takeImport();
}

function recommendedCard(item) {
  const installing = !!busy && busy.id === item.id;
  return h(
    "div.ext-recommended",
    { attrs: { "data-id": item.id } },
    h("div.grow", h("div.ext-name", { text: item.name }), h("p.ext-description", { text: t(item.note) })),
    h(
      "button.btn",
      { class: installing ? "busy" : "", disabled: !!data.held || !!busy, title: data.held ? t("error.extension_held") : "", attrs: { "data-action": "install-recommended" }, onclick: () => installRecommended(item).catch(showError) },
      installing ? h("span.spinner") : null,
      t(installing ? "ext.recommended.installing" : "ext.recommended.install")
    )
  );
}

let progressText = null;

function render() {
  // A control of a card that had the focus gets it back in the new cards.
  const focused = document.activeElement;
  const focusedCard = focused && focused.closest ? focused.closest(".ext-card[data-id]") : null;
  const refocus = focusedCard
    ? focused.dataset && focused.dataset.action
      ? { id: focusedCard.dataset.id, selector: `[data-action="${CSS.escape(focused.dataset.action)}"]` }
      : focused.matches && focused.matches('input[role="switch"]')
        ? { id: focusedCard.dataset.id, selector: 'input[role="switch"]' }
        : null
    : null;
  const selection = focused instanceof HTMLTextAreaElement
    ? [focused.selectionStart, focused.selectionEnd, focused.selectionDirection] : null;
  const notices = [];
  if (!data.supported) notices.push(notice("info", t("ext.unsupported")));
  if (inPrivate) notices.push(notice("info", t("ext.private")));
  if (data.restart_needed) {
    notices.push(notice("warn", t("ext.restart"), h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") })));
  }
  if (data.held) {
    notices.push(
      notice("warn", t("ext.held"), h("button.btn.primary", { attrs: { "data-action": "restart-held" }, text: t("common.restart_now"), onclick: () => send("app.restart") }))
    );
  }
  // Nothing is given to the engine while extensions are held back, and one
  // package at a time.
  for (const button of [fromFile, fromStore]) {
    button.disabled = !!data.held || !!busy;
    button.title = data.held ? t("error.extension_held") : "";
  }
  // Only for what came from the store, and one check at a time.
  checkUpdates.hidden = !data.extensions.some((extension) => extension.source === "chrome_web_store");
  checkUpdates.disabled = checkingUpdates || !!busy;
  checkUpdates.classList.toggle("busy", checkingUpdates);
  progressText = busy && !busy.id && !busy.inDialog ? h("span", { text: busy.text }) : null;
  mount(
    content,
    notices,
    importOutcome ? importReport(importOutcome) : null,
    progressText
      ? h(
          "div.ext-progress",
          h("span.spinner"),
          progressText,
          busy.stop
            ? h("button.btn.small", {
                attrs: { "data-action": "import-stop" },
                disabled: !!busy.stopped,
                text: t("ext.import.stop"),
                onclick: () => {
                  busy.stopped = true;
                  busy.stop();
                  render();
                },
              })
            : null
        )
      : null,
    data.extensions.length === 0 ? emptyState("puzzle", t("ext.empty.title"), t("ext.empty.text")) :
      matches?.length === 0 ? h("div.tools.center", h("button.btn", { text: t("common.reset_search"), onclick: () => {
        search.value = "";
        statusFilter.value = "all";
        sortOrder.value = "name";
        filterCards();
        search.focus();
      } })) : h("div.ext-list", (matches || data.extensions).map(card)),
    recommendedSection(),
    h("p.ext-footnote", { text: `${t("ext.note.ui")} ${t("ext.note.safety")}` })
  );
  if (refocus) {
    const target = content.querySelector(`.ext-card[data-id="${CSS.escape(refocus.id)}"] ${refocus.selector}`);
    if (target && !target.disabled) {
      target.focus({ preventScroll: true });
      if (selection && target instanceof HTMLTextAreaElement) target.setSelectionRange(...selection);
    }
  }
}

function recommendedSection() {
  if (!data.supported) return null;
  const items = RECOMMENDED.filter((item) => !byId.has(item.id));
  if (items.length === 0) return null;
  return h("div.ext-recommended-block", h("h2.ext-subhead", { text: t("ext.recommended.title") }), items.map(recommendedCard));
}

async function reload(conditional = false) {
  const request = ++listRevision;
  try {
    const next = await call("extensions.list", {
      expanded: [...expanded], ...(conditional ? { if_same: data.revision } : {}),
    });
    if (request !== listRevision || !next || next.unchanged) return;
    acceptList(next);
  } catch (error) {
    if (request !== listRevision) return;
    showError(error);
  }
  render();
}

function setBusy(value) {
  const onlyText =
    busy &&
    value &&
    !busy.id &&
    !value.id &&
    !busy.inDialog &&
    !value.inDialog &&
    !busy.stop &&
    !value.stop &&
    progressText &&
    progressText.isConnected;
  busy = value;
  if (onlyText) {
    progressText.textContent = value.text;
    return;
  }
  render();
}

/** Base64 of bytes, a part at a time: a long argument list overflows. */
function base64(bytes) {
  let binary = "";
  for (let at = 0; at < bytes.length; at += 0x8000) {
    binary += String.fromCharCode.apply(null, bytes.subarray(at, at + 0x8000));
  }
  return btoa(binary);
}

/** Sends the file to the host piece by piece and has it read as a package. */
async function installFromFile(file) {
  if (file.size === 0 || file.size > data.max_bytes) {
    toast(t("error.extension_too_large"), "danger");
    return;
  }
  setBusy({ text: t("ext.reading", { percent: 0 }), id: null });
  let offer;
  try {
    const size = file.size;
    const begun = await call("extensions.upload_begin", { size });
    const piece = begun.piece_bytes;
    for (let at = 0; at < size; at += piece) {
      const chunk = new Uint8Array(await file.slice(at, Math.min(size, at + piece)).arrayBuffer());
      await call("extensions.upload_piece", { upload: begun.upload, data: base64(chunk) });
      setBusy({ text: t("ext.reading", { percent: Math.min(99, Math.round(((at + piece) / size) * 100)) }), id: null });
    }
    offer = await call("extensions.upload_end", { upload: begun.upload });
  } catch (error) {
    setBusy(null);
    toast(errorText(error), "danger");
    idle();
    return;
  }
  setBusy(null);
  await offerDialog(offer);
  idle();
}

/**
 * Asks for the address of an extension's page in a store, or its
 * identifier, and fetches the package it names.
 */
async function storeDialog() {
  const input = h("input.input", { type: "text", spellcheck: false, placeholder: t("ext.store.placeholder") });
  const status = h("div.ext-store-status");
  let offer = null;
  const fetched = await dialog({
    title: t("ext.store.title"),
    iconName: "plus",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("ext.store.field") }), input),
        h("div.hint", { text: t("ext.store.hint") }),
        status
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("ext.store.fetch"),
        kind: "primary",
        action: "fetch",
        onclick: async () => {
          const text = input.value.trim();
          if (!text || busy) return false;
          mount(status, h("div.ext-progress", h("span.spinner"), h("span", { text: t("ext.store.fetching") })));
          // One package at a time: an extension a store's page asks for
          // meanwhile waits until this one is decided.
          setBusy({ text: t("ext.store.fetching"), id: null, inDialog: true });
          const next = status.closest(".dialog").querySelector('[data-action="fetch"]');
          next.disabled = input.disabled = true;
          try {
            offer = await call("extensions.fetch", { text });
          } catch (error) {
            mount(status, notice("danger", errorText(error)));
            return false;
          } finally {
            next.disabled = input.disabled = false;
            setBusy(null);
          }
          return true;
        },
      },
    ],
  });
  if (fetched && offer) await offerDialog(offer);
  idle();
}

/** Shows what a package is and asks; installs on a yes. */
async function offerDialog(offer) {
  reviewingOffer = true;
  try {
    await reviewOffer(offer);
  } finally {
    reviewingOffer = false;
  }
}

async function reviewOffer(offer) {
  const blocked = (offer.assessment.blockers || []).length > 0;
  const install = await dialog({
    title: t(offer.replaces ? "ext.offer.title.update" : "ext.offer.title"),
    iconName: "plug",
    large: true,
    build: () =>
      h(
        "div.ext-offer",
        h(
          "div.offer-top",
          extensionIcon(offer),
          h(
            "div.grow",
            h("div.ext-head", h("span.ext-name", { text: offer.name }), h("span.ext-version", { text: offer.version }), badge(offer)),
            offer.description ? h("div.ext-description", { text: offer.description }) : null
          )
        ),
        offer.replaces ? notice("info", t("ext.offer.replaces", { version: offer.replaces.version })) : null,
        h("div.hint", { text: t(blocked ? "ext.offer.blocked" : "ext.offer.asks") }),
        accessList(offer.assessment),
        // Where it was found: a link names its store, an identifier alone
        // may be either's.
        h(
          "div.ext-meta",
          h("span", { text: `${sourceText(offer)} · ${t("ext.offer.size", { files: offer.files, size: formatBytes(offer.bytes) })} · ` }),
          h("span.mono", { text: offer.id })
        ),
        offer.plain_http ? notice("info", t("ext.offer.plain")) : null,
        offer.verified ? null : notice("warn", t("ext.offer.unsigned"))
      ),
    buttons: blocked
      ? [{ label: t("common.close"), kind: "primary", value: false }]
      : [
          { label: t("common.cancel"), kind: "ghost", value: false },
          { label: t(offer.replaces ? "ext.offer.update" : "ext.offer.install"), kind: "primary", action: "install", value: true },
        ],
  });
  if (!install) {
    send("extensions.discard", { ticket: offer.ticket });
    return;
  }
  await act(async () => {
    const answer = await call("extensions.install", { ticket: offer.ticket });
    toast(t(answer.restart_needed ? "ext.installed.restart" : "ext.installed", { name: offer.name }), "ok");
    return answer;
  });
}

// ---- The extensions of another browser ---------------------------------------
//
// Settings hands over the extensions the user chose to take from another
// browser (it installs nothing itself). This page takes them once, fetches
// those of the stores one at a time from their store, shows what each asks
// for in one review, and installs the chosen ones in one go - each new one
// on or off as it was in that browser. One Velocity has already stays on or
// off, and on the toolbar or in its menu, as the user has it here: the host
// never switches on what the user switched off, nor the other way round
// (and the review and the report say so). An unpacked one is read from its
// folder only if the user ticks it. Nothing of the other browser's own copy
// is used.

const STORES = ["chrome_web_store", "edge_addons"];

/** Takes what settings handed over, when the page is free to see to it. */
async function takeImport() {
  if (data.held || !data.supported || offerBusy()) {
    // It waits with the host until then.
    importWaiting = true;
    return;
  }
  importWaiting = false;
  offering = true;
  try {
    const batch = await call("extensions.take_import");
    if (batch && Array.isArray(batch.items) && batch.items.length) await importBatch(batch);
  } catch (error) {
    showError(error);
  } finally {
    offering = false;
  }
  idle();
}

/** Fetches the extensions of the stores one at a time, then asks once. */
async function importBatch(batch) {
  const browser = batch.browser || "";
  const fromStores = batch.stores?.map(i => batch.items[i]) ?? batch.items.filter((item) => STORES.includes(item.store));
  const folders = batch.folders?.map(i => batch.items[i]) ?? batch.items.filter((item) => item.store === "unpacked");
  const fetched = [];
  const failed = [];
  let stopped = false;
  importOutcome = null;
  for (let index = 0; index < fromStores.length; index += 1) {
    const item = fromStores[index];
    if (stopped) {
      failed.push({ name: item.name, reason: t("ext.import.stopped") });
      continue;
    }
    setBusy({
      text: t("ext.import.fetching", { n: index + 1, total: fromStores.length, name: item.name }),
      id: null,
      stop: () => {
        stopped = true;
      },
    });
    try {
      const offer = await call("extensions.fetch", { text: item.id, store: item.store });
      fetched.push({ item, offer });
    } catch (error) {
      failed.push({ name: item.name, reason: errorText(error) });
    }
  }
  setBusy(null);
  const outcome = {
    browser,
    total: batch.items.length,
    fetchedAny: fetched.length > 0 || folders.length > 0,
    installed: [],
    off: [],
    kept: [],
    failed,
    skipped: [],
    cancelled: false,
  };
  if (!outcome.fetchedAny) {
    importOutcome = outcome;
    render();
    return;
  }
  await importReview(batch, fetched, folders, outcome);
}

/**
 * How an extension of the other browser will be once installed. A new one
 * starts on or off as it was there; one Velocity has already keeps what the
 * user chose for it here (`replaces` says whether that one is on), whatever
 * it was there.
 */
function importState(item, offer, browser) {
  if (offer.replaces) return h("div.hint", { text: offer.replaces.enabled ? t("ext.import.kept.on") : t("ext.import.kept.off") });
  return item.enabled ? null : h("div.hint", { text: t("ext.import.off", { browser }) });
}

/**
 * An entry of the review: an extension of the other browser with its box,
 * and the offer the host keeps for it once there is one (an unpacked one
 * has none until its folder is read).
 */
function importEntry(item, offer, browser, onChange) {
  const blocked = !!offer && (offer.assessment.blockers || []).length > 0;
  // Blocked or unsigned ones are not chosen to begin with.
  const box = h("input.check", { type: "checkbox", checked: !!offer && !blocked && offer.verified, disabled: blocked, attrs: { "data-extension": item.id } });
  let refused = false;
  // What turns out to be something Velocity does not install (an unpacked
  // one, once its folder is read) cannot be chosen any more. A box that has
  // the focus is not disabled, which would drop the focus to the page: it
  // says it is unavailable, and a click on it changes nothing.
  const block = () => {
    refused = true;
    box.checked = false;
    if (document.activeElement === box) box.setAttribute("aria-disabled", "true");
    else box.disabled = true;
  };
  box.addEventListener("click", (event) => {
    if (refused) event.preventDefault();
  });
  box.addEventListener("change", onChange);
  const title = h("div.grow");
  const picture = h("span.ext-import-icon");
  const details = h("div.ext-import-details");
  const node = h("div.ext-import-item", { attrs: { "data-id": item.id } }, h("label.ext-import-head", box, picture, title), details);
  const head = (current) => {
    mount(picture, extensionIcon(current));
    mount(
      title,
      h(
        "div.ext-head",
        h("span.ext-name", { text: current.name }),
        current.version ? h("span.ext-version", { text: current.version }) : null,
        current.ticket ? badge(current) : null
      )
    );
  };
  head(offer || item);
  const show = (current) => {
    const isBlocked = (current.assessment.blockers || []).length > 0;
    head(current);
    mount(
      details,
      importState(item, current, browser),
      current.replaces ? notice("info", t("ext.offer.replaces", { version: current.replaces.version })) : null,
      h("div.hint", { text: t(isBlocked ? "ext.offer.blocked" : "ext.offer.asks") }),
      accessList(current.assessment),
      h("div.ext-meta", h("span", { text: `${sourceText(current)} · ${t("ext.offer.size", { files: current.files, size: formatBytes(current.bytes) })} · ` }), h("span.mono", { text: current.id })),
      current.verified ? null : notice("warn", t("ext.offer.unsigned"))
    );
  };
  if (offer) show(offer);
  return { item, offer, box, node, details, show, block };
}

/** The review of everything fetched: one dialog, one yes. */
async function importReview(batch, fetched, folders, outcome) {
  const browser = outcome.browser;
  const entries = [];
  let installButton = null;
  const sync = () => {
    if (!installButton && entries.length) installButton = entries[0].node.closest(".dialog")?.querySelector('[data-action="install-chosen"]') || null;
    if (installButton) installButton.disabled = !entries.some((entry) => entry.offer && entry.box.checked) || entries.some((entry) => entry.reading);
  };
  for (const { item, offer } of fetched) entries.push(importEntry(item, offer, browser, sync));
  for (const item of folders) {
    // While its folder is read the box is busy, not disabled: a disabled
    // box loses the keyboard focus. It stays the user's to change, and what
    // it says when the read is done counts - unticked meanwhile, it stays
    // unticked (the offer waits, for a tick, until the review ends).
    const entry = importEntry(item, null, browser, async () => {
      if (entry.reading || !entry.box.checked || entry.offer) return sync();
      // Read only now, from the folder the other browser recorded.
      entry.reading = true;
      entry.box.setAttribute("aria-busy", "true");
      sync();
      mount(entry.details, h("div.ext-progress", h("span.spinner"), h("span", { text: t("ext.import.reading") })));
      try {
        entry.offer = await call("extensions.import_folder", { id: item.id });
        if (!entry.node.isConnected) {
          // The review was closed meanwhile: the host keeps nothing for it.
          send("extensions.discard", { ticket: entry.offer.ticket });
          return;
        }
        if ((entry.offer.assessment.blockers || []).length > 0) entry.block();
        entry.show(entry.offer);
      } catch (error) {
        // Not read: unticked, and a tick reads it again.
        entry.box.checked = false;
        mount(entry.details, h("div.hint", { text: t("ext.import.unpacked") }), notice("danger", errorText(error)));
      }
      entry.reading = false;
      entry.box.removeAttribute("aria-busy");
      sync();
    });
    mount(entry.details, h("div.hint", { text: t("ext.import.unpacked") }), h("div.hint.ext-import-take", { text: t("ext.import.unpacked.take") }));
    entries.push(entry);
  }
  const plain = fetched.some(({ offer }) => offer.plain_http);
  const install = await dialog({
    title: t("ext.import.title", { browser }),
    iconName: "plug",
    large: true,
    build: () => {
      queueMicrotask(sync);
      return h(
        "div.ext-import",
        h("div.hint", { text: t("ext.import.hint", { browser }) }),
        entries.map((entry) => entry.node),
        outcome.failed.length
          ? h(
              "div.ext-import-failed",
              h("div.hint", { text: t("ext.import.failed") }),
              h("ul.ext-access", outcome.failed.map((failure) => h("li", { text: t("ext.import.reason", { name: failure.name, reason: failure.reason }) })))
            )
          : null,
        plain ? notice("info", t("ext.offer.plain")) : null
      );
    },
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("ext.import.install"),
        kind: "primary",
        action: "install-chosen",
        value: true,
        onclick: () => entries.some((entry) => entry.offer && entry.box.checked) && !entries.some((entry) => entry.reading),
      },
    ],
  });
  const chosen = install ? entries.filter((entry) => entry.offer && entry.box.checked && !(entry.offer.assessment.blockers || []).length) : [];
  // What was not chosen is dropped at once: the host keeps nothing for it.
  const selected = new Set(chosen);
  for (const entry of entries) {
    if (entry.offer && !selected.has(entry)) send("extensions.discard", { ticket: entry.offer.ticket });
  }
  outcome.skipped = entries.filter((entry) => !selected.has(entry)).map((entry) => (entry.offer ? entry.offer.name : entry.item.name));
  if (!chosen.length) {
    outcome.cancelled = true;
    importOutcome = outcome;
    render();
    return;
  }
  setBusy({ text: t("ext.store.fetching"), id: null, inDialog: true });
  let answer = null;
  try {
    answer = await call("extensions.install_many", {
      offers: chosen.map((entry) => ({ ticket: entry.offer.ticket, enabled: !!entry.item.enabled, pinned: !!entry.item.pinned })),
    });
  } catch (error) {
    // Nothing was installed (extensions are held back, say): each is said
    // so, and the offers are not kept waiting.
    for (const entry of chosen) {
      outcome.failed.push({ name: entry.offer.name, reason: errorText(error) });
      send("extensions.discard", { ticket: entry.offer.ticket });
    }
  }
  setBusy(null);
  if (answer) {
    if (answer.extensions) acceptList(answer);
    const byTicket = new Map(chosen.map((entry) => [entry.offer.ticket, entry]));
    const now = new Map((answer.extensions || []).map((extension) => [extension.id, extension]));
    for (const done of answer.installed || []) {
      const entry = byTicket.get(done.ticket);
      if (!entry) continue;
      outcome.installed.push(entry.offer.name);
      // The host says whether it took the place of one Velocity had: that
      // one kept what the user chose here. Only a new one is off "as it was"
      // in the other browser - and only if it is off now.
      const replaced = typeof done.replaced === "boolean" ? done.replaced : !!entry.offer.replaces;
      if (replaced) outcome.kept.push(entry.offer.name);
      else if (!entry.item.enabled && (!now.has(done.id) || now.get(done.id).enabled === false)) outcome.off.push(entry.offer.name);
    }
    for (const failure of answer.failed || []) {
      const entry = byTicket.get(failure.ticket);
      if (entry) outcome.failed.push({ name: entry.offer.name, reason: errorText({ code: failure.code }) });
    }
  }
  importOutcome = outcome;
  render();
}

/** What the import of another browser's extensions came to. */
function importReport(outcome) {
  const { browser } = outcome;
  const installed = outcome.installed.length;
  // Nothing installed because the user chose nothing; nothing could be
  // fetched; or so many of so many.
  const title = outcome.cancelled
    ? t("ext.import.cancelled", { browser })
    : outcome.fetchedAny
      ? t("ext.import.done", { browser, n: installed, total: outcome.total })
      : t("ext.import.none", { browser });
  const lines = outcome.failed.map((failure) => t("ext.import.not_installed", { name: failure.name, reason: failure.reason }));
  if (outcome.off.length) lines.push(t("ext.import.done_off", { browser, names: outcome.off.join(", ") }));
  if (outcome.kept.length) lines.push(t("ext.import.done_kept", { names: outcome.kept.join(", ") }));
  if (outcome.skipped.length && !outcome.cancelled) lines.push(t("ext.import.skipped", { names: outcome.skipped.join(", ") }));
  return notice(
    !outcome.cancelled && installed > 0 && !outcome.failed.length ? "ok" : "warn",
    h("div.ext-import-report", { attrs: { "data-report": "import" } }, h("b", { text: title }), lines.map((line) => h("div", { text: line }))),
    h("button.btn.small.ghost", {
      text: t("common.dismiss"),
      onclick: () => {
        importOutcome = null;
        render();
      },
    })
  );
}

// A mandatory proxy began or stopped waiting for the restart: extensions are
// held back with the pages of ordinary tabs, and let go with them.
on("extensions.changed", async () => {
  if (toggling) notified = true;
  else if (busy) changedWaiting = true;
  else await reload();
  // What another browser's import handed over waited for them.
  if (importWaiting && !busy && !offering) takeImport();
});
on("extensions.offer", () => takeStoreOffer());
on("extensions.import", () => takeImport());

await reload();
await takeStoreOffer();
await takeImport();
