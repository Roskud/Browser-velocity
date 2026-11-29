// velocity://extensions
//
// The list of installed extensions, and installing one. Installing is two
// steps with the user between them: the host reads a package and says what
// it is and what it asks for; only the user's yes installs it.
import { call, on, send } from "../lib/bridge.js";
import { h, icon, mount } from "../lib/dom.js";
import { t, has } from "../lib/i18n.js";
import { formatBytes } from "../lib/format.js";
import { RECOMMENDED } from "../lib/recommended.js";
import { initPage, confirmDialog, dialog, emptyState, errorText, notice, showError, toast, toggle } from "../lib/page.js";

await initPage("page.extensions");

let data = { supported: true, running: false, restart_needed: false, held: false, extensions: [], piece_bytes: 1048576, max_bytes: 134217728 };
/**
 * Work in progress: `{text, id, inDialog}`; `id` names the recommended
 * extension being fetched, `inDialog` says the dialog that started it shows
 * the progress itself. One package at a time.
 */
let busy = null;
/**
 * What came while the page was busy and is seen to once it is not: a store's
 * page asked for an extension (taking that offer hands it over, so it waits
 * with the host), or the list changed.
 */
let offerWaiting = false;
let changedWaiting = false;
/** Cards whose details are open. */
const expanded = new Set();

const content = h("div.ext-body");
const fromFile = h("button.btn", { attrs: { "data-action": "from-file" }, onclick: () => filePicker.click() }, icon("upload"), t("ext.add.file"));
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
        h("div.actions", fromFile, fromStore)
      ),
      h("p.page-sub", { text: t("ext.intro") }),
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
 */
function askedLater(assessment) {
  const granted = new Set(assessment.warnings || []);
  const hadAll = assessment.sites && assessment.sites.kind === "all";
  const warnings = [];
  const hosts = [];
  let all = false;
  let files = false;
  for (const entry of assessment.optional || []) {
    if (entry === "<all_urls>") {
      all = true;
      continue;
    }
    const at = entry.indexOf("://");
    if (at > 0) {
      const scheme = entry.slice(0, at).toLowerCase();
      if (scheme === "file") files = true;
      if (!["*", "http", "https", "ws", "wss", "ftp"].includes(scheme)) continue;
      const host = entry.slice(at + 3).split("/")[0].replace(/:[\d*]+$/, "").toLowerCase();
      if (host === "*" || /^\*\.[^.]+$/.test(host)) all = true;
      else if (host) hosts.push(host);
      continue;
    }
    const code = Object.hasOwn(OPTIONAL_WARNINGS, entry) ? OPTIONAL_WARNINGS[entry] : null;
    if (code && !granted.has(code) && !warnings.includes(code)) warnings.push(code);
  }
  const lines = [];
  if (all && !hadAll) {
    lines.push(t("ext.sites.all"));
  } else if (hosts.length && !hadAll) {
    const more = hosts.length > 6 ? t("ext.sites.more", { n: hosts.length - 6 }) : "";
    lines.push(t("ext.sites.listed", { hosts: hosts.slice(0, 6).join(", ") }) + more);
  }
  if (files && !assessment.files) lines.push(t("ext.files"));
  for (const code of warnings) lines.push(t(`ext.warn.${code}`));
  return lines;
}

function extensionIcon(extension) {
  return h(
    "div.ext-icon",
    extension.icon ? h("img", { src: extension.icon, alt: "" }) : h("span", { text: (extension.name || "?").charAt(0).toUpperCase() })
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
 * The card stays as it is; only the box follows the host's answer.
 */
function pinBox(extension) {
  const input = h("input.check", {
    type: "checkbox",
    checked: !!extension.pinned,
    disabled: !extension.enabled,
    attrs: { "data-action": "pin" },
  });
  input.addEventListener("change", async () => {
    const pinned = input.checked;
    input.disabled = true;
    try {
      const answer = await call("extensions.pin", { id: extension.id, pinned });
      extension.pinned = answer && typeof answer.pinned === "boolean" ? answer.pinned : pinned;
    } catch (error) {
      showError(error);
    }
    input.checked = !!extension.pinned;
    input.disabled = !extension.enabled;
  });
  return h("label.ext-on-toolbar", input, h("span", { text: t("ext.pin.label") }));
}

async function act(work) {
  try {
    const answer = await work();
    if (answer && answer.extensions) data = answer;
  } catch (error) {
    showError(error);
    await reload();
    return;
  }
  render();
}

function card(extension) {
  const usable = data.running && !data.held && extension.enabled && !extension.problem;
  const open = expanded.has(extension.id);
  // What it may do and where it came from: shown on request.
  const details = h(
    "div.ext-details",
    { class: open ? "" : "hidden" },
    accessList(extension.assessment),
    h("div.ext-meta", h("span", { text: `${sourceText(extension)} · ` }), h("span.mono", { text: extension.id }))
  );
  const more = h("button.btn.small", {
    class: open ? "active" : "",
    attrs: { "data-action": "details", "aria-expanded": String(open) },
    text: t("ext.details"),
    onclick: () => {
      const now = !expanded.has(extension.id);
      if (now) expanded.add(extension.id);
      else expanded.delete(extension.id);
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
      // The engine's own words are kept for the curious, in the tooltip.
      extension.problem ? notice("danger", h("span", { text: t("ext.problem"), title: extension.problem })) : null,
      details,
      h(
        "div.ext-foot",
        more,
        extension.options_page
          ? h("button.btn.small", { disabled: !usable, attrs: { "data-action": "options" }, text: t("ext.options"), onclick: () => send("extensions.open", { id: extension.id, page: "options" }) })
          : null,
        extension.popup_page
          ? h("button.btn.small", { disabled: !usable, attrs: { "data-action": "popup" }, text: t("ext.popup"), onclick: () => send("extensions.open", { id: extension.id, page: "popup" }) })
          : null,
        h("button.btn.small", { attrs: { "data-action": "remove" }, text: t("ext.remove"), onclick: () => remove(extension) }),
        pinBox(extension)
      )
    ),
    h(
      "div.ext-actions",
      toggle(extension.enabled, (enabled) => act(() => call("extensions.set_enabled", { id: extension.id, enabled })))
    )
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
async function takeStoreOffer() {
  if (data.held || !data.supported) return;
  if (busy || offering) {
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
  if (busy || offering) return;
  if (changedWaiting) {
    changedWaiting = false;
    reload();
  }
  if (offerWaiting) takeStoreOffer();
}

function recommendedCard(item) {
  const installing = !!busy && busy.id === item.id;
  return h(
    "div.ext-recommended",
    { attrs: { "data-id": item.id } },
    h("div.grow", h("div.ext-name", { text: item.name }), h("p.ext-description", { text: t(item.note) })),
    h(
      "button.btn",
      { class: installing ? "busy" : "", disabled: !!data.held || !!busy, attrs: { "data-action": "install-recommended" }, onclick: () => installRecommended(item).catch(showError) },
      installing ? h("span.spinner") : null,
      t(installing ? "ext.recommended.installing" : "ext.recommended.install")
    )
  );
}

function render() {
  const notices = [];
  if (!data.supported) notices.push(notice("info", t("ext.unsupported")));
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
  mount(
    content,
    notices,
    busy && !busy.id && !busy.inDialog ? h("div.ext-progress", h("span.spinner"), h("span", { text: busy.text })) : null,
    data.extensions.length === 0 ? emptyState("plug", t("ext.empty.title"), t("ext.empty.text")) : h("div.ext-list", data.extensions.map(card)),
    recommendedSection(),
    h("p.ext-footnote", { text: `${t("ext.note.ui")} ${t("ext.note.safety")}` })
  );
}

function recommendedSection() {
  if (!data.supported) return null;
  const installed = new Set((data.extensions || []).map((extension) => extension.id));
  const items = RECOMMENDED.filter((item) => !installed.has(item.id));
  if (items.length === 0) return null;
  return h("div.ext-recommended-block", h("h2.ext-subhead", { text: t("ext.recommended.title") }), items.map(recommendedCard));
}

async function reload() {
  try {
    data = await call("extensions.list");
  } catch (error) {
    showError(error);
  }
  render();
}

function setBusy(value) {
  busy = value;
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
    const bytes = new Uint8Array(await file.arrayBuffer());
    const begun = await call("extensions.upload_begin", { size: bytes.length });
    const piece = begun.piece_bytes;
    for (let at = 0; at < bytes.length; at += piece) {
      await call("extensions.upload_piece", { upload: begun.upload, data: base64(bytes.subarray(at, at + piece)) });
      setBusy({ text: t("ext.reading", { percent: Math.min(99, Math.round(((at + piece) / bytes.length) * 100)) }), id: null });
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

// A mandatory proxy began or stopped waiting for the restart: extensions are
// held back with the pages of ordinary tabs, and let go with them.
on("extensions.changed", () => {
  if (busy) changedWaiting = true;
  else reload();
});
on("extensions.offer", () => takeStoreOffer());

await reload();
await takeStoreOffer();
