// velocity://bookmarks
import { call, on } from "../lib/bridge.js";
import { h, icon, favicon, mount, debounce } from "../lib/dom.js";
import { t, tn } from "../lib/i18n.js";
import {
  initPage,
  confirmDialog,
  dialog,
  emptyState,
  emptySearch,
  link,
  menuButton,
  openUrl,
  pickTextFile,
  saveTextFile,
  select,
  showError,
  toast,
} from "../lib/page.js";

await initPage("page.bookmarks");

/** Root folders that cannot be renamed, moved or deleted. */
const ROOTS = new Set([1, 2]);
let view = { path: [], items: [] };
let folder = 1;
let searchRevision = 0;
let viewRevision = 0;
let found = null;
// A change during a search refreshes just the matches. Invalidate the
// hidden folder until it is actually needed again.
let folderStale = false;

const delayedSearch = debounce(runSearch, 180);
const searchMode = select([["all", t("common.all")], ["url", t("bm.url")], ["fuzzy", t("common.fuzzy")]], "all", () => {
  delayedSearch.cancel();
  runSearch();
});
searchMode.setAttribute("aria-label", t("common.search_mode"));
const crumbs = h("div.crumbs");
const list = h("div.list");
const search = h("input.input", {
  type: "search",
  placeholder: t("bm.search"),
  attrs: { "aria-label": t("bm.search") },
  oninput: delayedSearch,
});

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", icon("bookmark"), t("page.bookmarks")),
        h(
          "div.actions",
          h("button.btn", { attrs: { "data-action": "new-folder" }, onclick: () => edit(null, true) }, icon("folder"), t("bm.new_folder")),
          h("button.btn.primary", { attrs: { "data-action": "add" }, onclick: () => edit(null, false) }, icon("plus"), t("bm.add")),
          // Moving bookmarks in and out is rarer: it waits behind "more".
          // The icons are those of the same actions in the proxy manager.
          menuButton(t("common.more"), () => [
            { label: t("bm.sort.name_asc"), icon: "list", action: "sort-name-asc", onclick: () => sortFolder("name_asc") },
            { label: t("bm.sort.name_desc"), icon: "list", action: "sort-name-desc", onclick: () => sortFolder("name_desc") },
            { label: t("bm.sort.url"), icon: "globe", action: "sort-url", onclick: () => sortFolder("url") },
            { label: t("bm.sort.newest"), icon: "clock", action: "sort-newest", onclick: () => sortFolder("newest") },
            { label: t("bm.duplicates"), icon: "search", action: "find-duplicates", onclick: () => duplicatesDialog(false) },
            { label: t("bm.import_file"), icon: "upload", action: "import", onclick: importFile },
            { label: t("bm.export_file"), icon: "download", action: "export", onclick: exportFile },
            { label: t("bm.from_browser"), icon: "window", action: "from-browser", onclick: () => openUrl("velocity://settings/import") },
          ])
        )
      ),
      h("div.tools", h("div.search-box.grow", icon("search"), search), searchMode),
      crumbs,
      list
    )
  )
);

// Rust returns folders in display order, excluding invalid destinations.
// Only the two translated root names and the path separator are UI details.
function optionsFor(folders) {
  const path = [];
  return folders.map((entry) => {
    path.length = entry.depth;
    path.push(rootName(entry));
    return [entry.id, path.join(" › ")];
  });
}

function rootName(node) {
  if (node.id === 1) return t("bm.root.bar");
  if (node.id === 2) return t("bm.root.other");
  return node.title || t("bm.untitled");
}

// ---- Reordering -------------------------------------------------------------
//
// A bookmark or folder of the folder on screen is dragged onto another row
// (it goes before or after that row, or into it if the row is a folder and
// it is dropped on its middle) or onto a folder of the path above the
// list. Alt+Up and Alt+Down move the focused row by one place. The roots
// stay where they are, and the results of a search are not in a folder's
// order, so neither can be dragged.

let dragged = null;

/** Where a drop at `event` on `row` would put the dragged item. */
function dropSpot(event, row, target) {
  const box = row.getBoundingClientRect();
  const y = (event.clientY - box.top) / Math.max(box.height, 1);
  if (target.is_folder && !ROOTS.has(target.id) && y > 0.25 && y < 0.75) return "into";
  return y < 0.5 ? "before" : "after";
}

function clearDropMarks() {
  for (const node of document.querySelectorAll(".drop-before, .drop-after, .drop-into")) {
    node.classList.remove("drop-before", "drop-after", "drop-into");
  }
}

/** Moves `item` into `parent` at `position` (among the siblings once it has left its place). */
async function moveTo(item, parent, position) {
  try {
    await call("bookmarks.move", position == null ? { id: item.id, parent_id: parent } : { id: item.id, parent_id: parent, position });
  } catch (error) {
    showError(error);
  }
  await load();
}

/** Drops `item` next to or into `target`, one of the rows of `siblings` in folder `parent`. */
function dropOn(item, target, spot, siblings, parent) {
  if (!item || item.id === target.id) return;
  if (spot === "into") {
    moveTo(item, target.id, null);
    return;
  }
  let index = siblings.findIndex((node) => node.id === target.id);
  if (index < 0) return;
  if (spot === "after") index += 1;
  const from = siblings.findIndex((node) => node.id === item.id);
  // It leaves its own place first: the places after it move up by one.
  if (from >= 0 && from < index) index -= 1;
  if (from === index) return;
  moveTo(item, parent, index);
}

function draggable(row, item, siblings, parent) {
  row.draggable = true;
  row.addEventListener("dragstart", (event) => {
    dragged = item;
    row.classList.add("dragging");
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", item.url || rootName(item));
  });
  row.addEventListener("dragend", () => {
    dragged = null;
    row.classList.remove("dragging");
    clearDropMarks();
  });
  row.addEventListener("keydown", (event) => {
    if (!event.altKey || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
    event.preventDefault();
    const from = siblings.findIndex((node) => node.id === item.id);
    const to = event.key === "ArrowUp" ? from - 1 : from + 1;
    if (from < 0 || to < 0 || to >= siblings.length) return;
    focusAfterLoad = item.id;
    moveTo(item, parent, to);
  });
}

function dropTarget(row, target, siblings, parent) {
  row.addEventListener("dragover", (event) => {
    if (!dragged || dragged.id === target.id) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    const cls = `drop-${dropSpot(event, row, target)}`;
    if (row.classList.contains(cls)) return;
    clearDropMarks();
    row.classList.add(cls);
  });
  row.addEventListener("dragleave", (event) => {
    if (!row.contains(event.relatedTarget)) row.classList.remove("drop-before", "drop-after", "drop-into");
  });
  row.addEventListener("drop", (event) => {
    event.preventDefault();
    const spot = dropSpot(event, row, target);
    clearDropMarks();
    dropOn(dragged, target, spot, siblings, parent);
  });
}

/** A folder of the path above the list takes a dragged item into it. */
function crumbTarget(node, crumb) {
  crumb.addEventListener("dragover", (event) => {
    if (!dragged || dragged.id === node.id) return;
    event.preventDefault();
    crumb.classList.add("drop-into");
  });
  crumb.addEventListener("dragleave", () => crumb.classList.remove("drop-into"));
  crumb.addEventListener("drop", (event) => {
    event.preventDefault();
    crumb.classList.remove("drop-into");
    if (dragged && dragged.id !== node.id) moveTo(dragged, node.id, null);
  });
  return crumb;
}

let focusAfterLoad = null;

function itemRow(item) {
  const title = item.is_folder
    ? h("button.linkish.title", {
        text: rootName(item),
        onclick: (event) => navigate(item.id, event.currentTarget),
      })
    : link(item.url, item.title || item.url, "title");
  return h(
    "div.list-item",
    { dataset: { id: item.id } },
    item.is_folder ? icon("folder") : favicon(item.favicon, item.title || item.url),
    h(
      "div.grow",
      title,
      h("div.sub", { text: item.is_folder ? tn("bm.items", item.child_count) : item.url, title: item.url || "" })
    ),
    ROOTS.has(item.id)
      ? null
      : h(
          "div.row-actions",
          h("button.icon-btn", { title: t("common.edit"), attrs: { "aria-label": t("common.edit") }, onclick: () => edit(item, item.is_folder) }, icon("edit")),
          h("button.icon-btn", { title: t("common.delete"), attrs: { "aria-label": t("common.delete") }, onclick: () => remove(item) }, icon("trash"))
        )
  );
}

const BOOKMARK_RENDER_CHUNK = 200;
let bookmarkMoreObserver = null;

function stopBookmarkMoreObserver() {
  if (bookmarkMoreObserver) {
    bookmarkMoreObserver.disconnect();
    bookmarkMoreObserver = null;
  }
}

const visibleRows = new Map();

function render(focusFolder = false) {
  const currentCrumb = '[aria-current="location"]';
  const previous = crumbs.querySelector(currentCrumb);
  const keepFolderFocus = previous && document.activeElement === previous;
  stopBookmarkMoreObserver();
  visibleRows.clear();
  // The other root is reached from the bar. Keep the return path visible.
  const path = view.path[0]?.id === 2 ? [{ id: 1 }, ...view.path] : view.path;
  mount(
    crumbs,
    found
      ? h("span.muted", { text: tn("bm.results", found.items.length) })
      : path.map((node, index) => [
          index ? h("span.sep", { text: "›", attrs: { "aria-hidden": "true" } }) : null,
          crumbTarget(
            node,
            index === path.length - 1
              ? h("strong", { text: rootName(node), tabIndex: -1, attrs: { "aria-current": "location" } })
              : h("button.linkish", {
                  text: rootName(node),
                  onclick: (event) => navigate(node.id, event.currentTarget),
                })
          ),
        ])
  );
  const current = path[path.length - 1];
  const items = found?.items || view.items;
  // The link to the other root is navigation, never a reorder destination.
  const siblings = items.at(-1)?.id === 2 ? items.slice(0, -1) : items;
  if (!items.length) {
    focusAfterLoad = null;
    mount(list, found ? emptySearch(t("bm.no_match"), search, runSearch) : emptyState("bookmark", t("bm.empty.title"), t("bm.empty.text")));
  } else {
    const buildRow = (item) => {
      const row = itemRow(item);
      visibleRows.set(item.id, row);
      // Only the rows of the folder on screen are in an order to change.
      if (!found && current && !ROOTS.has(item.id)) {
        row.tabIndex = 0;
        draggable(row, item, siblings, current.id);
        dropTarget(row, item, siblings, current.id);
      }
      return row;
    };
    let initial = Math.min(items.length, BOOKMARK_RENDER_CHUNK);
    if (focusAfterLoad != null) {
      const targetIndex = items.findIndex((entry) => entry.id === focusAfterLoad);
      if (targetIndex >= initial) {
        initial = Math.min(items.length, Math.ceil((targetIndex + 1) / BOOKMARK_RENDER_CHUNK) * BOOKMARK_RENDER_CHUNK);
      }
    }
    const nodes = items.slice(0, initial).map(buildRow);
    let footer = null;
    const source = found || view;
    if (initial < items.length || source.more) {
      let shown = initial;
      const moreBtn = h("button.btn.small", { type: "button", text: t("hist.more") });
      const appendMore = async () => {
        if (moreBtn.disabled || !footer?.isConnected) return;
        if (shown >= items.length && !source.more) {
          stopBookmarkMoreObserver();
          return;
        }
        if (shown === items.length && source.more) {
          const latestView = viewRevision, latestSearch = searchRevision;
          const tail = items.at(-1);
          if (!tail) return load();
          moreBtn.disabled = true;
          try {
            const next = found
              ? await call("bookmarks.search", { text: source.query, grouped: true, url_refs: true, mode: source.mode, before: [tail.created_at, tail.id] })
              : await call("bookmarks.view", { id: folder, url_refs: true, offset: items.length, after: tail.id });
            if (!footer.isConnected || latestView !== viewRevision || latestSearch !== searchRevision) return;
            if (!found && (next.stale || next.path.at(-1)?.id !== folder)) return load();
            if (next.items.some(row => visibleRows.has(row.id))) return load();
            indexSites(next, source);
            if (found && crumbs.firstElementChild) crumbs.firstElementChild.textContent = tn("bm.results", items.length);
          } catch (error) {
            if (footer.isConnected) showError(error);
            return;
          } finally { moreBtn.disabled = false; }
        }
        const nextEnd = Math.min(items.length, shown + BOOKMARK_RENDER_CHUNK);
        const fragment = document.createDocumentFragment();
        for (let i = shown; i < nextEnd; i++) fragment.appendChild(buildRow(items[i]));
        list.insertBefore(fragment, footer);
        shown = nextEnd;
        if (shown >= items.length && !source.more) {
          stopBookmarkMoreObserver();
          footer.remove();
        }
      };
      moreBtn.addEventListener("click", appendMore);
      footer = h("div.tools.center", moreBtn);
      nodes.push(footer);
      if (typeof IntersectionObserver === "function") {
        const root = document.querySelector(".main");
        bookmarkMoreObserver = new IntersectionObserver(
          (entries) => {
            if (!footer.isConnected) return;
            if (!list.isConnected) {
              stopBookmarkMoreObserver();
              return;
            }
            // A short page can expose the footer immediately. Keep its
            // button stable until the user asks for the next window.
            if (entries.some(entry => entry.isIntersecting) && (!root || root.scrollHeight > root.clientHeight)) appendMore();
          },
          { root, rootMargin: "240px 0px" }
        );
        bookmarkMoreObserver.observe(footer);
      }
    }
    const restoreFocus = list.contains(document.activeElement) || document.activeElement === document.body;
    mount(list, nodes);
    if (focusAfterLoad != null) {
      const again = list.querySelector(`.list-item[data-id="${CSS.escape(String(focusAfterLoad))}"]`);
      focusAfterLoad = null;
      if (restoreFocus && again) (found ? again.querySelector(".title") : again).focus();
    }
  }
  if (focusFolder || keepFolderFocus) {
    crumbs.querySelector(currentCrumb)?.focus({ preventScroll: !focusFolder });
  }
}

async function runSearch() {
  const revision = ++searchRevision;
  const text = search.value.trim();
  if (!text && folderStale) return load();
  const current = () => revision === searchRevision && text === search.value.trim();
  try {
    const mode = searchMode.value;
    const results = text ? await call("bookmarks.search", { text, grouped: true, ...(searchMode.hidden ? {} : { mode, url_refs: true }) }) : null;
    if (!current()) return;
    found = results && Object.assign(indexSites(results), { query: text, mode });
    render();
  } catch (error) {
    if (current()) showError(error);
  }
}

function navigate(id, trigger) {
  delayedSearch.cancel();
  searchRevision++;
  search.value = "";
  found = null;
  folder = id;
  return load(trigger);
}

async function sortFolder(order) {
  try {
    const res = await call("bookmarks.sort", { id: folder, order });
    toast(t("bm.sorted", { count: res?.changed || 0 }));
    await load();
  } catch (error) {
    showError(error);
  }
}

async function duplicatesDialog(keepBar) {
  try {
    const res = await call("bookmarks.duplicates", { keep_bar: keepBar });
    const groups = res?.groups || [];
    if (!groups.length) {
      toast(t("bm.duplicates.none"));
      return;
    }
    const extraIds = [];
    for (const g of groups) {
      for (const item of g.items) {
        if (item.id !== g.keep_id) extraIds.push(item.id);
      }
    }
    const ok = await dialog({
      title: t("bm.duplicates.title"),
      iconName: "bookmark",
      build: () => {
        const preview = h("div.list");
        for (const g of groups.slice(0, 12)) {
          preview.append(
            h("div.list-item", h("div.grow", h("div.title", { text: g.items[0]?.title || g.url }), h("div.sub", { text: g.url })), h("span.muted", { text: `×${g.items.length}` }))
          );
        }
        return h("div.form", h("p", { text: t("bm.duplicates.text", { groups: groups.length, extra: extraIds.length }) }), preview);
      },
      buttons: [
        { label: t("common.cancel"), kind: "ghost", value: false },
        { label: t("bm.duplicates.keep_bar"), kind: "", value: "toggle_bar" },
        { label: t("bm.duplicates.remove", { count: extraIds.length }), kind: "danger", value: true },
      ],
    });
    if (ok === "toggle_bar") return duplicatesDialog(!keepBar);
    if (ok !== true) return;
    const removed = await call("bookmarks.remove_many", { ids: extraIds });
    toast(t("bm.duplicates.removed", { count: removed?.removed || 0 }));
    await load();
  } catch (error) {
    showError(error);
  }
}

async function load(trigger = null) {
  const revision = ++viewRevision;
  const queryNow = search.value.trim();
  if (!trigger && found && queryNow && found.query === queryNow && view.path.length) {
    folderStale = true;
    await runSearch();
    return;
  }
  try {
    const next = await call("bookmarks.view", searchMode.hidden ? { id: folder } : { id: folder, offset: 0, url_refs: true });
    if (revision !== viewRevision) return;
    searchMode.hidden = typeof next.more !== "boolean";
    folder = next.path.at(-1).id;
    const first = !view.path.length;
    const loaded = indexSites(next);
    // A keyboard move on a later page must keep its target focusable.
    const target = focusAfterLoad;
    let batch = next.items;
    while (target != null && !search.value.trim() && loaded.more && batch.length && !batch.some(row => row.id === target)) {
      const page = await call("bookmarks.view", { id: folder, url_refs: true, offset: loaded.items.length, after: batch.at(-1).id });
      if (revision !== viewRevision) return;
      if (page.stale || page.path.at(-1)?.id !== folder) {
        focusAfterLoad = null;
        return load();
      }
      if (!page.items.length) break;
      batch = page.items;
      indexSites(page, loaded);
    }
    view = loaded;
    folderStale = false;
    // Typing already schedules a search. The initial folder has no old
    // results to refresh, and must not wait on a second copy of that query.
    // Navigation removes the focused row or parent crumb. Move focus only
    // if the user has not gone somewhere else while the folder was loading.
    const query = search.value.trim();
    const focusFolder = trigger && document.activeElement === trigger && !query;
    if (!query) {
      found = null;
      render(focusFolder);
    } else if (first || focusFolder) {
      render(focusFolder);
    } else if (found && found.query === query) {
      await runSearch();
    } else {
      render(false);
    }
  } catch (error) {
    if (revision === viewRevision) {
      folder = view.path.at(-1)?.id || 1;
      showError(error);
    }
  }
}

let openingEditor = false;
async function edit(item, isFolder) {
  const title = h("input.input", { type: "text", maxLength: 300, value: item ? item.title : "" });
  const url = h("input.input", { type: "url", value: item && item.url ? item.url : "", placeholder: "https://", spellcheck: false });
  // The pending folder can differ from the one visible at click time.
  let parent = item ? item.parent_id : (view.path.at(-1)?.id ?? 1);
  if (openingEditor) return;
  openingEditor = true;
  let options;
  try {
    options = optionsFor(await call("bookmarks.folders", { exclude: item?.is_folder ? item.id : null }));
  } catch (error) {
    showError(error);
    return;
  } finally {
    openingEditor = false;
  }
  const saved = await dialog({
    title: t(item ? (isFolder ? "bm.edit_folder" : "bm.edit_bookmark") : isFolder ? "bm.new_folder" : "bm.add"),
    iconName: isFolder ? "folder" : "bookmark",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("common.name") }), title),
        isFolder ? null : h("label.field", h("span.field-label", { text: t("bm.url") }), url),
        h("label.field", h("span.field-label", { text: t("bm.folder") }), select(options, parent, (value) => (parent = Number(value))))
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          if (item) {
            await call("bookmarks.update", {
              id: item.id,
              title: title.value,
              url: isFolder ? null : url.value,
              parent_id: parent,
            });
          } else {
            await call("bookmarks.add", { parent_id: parent, title: title.value, url: isFolder ? null : url.value });
          }
        },
      },
    ],
  });
  if (saved) await load();
}

async function remove(item) {
  // Another window may add bookmarks after this page counted the children.
  if (item.is_folder) {
    const ok = await confirmDialog({
      title: t("bm.delete_folder.title"),
      text: t("bm.delete_folder.text", { name: rootName(item) }),
      confirmLabel: t("common.delete"),
      danger: true,
    });
    if (!ok) return;
  }
  const items = found?.items || view.items;
  const rowNode = visibleRows.get(item.id);
  const hadFocus = rowNode && rowNode.contains(document.activeElement);
  const index = hadFocus ? items.findIndex((entry) => entry.id === item.id) : -1;
  const focusable = index >= 0 ? [items[index + 1], items[index - 1]].find((entry) => entry && !ROOTS.has(entry.id)) : null;
  try {
    const res = await call("bookmarks.remove", { id: item.id });
    if (hadFocus && rowNode.contains(document.activeElement)) {
      if (focusable) focusAfterLoad = focusable.id;
      else search.focus();
    }
    if (res && typeof res.undo_id === "number") {
      const undoId = res.undo_id;
      toast(
        t(item.is_folder ? "bm.deleted_folder" : "bm.deleted", { name: rootName(item) }),
        "",
        {
          label: t("common.undo"),
          onclick: async () => {
            try {
              await call("bookmarks.restore", { undo_id: undoId });
              await load();
            } catch (error) {
              showError(error);
            }
          },
        }
      );
    }
  } catch (error) {
    showError(error);
  }
  await load();
}

async function importFile() {
  const file = await pickTextFile(".html,.htm,text/html");
  if (!file) return;
  if (file.error) {
    if (file.error === "too_large") toast(t("bm.import.too_large"), "danger");
    else showError({ code: file.error });
    return;
  }
  // Other browsers embed every site's icon in the export, which makes up
  // most of the file. The import does not use them.
  const html = file.text.replace(/\s(?:ICON|ICON_URI)=(?:"[^"]*"|'[^']*')/gi, "");
  try {
    const stats = await call("bookmarks.import", { html });
    const done = t("bm.import.done", { bookmarks: stats.bookmarks, folders: stats.folders, skipped: stats.skipped });
    // The file held more than one import takes: say what was left out.
    if (stats.truncated) toast(`${done} ${t("bm.import.truncated")}`, "danger");
    else toast(done, "ok");
  } catch (error) {
    if (error.code === "too_large") toast(t("bm.import.too_large"), "danger");
    else showError(error);
  }
  await load();
}

async function exportFile() {
  try {
    const result = await call("bookmarks.export");
    saveTextFile("velocity-bookmarks.html", result.html, "text/html");
  } catch (error) {
    showError(error);
  }
}

const siteKey = host => host.toLowerCase().replace(/^www\./, "");

// Rust has already parsed each URL. Both lists can be open at once, so
// keep each index with its own results and discard it on replacement.
function indexSites(page, target = { path: page.path, items: [], sites: new Map() }) {
  const { sites } = target;
  const aliases = page.aliases || {};
  const icons = page.icons || {};
  for (const [i, owner] of page.url_refs || []) page.items[i].url = page.items[owner].url;
  target.items.push(...page.items);
  const attach = (rows, row) => {
    rows.push(row);
    const key = Object.hasOwn(aliases, row.host) ? aliases[row.host] : row.host;
    row.favicon = Object.hasOwn(icons, key) ? icons[key] : null;
  };
  if (page.site_groups) {
    for (const [site, indices] of Object.entries(page.site_groups)) {
      if (!sites.has(site)) sites.set(site, []);
      const rows = sites.get(site);
      for (const index of indices) attach(rows, page.items[index]);
    }
  } else {
    for (const row of page.items) {
      if (!row.host || row.is_folder) continue;
      const site = siteKey(row.host);
      if (!sites.has(site)) sites.set(site, []);
      attach(sites.get(site), row);
    }
  }
  target.more = !!page.more;
  return target;
}

function applyFavicon(page, site, data, visible) {
  for (const row of page?.sites?.get(site) || []) {
    if (row.favicon === data) continue;
    row.favicon = data;
    if (visible) {
      const current = visibleRows.get(row.id)?.querySelector(".favicon");
      if (current) current.replaceWith(favicon(data, row.url));
    }
  }
}

on("bookmarks.changed", () => load());
on("favicons.changed", (payload) => {
  if (!payload || typeof payload.host !== "string" || typeof payload.data !== "string") return;
  const { host, data, site_key } = payload;
  const site = typeof site_key === "string" && site_key ? site_key : siteKey(host);
  if (!site) return;
  applyFavicon(view, site, data, !found);
  applyFavicon(found, site, data, !!found);
});
window.addEventListener("pagehide", stopBookmarkMoreObserver);
await load();
