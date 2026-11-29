// velocity://settings
import { call, on, send } from "../lib/bridge.js";
import { h, mount } from "../lib/dom.js";
import { t } from "../lib/i18n.js";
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

const SECTIONS = ["general", "appearance", "tabs", "downloads", "privacy", "import", "advanced"];
let current = SECTIONS.includes(info.section) ? info.section : "general";
let data = null;

const main = h("div.content");
const nav = sidebar(
  t("page.settings"),
  [
    { id: "general", icon: "settings", label: t("set.nav.general") },
    { id: "appearance", icon: "sun", label: t("set.nav.appearance") },
    { id: "tabs", icon: "tab", label: t("set.nav.tabs") },
    { id: "downloads", icon: "download", label: t("set.nav.downloads") },
    { id: "privacy", icon: "shield", label: t("set.nav.privacy") },
    { id: "import", icon: "upload", label: t("set.nav.import") },
    { id: "advanced", icon: "code", label: t("set.nav.advanced") },
  ],
  current,
  (id) => {
    current = id;
    render();
  }
);
mount(document.getElementById("app"), nav.node, h("div.main", main));

async function set(key, value) {
  try {
    const result = await call("settings.set", { key, value });
    if (result && result.restart_required) toast(t("set.restart_needed"));
  } catch (error) {
    showError(error);
  }
  await reload();
}

const value = (key) => data.values[key];
const bool = (key) => toggle(value(key), (checked) => set(key, checked));
const choice = (key, options) => select(options, value(key), (chosen) => set(key, chosen));

/** A text setting saved on Enter or when the field loses focus. */
function text(key, placeholder, type) {
  const input = h("input.input.wide", { type: type || "text", value: value(key), placeholder: placeholder || "", spellcheck: false });
  const commit = () => {
    if (input.value !== value(key)) set(key, input.value.trim());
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
  return [input, h("span.unit", { text: t("unit.min") })];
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
    migration.selected = migration.sources.length ? migration.sources[0].id : null;
  }
  migration.searching = false;
  render();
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
  const marks = report.bookmarks;
  if (marks) {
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
  if (pages) {
    lines.push(
      pages.imported > 0 || pages.already_present > 0
        ? t("set.import.done.history", { n: pages.imported, known: pages.already_present })
        : t("set.import.done.history_none")
    );
    if (pages.skipped > 0) lines.push(t("set.import.done.history_skipped", { n: pages.skipped }));
    if (pages.truncated) lines.push(t("set.import.done.history_truncated", { limit: pages.limit }));
  }
  return notice(
    "ok",
    h(
      "div.import-report",
      h("b", { text: t("set.import.done", { browser: report.browser }) }),
      lines.map((line) => h("div", { text: line })),
      h(
        "div.import-links",
        marks ? h("button.linkish", { text: t("set.import.open_bookmarks"), onclick: (event) => openUrl("velocity://bookmarks", event) }) : null,
        pages ? h("button.linkish", { text: t("set.import.open_history"), onclick: (event) => openUrl("velocity://history", event) }) : null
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
    const available = !!chosen && chosen[kind];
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
        ? h("span.muted", { text: t(kind === "bookmarks" && chosen.bookmarks_encrypted ? "set.import.kind.bookmarks.encrypted" : `set.import.kind.${kind}.none`) })
        : null
    );
  };
  const wanted = !!chosen && ((chosen.bookmarks && migration.bookmarks) || (chosen.history && migration.history));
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
                migration.selected = source.id;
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
      h("div.group.import-kinds", kindBox("bookmarks"), kindBox("history")),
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

// ---- Updates -----------------------------------------------------------------
//
// The host checks GitHub for a newer release. The result is shown here; the
// user can check on demand, turn the notices off, and (on Windows) install.

const updater = { status: null, checking: false, installing: false, failure: null };

async function loadUpdate() {
  try {
    updater.status = await call("update.state");
  } catch (error) {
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

function updateFailureText(error) {
  const key = error && error.code ? `error.${error.code}` : "";
  return key && t(key) !== key ? t(key) : (error && error.message) || String(error);
}

function updateSection() {
  const s = updater.status || { current: "", newer: false };
  const body = [h("div.group", row(t("set.update.current"), "", h("span.mono", { text: s.current || "–" })))];
  if (updater.checking) {
    body.push(h("p.section-note.update-checking", h("span.spinner"), h("span", { text: " " + t("set.update.checking") })));
  } else if (updater.failure) {
    body.push(notice("warn", t("set.update.failed", { reason: updateFailureText(updater.failure) })));
  } else if (s.newer) {
    const actions = [];
    if (s.installable) {
      actions.push(
        h("button.btn.primary", {
          disabled: updater.installing,
          text: updater.installing ? t("set.update.installing") : t("set.update.install"),
          onclick: () => installUpdate(),
        })
      );
    }
    actions.push(h("button.linkish", { text: t("set.update.notes"), onclick: (event) => openUrl(s.url, event) }));
    body.push(notice("info", t("set.update.available", { version: s.latest || "" }), h("div.update-actions", ...actions)));
  } else if (s.latest) {
    body.push(h("p.section-note", { text: t("set.update.up_to_date") }));
  }
  body.push(h("div.group", row(t("set.update.notify"), t("set.update.notify.desc"), bool("update_notifications_enabled"))));
  body.push(h("button.btn", { disabled: updater.checking, attrs: { "data-action": "check-update" }, text: t("set.update.check"), onclick: () => checkUpdate() }));
  return section(t("set.update"), ...body);
}

const views = {
  import: importView,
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
        row(t("set.homepage"), t("set.homepage.desc"), text("homepage", "velocity://newtab"), "stack"),
        row(t("set.home_button"), "", bool("show_home_button"))
      )
    ),
    section(
      t("set.search"),
      h(
        "div.group",
        row(
          t("set.search.engine"),
          t("set.search.engine.desc"),
          choice("search_engine", [...data.search_engines.map((engine) => [engine.id, engine.name]), ["custom", t("set.search.custom")]])
        ),
        value("search_engine") === "custom"
          ? row(t("set.search.custom_url"), t("set.search.custom_url.desc"), text("custom_search_url", "https://example.com/search?q=%s", "url"), "stack sub")
          : null
      )
    ),
    section(
      t("set.language"),
      h(
        "div.group",
        row(
          t("set.language.ui"),
          t("set.language.desc"),
          choice("language", data.languages.map((code) => [code, t(`set.language.${code}`)]))
        )
      )
    ),
    updateSection(),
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
                title: accent,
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
      h("p.section-note", { text: t("set.memory.note") }),
      h(
        "div.group",
        row(t("set.memory.sleep"), t("set.memory.sleep.desc"), minutes("tab_sleep_minutes")),
        row(t("set.memory.discard"), t("set.memory.discard.desc"), minutes("tab_discard_minutes")),
        row(t("set.memory.preload"), t("set.memory.preload.desc"), bool("preload_new_tab")),
        row(t("set.hw"), t("set.hw.desc"), bool("hardware_acceleration"))
      ),
      h("button.linkish", { text: t("set.open_performance"), onclick: (event) => openUrl("velocity://performance", event) })
    ),
  ],
  downloads: () => [
    section(
      t("set.downloads"),
      h(
        "div.group",
        row(t("set.downloads.dir"), t("set.downloads.dir.desc", { dir: data.download_dir }), text("download_dir", data.download_dir), "stack"),
        row(t("set.downloads.ask"), "", bool("ask_download_location")),
        row(t("set.downloads.notify"), t("set.downloads.notify.desc"), bool("notify_on_download_start"))
      ),
      h(
        "div.row-buttons",
        h("button.btn", { attrs: { "data-action": "open-folder" }, text: t("dl.open_folder"), onclick: () => call("downloads.open_dir").catch(showError) }),
        h("button.linkish", { text: t("set.open_downloads"), onclick: (event) => openUrl("velocity://downloads", event) })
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
          row(t("set.notifications"), t("set.notifications.desc"), bool("block_notification_requests"))
        )
      ),
      section(
        t("set.forms"),
        h("div.group", row(t("set.passwords"), t("set.passwords.desc"), bool("password_autosave")), row(t("set.autofill"), "", bool("general_autofill")))
      ),
      section(
        t("set.clear"),
        h("p.section-note", { text: t("set.clear.note") }),
        h("div.group", h("div.row.stack", h("div.checklist", ["history", "downloads", "cookies", "cache"].map(clearBox))))
      ),
      h("button.linkish", { text: t("set.open_privacy"), onclick: (event) => openUrl("velocity://privacy", event) }),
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

function render() {
  if (!data) return;
  mount(
    main,
    h("div.page-header", h("h1", { text: t(`set.nav.${current}`) })),
    data.restart_pending
      ? notice(
          "warn",
          t("set.restart_pending"),
          h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") })
        )
      : null,
    views[current]()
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
await loadUpdate();
await reload();
