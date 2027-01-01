// velocity://settings
import { call, on, send, MAX_MESSAGE_BYTES } from "../lib/bridge.js";
import { debounce, h, icon, mount, brandLogo } from "../lib/dom.js";
import { t, has, lang } from "../lib/i18n.js";
import { formatDate } from "../lib/format.js";
import { VOT } from "../lib/recommended.js";
import { profileName } from "../lib/profile.js";
import {
  initPage,
  sidebar,
  section,
  row,
  toggle,
  select,
  segmented,
  confirmDialog,
  dialog,
  emptyState,
  notice,
  errorText,
  showError,
  toast,
  openUrl,
  saveTextFile,
  pickTextFile,
} from "../lib/page.js";

const info = await initPage("page.settings");

const SECTIONS = ["general", "appearance", "tabs", "downloads", "privacy", "extensions", "import", "advanced", "about"];
/** The section the browser opens from its question after a crash: About,
 * with the error report shown (see `openReport`). */
const REPORT_SECTION = "report";
let current = info.section === REPORT_SECTION ? "about" : SECTIONS.includes(info.section) ? info.section : "general";
let data = null;
let query = "";
let lastPlace = null;

// The search box heads the list of sections, as in Edge. In a narrow window
// that list shows only icons; the box then goes under the title of the page.
const searchInput = h("input.input", {
  type: "search",
  spellcheck: false,
  placeholder: t("set.search_placeholder"),
  attrs: { "aria-label": t("set.search_placeholder"), "data-action": "search" },
});
const searchBox = h("div.search-box.settings-search", icon("search"), searchInput);
const sideSlot = h("div.sidebar-search");
const narrowSlot = h("div.settings-search-slot");

const nav = sidebar(
  t("page.settings"),
  [
    { id: "general", icon: "settings", label: t("set.nav.general") },
    { id: "appearance", icon: "sun", label: t("set.nav.appearance") },
    { id: "tabs", icon: "tab", label: t("set.nav.tabs") },
    { id: "downloads", icon: "download", label: t("set.nav.downloads") },
    { id: "privacy", icon: "shield", label: t("set.nav.privacy") },
    { id: "extensions", icon: "plug", label: t("set.nav.extensions") },
    { id: "import", icon: "upload", label: t("set.nav.import") },
    { id: "advanced", icon: "code", label: t("set.nav.advanced") },
    "-",
    { id: "about", icon: "info", label: t("set.nav.about") },
  ],
  current,
  (id) => showSection(id),
  sideSlot
);

const runSearch = debounce(() => {
  const next = searchInput.value.trim();
  if (next === query) return;
  query = next;
  render(true);
}, 120);
searchInput.addEventListener("input", runSearch);
searchInput.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && searchInput.value) {
    event.preventDefault();
    searchInput.value = "";
    query = "";
    render();
  }
});

const title = h("h1");
/** What render() draws: the sections, or what the search found. */
const pane = h("div.settings-pane");
const main = h("div.content", h("div.page-header", title), narrowSlot, pane);
const scroller = h("div.main", main);
mount(document.getElementById("app"), nav.node, scroller);

const narrowLayout = window.matchMedia("(max-width: 760px)");
const REDUCED_MOTION = window.matchMedia("(prefers-reduced-motion: reduce)");
function placeSearch() {
  const focused = document.activeElement === searchInput;
  (narrowLayout.matches ? narrowSlot : sideSlot).append(searchBox);
  if (focused) searchInput.focus();
}
narrowLayout.addEventListener("change", placeSearch);
placeSearch();

/**
 * Shows a section. Each has an address of its own, as in Edge: what follows
 * "#" names it (nothing for the first one). The browser reads the section
 * from the address, so the address bar, a reload, a copied link and the
 * reload that a change of language makes all come back to it.
 */
function showSection(id, fromAddress) {
  current = id;
  nav.select(id);
  // Clear the field even if the debounced input has not set query yet.
  searchInput.value = "";
  query = "";
  if (!fromAddress) {
    const hash = id === "general" ? "" : `#${id}`;
    if (location.hash !== hash) history.replaceState(null, "", hash || location.pathname + location.search);
  }
  render();
  scroller.scrollTop = 0;
}

// The browser opens a section of the page already in the tab by changing
// what follows "#" (the menu's "About Velocity", the notice of a new
// version): the document stays, so the page follows the address itself.
window.addEventListener("hashchange", () => {
  const id = location.hash.slice(1);
  if (id === REPORT_SECTION) {
    showSection("about", false);
    openReport("crash");
    return;
  }
  const next = SECTIONS.includes(id) ? id : "general";
  if (next !== current || query) showSection(next, true);
});

/**
 * Saves a setting. Returns null when the host took it, otherwise what was
 * wrong, in words. Unless `inline`, that is also shown at the bottom of the
 * page; a field shows it under itself instead.
 */
async function save(key, value, inline) {
  try {
    const result = await call("settings.set", { key, value });
    if (result && result.restart_required) toast(t("set.restart_needed"));
    return null;
  } catch (error) {
    const problem =
      error && error.code === "setting_invalid"
        ? has(`set.invalid.${key}`)
          ? t(`set.invalid.${key}`)
          : t("error.setting_invalid")
        : errorText(error);
    if (!inline) toast(problem, "danger");
    return problem;
  }
}

async function set(key, value) {
  await save(key, value);
  await reload();
}

/**
 * Every customization of Settings - Appearance - Customization and Look,
 * as a new profile has it. Theme, accent and density are not part of it.
 */
const LOOK_DEFAULTS = {
  ui_animations: true,
  tab_animations: true,
  popup_animations: true,
  page_animations: true,
  floating_tabs: true,
  translucent_surfaces: true,
  ui_font_size: "medium",
  corner_style: "rounded",
  tinted_chrome: false,
  tab_close_buttons: "hover",
  menu_icons: true,
  thin_scrollbars: true,
  newtab_background: "glow",
  newtab_clock: true,
};

/** Saves a batch of keys atomically via `settings.set_many`, with fallback for older hosts. */
async function saveMany(values) {
  const keys = Object.keys(values);
  if (!keys.length) return false;
  try {
    const answer = await call("settings.set_many", { values });
    if (answer && answer.restart_required) toast(t("set.restart_needed"));
    for (const [key, val] of Object.entries(values)) data.values[key] = val;
    return true;
  } catch (error) {
    if (error && error.code === "unknown_command") {
      for (const [key, val] of Object.entries(values)) {
        if (await save(key, val)) return false;
      }
      return true;
    }
    showError(error);
    return false;
  }
}

/** Puts the look back as it was, saving only what differs in one transaction. */
async function resetLook() {
  const patch = {};
  for (const [key, initial] of Object.entries(LOOK_DEFAULTS)) {
    if (key in data.values && data.values[key] !== initial) patch[key] = initial;
  }
  await saveMany(patch);
  await reload();
}

const value = (key) => data.values[key];
/** The browser's keys, as the reference in "Tabs" lists them. */
const KEYS = [
  [["Ctrl+T", "Ctrl+W", "Ctrl+Shift+T"], "set.keys.tabs"],
  [["Ctrl+Shift+A"], "set.keys.search_tabs"],
  [["Ctrl+L", "F6"], "set.keys.address"],
  [["Ctrl+F", "F3"], "set.keys.find"],
  [["F9"], "set.keys.reader"],
  [["Shift"], "set.keys.peek"],
  [["Ctrl++", "Ctrl+−", "Ctrl+0"], "set.keys.zoom"],
  [["Ctrl+Shift+S"], "set.keys.capture"],
  [["Ctrl+Shift+M"], "set.keys.mute"],
  [["Alt+P", "Alt+R"], "set.keys.proxy"],
  [["Ctrl+Shift+Delete"], "set.keys.clear"],
  [["F11"], "set.keys.fullscreen"],
];

const bool = (key) => toggle(value(key), (checked) => set(key, checked));
const choice = (key, options) => select(options, value(key), (chosen) => set(key, chosen));

// ---- Text fields ---------------------------------------------------------------
//
// What the host does not take stays in its field, marked, with the reason
// under the field, until it is corrected: nothing has to be typed twice.

/** Text the host refused, by setting: `{ text, problem }`. */
const drafts = new Map();
let refusals = 0;
/**
 * True while render() replaces the page. Taking a field being typed in out
 * of the page makes the engine report it changed; that is not the user
 * leaving it, and half a word is not saved.
 */
let redrawing = false;

/**
 * Saves, when the field is left, text a redraw carried into it. The field
 * is new, so the engine has seen no edit in it and leaving it reports no
 * change; what the user typed would be shown and never saved. A real edit
 * since makes the engine report the change itself.
 */
function commitCarried(input, commit) {
  input.addEventListener("input", () => delete input.dataset.carried);
  input.addEventListener("blur", () => {
    if (redrawing || !input.dataset.carried) return;
    delete input.dataset.carried;
    commit();
  });
}

/** Marks a field as refused; returns the words why, to go under it. */
function markInvalid(input, problem) {
  const id = `field-problem-${++refusals}`;
  input.classList.add("invalid");
  input.setAttribute("aria-invalid", "true");
  input.setAttribute("aria-describedby", id);
  return h("div.field-error", { text: problem, attrs: { id } });
}

/**
 * An address typed without its scheme, read as the address bar reads it:
 * "ya.ru" is https://ya.ru, a computer of the local network is plain http.
 * Anything else is left as it is, for the check that follows to judge.
 */
function withScheme(text) {
  if (!text || /\s/.test(text) || /^[a-z][a-z\d+.-]*:(?!\d)/i.test(text)) return text;
  const [name, port] = text.split(/[/?#]/)[0].split(/:(?=\d+$)/);
  const local = /^(localhost|\d{1,3}(\.\d{1,3}){3})$/i.test(name) || (port !== undefined && port !== "443");
  if (!local && !/^[^.]+(\.[^.]+)+\.?$/.test(name)) return text;
  return `${local ? "http" : "https"}://${text}`;
}

/**
 * A text setting saved on Enter or when the field loses focus; `normalize`
 * turns what was typed into what is saved. Returns the field and, while the
 * host refuses what was typed, the reason to show under it.
 */
function textField(key, { placeholder = "", type = "text", normalize = (text) => text } = {}) {
  const draft = drafts.get(key);
  const input = h("input.input.wide", {
    type,
    value: draft ? draft.text : value(key),
    placeholder,
    spellcheck: false,
    attrs: { "data-field": key },
  });
  const error = draft ? markInvalid(input, draft.problem) : null;
  let saving = null;
  const commit = async (retry) => {
    const typed = input.value;
    const wanted = normalize(typed.trim());
    if (wanted === value(key)) {
      // Back to what is saved: nothing is wrong any more.
      if (drafts.delete(key)) render();
      return;
    }
    // Leaving a field that still shows what was refused asks nothing new.
    const refused = drafts.get(key);
    if (wanted === saving || (!retry && refused && refused.text === typed)) return;
    saving = wanted;
    const problem = await save(key, wanted, true);
    saving = null;
    if (problem) {
      drafts.set(key, { text: typed, problem });
      render();
      return;
    }
    drafts.delete(key);
    // What was saved, as it was saved ("ya.ru" became https://ya.ru) - and
    // known saved at once: leaving the field again before the settings are
    // read back must not save the same text a second time.
    data.values[key] = wanted;
    input.value = wanted;
    await reload();
  };
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      commit(true);
    }
  });
  input.addEventListener("change", () => {
    if (!redrawing) commit(false);
  });
  commitCarried(input, () => commit(false));
  return { input, error };
}

/** A row with a text field, the reason the host refused it under the field. */
function textRow(label, description, key, options) {
  const { input, error } = textField(key, options);
  const node = row(label, description, input, "stack");
  if (error) node.append(error);
  return node;
}

/**
 * Modes of memory: sets of the settings under them, each of which has an
 * effect docs/PERFORMANCE.md measures - when background tabs sleep and are
 * unloaded, and whether the next new tab is prepared ahead. The mode shown
 * is the one the values match; none when they were set otherwise.
 */
const MEMORY_MODES = [
  ["saving", { tab_sleep_minutes: 5, tab_discard_minutes: 30, preload_new_tab: false }],
  ["balanced", { tab_sleep_minutes: 10, tab_discard_minutes: 120, preload_new_tab: true }],
  ["speed", { tab_sleep_minutes: 30, tab_discard_minutes: 480, preload_new_tab: true }],
];

function memoryMode() {
  const found = MEMORY_MODES.find(([, values]) => Object.entries(values).every(([key, wanted]) => value(key) === wanted));
  return found ? found[0] : "custom";
}

/** Saves what differs of a mode atomically in one transaction. */
async function setMemoryMode(mode) {
  const values = Object.fromEntries(MEMORY_MODES)[mode];
  if (!values) return;
  const patch = {};
  for (const [key, wanted] of Object.entries(values)) {
    if (value(key) !== wanted) patch[key] = wanted;
  }
  await saveMany(patch);
  await reload();
}

function memoryModeRow() {
  const mode = memoryMode();
  return keywords(
    row(
      t("set.memory.mode"),
      t(`set.memory.mode.${mode}.desc`),
      segmented(
        MEMORY_MODES.map(([id]) => [id, t(`set.memory.mode.${id}`)]),
        mode,
        (chosen) => setMemoryMode(chosen)
      )
    ),
    t("set.memory.mode.keywords")
  );
}

function minutes(key) {
  const input = h("input.input.number", { type: "number", min: 0, max: 1440, value: value(key), attrs: { "data-field": key } });
  const commit = () => {
    const number = Math.min(1440, Math.max(0, Math.round(Number(input.value) || 0)));
    input.value = number;
    if (number !== value(key)) set(key, number);
  };
  input.addEventListener("change", () => {
    if (!redrawing) commit();
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !redrawing) commit();
  });
  commitCarried(input, commit);
  return h("div.with-unit", input, h("span.unit", { text: t("unit.min") }));
}

/** Words that find a row in the search besides the ones it shows. */
function keywords(node, words) {
  node.dataset.keywords = words;
  return node;
}

/**
 * A row that leads elsewhere: to a page (`target` is its address) or to a
 * section of this one (`target` is a function that shows it). Reached by
 * Tab and opened by Enter, like a link.
 */
function linkRow(label, description, target, words) {
  const go = (event) => (typeof target === "function" ? target() : openUrl(target, event));
  const outside = typeof target === "string" && !target.startsWith("velocity://");
  const node = h(
    "div.row.clickable.link-row",
    { attrs: { role: "link", tabindex: "0" }, onclick: go },
    h("div.text", h("div.label", { text: label }), description ? h("div.desc", { text: description }) : null),
    h("div.control", icon(outside ? "external" : "chevron-right"))
  );
  node.addEventListener("keydown", (event) => {
    if (event.key === "Enter") go(event);
  });
  return words ? keywords(node, words) : node;
}

// ---- Import from another browser ---------------------------------------------
//
// The host lists the profiles of other browsers it found, each under an id
// of its own making; the page shows names and sends an id back. Of the
// profile the user picks, the host reads which extensions it has; nothing
// else is read from another browser until the user presses the button.
//
// Extensions are not installed here: the ones the user chose are handed to
// velocity://extensions, which fetches each from its store and asks once
// for all of them, as it asks for any other.

/**
 * Extensions handed over at once: as many offers as the host lets wait for
 * one review (MAX_OFFERS in src/extensions/commands.rs).
 */
const MAX_EXTENSIONS_AT_ONCE = 32;

const migration = {
  /** null until the first search has answered (or while it failed). */
  sources: null,
  searching: false,
  /** The other browser is being closed so that the import can repeat. */
  closing: false,
  closeFailure: null,
  /** Why the search for browsers failed, if it did. */
  searchFailure: null,
  selected: null,
  bookmarks: true,
  history: true,
  // Sign-ins to sites: they go into the engine of ordinary tabs, which a
  // private window does not use.
  cookies: !info.private,
  extensions: true,
  // The tabs of the last session: off until asked for, since they make a
  // bookmarks folder.
  tabs: false,
  /** The extensions of the chosen profile: `{id, items, truncated}`, null until read. */
  extensionList: null,
  extensionsFailure: null,
  /** The ids of the extensions the user chose. */
  chosen: new Set(),
  running: false,
  report: null,
  failure: null,
  /** How many extensions went to the page of extensions, or why none did. */
  handed: null,
  handFailure: null,
  /** The browser the latest outcome is about. */
  outcomeBrowser: "",
};

async function findBrowsers() {
  if (migration.searching) return;
  migration.searching = true;
  migration.searchFailure = null;
  migration.failure = null;
  render();
  let found = null;
  try {
    const answer = await call("migration.sources");
    found = (answer && answer.sources) || [];
  } catch (error) {
    // Not "no browsers found": the search did not happen.
    migration.searchFailure = error;
    console.warn("the search for browsers failed:", (error && error.code) || "", (error && error.message) || String(error));
  }
  migration.searching = false;
  if (found === null) {
    render();
    return;
  }
  migration.sources = found;
  // The profile used last is offered first: the browser the user lives in.
  // One that was picked stays picked, its extensions read anew.
  const latest = found.reduce((best, source) => (!best || (source.last_used || 0) > (best.last_used || 0) ? source : best), null);
  choose(found.find((source) => source.id === migration.selected) || latest);
  render();
}

const isFirefox = (source) => !!source && source.family === "firefox";

/** Can extensions be taken over from `source` here at all? */
const extensionsAvailable = (source) => !!source && !isFirefox(source) && !!source.extensions && info.platform === "windows";

/** Picks a profile to import from, with what can be taken from it. */
function choose(source) {
  migration.selected = source ? source.id : null;
  // A browser that encrypts sign-ins for itself gives (almost) none:
  // they are not asked for unless the user wants to try.
  migration.cookies = !info.private && !!source && !source.cookies_app_bound;
  migration.extensionList = null;
  migration.extensionsFailure = null;
  migration.chosen = new Set();
  if (extensionsAvailable(source)) loadImportExtensions(source);
}

/**
 * Chosen at first: what came from a store Velocity fetches from, was on,
 * is not here yet, and was installed by the user rather than a program.
 */
const chosenAtFirst = (item) =>
  !item.blocked && (item.store === "chrome_web_store" || item.store === "edge_addons") && item.enabled && !item.installed && !item.by_program;

/** Reads which extensions the profile has (the host reads, on a thread of its own). */
let extensionRequest = 0;
async function loadImportExtensions(source) {
  const request = ++extensionRequest;
  const id = source.id;
  let list = null;
  let failure = null;
  try {
    const answer = await call("migration.extensions", { id });
    const items = answer?.extensions || [];
    const choice = answer?.choice;
    const ids = positions => positions.map(i => items[i].id);
    const offered = choice ? null : items.filter(item => !item.blocked);
    list = {
      id, items, truncated: !!answer?.truncated,
      offered: choice?.offered ?? offered.length,
      first: choice ? ids(choice.first) : offered.slice(0, MAX_EXTENSIONS_AT_ONCE).map(item => item.id),
      defaults: choice ? ids(choice.defaults) : items.filter(chosenAtFirst).slice(0, MAX_EXTENSIONS_AT_ONCE).map(item => item.id),
    };
  } catch (error) {
    failure = error;
  }
  // Another profile was picked meanwhile: this answer is not about it.
  if (request !== extensionRequest || migration.selected !== id) return;
  migration.extensionList = list;
  migration.extensionsFailure = failure;
  migration.chosen = new Set(list?.defaults || []);
  render();
}

/** The extensions to hand over from `source`, as the page stands. */
function extensionsToTake(source) {
  if (!extensionsAvailable(source) || !migration.extensions) return [];
  const list = migration.extensionList;
  if (!list || list.id !== source.id) return [];
  return list.items.filter((item) => migration.chosen.has(item.id) && !item.blocked).map((item) => item.id);
}

/** Is there anything to do for `source` with what is ticked? */
function importWanted(source) {
  if (!source) return false;
  return (
    (source.bookmarks && migration.bookmarks) ||
    (source.history && migration.history) ||
    (!!source.tabs && migration.tabs) ||
    (!!source.cookies && migration.cookies && !info.private) ||
    (extensionsAvailable(source) && migration.extensions && migration.extensionList?.id === source.id && migration.chosen.size > 0)
  );
}

async function runImport() {
  const source = (migration.sources || []).find((candidate) => candidate.id === migration.selected);
  if (!source || migration.running) return;
  const bookmarks = !!source.bookmarks && migration.bookmarks;
  const history = !!source.history && migration.history;
  const cookies = !!source.cookies && migration.cookies && !info.private;
  const tabs = !!source.tabs && migration.tabs;
  const ids = extensionsToTake(source).slice(0, MAX_EXTENSIONS_AT_ONCE);
  migration.running = true;
  migration.stage = null;
  migration.closeFailure = null;
  migration.report = null;
  migration.failure = null;
  migration.handed = null;
  migration.handFailure = null;
  migration.outcomeBrowser = source.browser;
  migration.outcomeAppBound = !!source.cookies_app_bound;
  render();
  if (bookmarks || history || cookies || tabs) {
    try {
      migration.report = await call("migration.run", { id: source.id, bookmarks, history, cookies, tabs });
    } catch (error) {
      migration.failure = error;
    }
  }
  // The extensions go to their page, which fetches and installs them with
  // the user's yes; the report here says how many went.
  if (ids.length) {
    try {
      const answer = await call("migration.extensions_take", { id: source.id, ids });
      migration.handed = answer && typeof answer.handed === "number" ? answer.handed : ids.length;
    } catch (error) {
      migration.handFailure = error;
    }
  }
  migration.running = false;
  render();
}

/**
 * What a failed import says: the words for its code, about `browser`. The
 * host's own message is English and can be an engine's or the system's, so
 * it goes to the console, never to the user.
 */
function failureText(error, browser) {
  const key = error && error.code ? `error.${error.code}` : "";
  if (key && has(key)) return t(key, { browser: browser || "" });
  console.warn("the import failed:", (error && error.code) || "", (error && error.message) || String(error));
  return t("error.generic");
}

const sourceName = (source) => (source.sole ? source.browser : `${source.browser} — ${source.profile}`);

/** The words of the import button: the part the import is at while it runs. */
function runLabel() {
  if (!migration.running) return t("set.import.run");
  const key = migration.stage ? `set.import.stage.${migration.stage}` : "";
  return key && has(key) ? t(key) : t("set.import.running");
}

/** Did the last import find a file the other browser keeps locked? */
function lockedByBrowser() {
  const locked = (code) => typeof code === "string" && code.endsWith("_locked");
  if (migration.failure && locked(migration.failure.code)) return true;
  const report = migration.report;
  if (!report) return false;
  return ["bookmarks", "history", "cookies", "tabs"].some((part) => report[part] && locked(report[part].error));
}

/**
 * Closes the other browser (it holds its files while it runs, in the
 * background too) and repeats the import. Only on the user's click on the
 * button that says so.
 */
async function closeBrowserAndRetry() {
  const source = (migration.sources || []).find((candidate) => candidate.id === migration.selected);
  if (!source || migration.running || migration.closing) return;
  migration.closing = true;
  migration.closeFailure = null;
  render();
  try {
    await call("migration.close_browser", { id: source.id });
  } catch (error) {
    migration.closeFailure = error;
  }
  migration.closing = false;
  if (migration.closeFailure) {
    render();
    return;
  }
  await runImport();
}

/**
 * What an import did, part by part. `report` is the host's answer about
 * bookmarks, history and cookies (null when none of them was asked for);
 * what became of the extensions is added from `migration`.
 */
function importReport(report) {
  const browser = report ? report.browser : migration.outcomeBrowser;
  const lines = [];
  // Each part is imported on its own: one that failed is said so, and the
  // others are reported as usual.
  const failed = [];
  const partFailure = (part, code) => {
    const key = `set.import.part.${code}`;
    // A code this page has no words for is not shown as it is.
    if (!has(key)) console.warn("a part of the import failed:", code);
    const reason = t(has(key) ? key : "set.import.part.generic", { browser });
    failed.push(part);
    lines.push(t(`set.import.part_failed.${part}`, { reason }));
  };
  const marks = report ? report.bookmarks : null;
  if (marks && marks.error) partFailure("bookmarks", marks.error);
  else if (marks) {
    if (marks.imported > 0) {
      lines.push(t("set.import.done.bookmarks", { n: marks.imported, folders: marks.folders }));
      if (marks.on_bar > 0) lines.push(t("set.import.done.on_bar", { n: marks.on_bar }));
      if (marks.folder) lines.push(t(marks.folder_on_bar ? "set.import.done.folder_bar" : "set.import.done.folder_other", { folder: marks.folder }));
    } else {
      lines.push(t(marks.already_present > 0 ? "set.import.done.bookmarks_nothing_new" : "set.import.done.bookmarks_none"));
    }
    if (marks.already_present > 0) lines.push(t("set.import.done.bookmarks_known", { n: marks.already_present }));
    if (marks.skipped > 0) lines.push(t("set.import.done.bookmarks_skipped", { n: marks.skipped }));
    if (marks.truncated) lines.push(t("set.import.done.bookmarks_truncated"));
  }
  const pages = report ? report.history : null;
  if (pages && pages.error) partFailure("history", pages.error);
  else if (pages) {
    lines.push(
      pages.imported > 0 || pages.already_present > 0
        ? t("set.import.done.history", { n: pages.imported, known: pages.already_present })
        : t("set.import.done.history_none")
    );
    if (pages.skipped > 0) lines.push(t("set.import.done.history_skipped", { n: pages.skipped }));
    if (pages.truncated) lines.push(t("set.import.done.history_truncated", { limit: pages.limit }));
  }
  const cookies = report ? report.cookies : null;
  if (cookies) {
    if (cookies.unsupported) {
      lines.push(t("set.import.done.cookies_unsupported"));
    } else if (cookies.error) {
      const key = `set.import.done.${cookies.error}`;
      failed.push("cookies");
      lines.push(has(key) ? t(key, { browser }) : t("set.import.done.cookies_failed"));
    } else {
      const nonDup = cookies.imported + cookies.app_bound + cookies.unreadable + cookies.skipped;
      if (cookies.imported === 0 && nonDup > 0) failed.push("cookies");
      appendCookieReportLines(lines, cookies, browser);
    }
  }
  const tabs = report ? report.tabs : null;
  if (tabs && tabs.error) partFailure("tabs", tabs.error);
  else if (tabs) {
    if (tabs.imported > 0) lines.push(t("set.import.done.tabs", { n: tabs.imported }));
    else lines.push(t(tabs.already_present > 0 ? "set.import.done.tabs_known" : "set.import.done.tabs_none", { n: tabs.already_present }));
    if (tabs.imported > 0 && tabs.already_present > 0) lines.push(t("set.import.done.tabs_known", { n: tabs.already_present }));
    if (tabs.folder) lines.push(t("set.import.done.tabs_folder", { folder: tabs.folder }));
    if (tabs.skipped > 0) lines.push(t("set.import.done.tabs_skipped", { n: tabs.skipped }));
    if (tabs.truncated) lines.push(t("set.import.done.tabs_truncated"));
  }
  if (migration.handed !== null) {
    lines.push(t("set.import.done.extensions", { n: migration.handed }));
  } else if (migration.handFailure) {
    failed.push("extensions");
    lines.push(t("set.import.part_failed.extensions", { reason: failureText(migration.handFailure, browser) }));
  }
  const needFileCookieHint =
    !!migration.outcomeAppBound &&
    cookies &&
    !cookies.unsupported &&
    (cookies.error === "migration_cookies_locked" || cookies.app_bound > 0 || cookies.imported === 0);
  if (needFileCookieHint) {
    lines.push(t("set.import.done.cookies_app_bound_hint"));
  }
  return notice(
    failed.length ? "warn" : "ok",
    h(
      "div.import-report",
      h("b", { text: t(failed.length ? "set.import.done_partly" : "set.import.done", { browser }) }),
      lines.map((line) => h("div", { text: line })),
      h(
        "div.import-links",
        (marks && !marks.error) || (tabs && !tabs.error && tabs.imported > 0)
          ? h("button.linkish", { text: t("set.import.open_bookmarks"), onclick: (event) => openUrl("velocity://bookmarks", event) })
          : null,
        pages && !pages.error ? h("button.linkish", { text: t("set.import.open_history"), onclick: (event) => openUrl("velocity://history", event) }) : null,
        migration.handed ? h("button.linkish", { text: t("set.import.ext.open"), onclick: (event) => openUrl("velocity://extensions", event) }) : null,
        needFileCookieHint
          ? h("button.btn.ghost.small", {
              attrs: { "data-action": "goto-cookies-file" },
              text: t("set.import.goto_cookies_file"),
              onclick: () => {
                cookieFileInput.scrollIntoView({ behavior: "smooth", block: "center" });
                cookieFileInput.focus({ preventScroll: true });
              },
            })
          : null
      )
    )
  );
}

/** The nodes of the list of extensions that change without the page being drawn anew. */
const importNodes = { run: null, count: null, limit: null, boxes: [] };

/** Why `item` cannot be taken over, or what to know about it, in words. */
function extensionNote(item) {
  if (item.blocked) {
    const key = `set.import.ext.${item.blocked}`;
    return has(key) ? t(key) : "";
  }
  const store = item.store === "unpacked" ? t("set.import.ext.unpacked") : has(`ext.source.${item.store}`) ? t(`ext.source.${item.store}`) : "";
  const notes = [store];
  if (item.installed) notes.push(t("set.import.ext.installed"));
  if (item.by_program) notes.push(t("set.import.ext.by_program"));
  if (!item.enabled) notes.push(t("set.import.ext.off"));
  return notes.filter(Boolean).join(" · ");
}

/** Brings the counter, the boxes and the button in line with what is chosen. */
function syncExtensionChoice(source, syncBoxes = true) {
  const list = migration.extensionList;
  const offered = list?.offered ?? 0;
  const full = migration.chosen.size >= MAX_EXTENSIONS_AT_ONCE;
  if (importNodes.count) importNodes.count.textContent = t("set.import.ext.chosen", { n: migration.chosen.size, total: offered });
  if (importNodes.limit) importNodes.limit.classList.toggle("hidden", !full);
  if (syncBoxes) for (const { item, input } of importNodes.boxes) {
    input.checked = migration.chosen.has(item.id);
    // At most so many at once: the rest wait for the next import.
    input.disabled = !!item.blocked || migration.running || (full && !input.checked);
  }
  if (importNodes.run) importNodes.run.disabled = !importWanted(source) || migration.running || migration.searching;
}

/** The extensions of `source`, each with a box, under the box of the kind. */
function extensionChoice(source) {
  importNodes.count = null;
  importNodes.limit = null;
  importNodes.boxes = [];
  const list = migration.extensionList;
  const state = (content) => h("div.group.import-extensions", h("div.import-extensions-state", content));
  if (migration.extensionsFailure) return state(notice("danger", failureText(migration.extensionsFailure, source.browser)));
  if (!list || list.id !== source.id) {
    return state(h("div.probe.pending", h("span.spinner"), h("span", { text: t("set.import.ext.loading") })));
  }
  if (!list.items.length) return state(h("span.muted", { text: t("set.import.ext.empty") }));
  const rows = list.items.map((item) => {
    const input = h("input.check", { type: "checkbox", attrs: { "data-extension": item.id } });
    input.addEventListener("change", () => {
      const wasFull = migration.chosen.size >= MAX_EXTENSIONS_AT_ONCE;
      if (input.checked) migration.chosen.add(item.id);
      else migration.chosen.delete(item.id);
      syncExtensionChoice(source, wasFull !== (migration.chosen.size >= MAX_EXTENSIONS_AT_ONCE));
    });
    importNodes.boxes.push({ item, input });
    return h(
      "label.check-row.import-extension",
      { class: item.blocked ? "unavailable" : "" },
      input,
      h("span.import-extension-name", { text: item.name }),
      item.version ? h("span.import-extension-version", { text: item.version }) : null,
      h("span.muted.import-extension-note", { text: extensionNote(item) })
    );
  });
  const pick = (ids) => {
    migration.chosen = new Set(ids.slice(0, MAX_EXTENSIONS_AT_ONCE));
    syncExtensionChoice(source);
  };
  importNodes.count = h("span.import-extensions-count");
  importNodes.limit = h("div.import-extensions-limit.muted.hidden", { text: t("set.import.ext.limit", { max: MAX_EXTENSIONS_AT_ONCE }) });
  const node = h(
    "div.group.import-extensions",
    h(
      "div.import-extensions-head",
      importNodes.count,
      h("button.linkish", {
        attrs: { "data-action": "extensions-all" },
        disabled: !list.offered || migration.running,
        text: t("set.import.ext.select_all"),
        onclick: () => pick(list.first),
      }),
      h("button.linkish", {
        attrs: { "data-action": "extensions-none" },
        disabled: migration.running,
        text: t("set.import.ext.select_none"),
        onclick: () => pick([]),
      })
    ),
    h("div.import-extensions-list", rows),
    importNodes.limit,
    list.truncated ? h("div.import-extensions-limit.muted", { text: t("set.import.ext.truncated") }) : null
  );
  syncExtensionChoice(source);
  return node;
}

function importView() {
  if (migration.sources === null && !migration.searching && !migration.searchFailure) {
    // The first look at this section: see what is there.
    setTimeout(findBrowsers, 0);
  }
  const sources = migration.sources || [];
  const chosen = sources.find((source) => source.id === migration.selected) || null;
  const available = (kind) =>
    !!chosen && (kind === "extensions" ? extensionsAvailable(chosen) : !!chosen[kind] && !(kind === "cookies" && info.private));
  /** Why a kind is not offered, or what to know before taking it. */
  const kindNote = (kind) => {
    if (!chosen) return null;
    if (!available(kind)) {
      if (kind === "bookmarks" && chosen.bookmarks_encrypted) return "set.import.kind.bookmarks.encrypted";
      if (kind === "cookies" && info.private) return "set.import.kind.cookies.private";
      if (kind === "extensions" && isFirefox(chosen)) return "set.import.kind.extensions.firefox";
      if (kind === "tabs") return "set.import.kind.tabs.none";
      if (kind === "extensions" && chosen.extensions && info.platform !== "windows") return "set.import.kind.extensions.unsupported";
      return `set.import.kind.${kind}.none`;
    }
    return kind === "cookies" && chosen.cookies_app_bound ? "set.import.kind.cookies.app_bound" : null;
  };
  const kindBox = (kind) => {
    const note = kindNote(kind);
    return h(
      "label.check-row",
      { class: available(kind) ? "" : "unavailable" },
      h("input.check", {
        type: "checkbox",
        checked: available(kind) && migration[kind],
        disabled: !available(kind) || migration.running,
        attrs: { "data-kind": kind },
        onchange: (event) => {
          migration[kind] = event.target.checked;
          render();
        },
      }),
      h("span", { text: t(`set.import.kind.${kind}`) }),
      note
        ? h("span.muted", {
            attrs: note === "set.import.kind.cookies.app_bound" ? { "data-note": "app-bound" } : {},
            text: t(note, { browser: chosen.browser }),
          })
        : null
    );
  };
  importNodes.run = null;
  let list;
  if (migration.searchFailure) {
    list = notice(
      "danger",
      t("set.import.search_failed"),
      h("button.btn", { attrs: { "data-action": "import-retry" }, text: t("set.import.retry"), onclick: findBrowsers })
    );
  } else if (migration.sources === null || migration.searching) {
    list = h("div.group", h("div.row", h("div.probe.pending", h("span.spinner"), h("span", { text: t("set.import.searching") }))));
  } else if (sources.length === 0) {
    list = h("div.group", emptyState("search", t("set.import.none"), t("set.import.none.hint")));
  } else {
    list = [
      h(
        "div.group.import-sources",
        sources.map((source) =>
          h(
            "label.check-row.import-source",
            { class: source.id === migration.selected ? "selected" : "" },
            h("input.radio", {
              type: "radio",
              name: "import-source",
              checked: source.id === migration.selected,
              disabled: migration.running,
              onchange: () => {
                choose(source);
                render();
              },
            }),
            h("span.grow", { text: sourceName(source) }),
            h("span.muted", {
              text: t(source.bookmarks && source.history ? "set.import.has.both" : source.bookmarks ? "set.import.has.bookmarks" : "set.import.has.history"),
            })
          )
        )
      ),
      h("div.group.import-kinds", kindBox("bookmarks"), kindBox("history"), kindBox("tabs"), kindBox("cookies"), kindBox("extensions")),
      chosen && available("extensions") && migration.extensions
        ? [
            extensionChoice(chosen),
            h(
              "p.section-note.import-extensions-note",
              h("span", { text: `${t("set.import.ext.note")} ` }),
              h("button.linkish", { text: t("set.import.ext.open"), onclick: (event) => openUrl("velocity://extensions", event) })
            ),
          ]
        : null,
    ];
  }
  const run = h("button.btn.primary", {
    attrs: { "data-action": "import-run" },
    disabled: !importWanted(chosen) || migration.running || migration.searching,
    text: runLabel(),
    onclick: runImport,
  });
  importNodes.run = run;
  const outcome = migration.report || migration.handed !== null || migration.handFailure;
  return [
    section(
      t("set.import"),
      h("p.section-note", { text: t("set.import.note") }),
      list,
      h(
        "div.import-actions",
        run,
        h("button.btn.ghost", {
          attrs: { "data-action": "import-refresh" },
          disabled: migration.searching || migration.running,
          text: t("set.import.refresh"),
          onclick: findBrowsers,
        }),
        migration.running ? h("span.spinner") : null
      ),
      migration.failure ? notice("danger", failureText(migration.failure, migration.outcomeBrowser)) : null,
      outcome ? importReport(migration.report) : null,
      !migration.running && (migration.closing || lockedByBrowser())
        ? h(
            "div.import-actions.import-close",
            h("button.btn.primary", {
              attrs: { "data-action": "import-close-browser" },
              disabled: migration.closing,
              text: t(migration.closing ? "set.import.closing" : "set.import.close_and_retry", { browser: migration.outcomeBrowser || "" }),
              onclick: closeBrowserAndRetry,
            }),
            migration.closing ? h("span.spinner") : h("span.muted", { text: t("set.import.close_note") })
          )
        : null,
      migration.closeFailure ? notice("danger", t("set.import.close_failed", { browser: migration.outcomeBrowser || "" })) : null,
      h("p.section-note", { text: t("set.import.where") }),
      h("p.section-note", { text: t("set.import.file_hint") })
    ),
    cookieImportSection(),
    passwordImportSection(),
  ];
}

function cookieSkipReasonLines(cookies) {
  const expired = cookies.expired || 0;
  const partitioned = cookies.partitioned || 0;
  const malformed = cookies.malformed || 0;
  const accounted = expired + partitioned + malformed;
  const other = Math.max(0, (cookies.skipped || 0) - accounted);
  if (accounted === 0) return null;
  const parts = [];
  if (expired > 0) parts.push(t("set.import.done.cookies_reason_expired", { n: expired }));
  if (partitioned > 0) parts.push(t("set.import.done.cookies_reason_partitioned", { n: partitioned }));
  if (malformed > 0) parts.push(t("set.import.done.cookies_reason_malformed", { n: malformed }));
  if (other > 0) parts.push(t("set.import.done.cookies_reason_other", { n: other }));
  return parts.length ? t("set.import.done.cookies_reasons", { list: parts.join(", ") }) : null;
}

function appendCookieReportLines(lines, cookies, browser) {
  const duplicates = cookies.duplicates || 0;
  const nonDup = cookies.imported + cookies.app_bound + cookies.unreadable + cookies.skipped;
  const total = typeof cookies.total === "number" && cookies.total > 0 ? cookies.total : nonDup + duplicates;
  if (total > 0) lines.push(t("set.import.done.cookies_total", { n: total }));
  if (cookies.imported > 0) lines.push(t("set.import.done.cookies", { n: cookies.imported }));
  else if (duplicates > 0 && nonDup === 0) lines.push(t("set.import.done.cookies_duplicates", { n: duplicates }));
  else lines.push(t(nonDup > 0 ? "set.import.done.cookies_not_moved" : "set.import.done.cookies_none"));
  if (duplicates > 0 && !(cookies.imported === 0 && nonDup === 0)) {
    lines.push(t("set.import.done.cookies_duplicates", { n: duplicates }));
  }
  if (cookies.app_bound > 0) lines.push(t("set.import.done.cookies_app_bound", { n: cookies.app_bound, browser: browser || "" }));
  if (cookies.unreadable > 0) lines.push(t("set.import.done.cookies_unreadable", { n: cookies.unreadable }));
  if (cookies.skipped > 0) {
    lines.push(t("set.import.done.cookies_skipped", { n: cookies.skipped }));
    const detail = cookieSkipReasonLines(cookies);
    if (detail) lines.push(detail);
  }
  if (cookies.truncated) lines.push(t("set.import.done.cookies_truncated"));
}

const cookieFile = {
  file: null,
  text: "",
  running: false,
  report: null,
  failure: null,
};

const cookieFileInput = h("input", {
  type: "file",
  accept: ".json,.txt,application/json,text/plain",
  attrs: { "aria-label": t("set.cookies.import.file"), "data-action": "cookies-file" },
  onchange: () => {
    cookieFile.file = cookieFileInput.files && cookieFileInput.files[0] ? cookieFileInput.files[0] : null;
    cookieFile.report = null;
    cookieFile.failure = null;
    render();
  },
});

let cookieRunTextBtn = null;
let cookieTooLargeNotice = null;
let cookieFeedbackBox = null;

function syncCookieTextControls() {
  const tooLargeFile = !!cookieFile.file && cookieFile.file.size > MAX_COOKIE_FILE_BYTES;
  const tooLargeText = !!cookieFile.text && utf8Bytes(cookieFile.text) > MAX_COOKIE_FILE_BYTES;
  if (cookieTooLargeNotice) {
    const show = tooLargeFile || tooLargeText;
    if (show && !cookieTooLargeNotice.firstChild) {
      cookieTooLargeNotice.appendChild(notice("warn", t("set.cookies.import.too_large")));
    } else if (!show && cookieTooLargeNotice.firstChild) {
      cookieTooLargeNotice.replaceChildren();
    }
  }
  if (cookieRunTextBtn) {
    cookieRunTextBtn.disabled = info.private || !cookieFile.text.trim() || tooLargeText || cookieFile.running;
  }
}

const cookieTextInput = h("textarea.input.cookie-paste-box", {
  attrs: {
    "aria-label": t("set.cookies.import.paste_label"),
    "data-action": "cookies-text",
    placeholder: t("set.cookies.import.paste_placeholder"),
    spellcheck: "false",
  },
  oninput: () => {
    cookieFile.text = cookieTextInput.value;
    if (cookieFile.report || cookieFile.failure) {
      cookieFile.report = null;
      cookieFile.failure = null;
      if (cookieFeedbackBox) {
        mount(cookieFeedbackBox, null);
        cookieFeedbackBox.hidden = true;
      }
    }
    syncCookieTextControls();
  },
});

function cookieImportFailureText(error) {
  if (error && error.code === "too_large") return t("set.cookies.import.too_large");
  if (error && error.code === "migration_cookies_file_malformed") return t("set.cookies.import.malformed");
  if (error && error.code === "migration_cookies_private") return t("error.migration_cookies_private");
  if (error && error.code === "clipboard_failed") return t("set.cookies.import.clipboard_failed");
  if (error && error.code === "read_failed") return t("error.read_failed");
  return errorText(error);
}

let shownCookieReport = null;

function cookieFileReport(report) {
  if (report.unsupported) return notice("warn", t("set.import.done.cookies_unsupported"));
  if (report.error) {
    const key = `set.import.done.${report.error}`;
    return notice("danger", has(key) ? t(key, { browser: "" }) : t("set.import.done.cookies_failed"));
  }
  const appeared = report !== shownCookieReport;
  shownCookieReport = report;
  const textLines = [];
  appendCookieReportLines(textLines, report, "");
  const nodes = textLines.map((line, index) => (index === 0 ? h("b", { text: line }) : h("div", { text: line })));
  return h(appeared ? "div.import-report.report-enter" : "div.import-report", nodes);
}

const MAX_COOKIE_FILE_BYTES = 16 * 1024 * 1024;
// Keep each JSON IPC payload comfortably below the 2 MiB message envelope.
const COOKIE_CHUNK_BYTES = Math.floor(MAX_MESSAGE_BYTES * 0.7);
const utf8Encoder = new TextEncoder();
const utf8Bytes = (text) => utf8Encoder.encode(text).byteLength;

function splitCookieChunks(text) {
  const clean = text.replace(/^\uFEFF/, "");
  if (utf8Bytes(clean) <= COOKIE_CHUNK_BYTES) return [text];
  const trimmed = clean.trim();
  if (trimmed.startsWith("[") || trimmed.startsWith("{")) {
    let parsed;
    try {
      parsed = JSON.parse(trimmed);
    } catch {
      throw { code: "migration_cookies_file_malformed" };
    }
    const items = Array.isArray(parsed) ? parsed : parsed && Array.isArray(parsed.cookies) ? parsed.cookies : null;
    if (!items) throw { code: "migration_cookies_file_malformed" };
    if (items.length === 0) return ["[]"];
    const chunks = [];
    let batch = [];
    let batchBytes = 2;
    for (const item of items) {
      const encoded = JSON.stringify(item);
      const itemBytes = utf8Bytes(encoded);
      if (itemBytes + 2 > MAX_MESSAGE_BYTES - 1024) throw { code: "too_large" };
      if (batch.length > 0 && batchBytes + 1 + itemBytes > COOKIE_CHUNK_BYTES) {
        chunks.push(`[${batch.join(",")}]`);
        batch = [];
        batchBytes = 2;
      }
      batch.push(encoded);
      batchBytes += (batch.length > 1 ? 1 : 0) + itemBytes;
    }
    if (batch.length > 0) chunks.push(`[${batch.join(",")}]`);
    return chunks;
  }
  const chunks = [];
  let lines = [];
  let bytes = 0;
  for (const line of clean.split(/\r?\n/)) {
    const trimmedLine = line.trim();
    if (!trimmedLine || (trimmedLine.startsWith("#") && !trimmedLine.startsWith("#HttpOnly_"))) continue;
    const lineBytes = utf8Bytes(line) + 1;
    if (lineBytes > MAX_MESSAGE_BYTES - 1024) throw { code: "too_large" };
    if (lines.length > 0 && bytes + lineBytes > COOKIE_CHUNK_BYTES) {
      chunks.push(`# Netscape HTTP Cookie File\n${lines.join("\n")}\n`);
      lines = [];
      bytes = 0;
    }
    lines.push(line);
    bytes += lineBytes;
  }
  if (lines.length > 0) chunks.push(`# Netscape HTTP Cookie File\n${lines.join("\n")}\n`);
  if (!chunks.length) throw { code: "migration_cookies_file_malformed" };
  return chunks;
}

async function importCookiesPayload(rawText) {
  let text = rawText;
  let chunks = [];
  try {
    if (utf8Bytes(text) > MAX_COOKIE_FILE_BYTES) throw { code: "too_large" };
    chunks = splitCookieChunks(text);
    text = null;
    const total = {
      total: 0,
      imported: 0,
      duplicates: 0,
      app_bound: 0,
      unreadable: 0,
      skipped: 0,
      expired: 0,
      partitioned: 0,
      malformed: 0,
      truncated: false,
      error: null,
      unsupported: false,
    };
    for (let i = 0; i < chunks.length; i += 1) {
      const part = await call("migration.import_cookies_file", { text: chunks[i] });
      chunks[i] = "";
      total.total += part.total || 0;
      total.imported += part.imported || 0;
      total.duplicates += part.duplicates || 0;
      total.app_bound += part.app_bound || 0;
      total.unreadable += part.unreadable || 0;
      total.skipped += part.skipped || 0;
      total.expired += part.expired || 0;
      total.partitioned += part.partitioned || 0;
      total.malformed += part.malformed || 0;
      total.truncated = total.truncated || !!part.truncated;
      if (part.unsupported) {
        total.unsupported = true;
        break;
      }
      if (part.error) {
        total.error = part.error;
        break;
      }
    }
    cookieFile.report = total;
  } catch (error) {
    cookieFile.failure = error;
  } finally {
    chunks.length = 0;
  }
}

async function importCookiesFromFile() {
  const file = cookieFile.file;
  if (!file || cookieFile.running || info.private) return;
  cookieFile.running = true;
  cookieFile.report = null;
  cookieFile.failure = null;
  render();
  let text = null;
  try {
    text = await file.text();
  } catch {
    cookieFile.failure = { code: "read_failed" };
  }
  if (text !== null) {
    await importCookiesPayload(text);
    text = null;
  }
  cookieFile.running = false;
  render();
}

async function importCookiesFromText() {
  const raw = cookieFile.text;
  if (!raw.trim() || cookieFile.running || info.private) return;
  cookieFile.running = true;
  cookieFile.report = null;
  cookieFile.failure = null;
  render();
  await importCookiesPayload(raw);
  cookieFile.text = "";
  cookieTextInput.value = "";
  cookieFile.running = false;
  render();
}

async function pasteAndImportCookies() {
  if (cookieFile.running || info.private) return;
  cookieFile.running = true;
  cookieFile.report = null;
  cookieFile.failure = null;
  render();
  let text = "";
  try {
    if (!navigator.clipboard || typeof navigator.clipboard.readText !== "function") {
      throw new Error("clipboard unavailable");
    }
    text = await navigator.clipboard.readText();
  } catch {
    text = "";
  }
  if (!text || !text.trim()) {
    cookieFile.failure = { code: "clipboard_failed" };
  } else {
    await importCookiesPayload(text);
    text = "";
  }
  cookieFile.running = false;
  render();
}

function cookieImportSection() {
  const file = cookieFile.file;
  const tooLargeFile = !!file && file.size > MAX_COOKIE_FILE_BYTES;
  const tooLargeText = !!cookieFile.text && utf8Bytes(cookieFile.text) > MAX_COOKIE_FILE_BYTES;
  const tooLarge = tooLargeFile || tooLargeText;
  cookieFileInput.disabled = info.private || cookieFile.running;
  cookieTextInput.disabled = info.private || cookieFile.running;
  if (cookieTextInput.value !== cookieFile.text) cookieTextInput.value = cookieFile.text;
  const runFile = h("button.btn.primary", {
    attrs: { "data-action": "cookies-import" },
    disabled: info.private || !file || tooLargeFile || cookieFile.running,
    text: cookieFile.running ? t("set.cookies.import.running") : t("set.cookies.import.run"),
    onclick: importCookiesFromFile,
  });
  const pasteBtn = h("button.btn.ghost", {
    attrs: { "data-action": "cookies-paste" },
    disabled: info.private || cookieFile.running,
    text: t("set.cookies.import.paste_clipboard"),
    onclick: pasteAndImportCookies,
  });
  const runText = h("button.btn.primary", {
    attrs: { "data-action": "cookies-import-text" },
    disabled: info.private || !cookieFile.text.trim() || tooLargeText || cookieFile.running,
    text: cookieFile.running ? t("set.cookies.import.running") : t("set.cookies.import.run_text"),
    onclick: importCookiesFromText,
  });
  cookieTooLargeNotice = h("div.cookie-too-large", tooLarge ? notice("warn", t("set.cookies.import.too_large")) : null);
  cookieRunTextBtn = runText;
  const hasFeedback = !!(cookieFile.failure || cookieFile.report);
  cookieFeedbackBox = h(
    "div.cookie-feedback",
    { hidden: !hasFeedback },
    cookieFile.failure ? notice("danger", cookieImportFailureText(cookieFile.failure)) : null,
    cookieFile.report ? cookieFileReport(cookieFile.report) : null
  );
  return section(
    t("set.cookies.import.title"),
    h("p.section-note", { text: t("set.cookies.import.note") }),
    info.private ? notice("warn", t("error.migration_cookies_private")) : null,
    cookieTooLargeNotice,
    h("div.import-actions", cookieFileInput, runFile, cookieFile.running ? h("span.spinner") : null),
    h("div.cookie-paste-wrap", cookieTextInput, h("div.import-actions", pasteBtn, runText)),
    cookieFeedbackBox
  );
}

// ---- Saved passwords -----------------------------------------------------------
//
// The passwords the browser keeps, from an export of another browser: a card
// on the import page takes a CSV file, and the privacy page lists what is kept
// - searched, revealed one at a time (hidden again after a while), copied,
// deleted. A password is shown or copied here and nowhere else: it is never
// sent to a site or filled into a form.

/** Entries drawn at most; a longer list is narrowed by the search. */
const PASSWORD_LIST_LIMIT = 200;
/** How long a revealed password stays on the screen. */
const PASSWORD_SHOWN_MS = 10_000;
/** Data rows the host reads from one export; the rest are counted, not read. */
const PASSWORD_ROWS_LIMIT = 20_000;
/** Skipped rows listed in the report of an import; the rest are counted. */
const PASSWORD_SKIPS_LISTED = 5;

/** What the privacy page knows of the saved passwords. */
const savedPasswords = {
  /** `{id, site, username, created_ms}` for each, never the password; null until read. */
  list: null,
  /** Whether they survive a restart, as the host's vault says: true, false, or null until it has said. */
  persistent: null,
  /** The first read has been asked for (it is not asked again by itself). */
  requested: false,
  failure: null,
  query: "",
  /** The passwords on the screen now: id -> { password, timer }. */
  revealed: new Map(),
};

const passwordFile = {
  /** The export chosen on the import page, or null. */
  file: null,
  running: false,
  /** What the host answered to the last import, or why it failed. */
  report: null,
  failure: null,
};

// The file input and the search box are made once and kept: a redraw moves
// them rather than making new ones, so what was chosen or typed stays (a file
// input cannot be given its file back).
const passwordFileInput = h("input", {
  type: "file",
  accept: ".csv,text/csv",
  attrs: { "aria-label": t("set.passwords.import.file"), "data-action": "passwords-file" },
  onchange: () => {
    passwordFile.file = passwordFileInput.files && passwordFileInput.files[0] ? passwordFileInput.files[0] : null;
    passwordFile.report = null;
    passwordFile.failure = null;
    render();
  },
});

let passwordRequest = 0;
const searchPasswords = debounce(() => loadSavedPasswords(true), 120);
function changePasswordQuery(value) {
  savedPasswords.query = value;
  if (savedPasswords.matched == null) return drawSavedPasswords(); // Legacy host.
  ++passwordRequest;
  searchPasswords();
}

const passwordSearch = h("input.input", {
  type: "search",
  spellcheck: false,
  placeholder: t("set.passwords.search"),
  attrs: { "aria-label": t("set.passwords.search"), "data-action": "passwords-search" },
  oninput: () => {
    changePasswordQuery(passwordSearch.value);
  },
  onkeydown: (event) => {
    if (event.key === "Escape" && passwordSearch.value) {
      event.preventDefault();
      event.stopPropagation();
      passwordSearch.value = "";
      changePasswordQuery("");
    }
  },
});

const savedPasswordList = h("ul.saved-password-list");
const savedPasswordNote = h("p.saved-password-note", { attrs: { "aria-live": "polite" } });

/** Forgets a revealed password: its timer stops and the text goes from the page. */
function forgetPassword(id) {
  const shown = savedPasswords.revealed.get(id);
  if (!shown) return;
  clearTimeout(shown.timer);
  savedPasswords.revealed.delete(id);
}

function forgetAllPasswords() {
  for (const id of [...savedPasswords.revealed.keys()]) forgetPassword(id);
}

/** Reads the list of saved passwords from the host. */
async function loadSavedPasswords(searchOnly = false) {
  const request = ++passwordRequest;
  try {
    const answer = await call("passwords.list", { query: savedPasswords.query });
    if (request !== passwordRequest) return;
    savedPasswords.total = answer?.total;
    savedPasswords.matched = answer?.matched;
    savedPasswords.list = (answer && answer.passwords) || [];
    const persistent = answer && answer.persistent;
    savedPasswords.persistent = typeof persistent === "boolean" ? persistent : null;
    if (searchOnly === true && !savedPasswords.failure) return drawSavedPasswords();
    savedPasswords.failure = null;
  } catch (error) {
    if (request !== passwordRequest) return;
    savedPasswords.failure = error;
  }
  render();
}

/** Draws the entries that match the search, the first few of them. */
const savedPasswordTextCache = new WeakMap();

function savedPasswordSearchText(entry) {
  const raw = `${entry.site} ${entry.username}`;
  const cached = savedPasswordTextCache.get(entry);
  if (cached && cached.raw === raw) return cached.lower;
  const lower = raw.toLocaleLowerCase();
  savedPasswordTextCache.set(entry, { raw, lower });
  return lower;
}

function drawSavedPasswords() {
  const all = savedPasswords.list || [];
  const words = savedPasswords.matched != null ? [] : savedPasswords.query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
  const matches = words.length
    ? all.filter((entry) => {
        const text = savedPasswordSearchText(entry);
        return words.every((word) => text.includes(word));
      })
    : all;
  // Keep the keyboard focus on the same button of the same entry.
  const focused = document.activeElement;
  const spot = focused && savedPasswordList.contains(focused) ? { id: focused.dataset.id, action: focused.dataset.action } : null;
  mount(savedPasswordList, matches.slice(0, PASSWORD_LIST_LIMIT).map(passwordItem));
  if (spot && spot.id && spot.action) {
    const again = savedPasswordList.querySelector(
      `button[data-id="${CSS.escape(spot.id)}"][data-action="${CSS.escape(spot.action)}"]`
    );
    if (again) again.focus({ preventScroll: true });
  }
  let note = "";
  const matched = savedPasswords.matched ?? matches.length;
  if (!(savedPasswords.total ?? all.length)) note = t("set.passwords.empty");
  else if (!matches.length) note = t("set.passwords.not_found");
  else if (matched > PASSWORD_LIST_LIMIT) note = t("set.passwords.shown", { n: PASSWORD_LIST_LIMIT, total: matched });
  savedPasswordNote.textContent = note;
  savedPasswordNote.classList.toggle("hidden", !note);
}

/** One saved password: its site and user name, what is shown, and the actions. */
function passwordItem(entry) {
  const shown = savedPasswords.revealed.get(entry.id);
  const entryLabel = entry.username ? `${entry.site} (${entry.username})` : entry.site;
  const showLabel = shown ? t("set.passwords.hide") : t("set.passwords.show");
  return h(
    "li.saved-password",
    h("div.saved-password-text", h("div.saved-password-site", { text: entry.site }), h("div.saved-password-user", { text: entry.username || "—" })),
    h(
      "div.saved-password-value",
      shown ? h("code.mono", { text: shown.password }) : h("span.muted", { text: "••••••••" })
    ),
    h(
      "div.saved-password-actions",
      h("button.btn.small", {
        text: showLabel,
        dataset: { id: entry.id, action: "show" },
        attrs: { "aria-label": `${showLabel}: ${entryLabel}`, "aria-pressed": String(!!shown) },
        onclick: () => togglePassword(entry),
      }),
      h("button.btn.small", {
        text: t("common.copy"),
        dataset: { id: entry.id, action: "copy" },
        attrs: { "aria-label": `${t("common.copy")}: ${entryLabel}` },
        onclick: () => copyPassword(entry),
      }),
      h("button.btn.small", {
        text: t("common.edit"),
        dataset: { id: entry.id, action: "edit" },
        attrs: { "aria-label": `${t("common.edit")}: ${entryLabel}` },
        onclick: () => editPassword(entry),
      }),
      h("button.btn.small", {
        text: t("common.delete"),
        dataset: { id: entry.id, action: "delete" },
        attrs: { "aria-label": `${t("common.delete")}: ${entryLabel}` },
        onclick: () => deletePassword(entry),
      })
    )
  );
}

async function togglePassword(entry) {
  if (savedPasswords.revealed.has(entry.id)) {
    forgetPassword(entry.id);
    drawSavedPasswords();
    return;
  }
  try {
    const answer = await call("passwords.reveal", { id: entry.id });
    forgetPassword(entry.id);
    const timer = setTimeout(() => {
      forgetPassword(entry.id);
      drawSavedPasswords();
    }, PASSWORD_SHOWN_MS);
    savedPasswords.revealed.set(entry.id, { password: answer.password, timer });
    drawSavedPasswords();
  } catch (error) {
    showError(error);
  }
}

/** Copies the password to the clipboard; it does not appear on the page. */
async function copyPassword(entry) {
  let answer;
  try {
    answer = await call("passwords.reveal", { id: entry.id });
  } catch (error) {
    showError(error);
    return;
  }
  try {
    await navigator.clipboard.writeText(answer.password);
  } catch {
    showError({ code: "clipboard_failed" });
    return;
  }
  toast(t("common.copied"), "ok");
}

async function deletePassword(entry) {
  try {
    const answer = await call("passwords.delete", { id: entry.id });
    forgetPassword(entry.id);
    // Nothing was removed: the entry was gone already, so say so and read the list again.
    if (!answer || !answer.deleted) {
      showError({ code: "not_found" });
    } else {
      toast(t("set.passwords.deleted"), "ok");
    }
    await loadSavedPasswords();
  } catch (error) {
    showError(error);
  }
}

/**
 * Adds a password by hand, or changes a saved one (`entry`). For a change,
 * an empty password field keeps the saved password.
 */
async function editPassword(entry) {
  const site = h("input.input", {
    type: "text",
    value: entry ? entry.site : "",
    placeholder: "https://example.com",
    spellcheck: false,
    attrs: { "data-field": "password-site", autocomplete: "off" },
  });
  const username = h("input.input", {
    type: "text",
    value: entry ? entry.username : "",
    spellcheck: false,
    attrs: { "data-field": "password-user", autocomplete: "off" },
  });
  const password = h("input.input.wide", {
    type: "password",
    spellcheck: false,
    placeholder: entry ? t("set.passwords.edit.keep") : "",
    attrs: { "data-field": "password-value", autocomplete: "new-password" },
  });
  const toggleVisibility = h(
    "button.icon-btn",
    {
      type: "button",
      title: t("set.passwords.show"),
      attrs: { "aria-label": t("set.passwords.show"), "aria-pressed": "false", "data-action": "password-toggle" },
      onclick: () => {
        const reveal = password.type === "password";
        password.type = reveal ? "text" : "password";
        const label = t(reveal ? "set.passwords.hide" : "set.passwords.show");
        toggleVisibility.title = label;
        toggleVisibility.setAttribute("aria-label", label);
        toggleVisibility.setAttribute("aria-pressed", String(reveal));
      },
    },
    icon("eye")
  );
  const generateBtn = h(
    "button.btn.small",
    {
      type: "button",
      attrs: { "data-action": "password-generate" },
      onclick: async () => {
        try {
          const res = await call("passwords.generate");
          if (res?.password) {
            password.value = res.password;
            password.type = "text";
            const label = t("set.passwords.hide");
            toggleVisibility.title = label;
            toggleVisibility.setAttribute("aria-label", label);
            toggleVisibility.setAttribute("aria-pressed", "true");
          }
        } catch (error) {
          showError(error);
        }
      },
    },
    t("set.passwords.generate")
  );
  const saved = await dialog({
    title: t(entry ? "set.passwords.edit.title" : "set.passwords.add.title"),
    iconName: "key",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("set.passwords.edit.site") }), site),
        h("label.field", h("span.field-label", { text: t("set.passwords.edit.user") }), username),
        h("label.field", h("span.field-label", { text: t("set.passwords.edit.password") }), h("div.inline-form", password, toggleVisibility, generateBtn))
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          const args = { site: site.value, username: username.value, password: password.value };
          if (entry) await call("passwords.update", { id: entry.id, ...args });
          else await call("passwords.add", args);
          password.value = "";
          return true;
        },
      },
    ],
  });
  password.value = "";
  if (saved === true) {
    if (entry) forgetPassword(entry.id);
    toast(t("set.passwords.edit.saved"), "ok");
    await loadSavedPasswords();
  }
}

/** Writes every saved password to a CSV file in the downloads folder, after a warning. */
async function exportSavedPasswords() {
  const ok = await confirmDialog({
    title: t("set.passwords.export.title"),
    text: t("set.passwords.export.confirm"),
    confirmLabel: t("set.passwords.export.do"),
    danger: true,
  });
  if (!ok) return;
  try {
    const answer = await call("passwords.export");
    toast(t("set.passwords.export.done", { n: answer.count, file: answer.file || "" }), "ok");
    if (answer.unreadable) toast(t("set.passwords.export.unreadable", { n: answer.unreadable }), "warn");
  } catch (error) {
    showError(error);
  }
}

async function auditSavedPasswords() {
  try {
    const report = await call("passwords.audit");
    if (!report || !report.total) {
      toast(t("set.passwords.audit.empty"));
      return;
    }
    if (!report.weak && !report.reused_entries) {
      toast(t("set.passwords.audit.clean", { n: report.total }), "ok");
    } else {
      toast(
        t("set.passwords.audit.issues", {
          weak: report.weak,
          reused: report.reused_entries,
        }),
        "warn"
      );
    }
  } catch (error) {
    showError(error);
  }
}

async function clearSavedPasswords() {
  const ok = await confirmDialog({
    title: t("set.passwords.clear.title"),
    text: t("set.passwords.clear.confirm"),
    confirmLabel: t("common.delete"),
    danger: true,
  });
  if (!ok) return;
  try {
    const answer = await call("passwords.clear");
    forgetAllPasswords();
    toast(t("set.passwords.cleared", { n: answer.removed }), "ok");
  } catch (error) {
    showError(error);
  }
  await loadSavedPasswords();
}

/** The card of the privacy page: the count, the search, the list. */
function savedPasswordsSection() {
  if (!savedPasswords.requested && !indexingCatalog) {
    savedPasswords.requested = true;
    setTimeout(loadSavedPasswords, 0);
  }
  const count = savedPasswords.total ?? savedPasswords.list?.length ?? null;
  const loaded = count !== null;
  if (loaded) drawSavedPasswords();
  const failure = savedPasswords.failure;
  // The encryption is claimed only where the vault keeps the passwords across restarts.
  const persistent = savedPasswords.persistent;
  return section(
    t("set.passwords.title"),
    persistent === false ? notice("warn", t("set.passwords.session_only")) : null,
    failure ? notice("danger", errorText(failure), h("button.btn", { text: t("set.import.retry"), onclick: loadSavedPasswords })) : null,
    h(
      "div.group",
      row(
        loaded ? t("set.passwords.count", { n: count }) : failure ? "—" : t("common.loading"),
        persistent === true ? t("set.passwords.note") : "",
        h(
          "div.saved-passwords-buttons",
          h("button.btn", {
            text: t("set.passwords.add"),
            attrs: { "data-action": "passwords-add" },
            disabled: !loaded,
            onclick: () => editPassword(null),
          }),
          h("button.btn", {
            text: t("set.passwords.audit"),
            attrs: { "data-action": "passwords-audit" },
            disabled: !count,
            onclick: auditSavedPasswords,
          }),
          h("button.btn", {
            text: t("set.passwords.export"),
            attrs: { "data-action": "passwords-export" },
            disabled: !count,
            onclick: exportSavedPasswords,
          }),
          h("button.btn.danger", {
            text: t("set.passwords.clear"),
            attrs: { "data-action": "passwords-clear" },
            disabled: !count,
            onclick: clearSavedPasswords,
          })
        )
      ),
      loaded && count > 0 ? h("div.saved-passwords-tools", passwordSearch) : null,
      loaded && count > 0 ? savedPasswordList : null,
      loaded ? savedPasswordNote : null
    )
  );
}

/** Why an import failed, in words. */
function importFailureText(error) {
  if (error && error.code === "too_large") return t("set.passwords.import.too_large");
  if (error && error.code === "no_header") return t("set.passwords.import.no_header");
  if (error && error.code === "read_failed") return t("error.read_failed");
  return errorText(error);
}

/** The report drawn last: a report that is not this one has just appeared. */
let shownPasswordReport = null;

/** What an import did: the counts, the first skipped rows and why, what was not read. */
function passwordReport(report) {
  // It fades in when it first appears, not on the redraws after that (the
  // list being read again, a password shown on the privacy page).
  const appeared = report !== shownPasswordReport;
  shownPasswordReport = report;
  const skipped = report.skipped || [];
  const lines = [h("b", { text: t("set.passwords.import.done", { n: report.imported, known: report.duplicates, skipped: skipped.length }) })];
  for (const skip of skipped.slice(0, PASSWORD_SKIPS_LISTED)) {
    lines.push(h("div", { text: t(`set.passwords.import.skip.${skip.reason}`, { line: skip.line }) }));
  }
  if (skipped.length > PASSWORD_SKIPS_LISTED) {
    lines.push(h("div", { text: t("set.passwords.import.more", { n: skipped.length - PASSWORD_SKIPS_LISTED }) }));
  }
  if (report.not_read > 0) {
    lines.push(h("div", { text: t("set.passwords.import.not_read", { n: report.not_read, limit: PASSWORD_ROWS_LIMIT }) }));
  }
  return h(appeared ? "div.import-report.report-enter" : "div.import-report", lines);
}

/** Reads the chosen export and hands it to the host, which stores what it can. */
async function importPasswords() {
  const file = passwordFile.file;
  if (!file || passwordFile.running) return;
  passwordFile.running = true;
  passwordFile.report = null;
  passwordFile.failure = null;
  render();
  let text = null;
  try {
    text = await file.text();
  } catch {
    // The browser could not read the file: it was moved, or another program holds it.
    passwordFile.failure = { code: "read_failed" };
  }
  if (text !== null) {
    try {
      passwordFile.report = await call("passwords.import", { text });
    } catch (error) {
      passwordFile.failure = error;
    }
  }
  passwordFile.running = false;
  await loadSavedPasswords();
}

/** The card of the import page: a CSV file of passwords, and what came of it. */
function passwordImportSection() {
  const file = passwordFile.file;
  // A file over what one message can carry is not read at all.
  const tooLarge = !!file && file.size > MAX_MESSAGE_BYTES;
  const run = h("button.btn.primary", {
    attrs: { "data-action": "passwords-import" },
    disabled: !file || tooLarge || passwordFile.running,
    text: passwordFile.running ? t("set.passwords.import.running") : t("set.passwords.import.run"),
    onclick: importPasswords,
  });
  return section(
    t("set.passwords.import.title"),
    h("p.section-note", { text: t("set.passwords.import.note") }),
    tooLarge ? notice("warn", t("set.passwords.import.too_large")) : null,
    h("div.import-actions", passwordFileInput, run, passwordFile.running ? h("span.spinner") : null),
    passwordFile.failure ? notice("danger", importFailureText(passwordFile.failure)) : null,
    passwordFile.report ? passwordReport(passwordFile.report) : null
  );
}

// ---- Search engine -------------------------------------------------------------
//
// "Custom" needs an address before it can be chosen: picking it shows the
// field, and the choice is saved together with a valid address.

const customSearch = { draft: false };

function customUrlProblem(url) {
  if (!url) return "set.search.custom_url.empty";
  if (!/^https?:\/\//i.test(url)) return "set.search.custom_url.scheme";
  if (!url.includes("%s")) return "set.search.custom_url.no_query";
  try {
    new URL(url.replace(/%s/g, "q"));
  } catch {
    return "set.search.custom_url.bad";
  }
  return null;
}

/** An engine under the name the language of the page gives it (Яндекс). */
const engineName = (engine) => (has(`set.search.name.${engine.id}`) ? t(`set.search.name.${engine.id}`) : engine.name);

function searchEngineRows() {
  const custom = customSearch.draft || value("search_engine") === "custom";
  const engines = [...data.search_engines.map((engine) => [engine.id, engineName(engine)]), ["custom", t("set.search.custom")]];
  const rows = [
    row(
      t("set.search.engine"),
      t("set.search.engine.desc"),
      select(engines, custom ? "custom" : value("search_engine"), (chosen) => {
        drafts.delete("custom_search_url");
        if (chosen === "custom" && !value("custom_search_url")) {
          customSearch.draft = true;
          render();
          const field = main.querySelector('[data-field="custom-search"]');
          if (field) field.focus();
          return;
        }
        customSearch.draft = false;
        set("search_engine", chosen);
      })
    ),
  ];
  if (custom) {
    const draft = drafts.get("custom_search_url");
    const input = h("input.input.wide", {
      type: "url",
      value: draft ? draft.text : value("custom_search_url"),
      placeholder: "https://www.google.com/search?q=%s",
      spellcheck: false,
      attrs: { "data-field": "custom-search" },
    });
    const error = draft ? markInvalid(input, draft.problem) : null;
    const refuse = (problem) => {
      drafts.set("custom_search_url", { text: input.value, problem });
      render();
    };
    const apply = async () => {
      const url = withScheme(input.value.trim());
      const wrong = customUrlProblem(url);
      if (wrong) return refuse(t(wrong));
      let problem = url === value("custom_search_url") ? null : await save("custom_search_url", url, true);
      if (!problem && value("search_engine") !== "custom") problem = await save("search_engine", "custom", true);
      if (problem) return refuse(problem);
      drafts.delete("custom_search_url");
      customSearch.draft = false;
      input.value = url;
      await reload();
      toast(t("set.search.custom_saved"), "ok");
    };
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        apply();
      }
    });
    const node = row(
      t("set.search.custom_url"),
      t("set.search.custom_url.desc"),
      h("div.inline-form", input, h("button.btn.primary", { text: t("common.save"), attrs: { "data-action": "save-custom-search" }, onclick: apply })),
      "stack sub"
    );
    // A user who picked Custom in the results needs its editor there too.
    if (customSearch.draft) keywords(node, `${t("set.search.engine")} ${t("set.search.engine.desc")}`);
    if (error) node.append(error);
    rows.push(node);
  }
  return rows;
}

// ---- Translation of pages -------------------------------------------------------

const TRANSLATE_LANGUAGES = ["ru", "en", "uk", "be", "kk", "de", "fr", "es", "it", "pt", "pl", "tr", "zh", "ja", "ko", "ar"];

let languageNames = null;
let languageNamesLocale = "";

function languageName(code) {
  try {
    if (!languageNames || languageNamesLocale !== lang) {
      languageNames = new Intl.DisplayNames([lang], { type: "language" });
      languageNamesLocale = lang;
    }
    const name = languageNames.of(code) || code;
    return name.charAt(0).toLocaleUpperCase(lang) + name.slice(1);
  } catch {
    return code;
  }
}

function translationRows() {
  const target = value("translate_target");
  const languages = TRANSLATE_LANGUAGES.includes(target) || !target ? TRANSLATE_LANGUAGES : [target, ...TRANSLATE_LANGUAGES];
  const rows = [
    keywords(row(t("set.translate.offer"), t("set.translate.offer.desc"), bool("translate_offer")), t("set.translate.keywords")),
    keywords(
      row(
        t("set.translate.target"),
        "",
        choice("translate_target", [["", t("set.translate.target.auto", { name: languageName(data.translate_system) })], ...languages.map((code) => [code, languageName(code)])])
      ),
      t("set.translate.keywords")
    ),
  ];
  const never = value("translate_never") || [];
  if (never.length) {
    rows.push(
      keywords(
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("set.translate.never") })),
          h(
            "div.chips",
            never.map((code) =>
              h(
                "span.chip",
                h("span", { text: languageName(code) }),
                h(
                  "button.icon-btn",
                  {
                    title: t("set.translate.never.remove", { name: languageName(code) }),
                    attrs: { "data-lang": code, "aria-label": t("set.translate.never.remove", { name: languageName(code) }) },
                    onclick: () => set("translate_never", never.filter((other) => other !== code)),
                  },
                  icon("close")
                )
              )
            )
          )
        ),
        t("set.translate.keywords")
      )
    );
  }
  return rows;
}

/** The sites the user asked never to be offered to save a password for. */
function neverSaveRows() {
  const never = value("password_never_save") || [];
  if (!never.length) return [];
  const siteName = (site) => site.replace(/^https:\/\//, "");
  return [
    h(
      "div.row.stack",
      h("div.text", h("div.label", { text: t("set.passwords.never") })),
      h(
        "div.chips",
        never.map((site) =>
          h(
            "span.chip",
            h("span", { text: siteName(site) }),
            h(
              "button.icon-btn",
              {
                title: t("set.passwords.never.remove", { site: siteName(site) }),
                attrs: { "data-site": site, "aria-label": t("set.passwords.never.remove", { site: siteName(site) }) },
                onclick: () => set("password_never_save", never.filter((other) => other !== site)),
              },
              icon("close")
            )
          )
        )
      )
    ),
  ];
}

// ---- The default browser -------------------------------------------------------
//
// Windows lets no application make itself the default browser, and has no
// dialog for it an application could show: the host registers Velocity with
// Windows and opens Windows Settings at it, where the user makes the choice.
// The state is asked for again when the page comes back into view - most
// likely from those Settings.

const defaultBrowser = { state: null, opening: false };

async function loadDefaultBrowser() {
  try {
    defaultBrowser.state = await call("settings.default_browser");
  } catch {
    defaultBrowser.state = null;
  }
}

async function makeDefaultBrowser() {
  if (defaultBrowser.opening) return;
  defaultBrowser.opening = true;
  render();
  try {
    await call("settings.make_default_browser");
  } catch (error) {
    showError(error);
  }
  defaultBrowser.opening = false;
  render();
}

/** Shown only where the host can do it (Windows). */
function defaultBrowserSection() {
  const state = defaultBrowser.state;
  if (!state || !state.supported) return null;
  const status =
    state.is_default === true ? "set.default_browser.yes" : state.is_default === false ? "set.default_browser.no" : "set.default_browser.unknown";
  const control =
    state.is_default === true
      ? icon("check")
      : h("button.btn.primary", {
          // While Settings opens, the button keeps the focus and ignores
          // another press (disabled, it would lose the focus).
          attrs: { "data-action": "make-default-browser", "aria-disabled": defaultBrowser.opening ? "true" : null },
          text: t(defaultBrowser.opening ? "set.default_browser.opening" : "set.default_browser.make"),
          onclick: () => makeDefaultBrowser(),
        });
  return section(
    t("set.default_browser"),
    h(
      "div.group",
      keywords(row(t(status), t("set.default_browser.desc"), control), t("set.default_browser.keywords")),
      keywords(row(t("set.default_browser.prompt"), "", bool("default_browser_prompt")), t("set.default_browser.keywords"))
    )
  );
}

function defaultBrowserSignature(state) {
  return state ? `${state.supported ? 1 : 0}:${state.is_default}` : "";
}

async function refreshDefaultBrowser() {
  if (document.visibilityState !== "visible" || defaultBrowser.opening) return;
  const before = defaultBrowserSignature(defaultBrowser.state);
  await loadDefaultBrowser();
  if (defaultBrowserSignature(defaultBrowser.state) !== before) render();
}

// ---- Updates and the browser itself ------------------------------------------
//
// The host checks GitHub for a newer release. The result is shown in "About
// Velocity", as in other browsers: the user can check on demand, turn the
// notices off and (on Windows) install.

// `failure`: a check or installation the host could not start or finish;
// `failed` says which of the two.
const updater = { status: null, checking: false, installing: false, failure: null, failed: "" };
let appInfo = null;

let updateRead = 0;
async function loadUpdate() {
  const read = ++updateRead;
  try {
    const status = await call("update.state");
    if (read === updateRead) updater.status = status;
  } catch {
    // Keep the last known result when a refresh fails.
  }
}

async function checkUpdate() {
  if (updater.checking || updater.installing) return;
  ++updateRead; // Ignore an older snapshot still in transit.
  updater.checking = true;
  updater.failure = null;
  render();
  try {
    updater.status = await call("update.check");
  } catch (error) {
    updater.failure = error;
    updater.failed = "check";
  }
  updater.checking = false;
  render();
}

async function installUpdate() {
  if (updater.installing) return;
  updater.installing = true;
  updater.failure = null;
  render();
  try {
    // On success the browser quits - to let the installer run, or (only the
    // changed files fetched) to put them in place and start again.
    const answer = await call("update.install");
    if (answer && answer.delta) {
      updater.restarting = true;
      render();
    }
  } catch (error) {
    updater.failure = error;
    updater.failed = "install";
    updater.installing = false;
    render();
  }
}

const REPO = "https://github.com/Roskud/Browser-velocity";

function updateStatus() {
  const s = updater.status || {};
  if (updater.restarting) return ["busy", h("span.spinner"), t("about.update.restarting")];
  if (updater.installing) return ["busy", h("span.spinner"), t("about.update.installing")];
  if (updater.checking) return ["busy", h("span.spinner"), t("about.update.checking")];
  if (updater.failure && updater.failed === "install") return ["warn", icon("alert"), t("about.update.install_failed")];
  // A check the host could not make is still answered, with the reason in
  // `error` (no network, an odd answer from GitHub): it failed all the same.
  if (updater.failure || s.error) return ["warn", icon("alert"), t("about.update.failed")];
  if (s.newer) return ["new", icon("download"), t("about.update.available", { version: s.latest || "" })];
  if (s.latest) return ["ok", icon("check"), t("about.update.latest")];
  return ["", icon("info"), t("about.update.unknown")];
}

/** Why the last check or installation did not work, in words. */
function updateProblem() {
  if (updater.failure) return errorText(updater.failure);
  const code = updater.status && updater.status.error;
  if (!code) return "";
  return has(`error.${code}`) ? t(`error.${code}`) : t("error.generic");
}

/** The system and its build, as the language of the page writes them. */
function osLine() {
  return appInfo.os_build ? t("about.os_line", { name: appInfo.os, build: appInfo.os_build }) : appInfo.os;
}

function versionLine() {
  const build = appInfo ? appInfo.build : "release";
  const arch = appInfo ? appInfo.target : "";
  const bits = has(`about.arch.${arch}`) ? t(`about.arch.${arch}`) : arch;
  return t("about.version_line", {
    version: (appInfo && appInfo.version) || info.version,
    build: t(build === "debug" ? "about.build.debug" : "about.build.release"),
    bits,
  }).replace(/,\s*$/, "");
}

function aboutView() {
  const s = updater.status || {};
  const [kind, mark, words] = updateStatus();
  const problem = updateProblem();
  const actions = [];
  if (s.newer && s.installable && !updater.checking) {
    // While it installs, the button keeps the keyboard focus and ignores
    // another press: disabled, it would lose the focus to "What's new", and
    // the next Enter would take the tab away from the installation.
    actions.push(
      h("button.btn.primary", {
        attrs: { "data-action": "install-update", "aria-disabled": updater.installing ? "true" : null },
        text: t("about.update.install"),
        onclick: () => installUpdate(),
      })
    );
  }
  if (s.newer && s.url) {
    actions.push(h("button.btn", { text: t("about.update.notes"), onclick: (event) => openUrl(s.url, event) }));
  }
  if (!s.newer || updater.failure || s.error) {
    actions.push(
      h("button.btn", {
        disabled: updater.checking || updater.installing,
        attrs: { "data-action": "check-update" },
        text: t("about.update.check"),
        onclick: () => checkUpdate(),
      })
    );
  }
  const hero = keywords(
    h(
      "div.row.about-hero",
      h("div.about-logo", brandLogo()),
      h(
        "div.text",
        h("div.about-name", { text: (appInfo && appInfo.name) || "Velocity Browser" }),
        h("div.about-status", { class: kind }, mark, h("span", { text: words })),
        problem ? h("div.desc.about-problem", { text: problem }) : null,
        h("div.desc.about-version", { text: versionLine() }),
        appInfo && appInfo.engine ? h("div.desc.about-version", {
          text: appInfo.engine_version
            ? t("about.engine_line", { engine: appInfo.engine, version: appInfo.engine_version })
            : appInfo.engine,
        }) : null
      ),
      h("div.control.about-actions", actions)
    ),
    t("about.keywords")
  );
  const network = appInfo && has(`about.network.${appInfo.network}`) ? t(`about.network.${appInfo.network}`) : "";
  const fact = (label, text) => h("div.row.detail", h("div.text", h("div.label", { text: label })), h("div.fact-value.selectable", { text: text || "—" }));
  return [
    section(
      "",
      h(
        "div.group",
        hero,
        keywords(row(t("set.update.notify"), t("set.update.notify.desc"), bool("update_notifications_enabled")), t("about.keywords")),
        linkRow(t("about.help"), "", `${REPO}#readme`, t("about.help.keywords")),
        linkRow(t("about.report"), "", `${REPO}/issues`, t("about.help.keywords"))
      )
    ),
    section(
      t("report.section"),
      h(
        "div.group",
        keywords(row(t("report.ask"), t("report.ask.desc"), bool("crash_reports_ask")), t("report.keywords")),
        keywords(
          row(
            t("report.send_row"),
            t("report.send_row.desc"),
            h("button.btn", { attrs: { "data-action": "send-report" }, text: t("report.send_button"), onclick: () => openReport("manual") })
          ),
          t("report.keywords")
        )
      )
    ),
    section(
      "",
      h(
        "div.group",
        h(
          "div.row.about-legal",
          h(
            "div.text",
            h("div.label", { text: (appInfo && appInfo.name) || "Velocity Browser" }),
            h("div.desc", { text: t("about.legal.text") })
          )
        ),
        linkRow(t("about.licenses"), "", `${REPO}/blob/v${info.version}/THIRD-PARTY-NOTICES.md`, t("about.licenses.keywords"))
      )
    ),
    appInfo
      ? section(
          t("about.details"),
          h(
            "div.group",
            fact(t("about.os"), osLine()),
            fact(t("about.profile.name"), appInfo.profile && (appInfo.profile.name || t("profile.default_name"))),
            fact(t("about.profile.dir"), appInfo.profile_dir),
            fact(t("about.data_dir"), appInfo.data_dir),
            fact(t("about.network"), network),
            fact(t("about.vault"), t(appInfo.vault_persistent ? "about.vault.dpapi" : "about.vault.session"))
          )
        )
      : null,
  ];
}

// ---- Error reports ---------------------------------------------------------------
//
// The browser makes the report from its log; it is shown here whole and goes
// only when the user says so - to the project's relay, or, in a build
// without one, as GitHub's form for a new issue, filled in, in a new tab.

async function openReport(kind) {
  let preview;
  try {
    preview = await call("report.preview", { kind });
  } catch (error) {
    showError(error);
    return;
  }
  let comment = null;
  let answer = null;
  const done = await dialog({
    title: t("report.title"),
    iconName: "alert",
    large: true,
    build: () => {
      comment = h("textarea.textarea.report-comment", {
        rows: 3,
        maxLength: 2000,
        attrs: { "aria-label": t("report.comment") },
        placeholder: t("report.comment.placeholder"),
      });
      return [
        h("p.report-where", { text: t(preview.relay ? "report.where.relay" : "report.where.github") }),
        h("label.report-label", { text: t("report.comment") }),
        comment,
        h("div.report-label", { text: t("report.preview") }),
        h("pre.report-preview.selectable", { text: preview.text, attrs: { tabindex: "0", "aria-label": t("report.preview") } }),
      ];
    },
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t(preview.relay ? "report.send" : "report.open"),
        kind: "primary",
        action: "send-report-now",
        onclick: async () => {
          answer = await call("report.send", { kind, comment: comment ? comment.value : "" });
        },
      },
    ],
  });
  if (done !== true || !answer) return;
  if (answer.sent) toast(t("report.sent"), "ok");
  else if (answer.opened) toast(t("report.opened"));
}

// ---- Extensions ------------------------------------------------------------------
//
// The recommended extension can be found, installed and switched here; the
// page of extensions does the installing, with its usual checks and question.

const extensions = { list: null, failure: false, loading: false };

async function loadExtensions() {
  extensions.loading = true;
  try {
    extensions.list = await call("extensions.list");
    extensions.failure = false;
  } catch {
    extensions.list = null;
    extensions.failure = true;
  }
  extensions.loading = false;
}

function votControl() {
  const list = extensions.list;
  if (!list) return h("span.muted", { text: extensions.failure ? t("set.ext.unavailable") : t("common.loading") });
  const installed = (list.extensions || []).find((extension) => extension.id === VOT.id);
  if (installed) {
    return toggle(installed.enabled, async (enabled) => {
      try {
        const params = { id: VOT.id, enabled };
        if (typeof list.revision === "number") params.base = list.revision;
        const answer = await call("extensions.set_enabled", params);
        if (answer && answer.extensions) {
          extensions.list = answer;
        } else if (answer && answer.patch && extensions.list === list) {
          const { patch, ...meta } = answer;
          delete meta.base;
          Object.assign(extensions.list, meta);
          Object.assign(installed, patch);
        } else {
          await loadExtensions();
        }
        if (answer && answer.restart_needed) toast(t("ext.restart"));
      } catch (error) {
        showError(error);
        await loadExtensions();
      }
      render();
    });
  }
  return h("button.btn", {
    disabled: !list.supported || !!list.held,
    attrs: { "data-action": "install-vot" },
    text: t("ext.recommended.install"),
    onclick: () => send("extensions.suggest", { id: VOT.id }),
  });
}

/** Why the recommended extension cannot be installed now, if it cannot. */
function votBlocked() {
  const list = extensions.list;
  if (!list || (list.extensions || []).some((extension) => extension.id === VOT.id)) return "";
  if (!list.supported) return t("ext.unsupported");
  if (list.held) return t("extmenu.note.held");
  return "";
}

function votRow() {
  const node = row(t("set.ext.vot"), t("ext.recommended.vot"), votControl());
  // The button is greyed out then; a greyed-out button tells nothing (and
  // shows no tooltip), so the reason is written in the row.
  const reason = votBlocked();
  if (reason) node.querySelector(".text").append(h("div.desc.row-note", { text: reason }));
  return keywords(node, t("set.ext.vot.keywords"));
}

function extensionsView() {
  if (extensions.list === null && !extensions.failure && !extensions.loading && !indexingCatalog) loadExtensions().then(render);
  const count = extensions.list ? (extensions.list.extensions || []).length : null;
  return [
    // Under the title "Extensions" the way to all of them needs no title of its own.
    section(
      "",
      h(
        "div.group",
        linkRow(
          t("set.ext.manage"),
          count === null ? t("set.ext.manage.desc") : t("set.ext.manage.count", { n: count }),
          "velocity://extensions",
          t("set.ext.manage.keywords")
        )
      )
    ),
    section(t("set.ext.translation"), h("div.group", votRow())),
  ];
}

// ---- Download folder ------------------------------------------------------------
//
// Typed, or chosen in the system's folder picker (Windows only) - which the
// host shows on a thread of its own and saves from, with the same checks.

let choosingFolder = false;

async function chooseFolder() {
  if (choosingFolder) return;
  choosingFolder = true;
  render();
  try {
    const answer = await call("settings.choose_download_dir");
    if (answer && answer.path) drafts.delete("download_dir");
  } catch (error) {
    toast(error && error.code === "setting_invalid" ? t("set.invalid.download_dir") : errorText(error), "danger");
  }
  choosingFolder = false;
  await reload();
}

function downloadFolderRow() {
  const { input, error } = textField("download_dir", { placeholder: data.download_dir });
  const node = row(
    t("set.downloads.dir"),
    t("set.downloads.dir.desc"),
    h(
      "div.inline-form",
      input,
      // While the picker opens, the button keeps the keyboard focus and
      // ignores another press: disabled, it would lose the focus to "Open
      // downloads folder", and the next Enter would open that.
      info.platform === "windows"
        ? h("button.btn", {
            attrs: { "data-action": "choose-folder", "aria-disabled": choosingFolder ? "true" : null },
            text: t("set.downloads.dir.change"),
            onclick: chooseFolder,
          })
        : null,
      h("button.btn", { attrs: { "data-action": "open-folder" }, text: t("dl.open_folder"), onclick: () => call("downloads.open_dir").catch(showError) })
    ),
    "stack"
  );
  if (error) node.append(error);
  return node;
}

let adblockLists = null;

async function loadAdblockLists() {
  try {
    adblockLists = await call("privacy.lists");
  } catch {
    adblockLists = null;
  }
}

function adblockListNote(list) {
  if (!list.enabled) return t("pv.lists.off");
  if (list.error) return t("pv.lists.failed");
  if (!list.updated_ms) return t("pv.lists.pending");
  return t("pv.lists.state", {
    rules: String(list.rules),
    when: list.updated_ms ? formatDate(list.updated_ms) : "",
  });
}

function adblockListsSection() {
  if (!adblockLists || !Array.isArray(adblockLists.lists)) return null;
  const apply = (answer) => {
    if (answer && Array.isArray(answer.lists)) adblockLists = answer;
    render();
  };
  return section(
    t("pv.lists"),
    h("p.section-note", { text: t("pv.lists.note") }),
    h(
      "div.group",
      adblockLists.lists.map((list) =>
        row(
          list.name,
          adblockListNote(list),
          toggle(list.enabled, async (enabled) => {
            try {
              apply(await call("privacy.set_list", { id: list.id, enabled }));
            } catch (error) {
              showError(error);
            }
          })
        )
      ),
      linkRow(t("pv.rules"), t("pv.rules.note"), "velocity://privacy", t("set.privacy.keywords"))
    ),
    h(
      "div.tools",
      h("button.btn", {
        text: adblockLists.fetching ? t("pv.lists.updating") : t("pv.lists.update"),
        disabled: adblockLists.fetching,
        attrs: { "data-action": "update-lists" },
        onclick: async () => {
          try {
            apply(await call("privacy.update_lists"));
            setTimeout(async () => {
              await loadAdblockLists();
              render();
            }, 4000);
          } catch (error) {
            showError(error);
          }
        },
      })
    )
  );
}

// ---- The sections ----------------------------------------------------------------

function resetSectionCard(sectionName) {
  return section(
    "",
    h(
      "div.group",
      row(
        t("set.reset_section.label"),
        t("set.reset_section.desc"),
        h("button.btn", {
          text: t("common.reset"),
          attrs: { "data-action": `reset-section-${sectionName}` },
          onclick: async () => {
            const ok = await confirmDialog({
              title: t("set.reset_section.label"),
              text: t("set.reset_section.confirm"),
              confirmLabel: t("common.reset"),
              danger: true,
            });
            if (!ok) return;
            try {
              const result = await call("settings.reset_section", { section: sectionName });
              toast(t("set.reset_section.done"), "ok");
              if (result?.restart_required) restartWanted = true;
            } catch (error) {
              showError(error);
            }
            await reload();
          },
        })
      )
    )
  );
}

const views = {
  import: importView,
  about: aboutView,
  extensions: extensionsView,
  general: () => [
    // Edge begins its settings with the profiles; settings belong to one.
    section(
      "",
      h(
        "div.group",
        linkRow(t("page.profiles"), t("set.open_profiles.desc", { name: profileName(info.profile) }), "velocity://profiles", t("set.find.profiles.keywords")),
        keywords(
          row(
            t("set.onboarding.title"),
            t("set.onboarding.desc"),
            h("button.btn", { text: t("set.onboarding.open"), onclick: () => openUrl("velocity://newtab?onboarding=1") })
          ),
          t("set.onboarding.keywords")
        )
      )
    ),
    defaultBrowserSection(),
    section(
      t("set.startup"),
      h(
        "div.group",
        row(
          t("set.startup.mode"),
          "",
          choice("startup_mode", [
            ["new_tab", t("set.startup.new_tab")],
            ["restore_session", t("set.startup.restore")],
            ["homepage", t("set.startup.homepage")],
          ])
        ),
        keywords(
          textRow(t("set.homepage"), t("set.homepage.desc"), "homepage", { placeholder: "https://", type: "url", normalize: withScheme }),
          t("set.homepage.keywords")
        )
      )
    ),
    section(t("set.search"), h("div.group", searchEngineRows())),
    section(
      t("set.language"),
      h(
        "div.group",
        row(
          t("set.language.ui"),
          t("set.language.desc"),
          choice("language", data.languages.map((code) => [code, t(`set.language.${code}`)]))
        ),
        translationRows()
      )
    ),
    resetSectionCard("general"),
  ],
  appearance: () => [
    // The first rows are the look itself: under the title "Appearance" they
    // need no heading (one saying "Theme" above the row "Theme" said it twice).
    section(
      "",
      h(
        "div.group",
        row(
          t("set.theme.mode"),
          "",
          segmented(
            [
              ["dark", t("set.theme.dark")],
              ["light", t("set.theme.light")],
              ["system", t("set.theme.system")],
            ],
            value("theme"),
            (theme) => set("theme", theme)
          ),
          "appearance-previews"
        ),
        info.platform === "windows"
          ? row(
              t("set.website_theme"),
              t("set.website_theme.desc"),
              choice("website_theme", [
                ["native", t("set.website_theme.native")],
                ["light", t("set.website_theme.light")],
                ["dark", t("set.website_theme.dark")],
                ["browser", t("set.website_theme.browser")],
              ])
            )
          : null,
        row(
          t("set.accent"),
          "",
          h(
            "div.swatches",
            { attrs: { role: "group" } },
            data.accents.map((accent) => {
              const name = has(`set.accent.${accent}`) ? t(`set.accent.${accent}`) : accent;
              return h("button.swatch", {
                class: accent === value("accent") ? "active" : "",
                title: name,
                dataset: { accent },
                attrs: { "aria-label": name, "aria-pressed": String(accent === value("accent")) },
                onclick: () => set("accent", accent),
              });
            })
          )
        ),
        row(
          t("set.density"),
          t("set.density.desc"),
          segmented(
            [
              ["comfortable", t("set.density.comfortable")],
              ["compact", t("set.density.compact")],
            ],
            value("density"),
            (density) => set("density", density)
          )
        )
      )
    ),
    section(
      t("set.appearance.motion"),
      h(
        "div.group",
        row(t("set.ui_animations"), t("set.ui_animations.desc"), bool("ui_animations")),
        // Each animation on its own; all of them stop with the one above.
        ...["tab_animations", "popup_animations", "page_animations"].map((key) =>
          row(t(`set.${key}`), t(`set.${key}.desc`), toggle(value(key), (checked) => set(key, checked), !value("ui_animations")))
        )
      )
    ),
    section(
      t("set.appearance.layout"),
      h(
        "div.group",
        row(
          t("set.ui_font_size"),
          t("set.ui_font_size.desc"),
          segmented(
            ["small", "medium", "large"].map((size) => [size, t(`set.ui_font_size.${size}`)]),
            value("ui_font_size"),
            (size) => set("ui_font_size", size)
          )
        ),
        row(
          t("set.corner_style"),
          t("set.corner_style.desc"),
          segmented(
            ["square", "rounded", "round"].map((style) => [style, t(`set.corner_style.${style}`)]),
            value("corner_style"),
            (style) => set("corner_style", style)
          )
        ),
        row(t("set.floating_tabs"), t("set.floating_tabs.desc"), bool("floating_tabs")),
        row(t("set.translucent_surfaces"), t("set.translucent_surfaces.desc"), bool("translucent_surfaces")),
        row(t("set.tinted_chrome"), t("set.tinted_chrome.desc"), bool("tinted_chrome")),
        row(
          t("set.tab_close_buttons"),
          t("set.tab_close_buttons.desc"),
          segmented(
            ["hover", "always"].map((mode) => [mode, t(`set.tab_close_buttons.${mode}`)]),
            value("tab_close_buttons"),
            (mode) => set("tab_close_buttons", mode)
          )
        ),
        row(t("set.menu_icons"), t("set.menu_icons.desc"), bool("menu_icons")),
        row(t("set.thin_scrollbars"), t("set.thin_scrollbars.desc"), bool("thin_scrollbars")),
        row(
          t("set.look_reset"),
          t("set.look_reset.desc"),
          h("button.btn", { attrs: { "data-action": "look-reset" }, text: t("set.look_reset.button"), onclick: resetLook })
        )
      )
    ),
    section(
      t("set.appearance.newtab"),
      h(
        "div.group",
        row(
          t("set.newtab_background"),
          t("set.newtab_background.desc"),
          segmented(
            ["plain", "glow", "aurora"].map((kind) => [kind, t(`set.newtab_background.${kind}`)]),
            value("newtab_background"),
            (kind) => set("newtab_background", kind)
          ),
          "appearance-previews"
        ),
        row(t("set.newtab_clock"), t("set.newtab_clock.desc"), bool("newtab_clock")),
        // The new tab page's widgets: none at first; the weather's place and
        // the currency are chosen on the page itself ("Widgets").
        row(
          t("set.newtab_widgets"),
          t("set.newtab_widgets.desc"),
          h(
            "div.widget-toggles",
            ["weather", "rates", "system", "note"].map((id) =>
              h(
                "label.widget-toggle",
                { attrs: { "data-widget-setting": id } },
                h("span", { text: t(`widgets.${id}`) }),
                toggle((value("newtab_widgets") || []).includes(id), (checked) => {
                  const order = ["weather", "rates", "system", "note"];
                  const chosen = new Set(value("newtab_widgets") || []);
                  if (checked) chosen.add(id);
                  else chosen.delete(id);
                  set(
                    "newtab_widgets",
                    order.filter((other) => chosen.has(other))
                  );
                })
              )
            )
          )
        )
      )
    ),
    // What the toolbar shows, together, as in Edge.
    section(
      t("set.toolbar"),
      h(
        "div.group",
        row(t("set.home_button"), "", bool("show_home_button")),
        row(t("set.bookmarks_bar"), "", bool("show_bookmarks_bar"))
      )
    ),
    section(
      t("set.window"),
      h(
        "div.group",
        row(t("set.native_frame"), t("set.native_frame.desc"), bool("native_window_frame")),
        row(t("set.tray"), t("set.tray.desc"), bool("minimize_to_tray"))
      )
    ),
    resetSectionCard("appearance"),
  ],
  tabs: () => [
    section(
      t("set.tabs"),
      h(
        "div.group",
        row(t("set.tabs.next_to_current"), "", bool("new_tab_next_to_current")),
        row(t("set.tabs.confirm_close"), "", bool("confirm_close_multiple")),
        // The same setting as "On start-up" (General): a switch here, where
        // one looks for what becomes of the tabs.
        row(
          t("set.tabs.restore"),
          t(value("minimize_to_tray") ? "set.tabs.restore.desc_tray" : "set.tabs.restore.desc"),
          toggle(value("startup_mode") === "restore_session", (on) => set("startup_mode", on ? "restore_session" : "new_tab"))
        )
      )
    ),
    // Link Peek and Smart Selection: a script of every web page, so a
    // change applies to the pages opened after it.
    section(
      t("set.tools.title"),
      h(
        "div.group",
        row(t("set.tools.peek"), t("set.tools.peek.desc"), bool("link_peek")),
        row(
          t("set.tools.peek_key"),
          t("set.tools.peek_key.desc"),
          choice("link_peek_key", [
            ["shift", "Shift"],
            ["alt", "Alt"],
          ])
        ),
        row(t("set.tools.selection"), t("set.tools.selection.desc"), bool("smart_selection"))
      ),
      h("p.section-note", { text: t("set.tools.reload_hint") })
    ),
    // What the keys do, to look up (they are not changed here).
    section(
      t("set.keys.title"),
      h(
        "div.group.keys",
        KEYS.map(([keys, label]) =>
          h(
            "div.row.key-row",
            h("div.text", h("div.label", { text: t(label) })),
            h("div.control", keys.map((key) => h("kbd.key", { text: key })))
          )
        )
      )
    ),
    section(
      t("set.memory"),
      h(
        "div.group",
        memoryModeRow(),
        row(t("set.memory.sleep"), t("set.memory.sleep.desc"), minutes("tab_sleep_minutes")),
        row(t("set.memory.discard"), t("set.memory.discard.desc"), minutes("tab_discard_minutes")),
        row(t("set.memory.preload"), t("set.memory.preload.desc"), bool("preload_new_tab")),
        row(t("set.hw"), t("set.hw.desc"), bool("hardware_acceleration")),
        linkRow(t("page.performance"), t("set.open_performance.desc"), "velocity://performance", t("set.performance.keywords"))
      )
    ),
    resetSectionCard("tabs"),
  ],
  downloads: () => [
    // One group: a heading would only say "Downloads" under "Downloads".
    section(
      "",
      h(
        "div.group",
        downloadFolderRow(),
        row(t("set.downloads.ask"), "", bool("ask_download_location")),
        row(t("set.downloads.notify"), "", bool("notify_on_download_start")),
        linkRow(t("set.open_downloads"), "", "velocity://downloads")
      )
    ),
    resetSectionCard("downloads"),
  ],
  privacy: () => {
    const clear = value("clear_on_exit");
    const clearBox = (key) =>
      h(
        "label.check-row",
        h("input.check", {
          type: "checkbox",
          checked: clear[key],
          onchange: (event) => set("clear_on_exit", { ...clear, [key]: event.target.checked }),
        }),
        h("span", { text: t(`set.clear.${key}`) })
      );
    return [
      section(
        t("set.protection"),
        h(
          "div.group",
          row(
            t("set.tracking"),
            t("set.tracking.desc"),
            choice("tracking_prevention", [
              ["off", t("set.tracking.off")],
              ["basic", t("set.tracking.basic")],
              ["balanced", t("set.tracking.balanced")],
              ["strict", t("set.tracking.strict")],
            ])
          ),
          row(t("set.adblock"), t("set.adblock.desc"), bool("adblock_enabled")),
          row(
            t("set.webrtc"),
            t("set.webrtc.desc"),
            choice("webrtc_policy", [
              ["auto", t("set.webrtc.auto")],
              ["default", t("set.webrtc.default")],
              ["public_interface_only", t("set.webrtc.public")],
              ["disable_non_proxied_udp", t("set.webrtc.proxied")],
            ])
          ),
          row(t("set.notifications"), "", bool("block_notification_requests")),
          linkRow(
            t("set.site_permissions"),
            t("set.site_permissions.desc"),
            "velocity://privacy/permissions",
            t("set.privacy.keywords")
          )
        )
      ),
      adblockListsSection(),
      // The proxy manager, the browser's own way to choose the route.
      section(
        t("set.network"),
        h(
          "div.group",
          linkRow(t("page.proxy"), t("set.find.proxy"), "velocity://proxy", t("set.find.proxy.keywords")),
          row(t("set.prefetch_site_icons"), t("set.prefetch_site_icons.desc"), bool("prefetch_site_icons")),
          row(t("set.notify_proxy_issues"), t("set.notify_proxy_issues.desc"), bool("notify_proxy_issues"))
        )
      ),
      section(
        t("set.forms"),
        h(
          "div.group",
          row(t("set.passwords.autofill"), t("set.passwords.autofill.desc"), bool("password_autofill")),
          row(t("set.passwords.offer_save"), t("set.passwords.offer_save.desc"), bool("password_offer_save")),
          row(t("set.passwords.suggest"), t("set.passwords.suggest.desc"), bool("password_suggest")),
          ...neverSaveRows(),
          row(t("set.autofill"), "", bool("general_autofill")),
          row(t("set.passwords.engine"), t("set.passwords.engine.desc"), bool("password_autosave"))
        )
      ),
      savedPasswordsSection(),
      section(
        t("set.clear"),
        h(
          "div.group",
          row(
            t("set.clear.label"),
            t("set.clear.note"),
            h("div.checklist", { attrs: { role: "group" } }, ["history", "downloads", "cookies", "cache"].map(clearBox)),
            "stack"
          ),
          linkRow(t("page.privacy"), t("set.open_privacy.desc"), "velocity://privacy", t("set.privacy.keywords"))
        )
      ),
      resetSectionCard("privacy"),
    ];
  },
  advanced: () => [
    section(
      t("set.developer"),
      h(
        "div.group",
        row(t("set.devtools"), t("set.devtools.desc"), bool("devtools_enabled")),
        row(t("set.file_urls"), t("set.file_urls.desc"), bool("file_urls_enabled"))
      )
    ),
    section(
      t("set.backup.title"),
      h(
        "div.group",
        row(
          t("set.backup.export"),
          t("set.backup.export.desc"),
          h("button.btn", {
            attrs: { "data-action": "settings-export" },
            text: t("set.backup.export"),
            onclick: async () => {
              try {
                const payload = await call("settings.export");
                saveTextFile("velocity-settings.json", JSON.stringify(payload, null, 2), "application/json");
                toast(t("set.backup.exported"));
              } catch (error) {
                showError(error);
              }
            },
          })
        ),
        row(
          t("set.backup.import"),
          t("set.backup.import.desc"),
          h("button.btn", {
            attrs: { "data-action": "settings-import" },
            text: t("set.backup.import"),
            onclick: async () => {
              try {
                const file = await pickTextFile(".json,application/json", 512 * 1024);
                if (!file) return;
                let parsed;
                try {
                  parsed = JSON.parse(file.text);
                } catch {
                  toast(t("set.backup.invalid"), "danger");
                  return;
                }
                const values = parsed && typeof parsed.settings === "object" && !Array.isArray(parsed.settings) ? parsed.settings : null;
                if (!values || parsed.format !== "velocity-settings") {
                  toast(t("set.backup.invalid"), "danger");
                  return;
                }
                const res = await call("settings.import", { settings: values });
                toast(t("set.backup.imported", { count: res?.changed || 0 }));
                await reload();
              } catch (error) {
                showError(error);
              }
            },
          })
        )
      )
    ),
    section(
      t("set.reset"),
      h(
        "div.group",
        row(
          t("set.reset.label"),
          t("set.reset.desc"),
          h("button.btn.danger", {
            text: t("common.reset"),
            onclick: async () => {
              const ok = await confirmDialog({
                title: t("set.reset.label"),
                text: t("set.reset.confirm"),
                confirmLabel: t("common.reset"),
                danger: true,
              });
              if (!ok) return;
              try {
                await call("settings.reset");
              } catch (error) {
                showError(error);
              }
              await reload();
            },
          })
        )
      )
    ),
  ],
};

// ---- Search ------------------------------------------------------------------------
//
// Register the catalog once, then build matching sections and highlight
// the returned rows. A row matches when each word typed begins a
// word of the row (what it shows, and the words it is also found by), of
// its group's heading or of its section's name in the list on the left. A
// Russian word is compared without its ending, so "пароль" finds "пароли".
// Choices folded away in a list do not count: the row shows none of them.
// Pages of their own (data import, bookmarks, history) are found by a row
// that leads there.

const SEARCHED = ["general", "appearance", "tabs", "downloads", "privacy", "extensions", "advanced", "about"];

const ELSEWHERE = [
  { label: "set.nav.import", desc: "set.find.import", section: "import", words: "set.find.import.keywords" },
  { label: "page.bookmarks", desc: "", url: "velocity://bookmarks", words: "set.find.bookmarks.keywords" },
  { label: "page.history", desc: "", url: "velocity://history", words: "set.find.history.keywords" },
];

const fold = (text) => String(text || "").toLocaleLowerCase().replace(/ё/g, "е");
const WORD = /[\p{L}\p{N}]+/gu;
const wordsOf = (text) => fold(text).match(WORD) || [];

// Endings of Russian words, longest first. A typed word loses one (if it is
// long enough to keep three letters), so that its other forms are found.
const ENDINGS = ["ами", "ями", "ого", "его", "ому", "ему", "ыми", "ими", "ая", "яя", "ое", "ее", "ые", "ие", "ой", "ей", "ий", "ый", "ую", "юю", "ом", "ем", "ам", "ям", "ах", "ях", "ов", "ев", "ым", "им", "ых", "их", "ок", "ек", "а", "я", "о", "е", "ы", "и", "у", "ю", "ь", "й"];

/** The part of a typed word that a word of the page has to begin with. */
function stem(word) {
  if (word.length < 5 || !/[а-я]/.test(word)) return word;
  const ending = ENDINGS.find((end) => word.endsWith(end) && word.length - end.length >= 3);
  let base = ending ? word.slice(0, -ending.length) : word;
  // "загрузка" / "загрузок", "вкладка" / "вкладок": the vowel before "к" comes and goes.
  if (base.length > 4 && /[^аеиоуыэюя]к$/.test(base)) base = base.slice(0, -1);
  return base;
}

/** The words typed, each with the part that has to match. */
const termsOf = (text) => wordsOf(text).map((word) => ({ word, stem: stem(word) }));

/** Does each typed word begin one of `words`? */
const covers = (words, terms) => terms.every((term) => words.some((word) => word.startsWith(term.stem)));

/** What a row shows, without the choices its lists keep folded away. */
function shownText(node) {
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT, {
    acceptNode: (text) => {
      const option = text.parentElement && text.parentElement.closest("option");
      return option && !option.selected ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
    },
  });
  const parts = [];
  while (walker.nextNode()) parts.push(walker.currentNode.nodeValue);
  return parts.join(" ");
}

/** How much of `word` (folded) to mark for a typed word: what they share. */
function marked(word, term) {
  if (!word.startsWith(term.stem)) return 0;
  let length = term.stem.length;
  while (length < word.length && length < term.word.length && word[length] === term.word[length]) length += 1;
  return length;
}

const elsewhereWordCache = new WeakMap();

function elsewhereWords(item) {
  const raw = `${t(item.label)} ${item.desc ? t(item.desc) : ""} ${t(item.words)}`;
  const cached = elsewhereWordCache.get(item);
  if (cached && cached.raw === raw) return cached.words;
  const words = wordsOf(raw);
  elsewhereWordCache.set(item, { raw, words });
  return words;
}

/** Marks the beginnings of words in the text of `node` that the typed words match. */
function highlight(node, terms) {
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
  const texts = [];
  while (walker.nextNode()) texts.push(walker.currentNode);
  for (const textNode of texts) {
    const source = textNode.nodeValue;
    const folded = fold(source);
    // Folding keeps the length of Cyrillic and Latin text; marks are not
    // risked in text where it does not.
    if (folded.length !== source.length) continue;
    const parts = [];
    let from = 0;
    for (const match of folded.matchAll(WORD)) {
      let length = 0;
      for (const term of terms) {
        const next = marked(match[0], term);
        if (next > length) length = next;
      }
      if (length <= 0) continue;
      if (match.index > from) parts.push(document.createTextNode(source.slice(from, match.index)));
      parts.push(h("mark.found", { text: source.slice(match.index, match.index + length) }));
      from = match.index + length;
    }
    if (!parts.length) continue;
    if (from < source.length) parts.push(document.createTextNode(source.slice(from)));
    textNode.replaceWith(...parts);
  }
}

const MARKED = ".label, .desc, .about-name, .about-status span, .check-row span, .fact-value, .segmented button, .chip span";

/** The group with only its rows that match, or null if none does. */
function filterSection(node, terms, sectionWords, indices) {
  const title = node.querySelector(":scope > h2");
  const titleWords = indices ? [] : [...sectionWords, ...wordsOf(title ? title.textContent : "")];
  let position = 0;
  let found = 0;
  for (const item of [...node.querySelectorAll(".row")]) {
    const words = indices ? null : [...titleWords, ...wordsOf(`${shownText(item)} ${item.dataset.keywords || ""}`)];
    if (indices ? indices[found] === position++ : covers(words, terms)) {
      found += 1;
      for (const part of item.querySelectorAll(MARKED)) highlight(part, terms);
    } else {
      item.remove();
    }
  }
  if (!found) return null;
  // Notes and stray controls belong to rows that are gone.
  for (const child of [...node.children]) {
    if (child === title) continue;
    if (!child.querySelector(".row") && !child.classList.contains("row")) child.remove();
  }
  if (title) highlight(title, terms);
  return node;
}

const sectionNodes = id => [views[id]()].flat(4).filter((node) => node instanceof Element && node.matches("section.section"));

// Only the DOM knows the translated labels and currently selected options.
// Upload those strings once. Further keystrokes send a revision and a query.
let catalogRevision = 0;
let registered = false;
let indexingCatalog = false;
let searchRequest = 0;
let registration;
async function indexedSearch(request) {
  // While the catalog is in flight, only the newest keystroke needs a
  // follow-up query. A settings change invalidates this wait immediately.
  if (registration?.revision === catalogRevision) {
    await registration.done;
    if (request !== searchRequest) return;
  }
  const args = { revision: catalogRevision, query };
  let initial = null;
  if (!registered) {
    indexingCatalog = true;
    try {
      initial = SEARCHED.map(sectionNodes);
    } finally {
      indexingCatalog = false;
    }
    args.catalog = initial.map((sections, i) => ({
      name: t("set.nav." + SEARCHED[i]),
      groups: sections.map(node => [
        node.querySelector(":scope > h2")?.textContent || "",
        Array.from(node.querySelectorAll(".row"), row => shownText(row) + " " + (row.dataset.keywords || "")),
      ]),
    }));
    args.elsewhere = ELSEWHERE.map(item => [t(item.label), item.desc ? t(item.desc) : "", t(item.words)].join(" "));
  }
  const done = call("settings.search", args).catch(() => null);
  if (initial) registration = { revision: catalogRevision, done };
  const plan = await done;
  if (registration?.done === done) registration = null;
  if (args.revision !== catalogRevision) return;
  const valid = plan?.revision === catalogRevision && Array.isArray(plan?.sections);
  if (initial && valid) registered = true;
  if (request !== searchRequest || args.query !== query) return;
  if (!valid) {
    registered = false;
    if (!initial) return indexedSearch(request);
    paint(null, initial);
    return;
  }
  registered = true;
  paint(plan, initial);
}

function searchView(plan, initial) {
  const terms = plan ? plan.terms : termsOf(query);
  const found = [];
  if (terms.length) {
    const results = [];
    const sections = plan ? plan.sections : SEARCHED.map((_, i) => [i, null]);
    for (const [index, groups] of sections) {
      const id = SEARCHED[index];
      const name = t("set.nav." + id);
      const sectionWords = plan ? [] : wordsOf(name);
      const nodes = initial?.[index] || sectionNodes(id);
      const kept = groups
        ? groups.map(([i, rows]) => nodes[i] && filterSection(nodes[i], terms, [], rows)).filter(Boolean)
        : nodes.map(node => filterSection(node, terms, sectionWords)).filter(Boolean);
      if (!kept.length) continue;
      const origin = h("button.linkish", { text: name, onclick: () => showSection(id) });
      highlight(origin, terms);
      results.push({ named: !plan && covers(sectionWords, terms), nodes: [h("div.search-origin", origin), kept] });
    }
    if (!plan) results.sort((a, b) => Number(b.named) - Number(a.named));
    for (const result of results) found.push(result.nodes);
    const elsewhere = plan ? plan.links.map(i => ELSEWHERE[i]) : ELSEWHERE.filter(item => covers(elsewhereWords(item), terms));
    if (elsewhere.length) {
      const rows = elsewhere.map((item) => {
        const node = linkRow(t(item.label), item.desc ? t(item.desc) : "", item.url || (() => showSection(item.section)));
        for (const part of node.querySelectorAll(".label, .desc")) highlight(part, terms);
        return node;
      });
      found.push(h("div.search-origin", h("span", { text: t("set.find.elsewhere") })), section("", h("div.group", rows)));
    }
  }
  if (!found.length) return emptyState("search", t("set.find.none", { query }), t("set.find.none.hint"));
  return found;
}

// ---- Drawing -------------------------------------------------------------------------
//
// The page is drawn anew after every change. Keyboard focus stays where it
// was: on the same control of the row with the same name.

// The controls of a row, enabled or not: one drawn disabled keeps its
// place, so that the one after it is not taken for it.
const CONTROLS = 'button, input, select, textarea, [tabindex="0"]';

const rowName = (node) => {
  const label = node.querySelector(".label, .about-name");
  return label ? label.textContent : "";
};

/**
 * Where the keyboard focus is, in terms that outlast drawing the page again.
 * A field being typed in keeps what is typed, as on the privacy page: the
 * host may announce a change made elsewhere meanwhile.
 */
function focusSpot() {
  const active = document.activeElement;
  if (!active || !pane.contains(active)) return null;
  const item = active.closest(".row");
  if (!item) return null;
  let selection = null;
  try {
    if (typeof active.selectionStart === "number") selection = [active.selectionStart, active.selectionEnd];
  } catch {
    selection = null;
  }
  return {
    name: rowName(item),
    index: [item, ...item.querySelectorAll(CONTROLS)].indexOf(active),
    radio: active.getAttribute("role") === "radio",
    field: active.dataset.field || "",
    action: active.dataset.action || "",
    value: active.value,
    selection,
  };
}

function restoreFocus(spot) {
  if (!spot || pane.contains(document.activeElement)) return;
  let target = spot.field ? pane.querySelector(`[data-field="${CSS.escape(spot.field)}"]`) : null;
  if (target && target.value !== spot.value) {
    target.value = spot.value;
    // Saved when the field is left (see commitCarried).
    target.dataset.carried = "1";
  }
  if (!target) {
    let item = null;
    for (const node of pane.querySelectorAll(".row")) {
      if (rowName(node) === spot.name) {
        item = node;
        break;
      }
    }
    if (!item) return;
    // The same control: by its name, else by its place among the row's.
    const named = spot.action ? item.querySelector(`[data-action="${CSS.escape(spot.action)}"]`) : null;
    target = spot.radio ? item.querySelector('[role="radio"][tabindex="0"]') : named || (spot.index === 0 ? item : item.querySelectorAll(CONTROLS)[spot.index - 1]);
  }
  // A control that cannot be used now does not get the focus - nor does
  // another one in its place, which the next key would then press.
  if (!target || target.disabled) return;
  target.focus({ preventScroll: true });
  if (spot.selection) {
    try {
      target.setSelectionRange(spot.selection[0], spot.selection[1]);
    } catch {
      // Not a field with a caret.
    }
  }
}

function render(typing = false) {
  if (!data) return;
  const request = ++searchRequest;
  if (typing !== true) {
    registered = false;
    catalogRevision++;
  }
  if (query && data.search_index === 1) {
    indexedSearch(request).catch(error => {
      if (request === searchRequest) showError(error);
    });
    return;
  }
  paint();
}

function paint(plan, initial) {
  const searching = query.length > 0;
  nav.select(searching ? null : current);
  document.body.classList.toggle("searching", searching);
  title.textContent = searching ? t("set.find.title") : t(`set.nav.${current}`);
  const spot = focusSpot();
  const content = [
    // Wherever the user is, About included: that is where Edge offers it.
    !searching && data.restart_pending
      ? notice("warn", t("set.restart_pending"), h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") }))
      : null,
    searching ? searchView(plan, initial) : views[current](),
  ];
  // Only where the user actually moved to a different place (a sidebar
  // click, a closed search, "#section" from the address bar) - never on a
  // field they just changed in the section they are already looking at,
  // which re-renders through this same function.
  const place = searching ? "__search__" : current;
  if (place !== lastPlace) {
    lastPlace = place;
    pane.classList.remove("section-enter");
    if (
      document.documentElement.dataset.animations === "on" &&
      !REDUCED_MOTION.matches
    ) {
      void pane.offsetWidth;
      pane.classList.add("section-enter");
    }
  }
  redrawing = true;
  try {
    mount(pane, content);
  } finally {
    redrawing = false;
  }
  restoreFocus(spot);
}

let reloadSeq = 0;
async function reload() {
  const seq = ++reloadSeq;
  try {
    const next = await call("settings.get");
    if (seq !== reloadSeq) return;
    data = next;
    render();
  } catch (error) {
    if (seq !== reloadSeq) return;
    showError(error);
  }
}

// Which part the import is at: shown on its button while it runs.
on("migration.progress", (data) => {
  if (!migration.running || !data || typeof data.stage !== "string") return;
  migration.stage = data.stage;
  if (importNodes.run) importNodes.run.textContent = runLabel();
});

on("settings.changed", () => reload());
on("update.changed", async () => {
  if (updater.checking) return;
  await loadUpdate();
  render();
});
on("extensions.changed", async () => {
  if (extensions.list === null || extensions.loading) return;
  await loadExtensions();
  render();
});

try {
  appInfo = await call("app.info");
} catch {
  appInfo = null;
}
await loadUpdate();
await loadDefaultBrowser();
await loadAdblockLists();
await reload();
// Opened from the browser's question after a crash: the report at once,
// and the address names the section the page shows.
if (info.section === REPORT_SECTION) {
  history.replaceState(null, "", "#about");
  openReport("crash");
}
window.addEventListener("focus", () => refreshDefaultBrowser());
document.addEventListener("visibilitychange", () => refreshDefaultBrowser());
