// velocity://settings
import { call, on, send } from "../lib/bridge.js";
import { debounce, h, icon, mount } from "../lib/dom.js";
import { t, has, lang } from "../lib/i18n.js";
import { VOT } from "../lib/recommended.js";
import {
  initPage,
  sidebar,
  section,
  row,
  toggle,
  select,
  segmented,
  confirmDialog,
  emptyState,
  notice,
  showError,
  toast,
  openUrl,
} from "../lib/page.js";

const info = await initPage("page.settings");

const SECTIONS = ["general", "appearance", "tabs", "downloads", "privacy", "extensions", "import", "advanced", "about"];
let current = SECTIONS.includes(info.section) ? info.section : "general";
let data = null;
let query = "";

const main = h("div.content");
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
    { id: "about", icon: "zap", label: t("set.nav.about") },
  ],
  current,
  (id) => showSection(id)
);

const searchInput = h("input.input", {
  type: "search",
  spellcheck: false,
  placeholder: t("set.search_placeholder"),
  attrs: { "aria-label": t("set.search_placeholder"), "data-action": "search" },
});
const runSearch = debounce(() => {
  const next = searchInput.value.trim();
  if (next === query) return;
  query = next;
  render();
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

const scroller = h("div.main", h("div.settings-bar", h("div.search-box.settings-search", icon("search"), searchInput)), main);
mount(document.getElementById("app"), nav.node, scroller);

function showSection(id) {
  current = id;
  nav.select(id);
  if (query) {
    searchInput.value = "";
    query = "";
  }
  render();
  scroller.scrollTop = 0;
}

/** Saves a setting; says in words what was wrong if it was not taken. */
async function save(key, value) {
  try {
    const result = await call("settings.set", { key, value });
    if (result && result.restart_required) toast(t("set.restart_needed"));
    return true;
  } catch (error) {
    if (error && error.code === "setting_invalid") {
      toast(has(`set.invalid.${key}`) ? t(`set.invalid.${key}`) : t("error.setting_invalid"), "danger");
    } else {
      showError(error);
    }
    return false;
  }
}

async function set(key, value) {
  await save(key, value);
  await reload();
}

const value = (key) => data.values[key];
const bool = (key) => toggle(value(key), (checked) => set(key, checked));
const choice = (key, options) => select(options, value(key), (chosen) => set(key, chosen));

/** A text setting saved on Enter or when the field loses focus. */
function text(key, placeholder, type) {
  const input = h("input.input.wide", { type: type || "text", value: value(key), placeholder: placeholder || "", spellcheck: false });
  const commit = () => {
    if (input.value.trim() !== value(key)) set(key, input.value.trim());
  };
  input.addEventListener("change", commit);
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") input.blur();
  });
  return input;
}

function minutes(key) {
  const input = h("input.input.number", { type: "number", min: 0, max: 1440, value: value(key) });
  input.addEventListener("change", () => {
    const number = Math.min(1440, Math.max(0, Math.round(Number(input.value) || 0)));
    input.value = number;
    set(key, number);
  });
  return h("div.with-unit", input, h("span.unit", { text: t("unit.min") }));
}

/** Words that find a row in the search besides the ones it shows. */
function keywords(node, words) {
  node.dataset.keywords = words;
  return node;
}

/** A row that opens another page of the browser. */
function linkRow(label, description, url, words) {
  const node = h(
    "div.row.clickable.link-row",
    { attrs: { role: "link", tabindex: "0" }, onclick: (event) => openUrl(url, event) },
    h("div.text", h("div.label", { text: label }), description ? h("div.desc", { text: description }) : null),
    h("div.control", icon(url.startsWith("velocity://") ? "chevron-right" : "external"))
  );
  node.addEventListener("keydown", (event) => {
    if (event.key === "Enter") openUrl(url, event);
  });
  return words ? keywords(node, words) : node;
}

// ---- Import from another browser ---------------------------------------------
//
// The host lists the profiles of other browsers it found, each under an id
// of its own making; the page shows names and sends an id back. Nothing is
// read from another browser until the user presses the button.

const migration = {
  /** null until the first search has answered. */
  sources: null,
  searching: false,
  selected: null,
  bookmarks: true,
  history: true,
  // Sign-ins to sites: they go into the engine of ordinary tabs, which a
  // private window does not use.
  cookies: !info.private,
  running: false,
  report: null,
  failure: null,
};

async function findBrowsers() {
  if (migration.searching) return;
  migration.searching = true;
  migration.failure = null;
  render();
  try {
    const answer = await call("migration.sources");
    migration.sources = (answer && answer.sources) || [];
  } catch (error) {
    migration.sources = [];
    migration.failure = error;
  }
  if (!migration.sources.some((source) => source.id === migration.selected)) {
    // The profile used last is offered first: the browser the user lives in.
    const latest = migration.sources.reduce(
      (best, source) => (!best || (source.last_used || 0) > (best.last_used || 0) ? source : best),
      null
    );
    choose(latest);
  }
  migration.searching = false;
  render();
}

/** Picks a profile to import from, with what can be taken from it. */
function choose(source) {
  migration.selected = source ? source.id : null;
  // A browser that encrypts sign-ins for itself gives (almost) none:
  // they are not asked for unless the user wants to try.
  migration.cookies = !info.private && !!source && !source.cookies_app_bound;
}

async function runImport() {
  const source = (migration.sources || []).find((candidate) => candidate.id === migration.selected);
  if (!source || migration.running) return;
  migration.running = true;
  migration.report = null;
  migration.failure = null;
  render();
  try {
    migration.report = await call("migration.run", {
      id: source.id,
      bookmarks: source.bookmarks && migration.bookmarks,
      history: source.history && migration.history,
      cookies: !!source.cookies && migration.cookies && !info.private,
    });
  } catch (error) {
    migration.failure = error;
  }
  migration.running = false;
  render();
}

/** What a failed import says: the words for its code, if there are any. */
function failureText(error) {
  const key = error && error.code ? `error.${error.code}` : "";
  return key && t(key) !== key ? t(key) : (error && error.message) || String(error);
}

const sourceName = (source) => (source.sole ? source.browser : `${source.browser} — ${source.profile}`);

function importReport(report) {
  const lines = [];
  // Each part is imported on its own: one that failed is said so, and the
  // others are reported as usual.
  const failed = [];
  const partFailure = (part, error) => {
    const key = `set.import.part.${error}`;
    const reason = has(key) ? t(key, { browser: report.browser }) : failureText({ code: error });
    failed.push(part);
    lines.push(t(`set.import.part_failed.${part}`, { reason }));
  };
  const marks = report.bookmarks;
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
  const pages = report.history;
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
  const cookies = report.cookies;
  if (cookies) {
    if (cookies.unsupported) {
      lines.push(t("set.import.done.cookies_unsupported"));
    } else if (cookies.error) {
      const key = `set.import.done.${cookies.error}`;
      failed.push("cookies");
      lines.push(has(key) ? t(key, { browser: report.browser }) : t("set.import.done.cookies_failed"));
    } else {
      // "None found" only when there were none; otherwise the reasons say
      // why what was found did not come.
      const found = cookies.imported + cookies.app_bound + cookies.unreadable + cookies.skipped;
      if (cookies.imported > 0) lines.push(t("set.import.done.cookies", { n: cookies.imported }));
      else lines.push(t(found > 0 ? "set.import.done.cookies_not_moved" : "set.import.done.cookies_none"));
      if (cookies.imported === 0 && found > 0) failed.push("cookies");
      if (cookies.app_bound > 0) lines.push(t("set.import.done.cookies_app_bound", { n: cookies.app_bound, browser: report.browser }));
      if (cookies.unreadable > 0) lines.push(t("set.import.done.cookies_unreadable", { n: cookies.unreadable }));
      if (cookies.skipped > 0) lines.push(t("set.import.done.cookies_skipped", { n: cookies.skipped }));
      if (cookies.truncated) lines.push(t("set.import.done.cookies_truncated"));
    }
  }
  return notice(
    failed.length ? "warn" : "ok",
    h(
      "div.import-report",
      h("b", { text: t(failed.length ? "set.import.done_partly" : "set.import.done", { browser: report.browser }) }),
      lines.map((line) => h("div", { text: line })),
      h(
        "div.import-links",
        marks && !marks.error ? h("button.linkish", { text: t("set.import.open_bookmarks"), onclick: (event) => openUrl("velocity://bookmarks", event) }) : null,
        pages && !pages.error ? h("button.linkish", { text: t("set.import.open_history"), onclick: (event) => openUrl("velocity://history", event) }) : null
      )
    )
  );
}

function importView() {
  if (migration.sources === null && !migration.searching) {
    // The first look at this section: see what is there.
    setTimeout(findBrowsers, 0);
  }
  const sources = migration.sources || [];
  const chosen = sources.find((source) => source.id === migration.selected) || null;
  const kindBox = (kind) => {
    const available = !!chosen && chosen[kind] && !(kind === "cookies" && info.private);
    return h(
      "label.check-row",
      { class: available ? "" : "unavailable" },
      h("input.check", {
        type: "checkbox",
        checked: available && migration[kind],
        disabled: !available || migration.running,
        attrs: { "data-kind": kind },
        onchange: (event) => {
          migration[kind] = event.target.checked;
          render();
        },
      }),
      h("span", { text: t(`set.import.kind.${kind}`) }),
      chosen && !available
        ? h("span.muted", {
            text: t(
              kind === "bookmarks" && chosen.bookmarks_encrypted
                ? "set.import.kind.bookmarks.encrypted"
                : kind === "cookies" && info.private
                  ? "set.import.kind.cookies.private"
                  : `set.import.kind.${kind}.none`,
              { browser: chosen.browser }
            ),
          })
        : chosen && available && kind === "cookies" && chosen.cookies_app_bound
          ? h("span.muted", { attrs: { "data-note": "app-bound" }, text: t("set.import.kind.cookies.app_bound", { browser: chosen.browser }) })
          : null
    );
  };
  const wanted =
    !!chosen &&
    ((chosen.bookmarks && migration.bookmarks) || (chosen.history && migration.history) || (chosen.cookies && migration.cookies && !info.private));
  let list;
  if (migration.sources === null || migration.searching) {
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
      h("div.group.import-kinds", kindBox("bookmarks"), kindBox("history"), kindBox("cookies")),
    ];
  }
  return [
    section(
      t("set.import"),
      h("p.section-note", { text: t("set.import.note") }),
      list,
      h(
        "div.import-actions",
        h("button.btn.primary", {
          attrs: { "data-action": "import-run" },
          disabled: !wanted || migration.running || migration.searching,
          text: migration.running ? t("set.import.running") : t("set.import.run"),
          onclick: runImport,
        }),
        h("button.btn.ghost", {
          attrs: { "data-action": "import-refresh" },
          disabled: migration.searching || migration.running,
          text: t("set.import.refresh"),
          onclick: findBrowsers,
        }),
        migration.running ? h("span.spinner") : null
      ),
      migration.failure ? notice("danger", failureText(migration.failure)) : null,
      migration.report ? importReport(migration.report) : null,
      h("p.section-note", { text: t("set.import.where") }),
      h("p.section-note", { text: t("set.import.file_hint") })
    ),
  ];
}

// ---- Search engine -------------------------------------------------------------
//
// "Custom" needs an address before it can be chosen: picking it shows the
// field, and the choice is saved together with a valid address.

const customSearch = { draft: false, problem: null };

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

function searchEngineRows() {
  const custom = customSearch.draft || value("search_engine") === "custom";
  const engines = [...data.search_engines.map((engine) => [engine.id, engine.name]), ["custom", t("set.search.custom")]];
  const rows = [
    row(
      t("set.search.engine"),
      t("set.search.engine.desc"),
      select(engines, custom ? "custom" : value("search_engine"), (chosen) => {
        customSearch.problem = null;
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
    const input = h("input.input.wide", {
      type: "url",
      value: value("custom_search_url"),
      placeholder: "https://www.google.com/search?q=%s",
      spellcheck: false,
      attrs: { "data-field": "custom-search" },
    });
    const apply = async () => {
      const url = input.value.trim();
      customSearch.problem = customUrlProblem(url);
      if (customSearch.problem) {
        render();
        return;
      }
      const saved = (url === value("custom_search_url") || (await save("custom_search_url", url))) && (value("search_engine") === "custom" || (await save("search_engine", "custom")));
      if (saved) customSearch.draft = false;
      await reload();
      if (saved) toast(t("set.search.custom_saved"), "ok");
    };
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter") apply();
    });
    rows.push(
      h(
        "div.row.stack.sub",
        h("div.text", h("div.label", { text: t("set.search.custom_url") }), h("div.desc", { text: t("set.search.custom_url.desc") })),
        h("div.inline-form", input, h("button.btn.primary", { text: t("common.save"), attrs: { "data-action": "save-custom-search" }, onclick: apply })),
        customSearch.problem ? h("div.field-error", { text: t(customSearch.problem) }) : null
      )
    );
  }
  return rows;
}

// ---- Translation of pages -------------------------------------------------------

const TRANSLATE_LANGUAGES = ["ru", "en", "uk", "be", "kk", "de", "fr", "es", "it", "pt", "pl", "tr", "zh", "ja", "ko", "ar"];

function languageName(code) {
  try {
    const name = new Intl.DisplayNames([lang], { type: "language" }).of(code) || code;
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
                    attrs: { "data-lang": code },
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

// ---- Updates and the browser itself ------------------------------------------
//
// The host checks GitHub for a newer release. The result is shown in "About
// Velocity", as in other browsers: the user can check on demand, turn the
// notices off and (on Windows) install.

const updater = { status: null, checking: false, installing: false, failure: null };
let appInfo = null;

async function loadUpdate() {
  try {
    updater.status = await call("update.state");
  } catch {
    updater.status = null;
  }
}

async function checkUpdate() {
  if (updater.checking || updater.installing) return;
  updater.checking = true;
  updater.failure = null;
  render();
  try {
    updater.status = await call("update.check");
  } catch (error) {
    updater.failure = error;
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
    // On success the browser quits to let the installer run; this call does
    // not return in that case.
    await call("update.install");
  } catch (error) {
    updater.failure = error;
    updater.installing = false;
    render();
  }
}

const REPO = "https://github.com/Roskud/Browser-velocity";

function updateStatus() {
  const s = updater.status || {};
  if (updater.installing) return ["busy", h("span.spinner"), t("about.update.installing")];
  if (updater.checking) return ["busy", h("span.spinner"), t("about.update.checking")];
  if (updater.failure) return ["warn", icon("alert"), t("about.update.failed")];
  if (s.newer) return ["new", icon("download"), t("about.update.available", { version: s.latest || "" })];
  if (s.latest) return ["ok", icon("check"), t("about.update.latest")];
  return ["", icon("info"), t("about.update.unknown")];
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
  const actions = [];
  if (s.newer && s.installable && !updater.checking) {
    actions.push(
      h("button.btn.primary", {
        disabled: updater.installing,
        attrs: { "data-action": "install-update" },
        text: t("about.update.install"),
        onclick: () => installUpdate(),
      })
    );
  }
  if (s.newer && s.url) {
    actions.push(h("button.btn", { text: t("about.update.notes"), onclick: (event) => openUrl(s.url, event) }));
  }
  if (!s.newer || updater.failure) {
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
      h("div.about-logo", icon("zap")),
      h(
        "div.text",
        h("div.about-name", { text: (appInfo && appInfo.name) || "Velocity Browser" }),
        h("div.about-status", { class: kind }, mark, h("span", { text: words })),
        updater.failure ? h("div.desc", { text: failureText(updater.failure) }) : null,
        h("div.desc.about-version", { text: versionLine() }),
        appInfo && appInfo.engine_version ? h("div.desc.about-version", { text: t("about.engine_line", { version: appInfo.engine_version }) }) : null
      ),
      h("div.control.about-actions", actions)
    ),
    t("about.keywords")
  );
  const network = appInfo && has(`about.network.${appInfo.network}`) ? t(`about.network.${appInfo.network}`) : "";
  const fact = (label, text) => h("div.row.detail", h("div.text", h("div.label", { text: label })), h("div.fact-value.selectable", { text: text || "—" }));
  return [
    appInfo && appInfo.restart_pending ? notice("warn", t("set.restart_pending"), h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") })) : null,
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
            fact(t("about.os"), appInfo.os),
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

// ---- Extensions ------------------------------------------------------------------
//
// The recommended extension can be found, installed and switched here; the
// page of extensions does the installing, with its usual checks and question.

const extensions = { list: null, failure: false };

async function loadExtensions() {
  try {
    extensions.list = await call("extensions.list");
    extensions.failure = false;
  } catch {
    extensions.list = null;
    extensions.failure = true;
  }
}

function votControl() {
  const list = extensions.list;
  if (!list) return h("span.muted", { text: extensions.failure ? t("set.ext.unavailable") : t("common.loading") });
  const installed = (list.extensions || []).find((extension) => extension.id === VOT.id);
  if (installed) {
    return toggle(installed.enabled, async (enabled) => {
      try {
        const answer = await call("extensions.set_enabled", { id: VOT.id, enabled });
        if (answer && answer.extensions) extensions.list = answer;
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
    title: list.supported ? "" : t("ext.unsupported"),
    attrs: { "data-action": "install-vot" },
    text: t("ext.recommended.install"),
    onclick: () => send("extensions.suggest", { id: VOT.id }),
  });
}

function extensionsView() {
  if (extensions.list === null && !extensions.failure) loadExtensions().then(render);
  const count = extensions.list ? (extensions.list.extensions || []).length : null;
  return [
    section(
      t("set.ext.translation"),
      h("div.group", keywords(row(t("set.ext.vot"), t("ext.recommended.vot"), votControl()), t("set.ext.vot.keywords")))
    ),
    section(
      t("set.nav.extensions"),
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
  ];
}

// ---- The sections ----------------------------------------------------------------

const views = {
  import: importView,
  about: aboutView,
  extensions: extensionsView,
  general: () => [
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
        row(t("set.homepage"), t("set.homepage.desc"), text("homepage", "https://", "url"), "stack"),
        row(t("set.home_button"), "", bool("show_home_button"))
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
  ],
  appearance: () => [
    section(
      t("set.theme"),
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
          )
        ),
        row(
          t("set.accent"),
          "",
          h(
            "div.swatches",
            data.accents.map((accent) =>
              h("button.swatch", {
                class: accent === value("accent") ? "active" : "",
                title: has(`set.accent.${accent}`) ? t(`set.accent.${accent}`) : accent,
                dataset: { accent },
                onclick: () => set("accent", accent),
              })
            )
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
      t("set.window"),
      h(
        "div.group",
        row(t("set.bookmarks_bar"), "", bool("show_bookmarks_bar")),
        row(t("set.native_frame"), t("set.native_frame.desc"), bool("native_window_frame"))
      )
    ),
  ],
  tabs: () => [
    section(
      t("set.tabs"),
      h(
        "div.group",
        row(t("set.tabs.next_to_current"), "", bool("new_tab_next_to_current")),
        row(t("set.tabs.confirm_close"), "", bool("confirm_close_multiple"))
      )
    ),
    section(
      t("set.memory"),
      h(
        "div.group",
        row(t("set.memory.sleep"), t("set.memory.sleep.desc"), minutes("tab_sleep_minutes")),
        row(t("set.memory.discard"), t("set.memory.discard.desc"), minutes("tab_discard_minutes")),
        row(t("set.memory.preload"), t("set.memory.preload.desc"), bool("preload_new_tab")),
        row(t("set.hw"), t("set.hw.desc"), bool("hardware_acceleration")),
        linkRow(t("page.performance"), t("set.open_performance.desc"), "velocity://performance", t("set.performance.keywords"))
      )
    ),
  ],
  downloads: () => [
    section(
      t("set.downloads"),
      h(
        "div.group",
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("set.downloads.dir") }), h("div.desc", { text: t("set.downloads.dir.desc") })),
          h(
            "div.inline-form",
            text("download_dir", data.download_dir),
            h("button.btn", { attrs: { "data-action": "open-folder" }, text: t("dl.open_folder"), onclick: () => call("downloads.open_dir").catch(showError) })
          )
        ),
        row(t("set.downloads.ask"), "", bool("ask_download_location")),
        row(t("set.downloads.notify"), "", bool("notify_on_download_start")),
        linkRow(t("set.open_downloads"), "", "velocity://downloads")
      )
    ),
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
          row(t("set.notifications"), "", bool("block_notification_requests"))
        )
      ),
      section(
        t("set.forms"),
        h("div.group", row(t("set.passwords"), t("set.passwords.desc"), bool("password_autosave")), row(t("set.autofill"), "", bool("general_autofill")))
      ),
      section(
        t("set.clear"),
        h(
          "div.group",
          h(
            "div.row.stack",
            h("div.text", h("div.label", { text: t("set.clear.label") }), h("div.desc", { text: t("set.clear.note") })),
            h("div.checklist", ["history", "downloads", "cookies", "cache"].map(clearBox))
          ),
          linkRow(t("page.privacy"), t("set.open_privacy.desc"), "velocity://privacy", t("set.privacy.keywords"))
        )
      ),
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
// Every section is built and only the rows that mention what was typed are
// kept, with the words marked. Pages of their own (the proxy manager, data
// import...) are found by a row that leads there.

const SEARCHED = ["general", "appearance", "tabs", "downloads", "privacy", "extensions", "advanced", "about"];

const ELSEWHERE = [
  { label: "page.proxy", desc: "set.find.proxy", url: "velocity://proxy", words: "set.find.proxy.keywords" },
  { label: "set.nav.import", desc: "set.find.import", section: "import", words: "set.find.import.keywords" },
  { label: "page.bookmarks", desc: "", url: "velocity://bookmarks", words: "set.find.bookmarks.keywords" },
  { label: "page.history", desc: "", url: "velocity://history", words: "set.find.history.keywords" },
  { label: "page.profiles", desc: "", url: "velocity://profiles", words: "set.find.profiles.keywords" },
];

const fold = (text) => String(text || "").toLocaleLowerCase().replace(/ё/g, "е");

/** Marks each place `needle` occurs in the text of `node`. */
function highlight(node, needle) {
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
  const texts = [];
  while (walker.nextNode()) texts.push(walker.currentNode);
  for (const textNode of texts) {
    const source = textNode.nodeValue;
    const folded = fold(source);
    let at = folded.indexOf(needle);
    if (at < 0) continue;
    const parts = [];
    let from = 0;
    while (at >= 0) {
      if (at > from) parts.push(document.createTextNode(source.slice(from, at)));
      parts.push(h("mark.found", { text: source.slice(at, at + needle.length) }));
      from = at + needle.length;
      at = folded.indexOf(needle, from);
    }
    if (from < source.length) parts.push(document.createTextNode(source.slice(from)));
    textNode.replaceWith(...parts);
  }
}

/** The section with only its rows that match, or null if none does. */
function filterSection(node, needle) {
  const title = node.querySelector(":scope > h2");
  const titleHit = !!title && fold(title.textContent).includes(needle);
  let found = 0;
  for (const item of [...node.querySelectorAll(".row")]) {
    const words = fold(item.textContent + " " + (item.dataset.keywords || ""));
    if (titleHit || words.includes(needle)) {
      found += 1;
      for (const part of item.querySelectorAll(".label, .desc, .about-name, .check-row span")) highlight(part, needle);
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
  if (title) highlight(title, needle);
  return node;
}

function searchView() {
  const needle = fold(query);
  const found = [];
  for (const id of SEARCHED) {
    const nodes = [views[id]()].flat(4).filter((node) => node instanceof Element && node.matches("section.section"));
    const kept = nodes.map((node) => filterSection(node, needle)).filter(Boolean);
    if (!kept.length) continue;
    found.push(h("div.search-origin", h("button.linkish", { text: t(`set.nav.${id}`), onclick: () => showSection(id) })), kept);
  }
  const elsewhere = ELSEWHERE.filter((item) => fold(`${t(item.label)} ${item.desc ? t(item.desc) : ""} ${t(item.words)}`).includes(needle));
  if (elsewhere.length) {
    const rows = elsewhere.map((item) => {
      const node = item.url
        ? linkRow(t(item.label), item.desc ? t(item.desc) : "", item.url)
        : h(
            "div.row.clickable.link-row",
            { onclick: () => showSection(item.section) },
            h("div.text", h("div.label", { text: t(item.label) }), item.desc ? h("div.desc", { text: t(item.desc) }) : null),
            h("div.control", icon("chevron-right"))
          );
      for (const part of node.querySelectorAll(".label, .desc")) highlight(part, needle);
      return node;
    });
    found.push(h("div.search-origin", h("span", { text: t("set.find.elsewhere") })), section("", h("div.group", rows)));
  }
  if (!found.length) return emptyState("search", t("set.find.none", { query }), t("set.find.none.hint"));
  return found;
}

function render() {
  if (!data) return;
  const searching = query.length > 0;
  nav.select(searching ? null : current);
  document.body.classList.toggle("searching", searching);
  mount(
    main,
    h("div.page-header", h("h1", { text: searching ? t("set.find.title") : t(`set.nav.${current}`) })),
    !searching && data.restart_pending && current !== "about"
      ? notice("warn", t("set.restart_pending"), h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") }))
      : null,
    searching ? searchView() : views[current]()
  );
}

async function reload() {
  try {
    data = await call("settings.get");
    render();
  } catch (error) {
    showError(error);
  }
}

on("settings.changed", () => reload());
on("update.changed", async () => {
  await loadUpdate();
  render();
});
on("extensions.changed", async () => {
  if (extensions.list === null) return;
  await loadExtensions();
  render();
});

try {
  appInfo = await call("app.info");
} catch {
  appInfo = null;
}
await loadUpdate();
await reload();
