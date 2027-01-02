// Popup document: address-bar palette, menus and bubbles.
//
// One hidden WebView hosts every popup. The host sends `overlay.show` with
// the popup kind; this document renders it, reports the size it needs, and
// the host then places the WebView under its anchor and reveals it.

import { call, send, on } from "../lib/bridge.js";
import { installEditMenu } from "../lib/edit-menu.js";
import { h, icon, mount, favicon } from "../lib/dom.js";
import { t, tn, has, localize, lang } from "../lib/i18n.js";
import { formatBytes, formatMs, relativeTime } from "../lib/format.js";
import { applyUi } from "../lib/appearance.js";
import { routeName, routeText, countryRows, ruleGroups } from "../lib/route.js";
import { fileBadge, finalizing, patchBytes, rateExpiry, reconcileDownloads, retryHandler, stateLine, transferPercent } from "../lib/download-state.js";
import { rankEntries, searchWords } from "../lib/tab-search.js";
import { profileName, profileInitial, profileContrastColor } from "../lib/profile.js";
import { evaluate, convert, formatNumber } from "../lib/smart.js";

/** `text` cut to `limit` characters, with an ellipsis when cut. */
function shorten(text, limit) {
  const chars = Array.from(text.trim());
  return chars.length > limit ? chars.slice(0, limit - 1).join("").trimEnd() + "…" : chars.join("");
}

const popup = document.getElementById("popup");
const START_ALIGNED = new Set(["page_menu", "site_info", "tab_menu", "bookmark_menu", "omnibox_menu", "tab_search"]);
const REDUCED_MOTION = window.matchMedia("(prefers-reduced-motion: reduce)");
let current = null; // { kind, data, limits, cleanup[] }
let generation = 0;

/** Closes the popup. `reason` ("blur", "escape") only goes to the host's log. */
function close(reason) {
  send("overlay.close", { reason: reason || "done" });
}

function runCommand(name) {
  send("command.run", { name });
  close();
}

function openPage(url, disposition) {
  send("tabs.open", { url, disposition: disposition || "foreground" });
  close();
}

/**
 * The words for a failed host call, by its code, as the pages put it (see
 * errorText in lib/page.js). The host's own message is English, and can be
 * an engine's or the system's: it goes to the console, never to the popup.
 */
function errorWords(error) {
  const key = error && error.code ? `error.${error.code}` : "";
  if (key && has(key)) return t(key);
  console.warn("failed:", (error && error.code) || "", (error && error.message) || String(error));
  return t("error.generic");
}

/**
 * Reports the popup's natural size to the host.
 *
 * The popup is measured against the limits the host sent, not against the
 * viewport: this document's window still has the size the previous popup
 * needed, and a popup measured inside that comes out clipped.
 */
function reportSize() {
  if (!current) return;
  const limits = current.limits;
  const maxWidth = Math.max(1, Math.floor(limits.max_width));
  // Limits are fixed for a generation. Apply them before the first layout.
  if (!current.measured || current.measured.fill !== current.fill) {
    popup.style.setProperty("--max-w", maxWidth + "px");
    popup.style.maxHeight = limits.max_height + "px";
    popup.style.width = current.fill ? Math.min(Math.ceil(limits.anchor_width), maxWidth) + "px" : "";
  }
  const rect = popup.getBoundingClientRect();
  const width = Math.max(1, Math.min(Math.ceil(rect.width), maxWidth));
  const height = Math.max(1, Math.min(Math.ceil(rect.height), limits.max_height));
  const previous = current.measured;
  current.measured = { width, height, fill: current.fill };
  if (previous?.width === width && previous.height === height) return;
  send("overlay.resize", { width, height, generation: current.generation });
}

// The CEF host sends translation keys. Older hosts may still supply a
// native caption. Only match complete engine labels, never user text.
const nativeLabels = new Map([
  ["save image as", "save_image_as"],
  ["copy image", "copy_image"],
  ["copy image address", "copy_image_address"],
  ["copy link address", "copy_link_address"],
  ["copy media address", "copy_media_address"],
  ["inspect", "inspect"],
  ["cut", "cut"],
  ["copy", "copy"],
  ["paste", "paste"],
  ["select all", "select_all"],
  ["paste as plain text", "paste_plain"],
  ["undo", "undo"],
  ["redo", "redo"],
  ["delete", "delete"],
  ["back", "back"],
  ["forward", "forward"],
  ["reload", "reload"],
  ["stop", "stop"],
  ["print", "print"],
  ["save as", "save_as"],
  ["save link as", "save_link_as"],
  ["save audio as", "save_audio_as"],
  ["save video as", "save_video_as"],
  ["open audio in new tab", "audio_new_tab"],
  ["open video in new tab", "video_new_tab"],
  ["copy audio address", "copy_audio_address"],
  ["copy video address", "copy_video_address"],
  ["copy video frame", "copy_video_frame"],
  ["view page source", "view_source"],
  ["view frame source", "view_frame_source"],
  ["reload frame", "reload_frame"],
  ["play", "play"],
  ["pause", "pause"],
  ["mute", "mute"],
  ["unmute", "unmute"],
  ["loop", "loop"],
  ["show controls", "controls"],
  ["picture in picture", "picture_in_picture"],
  ["copy link", "copy_link_address"],
  ["copy link location", "copy_link_address"],
  ["copy image location", "copy_image_address"],
  ["inspect element", "inspect"],
  ["paste and match style", "paste_plain"],
  ["open image in new tab", "image_new_tab"],
  ["open link in new tab", "new_tab"],
  ["open link in new window", "new_window"],
  ["open link in private window", "private_window"],
  ["open link in incognito window", "private_window"],
  ["open link", "open_link"],
  ["view source", "view_source"],
  ["save page as", "save_as"],
  ["check spelling", "check_spelling"],
  ["add to dictionary", "add_to_dictionary"],
  ["no spelling suggestions", "no_suggestions"],
]);

function pageLabel(item) {
  const label = item.label || "";
  if (item.id != null && lang !== "en" && !label.startsWith("page_menu.")) {
    const normalized = label.replaceAll("&", "").trim().toLowerCase()
      .replace(/(?:…|\.{3})$/, "").replace(/ in a new tab$/, " in new tab");
    const key = nativeLabels.get(normalized);
    if (key) return t("page_menu." + key);
  }
  return t(label, item.label_params);
}

// ------------------------------------------------------------------ notes --

/**
 * The notes kept from selections ("To notes"), in place of the menu that
 * opened them: the newest first, each with the page it came from; a note
 * is copied, its page opened, or it is deleted.
 */
async function showNotes() {
  if (!current) return;
  const list = h("div.notes-list");
  let shownNotes = [];
  const flashCopied = (button, originalTitle) => {
    clearTimeout(button._copiedTimer);
    button.title = t("sel.copied");
    button.setAttribute("aria-label", t("sel.copied"));
    button.classList.add("active");
    mount(button, icon("check"));
    button._copiedTimer = setTimeout(() => {
      if (!button.isConnected) return;
      button.title = originalTitle;
      button.setAttribute("aria-label", originalTitle);
      button.classList.remove("active");
      mount(button, icon("copy"));
    }, 1500);
  };
  const copyAll = h(
    "button.icon-btn.notes-copy-all",
    {
      title: t("notes.copy_all"),
      disabled: true,
      attrs: { "data-action": "notes-copy-all", "aria-label": t("notes.copy_all") },
      onclick: () => {
        // Each note with the page it came from, oldest last, as plain text.
        const text = shownNotes.map((note) => (note.url ? `${note.text}\n— ${note.title || note.url} (${note.url})` : note.text)).join("\n\n");
        call("selection.copy", { text })
          .then(() => flashCopied(copyAll, t("notes.copy_all")))
          .catch(() => {});
      },
    },
    icon("copy")
  );
  const panel = h(
    "div.notes",
    h("div.notes-head", icon("file"), h("span", { text: t("notes.title") }), copyAll),
    h("div.popup-scroll", list)
  );
  mount(popup, panel);
  const draw = (notes) => {
    shownNotes = notes;
    copyAll.disabled = !notes.length;
    if (!notes.length) {
      mount(list, h("div.notes-empty", { text: t("notes.empty") }));
      reportSize();
      return;
    }
    mount(
      list,
      notes.map((note) => {
        let site = "";
        try {
          site = note.url ? new URL(note.url).host : "";
        } catch {
          site = "";
        }
        const row = h(
          "div.note",
          { dataset: { note: note.id } },
          h("div.note-text", { text: note.text }),
          h(
            "div.note-meta",
            site
              ? h("button.note-source", { title: note.url, onclick: () => openPage(note.url) }, favicon(null, site), h("span", { text: note.title || site }))
              : h("span"),
            h("span.note-time", { text: relativeTime(note.created_at) }),
            (() => {
              const copyBtn = h(
                "button.icon-btn",
                {
                  title: t("sel.copy"),
                  attrs: { "data-action": "note-copy", "aria-label": t("sel.copy") },
                  onclick: () =>
                    call("selection.copy", { text: note.text })
                      .then(() => flashCopied(copyBtn, t("sel.copy")))
                      .catch(() => {}),
                },
                icon("copy")
              );
              return copyBtn;
            })(),
            h(
              "button.icon-btn",
              {
                title: t("common.delete"),
                attrs: { "data-action": "note-delete", "aria-label": t("common.delete") },
                onclick: () =>
                  call("notes.delete", { id: note.id })
                    .then(() => draw(notes.filter((other) => other.id !== note.id)))
                    .catch(() => {}),
              },
              icon("trash")
            )
          )
        );
        return row;
      })
    );
    reportSize();
  };
  try {
    draw(await call("notes.list"));
  } catch (error) {
    mount(list, h("div.notes-empty", { text: errorWords(error) }));
    reportSize();
  }
}

// ------------------------------------------------------------------ menus --

function menuItem(spec) {
  if (spec === "-") return h("div.menu-sep", { attrs: { role: "separator" } });
  if (spec.node) return spec.node;
  if (spec.title) return h("div.menu-title", { text: spec.title });
  const checkable = spec.checked !== undefined;
  const button = h(
    "button.menu-item",
    // `name`: what the row does, for a menu drawn anew to find it again.
    {
      class: [spec.danger ? "danger" : "", checkable ? "checkable" : "", spec.wrapLabel ? "wrap-label" : ""].filter(Boolean).join(" "),
      disabled: !!spec.disabled,
      attrs: {
        role: checkable ? "menuitemcheckbox" : "menuitem",
        "aria-checked": checkable ? String(!!spec.checked) : null,
        "data-action": spec.name || null,
      },
    },
    // Rows without an icon of their own keep the column empty.
    checkable
      ? spec.checked
        ? icon("check", "check-mark")
        : h("span.icon")
      : spec.icon
        ? icon(spec.icon)
        : h("span.icon"),
    h("span.label", { text: spec.label, title: spec.wrapLabel ? spec.label : null }),
    spec.hint ? h("span.hint", { text: spec.hint }) : null
  );
  button.addEventListener("click", () => {
    if (spec.command) runCommand(spec.command);
    else if (spec.action) spec.action();
  });
  return button;
}

function menu(items) {
  return h("div.menu", { attrs: { role: "menu" } }, items.filter(Boolean).map(menuItem));
}

/** A control of the popup that has the keyboard focus, if one has. */
function focusedControl(container) {
  const focused = document.activeElement;
  if (!focused || focused === document.body || !container.contains(focused)) return null;
  return focused.matches("button, input, select, textarea, a[href], [tabindex]") ? focused : null;
}

/**
 * Arrow-key navigation over `.menu-item` / `.suggestion` rows.
 *
 * The selected row is the one marked as such in the document, found again
 * at each key: rows drawn anew (a folder of bookmarks entered, a list
 * redrawn by the host) start again from the top, and Enter never picks a
 * row that is no longer shown. With no rows at all (a menu replaced by an
 * editor), the keys are left to the fields.
 *
 * Enter is the selected row's only while the keyboard is on the rows: a
 * control reached with Tab (a row's own buttons, say) takes Enter as a
 * button does, and the row lit before is no longer lit; an arrow key takes
 * the keyboard back to the rows. With no row lit, the arrows go on from a
 * row that has the focus (reached with Tab, or given it after a question
 * or a removal), which takes Enter as a button does.
 */
function enableRowKeys(container, selector, { focusRows = false } = {}) {
  let rowSeq = 0;
  // A page menu is immutable for its request. Dynamic lists still refresh
  // on every keystroke, including after a folder or editor replaces them.
  const enabled = () => Array.from(container.querySelectorAll(selector)).filter((row) => !row.disabled);
  const rows = focusRows ? enabled() : null;
  const labels = rows?.map((row) => (row.querySelector(".label")?.textContent || "").trim().toLocaleLowerCase(lang));
  let prefix = "";
  let typedAt = 0;
  let selected = null;
  const unselect = () => {
    if (focusRows) {
      selected?.classList.remove("selected");
      selected = null;
      return;
    }
    for (const row of container.querySelectorAll(`${selector}.selected`)) row.classList.remove("selected");
    if (!focusRows) container.removeAttribute("aria-activedescendant");
  };
  const handler = (event) => {
    if (event.defaultPrevented || event.isComposing) return;
    const typeAhead = focusRows && !event.altKey && !event.ctrlKey && !event.metaKey
      && event.key.length === 1 && event.key !== " ";
    if (!typeAhead && !["ArrowDown", "ArrowUp", "Home", "End", "Enter"].includes(event.key)) return;
    // The volume slider uses arrows, Home and End as native range controls.
    // Leave those keys to it instead of scrolling to an unrelated menu row.
    if (event.target instanceof HTMLInputElement && event.target.type === "range") return;
    const list = rows || enabled();
    if (list.length === 0) return;
    const lit = rows ? list.indexOf(selected) : list.findIndex((row) => row.classList.contains("selected"));
    const control = focusedControl(container);
    if (event.key === "Enter") {
      if (focusRows || lit < 0 || (control && control !== list[lit])) return;
      event.preventDefault();
      list[lit].click();
      return;
    }
    event.preventDefault();
    const index = lit >= 0 ? lit : control ? list.indexOf(control) : -1;
    let next;
    if (typeAhead) {
      const key = event.key.toLocaleLowerCase(lang);
      const now = performance.now();
      // Repeating a letter cycles through all commands starting with it.
      prefix = now - typedAt > 700 || prefix === key ? key : prefix + key;
      typedAt = now;
      const start = index < 0 ? 0 : index + (prefix === key ? 1 : 0);
      for (let offset = 0; offset < list.length; offset++) {
        const candidate = (start + offset) % list.length;
        if (labels[candidate].startsWith(prefix)) {
          next = candidate;
          break;
        }
      }
      if (next === undefined) {
        prefix = "";
        return;
      }
    } else {
      prefix = "";
      if (event.key === "Home") next = 0;
      else if (event.key === "End") next = list.length - 1;
      else if (event.key === "ArrowDown") next = (index + 1) % list.length;
      else next = index <= 0 ? list.length - 1 : index - 1;
    }
    if (focusRows && next === lit && control === list[next]) return;
    // Dynamic menus can keep focus on a field while rows change. The
    // static page menu has only actions: focus the selected button so
    // assistive technology announces it and Tab continues from it.
    if (!focusRows && control && control.matches("button, a[href]")) control.blur();
    unselect();
    const target = list[next];
    target.classList.add("selected");
    if (focusRows) {
      selected = target;
      target.focus({ preventScroll: true });
    } else {
      if (!target.id) target.id = `menu-opt-${++rowSeq}`;
      container.setAttribute("aria-activedescendant", target.id);
    }
    target.scrollIntoView({ block: "nearest" });
  };
  const moved = (event) => {
    if (!event.target.classList || !event.target.classList.contains("selected")) unselect();
  };
  window.addEventListener("keydown", handler);
  container.addEventListener("focusin", moved);
  current.cleanup.push(() => {
    window.removeEventListener("keydown", handler);
    container.removeEventListener("focusin", moved);
  });
}

// The popups whose rows are menu rows, driven with the arrow keys: the menus
// and the folders of bookmarks (the bar's folders and its chevron).
const ROW_KEY_KINDS = new Set([
  "main_menu",
  "tab_menu",
  "page_menu",
  "omnibox_menu",
  "bookmark_menu",
  "bookmark_folder",
  "extensions_menu",
  "extension_menu",
]);

/** The bubble that renames a bookmark, moves it to a folder or removes it. */
function bookmarkEditor(bookmark, folders, created) {
  const name = h("input.input", { id: "bm-edit-name", type: "text", value: bookmark.title || "", spellcheck: false });
  // The two folders every profile has are named in the language of the
  // interface; nested folders are indented with no-break spaces, which an
  // option keeps (ordinary ones collapse).
  const folderName = (f) => (f.id === 1 ? t("bm.root.bar") : f.id === 2 ? t("bm.root.other") : f.title);
  const folder = h(
    "select.select",
    { id: "bm-edit-folder" },
    folders.map((f) =>
      h("option", {
        value: String(f.id),
        selected: f.id === bookmark.parent_id,
        text: "\u00a0\u00a0\u00a0".repeat(Math.max(0, f.depth || 0)) + folderName(f),
      })
    )
  );
  const save = () => {
    send("bookmarks.update", { id: bookmark.id, title: name.value, parent_id: Number(folder.value) });
    close();
  };
  name.addEventListener("keydown", (event) => {
    if (event.key === "Enter") save();
  });
  setTimeout(() => {
    name.focus();
    name.select();
  }, 0);
  // The buttons have the size and the style of every other popup's: a plain
  // bordered one for the removal, the filled one for what Enter does.
  return h(
    "div.bubble",
    h("div.bubble-title", icon("star", "filled"), t(created ? "bookmark.added" : "bookmark.edit")),
    h("div.field", h("label", { attrs: { for: "bm-edit-name" }, text: t("bookmark.name") }), name),
    h("div.field", h("label", { attrs: { for: "bm-edit-folder" }, text: t("bookmark.folder") }), folder),
    h(
      "div.bubble-actions",
      h("button.btn.small", {
        attrs: { "data-action": "remove" },
        text: t("bookmark.remove"),
        onclick: () => {
          send("bookmarks.remove", { id: bookmark.id });
          close();
        },
      }),
      h("button.btn.small.primary", { attrs: { "data-action": "done" }, text: t("common.done"), onclick: save })
    )
  );
}

const isMac = false;
const mod = isMac ? "⌘" : "Ctrl+";

// ------------------------------------------------------------- extensions --

const STORE_URL = "https://chromewebstore.google.com/";

/**
 * Why extensions do not run here, as one note - the first reason that
 * applies - or null when they do.
 */
function extensionNote(state) {
  const s = state || {};
  let key = "";
  let warn = false;
  let action = null;
  if (!s.supported) {
    key = "extmenu.note.unsupported";
  } else if (s.held) {
    key = "extmenu.note.held";
    warn = true;
  } else if (!s.running && s.restart_needed) {
    key = "extmenu.note.restart";
    warn = true;
    action = h("button.btn.small.primary", {
      attrs: { "data-action": "restart" },
      text: t("extmenu.restart"),
      onclick: () => send("app.restart"),
    });
  } else if (s.page === "internal") {
    key = "extmenu.note.internal";
  }
  if (!key) return null;
  return h("div.ext-note", { class: warn ? "warn" : "" }, icon(warn ? "alert" : "info"), h("span.text", { text: t(key) }), action);
}

/** Opens the options page of an extension (in a tab of its own). */
function openExtensionOptions(id) {
  send("extensions.open", { id, page: "options" });
  close();
}

/** Asks the host to pin an extension or unpin it; resolves with what it is now. */
async function pinExtension(item) {
  try {
    const answer = await call("extensions.pin", { id: item.id, pinned: !item.pinned });
    return answer && typeof answer.pinned === "boolean" ? answer.pinned : !item.pinned;
  } catch (error) {
    console.warn("extensions.pin", error.code, error.message);
    return !!item.pinned;
  }
}

/**
 * The question before an extension is removed, in place of its rows.
 * `removed()` runs once the host has removed it, `cancel()` on a no; a
 * failure is said in the question's place, and can be tried again.
 */
function removalQuestion(item, removed, cancel) {
  const text = h("div.text", { text: t("ext.remove.title", { name: item.name || item.id }) });
  const ok = h("button.btn.small.danger", { attrs: { "data-action": "remove-ok" }, text: t("ext.remove") });
  // While the host answers the button only looks disabled: a disabled
  // button loses the keyboard focus, which would be on nothing afterwards.
  let asking = false;
  ok.addEventListener("click", async () => {
    if (asking) return;
    asking = true;
    ok.setAttribute("aria-disabled", "true");
    try {
      await call("extensions.remove", { id: item.id });
    } catch (error) {
      console.warn("extensions.remove", error.code, error.message);
      asking = false;
      ok.removeAttribute("aria-disabled");
      text.textContent = t("error.generic");
      text.classList.add("failed");
      if (text.isConnected) reportSize();
      return;
    }
    removed();
  });
  return h(
    "div.ext-confirm",
    { dataset: { extension: item.id } },
    text,
    h(
      "div.ext-confirm-actions",
      h("button.btn.small", { attrs: { "data-action": "remove-cancel" }, text: t("common.cancel"), onclick: cancel }),
      ok
    )
  );
}

/**
 * The actions of one extension, as menu rows: its pages, its place on the
 * toolbar and its removal, and the extensions page - in groups divided by
 * separators when `grouped`. The pages of one that did not start are not
 * there to open (the engine refused it), as on the extensions page.
 */
function extensionActions(item, { pin, remove, grouped }) {
  const stopped = !!item.problem;
  const pages = [
    // The host closes the popup itself and opens the extension's window.
    item.popup
      ? { name: "popup", icon: "window", label: t("ext.popup"), disabled: stopped, action: () => send("extensions.popup", { id: item.id }) }
      : null,
    item.options
      ? { name: "options", icon: "settings", label: t("ext.options"), disabled: stopped, action: () => openExtensionOptions(item.id) }
      : null,
  ].filter(Boolean);
  const own = [
    { name: "pin-row", icon: "pin", label: t(item.pinned ? "extmenu.unpin" : "extmenu.pin"), action: pin },
    { name: "remove-row", icon: "trash", label: t("extmenu.remove"), danger: true, action: remove },
  ];
  // Every way to the extensions page has the puzzle of the toolbar's button;
  // the sliders stand for the extension's own options here.
  const manage = { name: "manage", icon: "puzzle", label: t("extmenu.manage"), command: "open_extensions" };
  if (!grouped) return [...pages, ...own, manage];
  return [...pages, pages.length ? "-" : null, ...own, "-", manage].filter(Boolean);
}

/** Why an extension that did not start does nothing: a warning, in words. */
function problemNote(item) {
  if (!item || !item.problem) return null;
  return h("div.ext-note.warn", icon("alert"), h("span.text", { text: t("ext.problem") }));
}

// ------------------------------------------------------------------ views --

function zoomControls(initial, withFullscreen) {
  const change = async (dir) => {
    const result = await call("tabs.zoom", { dir });
    render(result.zoom);
  };
  const reset = () => change("reset");
  const value = withFullscreen
    ? h("button.value", { title: t("zoom.reset_action"), onclick: reset })
    : h("span.value");
  function render(zoom) {
    value.textContent = Math.round(zoom * 100) + "%";
    if (withFullscreen) value.setAttribute("aria-label", t("zoom.reset_action") + " · " + value.textContent);
  }
  render(initial);
  return h(
    "div.menu-zoom",
    h("span.label", icon("zoom-in"), t("menu.zoom")),
    h("button.icon-btn", { title: t("menu.zoom_out"), attrs: { "aria-label": t("menu.zoom_out") }, onclick: () => change("out") }, icon("minus")),
    value,
    h("button.icon-btn", { title: t("menu.zoom_in"), attrs: { "aria-label": t("menu.zoom_in") }, onclick: () => change("in") }, icon("plus")),
    withFullscreen
      ? h("button.icon-btn", { title: t("menu.fullscreen"), attrs: { "aria-label": t("menu.fullscreen") }, onclick: () => runCommand("toggle_fullscreen") }, icon("fullscreen"))
      : h("button.btn.small", { text: t("zoom.reset"), onclick: reset })
  );
}

// Pick a stable subscription target. The best member is only a preview,
// never a fixed server ID for a site rule.
function siteRoutePicker(choices, preferred, submit) {
  let selected = preferred;
  const label = t("proxy.site.choose");
  const trigger = h("button.btn.small.site-trigger", {
    attrs: { "aria-controls": "site-picker", "aria-expanded": "false" },
    onclick: () => toggle(panel.hidden),
  });
  const search = h("input.input", {
    type: "search", placeholder: t("proxy.site.search"), attrs: { "aria-label": t("proxy.site.search") },
    oninput: render,
  });
  const list = h("div.site-results", { attrs: { role: "group", "aria-label": label } });
  const panel = h("div.site-picker", { id: "site-picker", hidden: true },
    h("div.site-search", icon("search"), search), list);
  const add = h("button.btn.small.primary", {
    attrs: { "data-action": "site-proxy" }, text: t("proxy.site.add"), onclick: () => submit(selected),
  });
  const control = h("div.site-control", h("div.proxy-site-row", trigger, add), panel);

  function caption(item) {
    const emblem = item.code
      ? h("span.country-emblem", { text: item.code, dataset: { code: item.code }, attrs: { "aria-hidden": "true" } })
      : icon(item.target ? "shield-check" : "proxy");
    return [emblem, h("span.site-label", { text: item.name, title: item.name })];
  }
  function update() {
    trigger.replaceChildren(...caption(selected), icon("chevron-down"));
    trigger.setAttribute("aria-label", label + ": " + selected.name);
  }
  function render() {
    const query = search.value.trim().toLowerCase();
    const rows = document.createDocumentFragment();
    for (const item of choices) {
      if (query && ![item.name, item.code, item.title].some(text => text?.toLowerCase().includes(query))) continue;
      const row = h("button.site-choice", {
        attrs: { "aria-pressed": String(item === selected) },
        onclick: () => {
          selected = item;
          update();
          toggle(false);
        },
      }, caption(item),
      item.count ? h("span.site-count", { text: item.count, title: tn("proxy.pool", item.count) }) : null,
      item.ms != null ? h("span.site-ms", { text: formatMs(item.ms) }) : null,
      item === selected ? icon("check") : null);
      rows.append(row);
    }
    if (!rows.childElementCount) rows.append(h("div.bubble-note", { text: t("pm.no_match"), attrs: { role: "status" } }));
    list.replaceChildren(rows);
    list.scrollTop = 0;
    reportSize();
  }
  function toggle(open) {
    panel.hidden = !open;
    add.disabled = open;
    trigger.setAttribute("aria-expanded", String(open));
    if (open) {
      search.value = "";
      render();
      search.focus();
      list.querySelector('[aria-pressed="true"]')?.scrollIntoView({ block: "nearest" });
    } else {
      trigger.focus();
      reportSize();
    }
  }
  control.addEventListener("keydown", event => {
    if (event.isComposing || panel.hidden) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      toggle(false);
    } else if (event.key === "Enter" && event.target === search) {
      event.preventDefault();
      list.querySelector("button")?.click();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const items = [search, ...list.querySelectorAll("button")];
      const index = Math.max(0, items.indexOf(event.target));
      items[(index + (event.key === "ArrowDown" ? 1 : items.length - 1)) % items.length].focus();
    }
  });
  update();
  return control;
}

const views = {
  async main_menu(data) {
    const zoomRow = zoomControls(data.zoom || 1, true);
    const node = menu([
      { icon: "plus", label: t("menu.new_tab"), hint: mod + "T", command: "new_tab" },
      { icon: "window", label: t("menu.new_window"), hint: mod + "N", command: "new_window" },
      { icon: "private", label: t("menu.new_private_window"), hint: mod + "Shift+N", command: "new_private_window" },
      "-",
      { icon: "history", label: t("menu.history"), hint: mod + "H", command: "open_history" },
      { icon: "download", label: t("menu.downloads"), hint: mod + "J", command: "open_downloads" },
      // The notes kept from selections sit with the bookmarks: a button of
      // the row, so the menu is no taller (it must fit a 1366x768 screen).
      {
        node: h(
          "div.menu-split",
          menuItem({ icon: "bookmark", label: t("menu.bookmarks"), hint: mod + "Shift+O", command: "open_bookmarks" }),
          h(
            "button.icon-btn.menu-trail",
            { title: t("menu.notes"), attrs: { "data-action": "notes", "aria-label": t("menu.notes") }, onclick: () => showNotes() },
            icon("file")
          )
        ),
      },
      {
        label: t("menu.bookmarks_bar"),
        hint: mod + "Shift+B",
        checked: !!data.show_bookmarks_bar,
        command: "toggle_bookmarks_bar",
      },
      "-",
      { icon: "proxy", label: t("menu.proxy_manager"), command: "open_proxy_manager" },
      { icon: "shield", label: t("menu.privacy"), command: "open_privacy" },
      { icon: "user", label: t("menu.profiles"), command: "open_profiles" },
      { icon: "puzzle", label: t("menu.extensions"), command: "open_extensions" },
      "-",
      { icon: "search", label: t("menu.find"), hint: mod + "F", command: "find" },
      // The reader view sits with the translation: a button of the row,
      // so the menu is no taller.
      {
        node: h(
          "div.menu-split",
          menuItem({ icon: "globe", label: t("menu.translate"), command: "translate_page", disabled: !data.web_page }),
          h(
            "button.icon-btn.menu-trail",
            {
              title: t("menu.reader") + " (F9)",
              disabled: !data.web_page,
              attrs: { "data-action": "reader", "aria-label": t("menu.reader") },
              onclick: () => runCommand("reader_mode"),
            },
            icon("book")
          )
        ),
      },
      { icon: "printer", label: t("menu.print"), hint: mod + "P", command: "print" },
      { icon: "code", label: t("menu.devtools"), hint: "F12", command: "devtools", disabled: !data.devtools },
      { icon: "trash", label: t("menu.clear_data"), hint: mod + "Shift+Del", command: "clear_browsing_data" },
      "-",
      { icon: "settings", label: t("menu.settings"), command: "open_settings" },
      // "About" is in Settings (its last section): the menu still fits a
      // 1366x768 screen with "Exit" at its end.
      { icon: "power", label: t("menu.exit"), command: "quit" },
    ]);
    // Zoom is a group of its own, ahead of the page tools. (The theme is
    // chosen in Settings, as in other browsers: the menu stays short
    // enough for a 1366x768 screen.)
    // The zoom row goes before "Find" and its group.
    const tools = [...node.children].find((child) => child.textContent.includes(t("menu.find")));
    node.insertBefore(zoomRow, tools);
    node.insertBefore(h("div.menu-sep"), tools);
    node.classList.add("main-menu");
    return node;
  },

  /**
   * The header of a link preview (Link Peek), lying over the top of its
   * page: the page's title and address, "Open in tab" and "Close". It stays
   * when the keyboard goes into the preview's page.
   */
  peek(data) {
    current.fill = true;
    current.keepOnBlur = true;
    const mark = h("span.peek-mark");
    const title = h("div.peek-title");
    const address = h("div.peek-url");
    const draw = (state) => {
      if (!state || !state.url) return;
      let site = "";
      try {
        site = new URL(state.url).host;
      } catch {
        site = state.url;
      }
      mount(mark, state.loading ? h("span.spinner") : state.favicon ? favicon(state.favicon, site) : icon("eye"));
      title.textContent = state.title || state.url;
      address.textContent = state.url;
      address.title = state.url;
    };
    draw(data);
    current.cleanup.push(on("peek.state", draw));
    return h(
      "div.peek-head",
      { attrs: { role: "toolbar", "aria-label": t("peek.title") } },
      mark,
      h("div.peek-text", title, address),
      (() => {
        const size = h("button.icon-btn.peek-size", { attrs: { "data-action": "peek-size" }, onclick: () => send("peek.toggle_size") });
        const drawSize = (state) => {
          const big = !!(state && state.expanded);
          size.title = t(big ? "peek.shrink" : "peek.expand");
          size.setAttribute("aria-label", size.title);
          mount(size, icon(big ? "win-restore" : "win-maximize"));
        };
        drawSize(data);
        current.cleanup.push(on("peek.state", drawSize));
        return size;
      })(),
      h(
        "button.btn.peek-open",
        { attrs: { "data-action": "peek-open" }, onclick: () => send("peek.open_tab") },
        icon("external"),
        h("span", { text: t("peek.open_tab") })
      ),
      h("button.icon-btn.peek-close", { title: t("peek.close"), attrs: { "data-action": "peek-close", "aria-label": t("peek.close") }, onclick: () => close("button") }, icon("close"))
    );
  },

  /**
   * The bar of a selection (Smart Selection): copy, search, translate, to
   * notes - and, when the text is a sum or a quantity, its value or the
   * quantity in other units, a click copying them.
   */
  selection_translation() {
    const mine = current;
    const answer = h("div.sel-translation", { attrs: { "aria-live": "polite" } });
    const draw = (...nodes) => {
      if (current !== mine) return;
      mount(answer, ...nodes);
      reportSize();
    };
    const translate = async () => {
      draw(h("span.sel-wait", h("span.spinner"), t("sel.translating")));
      try {
        const result = await call("selection.translate_menu", { generation: mine.generation });
        draw(
          h("div.sel-translation-text", { text: result.text }),
          result.truncated ? h("div.hint", { text: t("sel.translation_partial") }) : null,
          h("button.btn.ghost.sel-small", { text: t("sel.copy"), onclick: async (event) => {
            const button = event.currentTarget;
            try {
              await call("selection.copy", { text: result.text });
              if (current === mine) button.textContent = t("sel.copied");
            } catch (error) {
              if (current === mine) button.title = errorWords(error);
            }
          } })
        );
      } catch (error) {
        draw(h("span", { text: errorWords(error) }), h("button.btn.small", { text: t("sel.translation_retry"), onclick: translate }));
      }
    };
    translate();
    return h("div.menu.sel-context-translation", answer);
  },

  selection(data) {
    const text = String(data.text || "").trim();
    if (!text) return null;
    const mine = current;
    let translating = false;
    const locale = lang;
    const answer = h("div.sel-answer");
    const say = (content, kind) => {
      if (current !== mine) return;
      mount(answer, content);
      answer.className = "sel-answer" + (kind ? " " + kind : "");
      reportSize();
    };
    const copyValue = (value) => {
      call("selection.copy", { text: value })
        .then(() => say(h("span", { text: t("sel.copied") }), "ok"))
        .catch((error) => say(h("span", { text: errorWords(error) }), "bad"));
    };
    const chips = [];
    const value = Object.prototype.hasOwnProperty.call(data, "math") ? data.math : evaluate(text);
    if (value !== null && value !== undefined) {
      const shown = formatNumber(value, locale);
      chips.push(
        h(
          "button.sel-chip",
          { title: t("sel.copy_value"), attrs: { "data-action": "sel-calc" }, onclick: () => copyValue(String(Number(value.toPrecision(12)))) },
          h("span.sel-eq", { text: "=" }),
          h("span", { text: shown })
        )
      );
    }
    // A sum of money: converted into the user's currency when asked (the
    // rates are fetched then, not for every selection).
    const money = data.money;
    if (money && data.currency && money.currency !== data.currency) {
      const chip = h(
        "button.sel-chip",
        { title: t("sel.convert_money", { currency: data.currency }), attrs: { "data-action": "sel-money" } },
        h("span.sel-eq", { text: "→" }),
        h("span", { text: data.currency })
      );
      chip.addEventListener("click", () => {
        if (chip.dataset.value) return copyValue(chip.dataset.value);
        chip.disabled = true;
        call("selection.currency", { amount: money.amount, currency: money.currency })
          .then((result) => {
            const shown = `${formatNumber(Number(result.value.toFixed(2)), locale)} ${result.currency}`;
            chip.dataset.value = shown;
            chip.title = t("sel.copy_value");
            mount(chip, h("span.sel-eq", { text: "≈" }), h("span", { text: shown }));
            reportSize();
          })
          .catch((error) => say(h("span", { text: errorWords(error) }), "bad"))
          .finally(() => (chip.disabled = false));
      });
      chips.push(chip);
    }
    const link = data.link;
    if (link) {
      chips.push(
        h(
          "button.sel-chip.sel-open",
          { title: link, attrs: { "data-action": "sel-open-link" }, onclick: () => openPage(link) },
          icon("external"),
          h("span", { text: t("sel.open_link") })
        )
      );
    }
    const unitResults = Array.isArray(data.units)
      ? data.units.map((u) => ({
          value: u.value,
          unit: u.unit,
          text: `${formatNumber(Number(u.value.toPrecision(6)), locale)} ${u.symbol}`,
        }))
      : convert(text, locale);
    for (const result of unitResults.slice(0, 2)) {
      chips.push(
        h(
          "button.sel-chip",
          { title: t("sel.copy_value"), attrs: { "data-action": "sel-unit" }, onclick: () => copyValue(result.text) },
          h("span.sel-eq", { text: "≈" }),
          h("span", { text: result.text })
        )
      );
    }
    const action = (name, iconName, label, run) =>
      h("button.sel-btn", { title: label, attrs: { "data-action": name, "aria-label": label }, onclick: run }, icon(iconName), h("span", { text: label }));
    const bar = h(
      "div.sel-bar",
      { attrs: { role: "toolbar", "aria-label": t("sel.title") } },
      chips,
      chips.length ? h("span.sel-sep") : null,
      action("sel-copy", "copy", t("sel.copy"), () => {
        call("selection.copy", { text })
          .then(() => {
            if (current === mine) close("done");
          })
          .catch((error) => say(h("span", { text: errorWords(error) }), "bad"));
      }),
      action("sel-search", "search", t("sel.search", { engine: data.engine || "" }), () => send("selection.search", { text })),
      action("sel-translate", "globe", t("sel.translate"), async (event) => {
        if (current !== mine || translating) return;
        const button = event.currentTarget;
        translating = true;
        // Keep keyboard focus while suppressing repeated activations.
        button.setAttribute("aria-disabled", "true");
        try {
          say(h("span.sel-wait", h("span.spinner"), h("span", { text: t("sel.translating") })));
          const result = await call("selection.translate", { text });
          if (current !== mine) return;
          say(
            h(
              "div.sel-translation",
              h("div.sel-translation-text", { text: result.text }),
              result.truncated ? h("div.hint", { text: t("sel.translation_partial") }) : null,
              h("button.btn.ghost.sel-small", { attrs: { "data-action": "sel-copy-translation" }, onclick: () => copyValue(result.text) }, icon("copy"), h("span", { text: t("sel.copy") }))
            )
          );
        } catch (error) {
          if (current === mine) say(h("span", { text: errorWords(error) }), "bad");
        } finally {
          translating = false;
          button.removeAttribute("aria-disabled");
        }
      }),
      action("sel-note", "bookmark", t("sel.note"), () => {
        call("selection.note", { text })
          .then(() =>
            say(
              h(
                "span.sel-noted",
                h("span", { text: t("sel.noted") }),
                h("button.sel-link", { attrs: { "data-action": "sel-open-notes" }, onclick: () => showNotes() }, t("sel.open_notes"))
              ),
              "ok"
            )
          )
          .catch((error) => say(h("span", { text: errorWords(error) }), "bad"));
      })
    );
    return h("div.sel", bar, answer);
  },

  /** What a tab under the pointer is: its title, its site, and how it is. */
  tab_card(data) {
    if (!data.id) return null;
    const url = data.url || "";
    let site = data.site || "";
    if (!site && url) {
      // Compatibility with older hosts that supplied the whole address.
      try {
        const parsed = new URL(url);
        if (parsed.protocol === "http:" || parsed.protocol === "https:") site = parsed.host;
      } catch {
        // Never show a malformed address in a hover card.
      }
    }
    const facts = [];
    const fact = (name, text, kind) => facts.push(h(`div.tab-card-fact${kind ? "." + kind : ""}`, icon(name), h("span", { text })));
    if (data.state === "sleeping") fact("moon", t("tabcard.sleeping"));
    if (data.state === "unloaded") fact("moon", t("tabcard.unloaded"));
    if (data.state === "crashed") fact("alert", t("tabcard.crashed"), "warn");
    if (data.unsaved) fact("edit", t("tabcard.unsaved"), "warn");
    if (data.pinned) fact("pin", t("tabcard.pinned"));
    if (data.proxied) fact("proxy", t("tabcard.proxied"), "accent");
    if (data.muted) fact("volume-off", t("tabcard.muted"));
    else if (data.audible) fact("volume", t("tabcard.audible"));
    if (data.blocked > 0) fact("shield", t("tabcard.blocked", { count: data.blocked }));
    if (data.zoom_percent > 0 && data.zoom_percent !== 100) {
      fact("search", t("tabcard.zoom", { percent: data.zoom_percent }));
    }
    if (data.last_active > 0) fact("history", t("tabcard.last_active", { time: relativeTime(data.last_active) }));
    return h(
      "div.tab-card",
      h(
        "div.tab-card-head",
        favicon(data.favicon || null, site || data.title || ""),
        h("div.tab-card-title", { text: data.title || site || t("tab.untitled"), attrs: { dir: "auto" } })
      ),
      site && data.title && site !== data.title ? h("div.tab-card-site", { text: site, attrs: { dir: "ltr" } }) : null,
      facts.length ? h("div.tab-card-facts", facts) : null
    );
  },

  // Rust supplies the exact choices with overlay.show, including the
  // count from the same selector that will close the duplicates.
  tab_menu(tab) {
    if (!tab.id) return null;
    const act = (cmd, args) => () => {
      send(cmd, { id: tab.id, ...args });
      close();
    };
    const owner = current;
    const share = tab.share;
    const message = h("div.menu-status.hidden", { attrs: { role: "alert" } });
    let copying = false;
    const copy = (text) => async () => {
      if (copying || current !== owner) return;
      copying = true;
      try {
        if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(text);
        else await call("selection.copy", { text });
        if (current === owner) close();
      } catch {
        if (current !== owner) return;
        copying = false;
        message.textContent = t("error.clipboard_failed");
        message.classList.remove("hidden");
        reportSize();
      }
    };
    const proxyItems = tab.proxies.map((proxy) => ({
      label: proxy.name,
      checked: proxy.checked,
      wrapLabel: true,
      action: act("tabs.set_proxy", { proxy_id: proxy.id }),
    }));
    return menu([
      { icon: "reload", label: t("tab.reload"), hint: mod + "R", action: act("tabs.reload") },
      { icon: "copy", label: t("tab.duplicate"), action: act("tabs.duplicate") },
      share ? { icon: "link", label: t("tab.copy_url"), action: copy(share.url) } : null,
      share?.clean ? { icon: "link", label: t("page_menu.clean_link"), wrapLabel: true, action: copy(share.clean) } : null,
      share?.label ? { icon: "code", label: t("tab.copy_markdown"), action: copy("[" + share.label + "](<" + share.url + ">)") } : null,
      share ? { node: message } : null,
      // The only tab of a window would only move the window.
      tab.can_move ? { icon: "external", label: t("tab.move_to_new_window"), action: act("tabs.move_to_new_window") } : null,
      // The browser's other windows, named by the page they show.
      ...tab.windows.map((other) => ({
        icon: "external",
        label: t("tab.move_to_window", { title: shorten(other.title || t("tab.untitled"), 40) }),
        action: act("tabs.move_to_window", { window: other.id }),
      })),
      tab.windows_more > 0 ? { label: `+${tab.windows_more}…`, disabled: true } : null,
      {
        icon: "pin",
        label: t(tab.pinned ? "tab.unpin" : "tab.pin"),
        action: act("tabs.pin", { pinned: !tab.pinned }),
      },
      {
        icon: tab.muted ? "volume" : "volume-off",
        label: t(tab.muted ? "tab.unmute" : "tab.mute"),
        action: act("tabs.mute", { muted: !tab.muted }),
      },
      tab.web_page && tab.host
        ? {
            icon: tab.site_muted ? "volume" : "volume-off",
            label: t(tab.site_muted ? "tab.unmute_site" : "tab.mute_site"),
            action: act("tabs.mute_site", { muted: !tab.site_muted }),
          }
        : null,
      // A video of a web page in a floating window.
      tab.web_page ? { icon: "window", label: t("tab.pip"), name: "pip", action: act("tabs.pip") } : null,
      // Louder than the page plays it - what volume boosters do elsewhere
      // (they cannot here: the engine gives extensions no tab's sound).
      "-",
      { title: t("tab.volume") },
      (() => {
        let vol = typeof tab.volume === "number" ? Math.max(0, Math.min(300, tab.volume)) : 100;
        let lastNonZero = vol > 0 ? vol : 100;
        let sendTimer = 0;
        let lastSent = vol;
        const flush = () => {
          clearTimeout(sendTimer);
          sendTimer = 0;
          if (lastSent === vol) return;
          lastSent = vol;
          send("tabs.volume", { id: tab.id, percent: vol });
        };
        const muteBtn = h("button.icon-btn", {
          type: "button",
          attrs: { "data-action": "volume-mute", "aria-label": vol === 0 ? t("tab.unmute") : t("tab.mute") },
          title: vol === 0 ? t("tab.unmute") : t("tab.mute"),
        });
        const slider = h("input.menu-volume-slider", {
          type: "range",
          min: "0",
          max: "300",
          step: "5",
          value: String(vol),
          attrs: { "data-action": "volume-slider", "aria-label": t("tab.volume") },
        });
        const valueBtn = h("button.menu-volume-value", {
          type: "button",
          text: `${vol}%`,
          title: t("zoom.reset"),
          attrs: { "data-action": "volume-reset" },
        });
        const sync = (next, immediate) => {
          vol = next;
          if (vol > 0) lastNonZero = vol;
          slider.value = String(vol);
          valueBtn.textContent = `${vol}%`;
          mount(muteBtn, icon(vol === 0 ? "volume-off" : "volume"));
          const label = vol === 0 ? t("tab.unmute") : t("tab.mute");
          muteBtn.title = label;
          muteBtn.setAttribute("aria-label", label);
          if (immediate) flush();
          else if (!sendTimer) sendTimer = setTimeout(flush, 60);
        };
        mount(muteBtn, icon(vol === 0 ? "volume-off" : "volume"));
        muteBtn.addEventListener("click", () => sync(vol === 0 ? lastNonZero : 0, true));
        valueBtn.addEventListener("click", () => sync(100, true));
        slider.addEventListener("input", () => {
          let v = Number(slider.value);
          // Gentle magnetic snap around 100% so returning to normal is effortless.
          if (v >= 95 && v <= 105) v = 100;
          sync(v, false);
        });
        slider.addEventListener("change", () => {
          let v = Number(slider.value);
          if (v >= 95 && v <= 105) v = 100;
          sync(v, true);
        });
        // The menu closing in the middle of a drag keeps the level it was
        // left at.
        current.cleanup.push(flush);
        return { node: h("div.menu-volume", muteBtn, slider, valueBtn) };
      })(),
      proxyItems.length ? "-" : null,
      proxyItems.length ? { title: t("tab.proxy_for_tab") } : null,
      proxyItems.length
        ? {
            label: t("tab.proxy_default"),
            checked: tab.default_proxy,
            action: act("tabs.set_proxy", { proxy_id: null }),
          }
        : null,
      ...proxyItems,
      tab.proxies_more > 0
        ? {
            icon: "proxy",
            label: t("proxy.more_in_manager", { n: tab.proxies_more }),
            action: () => openPage("velocity://proxy"),
          }
        : null,
      "-",
      { icon: "close", label: t("tab.close"), hint: mod + "W", action: act("tabs.close") },
      { label: t("tab.close_others"), action: act("tabs.close_others"), disabled: !tab.can_close_others },
      { label: t("tab.close_right"), action: act("tabs.close_right"), disabled: !tab.can_close_right },
      // Pages open more than once: offered only when there are some.
      tab.duplicates ? { label: tn("tab.close_duplicates", tab.duplicates), name: "close-duplicates", action: act("tabs.close_duplicates") } : null,
      "-",
      {
        icon: "history",
        label: t("tab.reopen_closed"),
        hint: mod + "Shift+T",
        command: "reopen_closed_tab",
        disabled: !tab.can_reopen,
      },
    ]);
  },

  // The page's context menu. The host decides what is in it (its own
  // entries first, then the web engine's); a row answers either with one of
  // the host's entries (`custom`, an index) or with an engine command (`id`).
  async page_menu(data) {
    const owner = current;
    let answered = false;
    const choose = (item) => () => {
      if (answered || owner !== current) return;
      answered = true;
      if (item.copy_text) navigator.clipboard?.writeText(item.copy_text).catch(() => {});
      const choice = item.custom != null ? { custom: item.custom } : { id: item.id };
      send("contextmenu.select", { request_id: data.request_id, ...choice });
      send("overlay.close", { reason: "done", kind: "page_menu" });
    };
    const items = (data.items || []).map((item) => {
      if (item.kind === "separator") return "-";
      if (item.kind === "title") return { title: t(item.label, item.label_params) };
      return {
        label: pageLabel(item),
        hint: item.hint || "",
        icon: item.icon || null,
        checked: item.checked == null ? undefined : !!item.checked,
        disabled: item.enabled === false || (item.custom == null && item.id == null),
        wrapLabel: true,
        action: choose(item),
      };
    });
    if (!items.some((item) => item.action && !item.disabled)) {
      items.push(
        { node: h("div.menu-status", { text: t("page_menu.empty"), attrs: { role: "status" } }) },
        { label: t("common.close"), action: () => close() }
      );
    }
    const root = menu(items);
    root.classList.add("page-actions");
    root.setAttribute("aria-label", t("page_menu.menu"));
    return root;
  },

  // The window's tabs, searched by their titles and addresses
  // (Ctrl+Shift+A): typed words narrow the list, the arrows choose, Enter
  // Search over open tabs, recently closed tabs, and browsing history;
  // Enter or a click activates, reopens, or opens the chosen entry, and
  // Delete closes the selected open tab.
  async tab_search() {
    const mine = current;
    const { tabs, active, closed = [], private: isPrivate, search_generation: generation, filters = {} } = await call("tabs.list", { for_search: true });
    if (current !== mine) return null;
    const label = t(isPrivate ? "tab_search.private" : "tab_search.placeholder");
    const box = h("div.menu.tab-search");
    const input = h("input.tab-search-input", {
      attrs: {
        type: "search",
        placeholder: label,
        "aria-label": label,
        role: "combobox",
        "aria-expanded": "true",
        "aria-controls": "tab-search-list",
        "aria-autocomplete": "list",
        spellcheck: "false",
        autocomplete: "off",
      },
    });
    const list = h("div.tab-search-list", { id: "tab-search-list", attrs: { role: "listbox", "aria-label": label } });
    let openEntries = tabs.map((tab) => ({ kind: "open", tab }));
    const closedEntries = closed.map((tab, nth) => ({ kind: "closed", tab, nth }));
    const openById = new Map(openEntries.map(entry => [entry.tab.id, entry]));
    const closedById = new Map(closedEntries.map(entry => [entry.tab.closed_id, entry]));
    let ranked = null;
    let rankRequest = 0;
    let ranking = false;
    let rankBusy = false;
    let savedEntries = [];
    let found = [];
    let options = [];
    let selected = 0;
    let shown = false;
    let querying = false;
    let scope = "all";
    let filterIds = null;
    const groups = [
      ["same_host", "tab_search.same_host"], ["recent", "tab_search.recent"], ["audible", "tab_search.audible"], ["muted", "tab_search.muted"],
      ["pinned", "tab_search.pinned"], ["dormant", "tab_search.dormant"], ["duplicates", "tab_search.duplicates"],
    ].filter(([key]) => filters[key]?.length);
    if (mine.limits.max_width < 390 || (groups.length && !isPrivate)) {
      input.placeholder = t("common.search");
      input.title = label;
    }
    const filter = h("select.select.tab-search-filter", {
      title: t("tab_search.filter"), attrs: { "aria-label": t("tab_search.filter") },
      onchange: () => changeScope("tabs", filter.value),
    }, h("option", { value: "", text: t("tab_search.any") }),
      groups.map(([key, label]) => h("option", { value: key, text: t(label) })));
    const failure = h("div.tab-search-error.hidden", {},
      h("span", { text: t("tab_search.saved_failed"), attrs: { role: "status" } }),
      h("button.search-scope", { text: t("tab_search.retry"), onclick: () => {
        input.focus();
        failure.classList.add("hidden");
        refreshSaved();
        reportSize();
      } }));
    const scopes = h("div.search-scopes", { attrs: { role: "group", "aria-label": t("tab_search.scope") } });
    if (!isPrivate) {
      for (const [value, key] of [["all", "tab_search.all"], ["tabs", "set.tabs"], ["bookmarks", "menu.bookmarks"], ["history", "menu.history"]]) {
        scopes.append(h("button.search-scope", {
          text: t(key), title: t(key), dataset: { scope: value }, attrs: { "aria-pressed": String(value === scope) },
          onclick: () => changeScope(value, ""),
        }));
      }
    }
    const confirmation = h("div.search-confirm", { hidden: true, attrs: { role: "group", "aria-label": t("tab_search.confirm_clear") } });
    if (!isPrivate && closedEntries.length) {
      function finishClear() {
        confirmation.hidden = true;
        scopes.hidden = false;
        input.focus({ preventScroll: true });
        reportSize();
      }
      const cancel = h("button.btn.small", { text: t("common.cancel"), onclick: finishClear });
      const clearClosedBtn = h("button.search-clear", {
        title: t("tab_search.clear_closed"),
        attrs: { "aria-label": t("tab_search.clear_closed") },
        dataset: { action: "clear-closed" },
        onclick: () => {
          scopes.hidden = true;
          confirmation.hidden = false;
          cancel.focus({ preventScroll: true });
          reportSize();
        },
      }, icon("trash"));
      const confirm = h("button.btn.small.danger", {
        text: t("common.delete"),
        dataset: { action: "confirm-clear-closed" },
        onclick: () => {
          if (current !== mine || confirmation.hidden || !closedEntries.length) return;
          send("tabs.clear_closed");
          closedEntries.length = 0;
          closedById.clear();
          clearClosedBtn.remove();
          finishClear();
          resetResults();
        },
      });
      confirmation.append(h("span", { text: t("tab_search.confirm_clear") }), confirm, cancel);
      confirmation.addEventListener("keydown", event => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          finishClear();
        }
      });
      // Moving back to the search field abandons the destructive action.
      input.addEventListener("focus", () => { if (!confirmation.hidden) finishClear(); });
      scopes.append(clearClosedBtn);
    }
    function changeScope(value, key) {
      input.focus();
      if (value === scope && !filterIds && !key) return;
      scope = value;
      filter.value = key;
      filter.title = key ? filter.selectedOptions[0].text : t("tab_search.filter");
      filterIds = key ? new Set(filters[key]) : null;
      for (const button of scopes.querySelectorAll("[data-scope]")) button.setAttribute("aria-pressed", String(button.dataset.scope === scope));
      resetResults();
    }
    function closeResult(entry) {
      if (current !== mine || ranking || !openById.delete(entry.tab.id)) return;
      send("tabs.close", { id: entry.tab.id });
      openEntries = openEntries.filter((other) => other !== entry);
      draw();
      input.focus({ preventScroll: true });
    }
    const pick = (entry, event) => {
      if (!entry || current !== mine || ranking) return;
      if (entry.kind === "open") {
        send("tabs.activate", { id: entry.tab.id });
        close();
      } else if (entry.kind === "closed") {
        const id = entry.tab.closed_id;
        send("tabs.reopen_closed", id == null ? { nth: entry.nth } : { closed_id: id });
        close();
      } else {
        openPage(entry.item.url, event && event.ctrlKey ? "background" : "foreground");
      }
    };
    // A popup owns an immutable snapshot. Reuse its buttons and listeners
    // while filtering, without retaining results from previous history queries.
    const buttons = new WeakMap();
    const fields = new WeakMap();
    const domain = (url) => {
      try {
        const parsed = new URL(url);
        return ["https:", "http:"].includes(parsed.protocol) ? parsed.hostname : "";
      } catch {
        return "";
      }
    };
    const row = (entry) => {
      if (buttons.has(entry)) return buttons.get(entry);
      const data = entry.item || entry.tab;
      const isCurrent = entry.kind === "open" && data.id !== undefined && data.id === active;
      const hintText = isCurrent ? t("tab_search.current") : data.host || (data.title && data.url ? domain(data.url) : "");
      const lead =
        entry.kind === "open"
          ? favicon(null, data.title || data.url)
          : entry.kind === "closed"
            ? icon("history")
            : entry.kind === "bookmark" ? icon("bookmark") : favicon(data.favicon, data.title || data.url);
      const button = h(
        "button.menu-item",
        {
          title: data.url || "",
          attrs: { role: "option", tabindex: "-1" },
        },
        lead,
        h("span.label", { text: data.title || data.url || t("tab.untitled") }),
        hintText ? h("span.hint", { class: isCurrent ? "current" : "", text: hintText }) : null
      );
      button.addEventListener("click", (event) => pick(entry, event));
      if (entry.item || entry.kind === "open") {
        button.addEventListener("auxclick", (event) => {
          if (event.button !== 1 || current !== mine || ranking) return;
          event.preventDefault();
          if (entry.kind === "open") closeResult(entry);
          else openPage(entry.item.url, "background");
        });
      }
      buttons.set(entry, button);
      return button;
    };
    const position = h("span.search-position");
    const shortcuts = mine.limits.max_height >= 280 && mine.limits.max_width >= 390
      ? h("div.search-shortcuts", { attrs: { "aria-hidden": "true" } },
          h("kbd", { text: "↑" }), h("kbd", { text: "↓" }), h("span", { text: t("tab_search.choose") }),
          h("kbd", { text: "Enter" }), h("span", { text: t("common.open") }), position)
      : null;
    function showPosition() {
      if (!shortcuts) return;
      position.textContent = found.length ? (selected + 1) + " / " + found.length : "";
    }
    const selectOption = (index) => {
      if (index === selected || !options[index]) return;
      const previous = options[selected];
      previous.classList.remove("selected");
      previous.setAttribute("aria-selected", "false");
      selected = index;
      showPosition();
      const next = options[index];
      next.classList.add("selected");
      next.setAttribute("aria-selected", "true");
      input.setAttribute("aria-activedescendant", next.id);
      next.scrollIntoView({ block: "nearest" });
    };
    let loadingTimer;
    mine.cleanup.push(() => clearTimeout(loadingTimer));
    function reflectBusy() {
      const busy = ranking || (querying && scope !== "tabs");
      list.setAttribute("aria-busy", String(busy));
      clearTimeout(loadingTimer);
      const empty = list.querySelector(".empty");
      if (!empty) return;
      if (!busy) {
        empty.textContent = t("tab_search.none");
        return;
      }
      loadingTimer = setTimeout(() => {
        if (current === mine && empty.isConnected) empty.textContent = t("tab_search.loading");
      }, 180);
    }
    const draw = (appendSaved = false) => {
      if (ranking) return;
      const words = ranked ? [] : searchWords(input.value);
      // The host ranks and limits history before attaching icons.
      // A late history reply only extends the local results. Keep their DOM
      // and the user's scroll position, even when selection is off screen.
      const start = appendSaved ? found.length : 0;
      if (start) {
        if (!savedEntries.length) return;
        found.push(...savedEntries);
      } else {
        const local = scope === "all" || scope === "tabs";
        // Filter IDs are in host order (including most-recent-first).
        // With a text query the host's relevance order takes priority.
        let openMatches = [];
        if (local && ranked) {
          for (const id of ranked.open) {
            if (filterIds && !filterIds.has(id)) continue;
            const entry = openById.get(id);
            if (entry) openMatches.push(entry);
          }
        } else if (local) {
          const candidates = filterIds ? Array.from(filterIds, id => openById.get(id)).filter(Boolean) : openEntries;
          openMatches = rankEntries(candidates, words, fields);
        }
        const closedMatches = !local || filterIds ? [] : ranked
          ? ranked.closed.map(id => closedById.get(id)).filter(Boolean)
          : rankEntries(closedEntries, words, fields);
        found = [...openMatches, ...closedMatches, ...savedEntries];
      }
      selected = Math.min(selected, Math.max(0, found.length - 1));
      showPosition();
      const next = found.slice(start).map(row);
      const unchanged = !start && next.length > 0 && next.length === options.length &&
        next.every((button, index) => button === options[index]);
      if (start) options.push(...next);
      else options = next;
      next.forEach((button, offset) => {
        const index = start + offset;
        if (!unchanged) button.id = `tab-search-opt-${index}`;
        if (button.getAttribute("aria-selected") !== String(index === selected)) {
          button.classList.toggle("selected", index === selected);
          button.setAttribute("aria-selected", String(index === selected));
        }
      });
      if (!found.length) {
        input.removeAttribute("aria-activedescendant");
        mount(list, h("div.empty", { text: t("tab_search.none"), attrs: { role: "status" } }));
      } else if (!unchanged) {
        const rows = [];
        next.forEach((button, offset) => {
          const index = start + offset;
          const entry = found[index];
          const prev = index > 0 ? found[index - 1] : null;
          if (entry.kind === "closed" && (!prev || prev.kind !== "closed")) {
            rows.push(h("div.menu-title", { text: t("tab_search.closed"), attrs: { role: "presentation" } }));
          } else if (entry.kind === "bookmark" && prev?.kind !== "bookmark") {
            rows.push(h("div.menu-title", { text: t("menu.bookmarks"), attrs: { role: "presentation" } }));
          } else if (entry.kind === "history" && (!prev || prev.kind !== "history")) {
            rows.push(h("div.menu-title", { text: t("menu.history"), attrs: { role: "presentation" } }));
          }
          rows.push(button);
        });
        if (start) list.append(...rows);
        else mount(list, rows);
      }
      if (!start && found.length) {
        input.setAttribute("aria-activedescendant", `tab-search-opt-${selected}`);
        options[selected].scrollIntoView({ block: "nearest" });
      }
      if (!found.length) reflectBusy();
      if (shown && current === mine && !unchanged) reportSize();
    };
    const refreshSaved = async () => {
      if (isPrivate || scope === "tabs" || querying || current !== mine) return;
      const q = input.value.trim();
      const source = scope;
      if (!q && source === "all") return;
      querying = true;
      reflectBusy();
      let failed = false;
      let visits = [];
      try {
        const reply = await call("history.query", { text: q, limit: 30, scope: source, grouped_icons: true });
        visits = Array.isArray(reply) ? reply : reply?.items || [];
        if (reply?.icons) {
          for (const item of visits) item.favicon = Object.hasOwn(reply.icons, item.host) ? reply.icons[item.host] : null;
        }
      } catch (error) {
        failed = true;
        console.warn("History search failed", error?.code);
      } finally {
        querying = false;
      }
      if (current !== mine || composing) return;
      // Only the latest text needs another database query after a burst.
      reflectBusy();
      if (source !== scope || q !== input.value.trim()) return refreshSaved();
      if (failed) {
        failure.classList.remove("hidden");
        reportSize();
        return;
      }
      if (!visits.length) return;
      savedEntries = visits.map(item => ({ kind: item.bookmark ? "bookmark" : "history", item }));
      draw(true);
    };
    async function refreshRank() {
      if (rankBusy || !ranking) return;
      rankBusy = true;
      const request = rankRequest;
      let reply = null;
      try {
        reply = await call("tabs.list", { for_search: true, search_generation: generation, query: input.value });
      } catch {
        // The snapshot is also sufficient for the old local scorer.
      } finally {
        rankBusy = false;
      }
      if (current !== mine) return;
      if (request !== rankRequest) return refreshRank();
      ranked = Array.isArray(reply?.open) && Array.isArray(reply?.closed) ? reply : null;
      list.inert = ranking = false;
      reflectBusy();
      draw();
    }
    function resetResults() {
      selected = 0;
      savedEntries = [];
      ranked = null;
      ++rankRequest;
      list.inert = ranking = generation != null && !!input.value.trim() && (scope === "all" || scope === "tabs");
      failure.classList.add("hidden");
      reflectBusy();
      if (ranking) {
        input.removeAttribute("aria-activedescendant");
        refreshRank();
      } else draw();
      refreshSaved();
    }
    let composing = false;
    let committed = null;
    input.addEventListener("compositionstart", () => {
      composing = true;
      ++rankRequest;
      list.inert = true;
      ranking = false;
      input.removeAttribute("aria-activedescendant");
    });
    input.addEventListener("compositionend", () => {
      composing = false;
      committed = input.value;
      resetResults();
    });
    input.addEventListener("input", (event) => {
      if (composing || event.isComposing) return;
      // Some IMEs emit a final input with the same committed value.
      const duplicate = input.value === committed;
      committed = null;
      if (!duplicate) resetResults();
    });
    input.addEventListener("keydown", (event) => {
      if (event.isComposing || composing) return;
      if ((event.key === "PageUp" || event.key === "PageDown") &&
          (event.ctrlKey || event.altKey || event.metaKey || event.shiftKey)) return;
      // Immediate keyboard actions must use the current text even if a
      // worker reply has not arrived yet.
      if (ranking && ["ArrowDown", "ArrowUp", "PageUp", "PageDown", "Home", "End", "Enter", "Delete"].includes(event.key)) {
        ++rankRequest;
        list.inert = ranking = false;
        reflectBusy();
        draw();
      }
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        if (!found.length) return;
        selectOption((selected + (event.key === "ArrowDown" ? 1 : found.length - 1)) % found.length);
      } else if (event.key === "PageDown" || event.key === "PageUp") {
        if (!found.length) return;
        event.preventDefault();
        const page = Math.max(1, Math.floor(list.clientHeight / Math.max(1, options[selected].offsetHeight)) - 1);
        selectOption(event.key === "PageDown" ? Math.min(found.length - 1, selected + page) : Math.max(0, selected - page));
      } else if (event.key === "Home" || event.key === "End") {
        if (!found.length) return;
        event.preventDefault();
        selectOption(event.key === "Home" ? 0 : found.length - 1);
      } else if (event.key === "Enter") {
        event.preventDefault();
        if (event.repeat) return;
        pick(found[selected], event);
      } else if (
        event.key === "Delete" &&
        input.selectionStart === input.value.length &&
        input.selectionEnd === input.value.length
      ) {
        const entry = found[selected];
        if (entry && entry.kind === "open") {
          event.preventDefault();
          if (event.repeat) return;
          closeResult(entry);
        }
      }
    });
    const searchBar = h("div.tab-search-bar", h("div.tab-search-field", icon("search"), input), groups.length ? filter : null);
    mount(box, [searchBar, isPrivate ? null : scopes, confirmation, failure, list, shortcuts]);
    draw();
    shown = true;
    requestAnimationFrame(() => {
      if (current === mine) input.focus();
    });
    return box;
  },

  // A folder of bookmarks as a menu. Folders inside it open in place, with a
  // row that leads back; `skip` leaves out the first bookmarks (those that
  // fit on the bookmarks bar).
  async bookmark_folder(data) {
    const mine = current;
    const box = h("div.menu.bm-menu", { attrs: { role: "menu" } });
    let trail = []; // the folders in the currently shown path
    let shown = false;
    let loading = false;
    const row = (item) => {
      const button = h(
        "button.menu-item",
        {
          title: item.url || item.title || "",
          dataset: { bookmarkId: item.id },
          attrs: { role: "menuitem", "aria-haspopup": item.is_folder ? "menu" : null },
        },
        item.is_folder ? icon("folder") : favicon(item.favicon, item.title || item.url),
        h("span.label", { text: item.title || item.url || "" }),
        item.is_folder ? icon("chevron-right", "into") : null
      );
      button.addEventListener("click", (event) => {
        if (loading) return;
        if (item.is_folder) {
          show(item.id, 0, [...trail, { id: item.id, title: item.title }]);
        } else {
          openPage(item.url, event.ctrlKey ? "background" : "current");
        }
      });
      button.addEventListener("auxclick", (event) => {
        if (!loading && event.button === 1 && !item.is_folder) openPage(item.url, "background");
      });
      return button;
    };
    const show = async (id, offset, nextTrail, more = null, restoreId = null) => {
      if (loading || current !== mine) return;
      loading = true;
      box.setAttribute("aria-busy", "true");
      try {
        const batch = await call("bookmarks.children", { id, offset });
        if (current !== mine) return;
        const buttons = batch.items.map((item) =>
          row({ ...item, favicon: batch.icons?.[item.host] ?? item.favicon })
        );
        box.querySelector(".bm-navigation-error")?.remove();
        if (batch.next_offset != null) {
          const next = h("button.menu-item.bm-next", { attrs: { role: "menuitem" } }, icon("more"),
            h("span.label", { text: t("bookmarks.more") }));
          next.addEventListener("click", () => show(id, batch.next_offset, nextTrail, next));
          buttons.push(next);
        }
        if (more) {
          const selected = more.classList.contains("selected");
          const focused = document.activeElement === more;
          more.replaceWith(...buttons);
          if (selected) {
            popup.removeAttribute("aria-activedescendant");
            buttons[0]?.classList.add("selected");
            buttons[0]?.focus({ preventScroll: true });
          }
          if (focused) buttons[0]?.focus({ preventScroll: true });
          if (selected || focused) buttons[0]?.scrollIntoView({ block: "nearest" });
          reportSize();
          return;
        }
        // A rapid second Enter still addresses the old rows. Commit the
        // new path only when its folder and rows are ready together.
        trail = nextTrail;
        draw(buttons);
        if (restoreId != null) {
          const restored = buttons.find(button => button.dataset.bookmarkId === String(restoreId));
          const target = restored || buttons[0] || box.querySelector(".bm-back");
          target?.focus({ preventScroll: true });
          target?.scrollIntoView({ block: "nearest" });
        }
      } catch (error) {
        if (current !== mine) return;
        box.querySelector(".bm-navigation-error")?.remove();
        const retry = h("button.menu-item", {
          attrs: { role: "menuitem" },
          onclick: () => show(id, offset, nextTrail, more, restoreId),
        }, icon("reload"), h("span.label", { text: t("bookmarks.retry_folder") }));
        box.append(h("div.bm-navigation-error", {},
          h("div.empty", { attrs: { role: "alert" }, text: errorWords(error) }), retry));
        if (shown) {
          reportSize();
          retry.scrollIntoView({ block: "nearest" });
        }
      } finally {
        loading = false;
        box.removeAttribute("aria-busy");
      }
    };
    const draw = (children) => {
      const rows = [];
      if (trail.length) {
        const back = h(
          "button.menu-item.bm-back",
          { attrs: { role: "menuitem", "aria-label": t("bookmarks.back_folder", {
            folder: trail[trail.length - 1].title || t("bookmark.folder"),
          }) } },
          icon("chevron-left"),
          h("span.label", { text: trail[trail.length - 1].title || t("bookmark.folder") })
        );
        back.addEventListener("click", () => goBack(false));
        rows.push(back, h("div.menu-sep"));
      }
      if (children.length === 0) rows.push(h("div.empty", { text: t("bookmarks.folder_empty"), attrs: { role: "status" } }));
      else rows.push(...children);
      if (shown) popup.removeAttribute("aria-activedescendant");
      box.setAttribute("aria-label", trail.at(-1)?.title || t("menu.bookmarks"));
      mount(box, rows);
      box.scrollTop = 0;
      if (shown) reportSize();
    };
    function goBack(restore) {
      if (!trail.length || loading) return;
      const nextTrail = trail.slice(0, -1);
      const parent = nextTrail.at(-1);
      show(parent ? parent.id : data.id, parent ? 0 : data.skip || 0, nextTrail, null,
        restore ? trail.at(-1).id : null);
    }
    const navigate = (event) => {
      if (current !== mine || event.isComposing || event.defaultPrevented ||
          event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
      if (event.key === "ArrowRight") {
        const row = box.querySelector(".menu-item.selected") || focusedControl(box);
        if (row?.getAttribute("aria-haspopup") !== "menu") return;
        event.preventDefault();
        if (!event.repeat && !loading) row.click();
      } else if (event.key === "ArrowLeft" || event.key === "Backspace") {
        event.preventDefault();
        if (!event.repeat) goBack(true);
      }
    };
    await show(data.id, data.skip || 0, []);
    if (current !== mine) return null;
    window.addEventListener("keydown", navigate);
    mine.cleanup.push(() => window.removeEventListener("keydown", navigate));
    shown = true;
    return box;
  },

  // The menu of one bookmark of the bookmarks bar.
  async bookmark_menu(data) {
    const mine = current;
    const item = await call("bookmarks.item", { id: data.id }).catch(() => null);
    if (!item) return null;
    const manage = { icon: "bookmark", label: t("bookmarks.manage"), action: () => openPage("velocity://bookmarks") };
    if (item.is_folder) {
      // A folder is emptied and deleted in the bookmarks manager, where the
      // question about its contents is asked.
      return menu([manage]);
    }
    return menu([
      { icon: "tab", label: t("bookmarks.open_new_tab"), action: () => openPage(item.url, "foreground") },
      { icon: "external", label: t("bookmarks.open_background"), action: () => openPage(item.url, "background") },
      "-",
      {
        icon: "edit",
        label: t("bookmarks.edit"),
        action: async () => {
          const folders = await call("bookmarks.folders");
          // The shared popup may have been dismissed or opened for another
          // menu while this editor was waiting for its folder list.
          if (current !== mine) return;
          mount(popup, bookmarkEditor(item, folders, false));
          reportSize();
        },
      },
      {
        icon: "trash",
        label: t("bookmark.remove"),
        danger: true,
        action: () => {
          send("bookmarks.remove", { id: item.id });
          close();
        },
      },
      "-",
      manage,
    ]);
  },

  async zoom() {
    const state = await call("tabs.zoom", { dir: "none" });
    return h("div.menu", { attrs: { role: "menu" } }, zoomControls(state.zoom, false));
  },

  async bookmark() {
    const [bookmark, folders] = await Promise.all([call("tabs.bookmark"), call("bookmarks.folders")]);
    return bookmarkEditor(bookmark, folders, bookmark.created);
  },

  async proxy() {
    const state = await call("proxy.state", { quick: true });
    const note = h("div.bubble-note.hidden");
    const apply = async (cmd, args) => {
      try {
        const result = await call(cmd, args);
        if (result && (result.restart || result.restart_required)) {
          note.classList.remove("hidden");
          mount(
            note,
            t("proxy.restart_needed"),
            " ",
            h("button.btn.small.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") })
          );
          reportSize();
          return;
        }
        close();
      } catch (error) {
        note.classList.remove("hidden");
        note.textContent = errorWords(error);
        reportSize();
      }
    };
    const option = (label, active, meta, onclick, dotClass) =>
      h(
        "button.proxy-option",
        { class: active ? "active" : "", onclick },
        h("span.dot", { class: dotClass || "" }),
        h("span.name", { text: label }),
        meta ? h("span.meta", { text: meta }) : null
      );
    const { current, favorites, others } = state;
    const statusKey = state.paused
      ? "proxy.tip.paused"
      : { blocked: "proxy.status.blocked", fallback: "proxy.status.fallback", failover: "proxy.status.failover", restart: "proxy.tip.restart" }[state.status];
    // The card names what happens: while a restart is pending, that; with a
    // proxy per site, the rotation and its size; else the route.
    const pool = state.label_kind === "pool";
    const headline =
      state.status === "restart"
        ? t(state.paused ? "proxy.chip.paused" : "proxy.chip.restart")
        : pool
          ? t("proxy.rotation")
          : routeName(state) || t("proxy.direct");
    const detail = pool
      ? tn("proxy.pool", Number(state.pool_size) || 0)
      : current
        ? `${["vless", "hysteria2"].includes(current.kind) ? t("pm.key.kind") : current.kind.toUpperCase()} · ${current.host.includes(":") ? `[${current.host}]` : current.host}:${current.port}`
        : "";
    // The list below chooses the route of every site without a rule of its
    // own; the page in the active tab may have one, and then it is said.
    const page = state.page || {};
    const pageNote = (() => {
      if (page.via === "rule_proxy_missing") return t("proxy.page.rule_proxy_missing");
      if (page.via === "rule_proxy_disabled") return t("proxy.page.rule_proxy_disabled", { name: page.label });
      if (page.via === "rule") {
        if (page.status === "blocked") return t("proxy.page.rule_block");
        if (page.status === "down") return t("proxy.page.rule_down", { name: page.label });
        return page.proxied ? t("proxy.page.rule_proxy", { name: page.label }) : t("proxy.page.rule_direct");
      }
      if (page.via === "local") return t("proxy.page.local");
      if (page.via === "site") return t("proxy.page.site", { name: page.label });
      return "";
    })();
    const rows = [
      option(t("proxy.direct"), state.mode === "direct", "", () => apply("proxy.set_mode", { mode: "direct" })),
      option(t("proxy.system"), state.mode === "system", "", () => apply("proxy.set_mode", { mode: "system" })),
    ];
    if (state.can_rotate) {
      rows.push(
        option(
          t("proxy.rotation"),
          state.mode === "rotation",
          tn("proxy.pool", state.pool_count),
          () => apply("proxy.set_mode", { mode: "rotation" })
        )
      );
    }
    const subscriptionLeft = (proxy) => {
      if (!proxy.expire) return "";
      const ms = proxy.expire * 1000 - Date.now();
      if (ms <= 0) return t("pm.sub.expired");
      const days = Math.floor(ms / 86_400_000);
      const hours = Math.floor((ms % 86_400_000) / 3_600_000);
      return days >= 1 ? t("pm.sub.span_d", { d: days }) : t("pm.sub.span_hm", { h: hours, m: Math.max(1, Math.floor((ms % 3_600_000) / 60_000)) });
    };
    const addProxyOption = (proxy) => {
      const check = proxy.last_check;
      const metaParts = [proxy.favorite ? "★" : "", check && check.country, check && check.ok ? formatMs(check.latency_ms) : "", subscriptionLeft(proxy)].filter(Boolean);
      const meta = metaParts.join(" · ");
      const dot = !check ? "" : check.ok ? "ok" : "danger";
      rows.push(
        option(proxy.name, proxy.selected, meta, () => apply("proxy.activate", { id: proxy.id }), dot)
      );
    };
    const countries = countryRows(state.countries);
    if (countries.length) {
      rows.push(h("div.menu-title", { text: t(countries.some(country => country.provider_pool) ? "pm.countries_and_profiles" : "pm.countries") }));
      for (const group of countries) {
        const meta = group.checking ? t("pm.checking") : group.ms == null ? "" : formatMs(group.ms);
        const button = option(group.name, group.selected, meta,
          () => apply("proxy.activate", { id: group.id, country: group.country }), group.selected ? "ok" : "");
        button.disabled = group.id == null;
        button.dataset.country = group.code;
        if (group.provider_pool) button.setAttribute("data-provider-pool", "");
        button.querySelector(".dot").replaceWith(h("span.country-emblem", group.provider_pool ? icon("proxy") : { text: group.code, dataset: { code: group.code } }));
        if (group.selected) button.append(icon("check"));
        rows.push(button);
      }
      if (favorites.length || others.length) rows.push(h("div.menu-sep"));
    }
    if (favorites.length) {
      rows.push(h("div.menu-title", { text: t("pm.rot.pool.favorites") }));
      for (const proxy of favorites) addProxyOption(proxy);
      if (others.length) rows.push(h("div.menu-sep"));
    }
    for (const proxy of others) addProxyOption(proxy);
    // The site in the active tab: sent through a proxy by a rule of its own
    // in one click, or taken back out of the rules.
    const siteBlock = (() => {
      const site = state.site;
      if (!site || site.bound) return null;
      const groups = ruleGroups(countries);
      const head = h("div.proxy-site-head", icon("globe"), h("span.proxy-site-name", { text: site.site, title: site.host }));
      if (!site.rules_apply) {
        return h("div.proxy-site", head, h("div.bubble-note", { text: t("proxy.site.not_in_mode") }));
      }
      const rule = site.rule;
      if (rule) {
        const match = rule.proxy_pool && groups.find(({ target }) =>
          target.subscription_id === rule.proxy_pool.subscription_id && target.code === rule.proxy_pool.code);
        const words =
          rule.action === "proxy"
            ? t("proxy.site.rule_proxy", { name: match?.name ?? state.rule_name ?? "—" })
            : rule.action === "direct"
              ? t("proxy.site.rule_direct")
              : t("proxy.site.rule_block");
        return h(
          "div.proxy-site",
          head,
          h(
            "div.proxy-site-row",
            h("span.grow.bubble-note", { text: rule.own ? words : `${words} (${rule.pattern})` }),
            rule.own
              ? h("button.btn.small", {
                  attrs: { "data-action": "site-clear" },
                  text: t("proxy.site.remove"),
                  onclick: () => apply("proxy.site_route", { site: site.site }),
                })
              : null
          )
        );
      }
      const available = groups.filter(group => group.id != null && group.count > 0);
      const usable = [...state.choices, ...available];
      if (!usable.length) {
        return h("div.proxy-site", head, h("div.bubble-note", { text: t("proxy.site.no_proxies") }));
      }
      const preferred = available.find(group => group.selected) || usable.find(proxy => proxy.id === current?.id) || usable[0];
      if (available.length || usable.length > 5) {
        return h("div.proxy-site", head, h("div.bubble-note", { text: t("proxy.site.via") }),
          siteRoutePicker(usable, preferred, item => apply("proxy.site_route", {
            site: site.site, ...(item.target ? { proxy_pool: item.target } : { proxy_id: item.id }),
          })));
      }
      const chooser =
        usable.length > 1
          ? h(
              "select.select.small",
              { attrs: { "aria-label": t("proxy.site.choose") } },
              usable.map((proxy) => h("option", { value: String(proxy.id), selected: proxy.id === preferred.id, text: proxy.name }))
            )
          : null;
      return h(
        "div.proxy-site",
        head,
        h("div.bubble-note", { text: chooser ? t("proxy.site.via") : t("proxy.site.via_one", { name: preferred.name }) }),
        h(
          "div.proxy-site-row",
          chooser || h("span.grow"),
          h("button.btn.small.primary", {
            attrs: { "data-action": "site-proxy" },
            text: t("proxy.site.add"),
            onclick: () => apply("proxy.site_route", { site: site.site, proxy_id: chooser ? Number(chooser.value) : preferred.id }),
          })
        )
      );
    })();
    return h(
      "div.bubble.wide",
      h("div.bubble-title", icon("proxy"), t("proxy.title")),
      h(
        "div.proxy-current",
        h("span.dot", { class: state.status === "blocked" ? "danger" : state.status === "ok" ? "ok" : "warn" }),
        h(
          "div.grow",
          h("div.name", { text: headline }),
          detail ? h("div.bubble-note", { text: detail }) : null,
          statusKey ? h("div.bubble-note.proxy-status", { text: t(statusKey) }) : null,
          state.protected ? h("div.proxy-flag", { title: t("proxy.kill_switch_tip") }, icon("lock"), h("span", { text: t("proxy.kill_switch_short") })) : null
        )
      ),
      pageNote ? h("div.bubble-note.proxy-page", { text: pageNote }) : null,
      siteBlock,
      h("div.proxy-list", rows),
      state.remaining > 0
        ? h("div.bubble-note", { text: t("proxy.more_in_manager", { n: state.remaining }) })
        : null,
      note,
      h(
        "div.bubble-actions",
        state.mode === "rotation"
          ? h("button.btn.small", { onclick: () => apply("proxy.rotate_now") }, icon("rotate"), t("proxy.rotate_now"))
          : null,
        h("button.btn.small", { text: t("proxy.open_manager"), onclick: () => openPage("velocity://proxy") })
      )
    );
  },

  async downloads() {
    // An answer that comes once this popup is gone changes nothing.
    const mine = current;
    const list = h("div.dl-list", { attrs: { role: "list", "aria-label": t("downloads.title") } });
    const folderError = h("div.bubble-note.hidden", { attrs: { role: "alert" } });
    const folder = h("button.icon-btn.dl-folder", {
      title: t("dl.open_folder"),
      attrs: { "aria-label": t("dl.open_folder"), "data-action": "open-folder" },
      onclick: async () => {
        if (folder.disabled || current !== mine) return;
        folder.disabled = true;
        try {
          await call("downloads.open_dir");
          if (current === mine) close();
        } catch (error) {
          if (current !== mine) return;
          folder.disabled = false;
          folderError.textContent = errorWords(error);
          folderError.classList.remove("hidden");
          reportSize();
          folder.focus({ preventScroll: true });
        }
      },
    }, icon("folder"));
    const rowControl = (id, action) =>
      list.querySelector(`.dl-item[data-id="${CSS.escape(String(id))}"] [data-action="${action}"]`);
    const showAll = h("button.btn.small", { text: t("downloads.show_all"), onclick: () => openPage("velocity://downloads") });
    let items = [];
    // The question for a file that can run programs, and what a row says
    // when its file cannot be opened: kept while progress redraws the list.
    let asking = null;
    const notes = new Map();
    // The popup's size is told to the host only when it changes: progress
    // alone changes no size, and every report moves the popup's window.
    const redraw = () => {
      draw();
      reportSize();
    };
    const failed = (item) => (error) => {
      if (current !== mine) return;
      notes.set(item.id, t(error && error.code === "file_missing" ? "downloads.file_missing" : "downloads.open_failed"));
      redraw();
    };
    const open = async (item, confirmed) => {
      try {
        if (confirmed) await call("downloads.open", { id: item.id, confirmed: true });
        else await call("downloads.open", { id: item.id });
        if (current === mine) close();
      } catch (error) {
        if (current !== mine) return;
        if (error && error.code === "confirm_required") {
          // Redrawing this row removes its buttons. Keep the current action
          // when focus moved while we waited; otherwise offer the safer Cancel.
          const focused = document.activeElement;
          const focusCancel = !confirmed && focused === rowControl(item.id, "open");
          const restoreShow = focused === rowControl(item.id, "show");
          asking = item.id;
          redraw();
          if (focusCancel) list.querySelector('.dl-confirm [data-action="cancel-open"]')?.focus();
          else if (restoreShow) rowControl(item.id, "show")?.focus({ preventScroll: true });
        } else {
          failed(item)(error);
        }
      }
    };
    // Takes a download that failed or was cancelled off the list, as the
    // downloads page does (the file, if any, stays where it is). The row
    // goes at once; the host's own refresh follows.
    const remove = async (item) => {
      let failure = null;
      try {
        await call("downloads.remove", { id: item.id });
      } catch (error) {
        failure = error;
      }
      if (current !== mine) return;
      if (failure) {
        notes.set(item.id, errorWords(failure));
      } else {
        items = items.filter((other) => other.id !== item.id);
        notes.delete(item.id);
      }
      redraw();
    };
    const button = (glyph, title, onclick, action) =>
      h("button.icon-btn", { title, attrs: { "aria-label": title, "data-action": action || null }, onclick }, icon(glyph));
    const lineOf = (item) => {
      // The warning comes first, so a narrow popup cuts the size and the
      // time rather than the warning.
      if (item.state === "completed" && item.danger === "executable") {
        const warning = t("dl.executable");
        return [
          warning.charAt(0).toLocaleUpperCase(lang) + warning.slice(1),
          item.total_bytes > 0 ? formatBytes(item.total_bytes) : "",
          relativeTime(item.ended_at || item.started_at),
        ]
          .filter(Boolean)
          .join(" · ");
      }
      return stateLine(item, "popup");
    };
    // Started again from its address (a page's own data: or blob: address is
    // gone with the page).
    const retry = async (item) => {
      try {
        await call("downloads.retry", { id: item.id });
        notes.delete(item.id);
      } catch (error) {
        notes.set(item.id, errorWords(error));
      }
      if (current === mine) redraw();
    };
    const retryable = (item) => !!item.retryable;
    const row = (item) => {
      const name = item.path.split(/[\\/]/).pop() || item.path;
      const running = item.state === "in_progress";
      const paused = item.state === "paused";
      const done = item.state === "completed";
      // Failed or cancelled. The engine keeps no way to go on with such a
      // download (one it can resume is reported as paused, with its
      // "Resume"), so it can only be taken off the list.
      const ended = item.state === "interrupted" || item.state === "cancelled";
      const known = item.total_bytes > 0;
      const note = notes.get(item.id);
      // Only a finished file that can run programs carries a warning sign,
      // and says so.
      const risky = done && item.danger === "executable";
      const line = lineOf(item);
      const percent = transferPercent(item);
      const node = h(
        "div.dl-item",
        { class: item.state, dataset: { id: item.id }, attrs: { role: "listitem", "aria-label": name } },
        risky ? icon("alert", "risky") : fileBadge(item.path, item.badge),
        h(
          "div.info",
          h("div.dl-title",
            h("div.name", { text: name, title: item.path }),
            known && (running || paused)
              ? h("span.dl-percent", { text: percent + "%", attrs: { "aria-hidden": "true" } })
              : null
          ),
          h("div.sub", {
            // Failed, or stopped by the engine and waiting to be resumed.
            class: note || item.state === "interrupted" || (paused && item.error) ? "failed" : "",
            text: note || line,
            title: note || (item.bytes_per_second ? stateLine(item) : line),
          }),
          // Of unknown size, or before the first bytes: a moving stripe.
          running || (paused && known)
            ? h(
                "div.dl-bar",
                {
                  class: running && (!known || !(item.received_bytes > 0)) ? "indeterminate" : "",
                  attrs: { role: "progressbar", "aria-label": name, "aria-valuenow": known ? String(percent) : null },
                },
                h("span", { style: { width: percent + "%" } })
              )
            : null
        ),
        running && !finalizing(item) ? button("pause", t("dl.pause"), () => send("downloads.pause", { id: item.id })) : null,
        paused ? button("play", t("dl.resume"), () => send("downloads.resume", { id: item.id })) : null,
        running || paused ? button("close", t("downloads.cancel"), () => send("downloads.cancel", { id: item.id })) : null,
        done ? button("external", t("downloads.open"), () => open(item, false), "open") : null,
        done ? button("folder", t("downloads.show"), () => call("downloads.show", { id: item.id }).catch(failed(item)), "show") : null,
        ended && retryable(item) ? button("reload", t("dl.retry"), retryHandler(item.id, () => retry(item)), "retry") : null,
        ended ? button("close", t("dl.remove"), () => remove(item), "remove") : null
      );
      if (asking !== item.id) return node;
      // Programs and scripts are opened only after an explicit yes.
      return [
        node,
        h(
          "div.dl-confirm",
          h("div.bubble-note", { text: t("downloads.confirm_open") }),
          h(
            "div.bubble-actions",
            h("button.btn.small", {
              attrs: { "data-action": "cancel-open" },
              text: t("common.cancel"),
              onclick: () => {
                if (current !== mine) return;
                asking = null;
                redraw();
                rowControl(item.id, "open")?.focus();
              },
            }),
            h("button.btn.small.danger", {
              attrs: { "data-action": "open-anyway" },
              text: t("dl.confirm.open"),
              onclick: () => {
                asking = null;
                open(item, true);
              },
            })
          )
        ),
      ];
    };
    // Rows by download, with what they were made from: progress updates a
    // row in place, so a button under the pointer or with the keyboard
    // focus is not replaced between a press and its release. A row whose
    // download changed in kind (finished, paused, failed) is drawn anew in
    // its place; the other rows stay in the list as they are, as moving a
    // row out of the list and back drops a press or the focus on it.
    const rows = new Map();
    const shapeOf = (item) =>
      [
        item.state,
        item.path,
        item.danger,
        item.total_bytes > 0,
        asking === item.id,
        finalizing(item),
        notes.get(item.id) || "",
        item.state === "paused" && !!item.error,
      ].join("|");
    const update = (node, item) => {
      const element = Array.isArray(node) ? node[0] : node;
      const bar = element.querySelector(".dl-bar");
      if (bar) {
        const value = String(transferPercent(item));
        const width = value + "%";
        if (bar.firstChild.style.width !== width) {
          bar.firstChild.style.width = width;
          if (item.total_bytes > 0) {
            bar.setAttribute("aria-valuenow", value);
            element.querySelector(".dl-percent").textContent = width;
          }
        }
        bar.classList.toggle("indeterminate", item.state === "in_progress" && !(item.total_bytes > 0 && item.received_bytes > 0));
      }
      const sub = element.querySelector(".sub");
      const text = notes.get(item.id) || lineOf(item);
      if (sub) {
        if (sub.textContent !== text) sub.textContent = text;
        const title = item.bytes_per_second && !notes.has(item.id) ? stateLine(item) : text;
        if (sub.title !== title) sub.title = title;
      }
    };
    let shown = "";
    const draw = () => {
      if (!items.length) {
        rows.clear();
        shown = "";
        mount(list, h("div.empty", { text: t("downloads.empty") }));
        return;
      }
      const nodes = items.map((item) => {
        const shape = shapeOf(item);
        const known = rows.get(item.id);
        if (known && known.shape === shape) {
          update(known.node, item);
          return known.node;
        }
        const node = row(item);
        rows.set(item.id, { shape, node });
        return node;
      });
      const order = items.map((item) => `${item.id}:${rows.get(item.id).shape}`).join(",");
      if (order === shown) return;
      shown = order;
      reconcileDownloads(list, nodes);
      for (const id of rows.keys()) if (!items.some((item) => item.id === id)) rows.delete(id);
    };
    // Every running download reports its progress several times a second,
    // each on its own clock: the list is asked for at most every
    // REFRESH_GAP (a debounce that waits for quiet would wait for ever while
    // two downloads run), one request at a time, and only the answer to the
    // latest is drawn.
    const REFRESH_GAP = 300;
    let loading = false;
    let loaded = false;
    let again = false;
    let lastLoad = 0;
    let timer = 0;
    const retryList = h("button.btn.small", {
      text: t("dl.retry"),
      onclick: () => {
        if (current !== mine || loading) return;
        clearTimeout(timer);
        void refresh();
      },
    });
    const loadFailure = h(
      "div.empty",
      h("div", { attrs: { role: "status" }, text: t("downloads.list_failed") }),
      h("div.bubble-actions", retryList)
    );
    const inFlightBytes = new Map();
    const refresh = async (initial = false) => {
      timer = 0;
      loading = true;
      if (retryList.isConnected) retryList.setAttribute("aria-disabled", "true");
      lastLoad = performance.now();
      try {
        const answer = await call("downloads.list", { limit: 8, recent: true });
        if (current !== mine) return;
        const focusAfterRetry = document.activeElement === retryList;
        loaded = true;
        items = answer;
        for (const item of items) patchBytes(item, inFlightBytes.get(item.id));
        if (asking !== null && !items.some(item => item.id === asking)) asking = null;
        if (initial) draw();
        else redraw();
        if (focusAfterRetry) showAll.focus({ preventScroll: true });
      } catch (error) {
        if (current !== mine) return;
        // An initial error is not an empty list. Later refresh errors leave
        // the most recent good rows and their controls in place.
        if (!loaded && !loadFailure.isConnected) {
          mount(list, loadFailure);
          if (!initial) reportSize();
        } else if (loaded) {
          console.warn("Could not refresh downloads", error?.code);
        }
      } finally {
        inFlightBytes.clear();
        loading = false;
        retryList.removeAttribute("aria-disabled");
        if (again && current === mine) {
          again = false;
          requestRefresh();
        }
      }
    };
    const requestRefresh = () => {
      if (loading) {
        again = true;
        return;
      }
      if (!timer) timer = setTimeout(refresh, Math.max(0, lastLoad + REFRESH_GAP - performance.now()));
    };
    const dirtyRows = new Set();
    let progressFrame = 0;
    const paintProgress = () => {
      progressFrame = 0;
      if (current !== mine) return;
      for (const item of items) {
        if (!dirtyRows.has(item.id)) continue;
        const known = rows.get(item.id);
        if (!known || known.shape !== shapeOf(item)) {
          redraw();
          break;
        }
        update(known.node, item);
      }
      dirtyRows.clear();
    };
    const rates = rateExpiry(id => {
      const item = items.find(row => row.id === id);
      if (!item?.bytes_per_second || item.state !== "in_progress") return;
      item.bytes_per_second = 0;
      item.seconds_left = 0;
      dirtyRows.add(id);
      if (!progressFrame) progressFrame = requestAnimationFrame(paintProgress);
    });
    current.cleanup.push(rates.clear);
    current.cleanup.push(on("downloads.progress", progress => {
      if (current !== mine) return;
      if (loading) inFlightBytes.set(progress.id, progress);
      const item = items.find(row => row.id === progress.id);
      if (!patchBytes(item, progress)) return;
      rates.track(item);
      dirtyRows.add(progress.id);
      if (!progressFrame) progressFrame = requestAnimationFrame(paintProgress);
    }));
    current.cleanup.push(() => cancelAnimationFrame(progressFrame));
    current.cleanup.push(on("downloads.changed", requestRefresh));
    current.cleanup.push(() => clearTimeout(timer));
    await refresh(true);
    return h(
      "div.bubble.wide",
      h("div.bubble-title", icon("download"), t("downloads.title"), folder),
      folderError,
      list,
      h("div.bubble-actions", showAll)
    );
  },

  async shield() {
    const mine = current;
    const site = await call("privacy.site_state");
    // The shield of the title is the toolbar's: checked while the page is
    // protected - blocking on, and not switched off for its site. A page of
    // the browser's own has no site and follows the global switch.
    const shieldOf = (on) => icon(on ? "shield-check" : "shield");
    const title = h("div.bubble-title", shieldOf(site.host ? !!site.protection : !!site.adblock_enabled), t("shield.title"));
    const privacy = h("button.btn.small", { text: t("shield.open_privacy"), onclick: () => openPage("velocity://privacy") });
    if (!site.host) {
      // One of the browser's own pages: nothing to protect here.
      return h("div.bubble", title, h("div.bubble-note", { text: t("shield.no_site") }), h("div.bubble-actions", privacy));
    }
    // With blocking off everywhere, the switch of one site would change
    // nothing: it stays off, and the row below says why.
    const toggle = h("input", {
      type: "checkbox",
      checked: !!site.protection,
      disabled: !site.adblock_enabled,
      attrs: { role: "switch", "aria-label": t("shield.protection") },
    });
    const adblock = h("dd");
    const show = () => {
      title.firstChild.replaceWith(shieldOf(!!site.protection));
      adblock.textContent = t(!site.adblock_enabled ? "common.off" : site.protection ? "common.on" : "shield.adblock_off_here");
    };
    show();
    // The switch and the rows say what the host did, not what was asked: a
    // site under a domain switched off as a whole stays off, and a change
    // the host refuses changes nothing. Each answer is what holds now (the
    // host answers in turn); the switch follows the answer to the last click.
    let clicks = 0;
    toggle.addEventListener("change", async () => {
      const click = ++clicks;
      try {
        const answer = await call("privacy.set_site_protection", { host: site.host, protect: toggle.checked });
        site.protection = !!(answer && answer.protection);
      } catch (error) {
        console.warn("privacy.set_site_protection", error.code, error.message);
      }
      if (current !== mine || click !== clicks) return;
      toggle.checked = !!site.protection;
      show();
      reportSize();
    });
    return h(
      "div.bubble",
      title,
      h("div.bubble-note.selectable", { text: site.host }),
      h(
        "div.bubble-row",
        h("div.grow", t("shield.protection")),
        h("label.switch", toggle, h("span.track"))
      ),
      h(
        "dl.kv",
        h("dt", { text: t("shield.blocked_here") }),
        h("dd", { text: String(site.blocked || 0) }),
        h("dt", { text: t("shield.tracking") }),
        h("dd", { text: t("tracking." + (site.tracking_level || "balanced")) }),
        h("dt", { text: t("shield.adblock") }),
        adblock
      ),
      h(
        "div.bubble-actions",
        h("button.btn.small", {
          text: t("shield.clear_site"),
          onclick: () => {
            send("privacy.clear_site", { host: site.host });
            close();
          },
        }),
        privacy
      )
    );
  },

  async site_info() {
    const site = await call("privacy.site_state");
    const security = site.security || "neutral";
    // A page without a host (one of the browser's own, a local file) has
    // no route and no permissions of its own.
    const tone = security === "insecure" ? "warn" : security === "certificate_error" ? "danger" : "";
    const title = site.host || t({ internal: "security.internal", local: "security.local" }[security] || "site.page_info");
    const route = site.host ? routeText(site.route) : "";
    const perms = Array.isArray(site.permissions) ? site.permissions : [];
    const permList = h("div.site-perms");
    const feedback = h("div.bubble-note.hidden", { attrs: { role: "alert" } });
    const manage = h("button.btn.small", { text: t("site.permissions"), onclick: () => openPage("velocity://privacy/permissions") });
    let busy = false;
    const redrawPerms = (items) => {
      if (!site.host || site.private) return;
      if (!items.length) {
        mount(permList, h("div.bubble-note", { text: t("site.permissions.none") }));
        return;
      }
      async function change(index, forget, trigger) {
        if (busy) return;
        busy = true;
        feedback.classList.add("hidden");
        permList.setAttribute("aria-busy", "true");
        const { origin, kind, allow } = items[index];
        try {
          if (forget) await call("privacy.permission_remove", { origin, kind });
          else await call("privacy.permission_set", { origin, kind, allow: !allow });
          if (!permList.isConnected) return;
          const restore = permList.contains(document.activeElement);
          const next = items.slice();
          if (forget) next.splice(index, 1);
          else next[index] = { ...items[index], allow: !allow };
          redrawPerms(next);
          if (restore) {
            const row = permList.children[Math.min(index, next.length - 1)];
            (row?.querySelector("button") || manage).focus({ preventScroll: true });
          }
        } catch {
          if (!permList.isConnected) return;
          feedback.textContent = t("permission.save_failed");
          feedback.classList.remove("hidden");
          if (permList.contains(document.activeElement)) trigger.focus();
        } finally {
          busy = false;
          permList.removeAttribute("aria-busy");
          if (permList.isConnected) reportSize();
        }
      }
      mount(permList, items.map((item, index) => {
        const label = t(has(`permission.kind.${item.kind}`) ? `permission.kind.${item.kind}` : "permission.kind.other");
        const canToggle = item.kind !== "other" && !item.kind.startsWith("external:");
        const status = t(item.allow ? "pv.perm.allowed" : "pv.perm.blocked");
        const action = t(item.allow ? "pv.perm.block" : "pv.perm.allow");
        return h("div.site-perm-row",
          h("span.site-perm-name", { text: label, title: label }),
          canToggle ? h("button.btn.small", {
            class: item.allow ? "" : "danger",
            text: status, title: action,
            attrs: { "aria-label": [status, label, site.host, action].join(" · ") },
            onclick: event => change(index, false, event.currentTarget),
          }) : h("span.bubble-note", { text: status }),
          h("button.icon-btn", {
            title: t("pv.perm.forget"),
            attrs: { "aria-label": [t("pv.perm.forget"), label, site.host].join(" · ") },
            onclick: event => change(index, true, event.currentTarget),
          }, icon("close"))
        );
      }));
    };
    redrawPerms(perms);
    return h(
      "div.bubble",
      h(
        "div.bubble-title",
        { class: tone },
        icon(security === "secure" ? "lock" : tone ? "alert" : "info"),
        h("span.title-text", { text: title, title })
      ),
      h("div.bubble-note", { text: t(`security.${security}_long`) }),
      route ? h("dl.kv", h("dt", { text: t("site.route") }), h("dd", { text: route, title: route })) : null,
      site.host && !site.private ? [permList, feedback] : null,
      site.host
        ? h(
            "div.bubble-actions",
            manage
          )
        : null
    );
  },

  async profile() {
    const { profiles, current: currentId } = await call("profiles.list");
    const rows = profiles.map((profile) =>
      h(
        "button.proxy-option",
        {
          class: profile.id === currentId ? "active" : "",
          onclick: () => {
            if (profile.id !== currentId) send("profiles.open", { id: profile.id });
            close();
          },
        },
        h("span.avatar", { style: { background: profile.color, "--avatar-fg": profileContrastColor(profile.color) }, text: profileInitial(profile) }),
        h("span.name", { text: profileName(profile) }),
        profile.id === currentId ? h("span.meta", { text: t("profile.current") }) : null
      )
    );
    return h(
      "div.bubble",
      h("div.bubble-title", icon("user"), t("profile.title")),
      h("div.proxy-list", rows),
      h(
        "div.bubble-actions",
        h("button.btn.small", { onclick: () => runCommand("new_private_window") }, icon("private"), t("menu.new_private_window")),
        h("button.btn.small", { text: t("profile.manage"), onclick: () => openPage("velocity://profiles") })
      )
    );
  },

  // The menu of the puzzle button, like Edge's: the extensions that are
  // turned on - each with its icon and name, its pin and its other actions
  // - and the ways to the extensions page and to the store. The host fills
  // `data`, and sends the same again ("extensions.update") when it changes.
  async extensions_menu(data) {
    const mine = current;
    let state = data.state || {};
    let items = Array.isArray(data.items) ? data.items.slice() : [];
    let openId = null; // the extension whose other actions are shown
    let askingId = null; // the extension whose removal is being asked about
    const notes = h("div.ext-notes");
    const list = h("div.ext-list");
    const pins = new Map(); // id -> its pin button, as drawn now
    const problemsLogged = new Set(); // ids whose failure went to the console

    const showPin = (button, pinned) => {
      const label = t(pinned ? "extmenu.unpin" : "extmenu.pin");
      button.classList.toggle("active", pinned);
      button.setAttribute("aria-pressed", pinned ? "true" : "false");
      button.setAttribute("aria-label", label);
      button.title = label;
    };
    // Gives the focus to the control `action` of extension `id` - in its
    // row, its actions or the question about it - as drawn now. False if
    // there is none, or it cannot take the focus (a row that is disabled).
    const focusOn = ([id, action]) => {
      for (const node of list.querySelectorAll("[data-extension]")) {
        if (node.dataset.extension !== id) continue;
        const control = node.querySelector(`[data-action="${action}"]`);
        if (control) {
          control.focus();
          return document.activeElement === control;
        }
      }
      return false;
    };
    // Draws the list anew. The control that had the focus keeps it, drawn
    // anew; `next` names another one to give it to instead (the question's
    // Cancel once it is asked, the row that asked it once it is answered).
    // A control that is not drawn any more (its extension removed, here or
    // by the host, whichever is heard of first) leaves the keyboard on the
    // row now in its extension's place, or the one before it, else on the
    // link to the extensions page.
    const redraw = (next) => {
      if (current !== mine) return;
      const focused = document.activeElement;
      const owner = focused && focused.dataset && focused.dataset.action ? focused.closest("[data-extension]") : null;
      const before = owner ? [owner.dataset.extension, focused.dataset.action] : null;
      const place = before ? Array.from(list.querySelectorAll(".ext-row"), (row) => row.dataset.extension).indexOf(before[0]) : -1;
      // The row the arrows lit stays lit, drawn anew (a list the host sent
      // meanwhile): the next Enter is still that row's.
      const litRow = list.querySelector(".ext-open.selected");
      const lit = litRow ? litRow.closest("[data-extension]").dataset.extension : null;
      draw();
      if (lit) {
        const again = list.querySelector(`.ext-row[data-extension="${CSS.escape(lit)}"] .ext-open`);
        if (again) again.classList.add("selected");
      }
      if (!(next && focusOn(next)) && before && !focusOn(before)) {
        const rows = list.querySelectorAll(".ext-open");
        (rows[Math.min(place, rows.length - 1)] || manage).focus();
      }
      reportSize();
    };
    const togglePin = async (item) => {
      const pinned = await pinExtension(item);
      if (current !== mine) return;
      // The data may have been replaced meanwhile: the extension by its id.
      const now = items.find((other) => other.id === item.id);
      if (!now) return;
      now.pinned = pinned;
      const button = pins.get(now.id);
      if (button) showPin(button, pinned);
      // Its row of actions says what a click does now.
      if (openId === now.id && askingId !== now.id) redraw();
      else reportSize();
    };
    const run = (item) => {
      // One that did not start has nothing to open: its actions open (or
      // close) under it instead, which say why.
      if (item.problem) {
        openId = openId === item.id ? null : item.id;
        askingId = null;
        redraw();
      } else if (item.popup) send("extensions.popup", { id: item.id });
      else if (item.options) openExtensionOptions(item.id);
      else runCommand("open_extensions");
    };
    const row = (item) => {
      const name = item.name || item.id;
      // Why it did not start is said in words; the engine's own message is
      // English (and an error code) and goes to the console, once.
      if (item.problem && !problemsLogged.has(item.id)) {
        problemsLogged.add(item.id);
        console.warn("extension did not start:", item.id, String(item.problem));
      }
      // What clicking it does not do: open a window of its own, or start.
      const hint = item.problem
        ? h("span.hint.problem", { text: t("extmenu.problem"), title: t("ext.problem") })
        : !item.popup && !item.options
          ? h("span.hint", { text: t("extmenu.no_window") })
          : null;
      const open = h(
        "button.menu-item.ext-open",
        { title: name, attrs: { "data-action": "open" }, onclick: () => run(item) },
        favicon(item.icon, name),
        h("span.label", { text: name }),
        hint
      );
      const pin = h("button.icon-btn.ext-pin-toggle", { attrs: { "data-action": "pin" }, onclick: () => togglePin(item) }, icon("pin"));
      showPin(pin, !!item.pinned);
      pins.set(item.id, pin);
      const expanded = openId === item.id;
      const more = h(
        "button.icon-btn.ext-more-toggle",
        {
          class: expanded ? "active" : "",
          title: t("extmenu.more"),
          attrs: { "data-action": "more", "aria-label": t("extmenu.more"), "aria-expanded": String(expanded) },
          onclick: () => {
            openId = expanded ? null : item.id;
            askingId = null;
            redraw();
          },
        },
        icon("more")
      );
      return h("div.ext-row", { dataset: { extension: item.id } }, open, pin, more);
    };
    const actions = (item) => {
      if (askingId === item.id) {
        return removalQuestion(
          item,
          () => {
            // Removed: drawn without it, and the keyboard goes on from the
            // row now in its place (redraw). The host's new list may have
            // come first and done so already; the keyboard stays there.
            items = items.filter((other) => other.id !== item.id);
            if (openId === item.id) openId = askingId = null;
            redraw();
          },
          () => {
            // Not removed: back to the row that asked.
            askingId = null;
            redraw([item.id, "remove-row"]);
          }
        );
      }
      return h(
        "div.ext-more",
        { dataset: { extension: item.id } },
        problemNote(item),
        extensionActions(item, {
          pin: () => togglePin(item),
          remove: () => {
            // Asked in place of its actions; Cancel, the answer that
            // changes nothing, has the focus.
            askingId = item.id;
            redraw([item.id, "remove-cancel"]);
          },
        }).map(menuItem)
      );
    };
    const draw = () => {
      mount(notes, extensionNote(state));
      pins.clear();
      if (items.length === 0) {
        mount(list, h("div.empty", { text: t("extmenu.empty") }));
        return;
      }
      mount(list, items.map((item) => (item.id === openId ? [row(item), actions(item)] : row(item))));
    };

    // The extensions changed while the menu is open: drawn anew, with the
    // actions of the one they were open for, if it is still there.
    current.cleanup.push(
      on("extensions.update", (next) => {
        if (current !== mine || !next) return;
        state = next.state || {};
        items = Array.isArray(next.items) ? next.items.slice() : [];
        if (!items.some((item) => item.id === openId)) openId = askingId = null;
        redraw();
      })
    );

    const manage = menuItem({ icon: "puzzle", label: t("extmenu.manage"), command: "open_extensions" });
    draw();
    return h(
      "div.menu.ext-menu",
      { attrs: { role: "menu" } },
      h("div.menu-title", { text: t("menu.extensions") }),
      notes,
      list,
      h("div.menu-sep"),
      manage,
      menuItem({ icon: "external", label: t("extmenu.store"), action: () => openPage(STORE_URL, "foreground") })
    );
  },

  // The menu of one pinned extension (the right button on its icon, or a
  // click when its window cannot open). The host fills `data`.
  async extension_menu(data) {
    const mine = current;
    const item = data.item || null;
    const box = h("div.menu.ext-one", { attrs: { role: "menu" } });
    // After an answer from the host: not a popup opened meanwhile.
    const done = () => {
      if (current === mine) close();
    };
    const manage = { icon: "puzzle", label: t("extmenu.manage"), command: "open_extensions" };
    if (!item) {
      // Removed or turned off meanwhile.
      return mount(box, extensionNote(data.state), h("div.empty", { text: t("extmenu.empty") }), menuItem("-"), menuItem(manage));
    }
    const name = item.name || item.id;
    // Drawn with its actions, or with the question about its removal in
    // their place; `focus` names the control to give the focus to (the
    // question's Cancel, or the row that asked it once it is answered no).
    const draw = (asking, focus) => {
      mount(
        box,
        h("div.menu-title", { text: name, title: name }),
        extensionNote(data.state),
        problemNote(item),
        asking
          ? removalQuestion(item, done, () => {
              draw(false, "remove-row");
              reportSize();
            })
          : extensionActions(item, {
              grouped: true,
              pin: async () => {
                await pinExtension(item);
                done();
              },
              remove: () => {
                draw(true, "remove-cancel");
                reportSize();
              },
            }).map(menuItem)
      );
      if (focus) box.querySelector(`[data-action="${focus}"]`)?.focus();
    };
    draw(false);
    return box;
  },

  async omnibox(data) {
    const owner = current;
    owner.fill = true;
    const input = h("input.palette-input", {
      type: "text",
      spellcheck: false,
      autocomplete: "off",
      placeholder: t("omnibox.placeholder"),
      value: data.text || "",
      attrs: {
        "aria-label": t("omnibox.placeholder"),
        role: "combobox",
        "aria-expanded": "false",
        "aria-controls": "omnibox-list",
        "aria-autocomplete": "both",
      },
    });
    const list = h("div.palette-list", { id: "omnibox-list", attrs: { role: "listbox", "aria-label": t("omnibox.placeholder") } });
    let items = [];
    let selected = 0;
    const notice = h("div.menu-status.hidden", { attrs: { role: "alert" } });
    let clipboardRequest = 0;
    let typed = data.text || "";
    let running = false;
    let pending = null;

    const ICON = { nav: "globe", search: "search", history: "history", bookmark: "star", tab: "tab", page: "zap" };
    const renderList = () => {
      input.setAttribute("aria-expanded", String(items.length > 0));
      if (items.length > 0) input.setAttribute("aria-activedescendant", `omnibox-opt-${selected}`);
      else input.removeAttribute("aria-activedescendant");
      // Single literal match. Build text nodes even for untrusted titles and URLs.
      const needle = typed.trim();
      const pattern = items.length && needle && needle.length <= 128 && RegExp.escape
        ? new RegExp(RegExp.escape(needle), "iu") : null;
      const highlight = text => {
        const match = pattern?.exec(text);
        if (!match || match[0].length === text.length) return text;
        return [text.slice(0, match.index), h("mark", { text: match[0] }), text.slice(match.index + match[0].length)];
      };
      mount(
        list,
        items.map((item, index) => {
          const row = h(
            "button.suggestion",
            {
              id: `omnibox-opt-${index}`,
              class: index === selected ? "selected" : "",
              tabIndex: -1,
              attrs: { role: "option", "aria-selected": String(index === selected) },
            },
            item.favicon ? favicon(item.favicon, item.title) : icon(ICON[item.type] || "globe"),
            h(
              "span.text",
              h("span.title", {}, highlight(item.title || item.url || "")),
              item.detail ? h("span.detail", {}, highlight(item.detail)) : null
            ),
            item.type === "tab" ? h("span.kind", { text: t("omnibox.switch_tab") }) : null,
            // The engine under the name the settings give it (Яндекс).
            item.type === "search"
              ? h("span.kind", { text: has(`set.search.name.${item.engine_id}`) ? t(`set.search.name.${item.engine_id}`) : item.engine || "" })
              : null
          );
          row.addEventListener("mousedown", (event) => {
            if (event.button !== 0 && event.button !== 1) return;
            event.preventDefault();
            commit(item, event.ctrlKey || event.button === 1);
          });
          return row;
        })
      );
      reportSize();
    };

    const commit = (item, newTab) => {
      if (!item) return;
      if (item.type === "tab") send("tabs.activate", { id: item.tab_id });
      else send("nav.go", { input: item.url || item.query || typed, disposition: newTab ? "foreground" : "current", typed: true });
      close();
    };

    // A slow history lookup must not queue a database job for every key.
    // Invalidate the selectable rows synchronously, before Enter can reuse one.
    const query = async (allowAutocomplete) => {
      selected = 0;
      if (items.length) {
        items = [];
        renderList();
      }
      pending = { text: typed, allowAutocomplete };
      if (running) return;
      running = true;
      try {
        while (pending && current === owner) {
          const request = pending;
          pending = null;
          const { text } = request;
          if (!text.trim()) continue;
          let result;
          try {
            result = await call("omnibox.query", { text, grouped_icons: true });
          } catch (error) {
            if (!pending && current === owner) console.warn("Suggestions unavailable", error?.code);
            continue;
          }
          if (pending || current !== owner) continue;
          items = result.items || [];
          if (result.icons && typeof result.icons === "object") {
            for (const item of items) {
              if (!item.favicon && item.icon_key && result.icons[item.icon_key]) {
                item.favicon = result.icons[item.icon_key];
              }
            }
          }
          const completion = result.autocomplete;
          if (request.allowAutocomplete && completion && completion.toLowerCase().startsWith(text.toLowerCase()) && input.value === text) {
            input.value = text + completion.slice(text.length);
            input.setSelectionRange(text.length, input.value.length);
          }
          renderList();
        }
      } finally {
        running = false;
      }
    };

    input.addEventListener("input", (event) => {
      ++clipboardRequest;
      if (!notice.classList.contains("hidden")) {
        notice.classList.add("hidden");
        reportSize();
      }
      typed = input.value;
      query(event.inputType && event.inputType.startsWith("insert"));
    });
    const updateSelection = (nextIndex) => {
      ++clipboardRequest;
      const options = list.children;
      const prev = options[selected];
      if (prev) {
        prev.classList.remove("selected");
        prev.setAttribute("aria-selected", "false");
      }
      selected = nextIndex;
      const next = options[selected];
      if (next) {
        next.classList.add("selected");
        next.setAttribute("aria-selected", "true");
        if (next.id) input.setAttribute("aria-activedescendant", next.id);
        else input.removeAttribute("aria-activedescendant");
        next.scrollIntoView({ block: "nearest" });
      } else {
        input.removeAttribute("aria-activedescendant");
      }
    };

    input.addEventListener("keydown", (event) => {
      if (event.isComposing) return;
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        if (items.length === 0) return;
        const nextIndex = (selected + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
        const item = items[nextIndex];
        input.value = item.type === "search" ? item.query || typed : item.url || typed;
        updateSelection(nextIndex);
      } else if (event.key === "Enter") {
        event.preventDefault();
        const text = input.value.trim();
        const item = items[selected];
        // Enter on the first row means "what I typed" (including an accepted
        // inline completion); other rows mean that row.
        if (selected > 0 && item) commit(item, event.altKey);
        else if (text) {
          // Ctrl+Enter, as in other browsers: a single word is a site's name
          // ("youtube" -> www.youtube.com).
          const input = event.ctrlKey && /^[\p{L}\p{N}-]+$/u.test(text) ? `www.${text}.com` : text;
          send("nav.go", { input, disposition: event.altKey ? "foreground" : "current", typed: true });
          close();
        }
      } else if ((event.ctrlKey || event.metaKey) && event.shiftKey && event.code === "KeyL") {
        event.preventDefault();
        event.stopPropagation();
        if (event.repeat) return;
        const request = ++clipboardRequest;
        const finishPaste = (clip, error) => {
          if (current !== owner || request !== clipboardRequest) return;
          const pasted = (clip || "").trim();
          if (!pasted) {
            notice.textContent = t(error ? "omnibox.clipboard_denied" : "omnibox.empty_clipboard");
            notice.classList.remove("hidden");
            reportSize();
            return;
          }
          send("nav.go", { input: pasted, disposition: "current", typed: true });
          close();
        };
        Promise.resolve().then(() => navigator.clipboard.readText())
          .then(clip => finishPaste(clip, false), () => finishPaste("", true));
      }
    });

    setTimeout(() => {
      if (current !== owner) return;
      input.focus();
      input.select();
    }, 0);
    query(false);
    return h("div.palette", h("div.palette-input-row", icon("search"), input), notice, list);
  },

  async omnibox_menu(data) {
    const owner = current;
    const actions = data.actions || {};
    const message = h("div.menu-status.hidden", { attrs: { role: "alert" } });
    let busy = false;
    const fail = (key) => {
      if (current !== owner) return;
      busy = false;
      message.textContent = t(key);
      message.classList.remove("hidden");
      reportSize();
    };
    const copy = text => async () => {
      if (!text || busy || current !== owner) return;
      busy = true;
      try {
        if (navigator.clipboard?.writeText) await navigator.clipboard.writeText(text);
        else await call("selection.copy", { text });
        if (current === owner) close();
      } catch {
        fail("error.clipboard_failed");
      }
    };
    const go = (input, typed = false) => {
      if (current !== owner || !input) return;
      send("nav.go", { input, disposition: "current", typed });
      close();
    };
    const paste = async () => {
      if (busy || current !== owner) return;
      busy = true;
      try {
        const input = (await navigator.clipboard.readText()).trim();
        if (input) go(input, true);
        else fail("omnibox.empty_clipboard");
      } catch {
        fail("omnibox.clipboard_denied");
      }
    };
    const copyAddress = copy(data.text);
    const shortcuts = (event) => {
      if (event.isComposing || event.altKey || !(event.ctrlKey || event.metaKey)) return;
      const action = event.code === "KeyC" && !event.shiftKey ? copyAddress
        : event.code === "KeyL" && event.shiftKey ? paste : null;
      if (!action) return;
      event.preventDefault();
      if (!event.repeat) action();
    };
    window.addEventListener("keydown", shortcuts);
    owner.cleanup.push(() => window.removeEventListener("keydown", shortcuts));
    return menu([
      { icon: "copy", label: t("page_menu.copy_address"), hint: mod + "C", disabled: !data.text, action: copyAddress },
      actions.clean ? { icon: "link", label: t("page_menu.clean_link"), wrapLabel: true, action: copy(actions.clean) } : null,
      actions.host ? { icon: "globe", label: t("omnibox.copy_host"), action: copy(actions.host) } : null,
      { icon: "external", label: t("omnibox.paste_and_go"), hint: mod + "Shift+L", action: paste },
      { node: message },
      actions.parent || actions.home ? "-" : null,
      actions.parent ? { icon: "folder", label: t("omnibox.parent"), action: () => go(actions.parent) } : null,
      actions.home ? { icon: "home", label: t("omnibox.site_root"), action: () => go(actions.home) } : null,
      "-",
      { icon: "edit", label: t("omnibox.edit_address"), action: () => send("command.run", { name: "focus_address_bar" }) },
    ]);
  },
};

// -------------------------------------------------------------- lifecycle --

function teardown() {
  if (!current) return;
  for (const cleanup of current.cleanup) {
    try {
      cleanup();
    } catch (error) {
      console.error(error);
    }
  }
  current = null;
  mount(popup);
  popup.className = "popup";
  popup.style.width = "";
  popup.removeAttribute("aria-activedescendant");
}

on("overlay.show", async (payload) => {
  teardown();
  hadFocus = document.hasFocus();
  const mine = ++generation;
  current = {
    kind: payload.kind,
    generation: payload.generation,
    limits: {
      max_width: payload.max_width || 800,
      max_height: payload.max_height || 600,
      anchor_width: payload.anchor_width || 480,
    },
    cleanup: [],
    fill: false,
  };
  const view = views[payload.kind];
  let node = null;
  try {
    node = view ? await view(payload.data || {}) : null;
  } catch (error) {
    console.error("popup failed", payload.kind, error);
    if (payload.kind === "page_menu") {
      node = menu([
        { node: h("div.menu-status", { text: t("error.generic"), attrs: { role: "alert" } }) },
        { label: t("common.close"), action: () => close() },
      ]);
    }
  }
  if (!current || mine !== generation) return; // superseded, or hidden, while loading
  if (!node) {
    close();
    return;
  }
  popup.classList.toggle("fill", !!current.fill);
  popup.classList.toggle("kind-peek", payload.kind === "peek");
  popup.classList.toggle("kind-selection", payload.kind === "selection");
  mount(popup, node);
  // Played once per popup shown (see .popup.entering in overlay.css), and
  // over then: rows made again while it is open (a search typed into it)
  // just appear.
  const origin = current.fill ? "top center" : START_ALIGNED.has(payload.kind) ? "top left" : "top right";
  popup.style.setProperty("--popup-origin", origin);
  const animate = document.documentElement.dataset.animations === "on"
    && document.documentElement.dataset.popupMotion === "on"
    && !REDUCED_MOTION.matches;
  popup.classList.toggle("entering", animate);
  // Only await entrance animations. Progress indicators can run indefinitely.
  const entrance = animate ? popup.getAnimations({ subtree: true })
    .filter(({ animationName }) => animationName === "popup-in" || animationName === "row-in") : [];
  Promise.allSettled(entrance.map((animation) => animation.finished)).then(() => {
    if (mine === generation) popup.classList.remove("entering");
  });
  if (!current.fill && ROW_KEY_KINDS.has(payload.kind)) {
    enableRowKeys(popup, ".menu-item", { focusRows: payload.kind === "page_menu" });
  }
  reportSize();
});

on("overlay.hide", teardown);
// The user changed the theme, the accent or the density.
on("ui.config", applyUi);

// Losing focus dismisses the popup - the focus it had: one the keyboard
// never reached (it went elsewhere as the popup opened) has none to lose.
let hadFocus = false;
window.addEventListener("focus", () => {
  if (current) hadFocus = true;
});
window.addEventListener("blur", () => {
  // The header of a link preview stays while the keyboard is in its page.
  if (current && hadFocus && !current.keepOnBlur) close("blur");
});
window.addEventListener("keydown", (event) => {
  if (event.isComposing) return;
  if (event.key === "Escape") {
    event.preventDefault();
    close("escape");
    return;
  }
  if (event.ctrlKey || event.altKey || event.metaKey || /^F\d+$/.test(event.key)) {
    const editing =
      (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement) &&
      /^[acvxzy]$/i.test(event.key) &&
      event.ctrlKey;
    if (!editing) {
      send("overlay.key", { vk: event.keyCode, ctrl: event.ctrlKey || event.metaKey, shift: event.shiftKey, alt: event.altKey });
    }
    if (/^F(5|7)$/.test(event.key) || (event.ctrlKey && /^[rpso]$/i.test(event.key))) event.preventDefault();
  }
});
installEditMenu();
window.addEventListener("contextmenu", (event) => {
  if (!event.target.closest("input, textarea, [contenteditable='true']")) event.preventDefault();
});

localize();
send("overlay.ready");
