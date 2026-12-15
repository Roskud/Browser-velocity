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
let tree = [];
let folder = 1;
let searchRevision = 0;
let treeRevision = 0;
let found = null;

const crumbs = h("div.crumbs");
const list = h("div.list");
const search = h("input.input", {
  type: "search",
  placeholder: t("bm.search"),
  attrs: { "aria-label": t("bm.search") },
  oninput: debounce(runSearch, 180),
});

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", { text: t("page.bookmarks") }),
        h(
          "div.actions",
          h("button.btn", { attrs: { "data-action": "new-folder" }, onclick: () => edit(null, true) }, icon("folder"), t("bm.new_folder")),
          h("button.btn.primary", { attrs: { "data-action": "add" }, onclick: () => edit(null, false) }, icon("plus"), t("bm.add")),
          // Moving bookmarks in and out is rarer: it waits behind "more".
          // The icons are those of the same actions in the proxy manager.
          menuButton(t("common.more"), () => [
            { label: t("bm.import_file"), icon: "upload", action: "import", onclick: importFile },
            { label: t("bm.export_file"), icon: "download", action: "export", onclick: exportFile },
            { label: t("bm.from_browser"), icon: "window", action: "from-browser", onclick: () => openUrl("velocity://settings/import") },
          ])
        )
      ),
      h("div.tools", h("div.search-box.grow", icon("search"), search)),
      crumbs,
      list
    )
  )
);

function find(nodes, id, trail) {
  for (const node of nodes) {
    const path = [...trail, node];
    if (node.id === id) return path;
    const inner = find(node.children || [], id, path);
    if (inner) return inner;
  }
  return null;
}

/**
 * Every folder as `[id, "Bookmarks bar › Work"]`: a nested one by its path.
 * The folder `skip` is left out with everything in it: a folder cannot be
 * put into itself or into a folder of its own.
 */
function folders(nodes, trail, out, skip) {
  for (const node of nodes) {
    if (!node.is_folder || node.id === skip) continue;
    const path = [...trail, rootName(node)];
    out.push([node.id, path.join(" › ")]);
    folders(node.children || [], path, out, skip);
  }
  return out;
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
    if (find([item], target.id, [])) return; // a folder into itself or its own subfolder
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
    clearDropMarks();
    row.classList.add(`drop-${dropSpot(event, row, target)}`);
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
    if (!dragged || dragged.id === node.id || find([dragged], node.id, [])) return;
    event.preventDefault();
    crumb.classList.add("drop-into");
  });
  crumb.addEventListener("dragleave", () => crumb.classList.remove("drop-into"));
  crumb.addEventListener("drop", (event) => {
    event.preventDefault();
    crumb.classList.remove("drop-into");
    if (dragged && dragged.id !== node.id && !find([dragged], node.id, [])) moveTo(dragged, node.id, null);
  });
  return crumb;
}

let focusAfterLoad = null;

function itemRow(item) {
  const title = item.is_folder
    ? h("button.linkish.title", {
        text: rootName(item),
        onclick: () => {
          folder = item.id;
          searchRevision++;
          search.value = "";
          found = null;
          render();
        },
      })
    : link(item.url, item.title || item.url, "title");
  return h(
    "div.list-item",
    { dataset: { id: item.id } },
    item.is_folder ? icon("folder") : favicon(item.favicon, item.title || item.url),
    h(
      "div.grow",
      title,
      h("div.sub", { text: item.is_folder ? tn("bm.items", (item.children || []).length) : item.url })
    ),
    ROOTS.has(item.id)
      ? null
      : h(
          "div.row-actions",
          h("button.icon-btn", { title: t("common.edit"), onclick: () => edit(item, item.is_folder) }, icon("edit")),
          h("button.icon-btn", { title: t("common.delete"), onclick: () => remove(item) }, icon("trash"))
        )
  );
}

const visibleRows = new Map();

function render() {
  visibleRows.clear();
  const path = find(tree, folder, []) || find(tree, 1, []) || [];
  mount(
    crumbs,
    found
      ? h("span.muted", { text: tn("bm.results", found.length) })
      : path.map((node, index) => [
          index ? h("span.sep", { text: "›" }) : null,
          crumbTarget(
            node,
            h("button.linkish", {
              text: rootName(node),
              onclick: () => {
                folder = node.id;
                render();
              },
            })
          ),
        ])
  );
  const current = path[path.length - 1];
  const items = found || (current ? current.children || [] : []);
  // Inside "Bookmarks bar" also offer the other root, so both are reachable
  // (once there is anything in it).
  const extra = !found && current && current.id === 1 ? tree.filter((node) => node.id === 2 && (node.children || []).length > 0) : [];
  if (items.length === 0 && extra.length === 0) {
    mount(list, found ? emptySearch(t("bm.no_match"), search, runSearch) : emptyState("bookmark", t("bm.empty.title"), t("bm.empty.text")));
  } else {
    mount(
      list,
      [...items, ...extra].map((item, index) => {
        const row = itemRow(item);
        visibleRows.set(item.id, row);
        // Only the rows of the folder on screen are in an order to change.
        if (!found && current && !ROOTS.has(item.id) && index < items.length) {
          row.tabIndex = 0;
          draggable(row, item, items, current.id);
          dropTarget(row, item, items, current.id);
        }
        return row;
      })
    );
    if (focusAfterLoad != null) {
      const again = list.querySelector(`.list-item[data-id="${focusAfterLoad}"]`);
      focusAfterLoad = null;
      if (again) again.focus();
    }
  }
}

async function runSearch() {
  const revision = ++searchRevision;
  const text = search.value.trim();
  const current = () => revision === searchRevision && text === search.value.trim();
  try {
    const results = text ? await call("bookmarks.search", { text }) : null;
    if (!current()) return;
    found = results;
    render();
  } catch (error) {
    if (current()) showError(error);
  }
}

async function load() {
  const revision = ++treeRevision;
  try {
    const next = await call("bookmarks.tree");
    if (revision !== treeRevision) return;
    tree = next;
    if (!find(tree, folder, [])) folder = 1;
    await runSearch();
  } catch (error) {
    if (revision === treeRevision) showError(error);
  }
}

async function edit(item, isFolder) {
  const title = h("input.input", { type: "text", maxLength: 300, value: item ? item.title : "" });
  const url = h("input.input", { type: "url", value: item && item.url ? item.url : "", placeholder: "https://", spellcheck: false });
  let parent = item ? item.parent_id : folder;
  const options = folders(tree, [], [], item && item.is_folder ? item.id : null);
  await dialog({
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
  await load();
}

async function remove(item) {
  const count = (item.children || []).length;
  if (item.is_folder && count > 0) {
    const ok = await confirmDialog({
      title: t("bm.delete_folder.title"),
      text: t("bm.delete_folder.text", { name: rootName(item) }),
      confirmLabel: t("common.delete"),
      danger: true,
    });
    if (!ok) return;
  }
  try {
    await call("bookmarks.remove", { id: item.id });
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
  const html = file.text.replace(/\s(?:ICON|ICON_URI)="[^"]*"/gi, "");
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

function sameSiteHost(url, host) {
  try {
    const a = new URL(url).hostname.toLowerCase().replace(/^www\./, "");
    const b = host.toLowerCase().replace(/^www\./, "");
    return Boolean(a) && a === b;
  } catch {
    return false;
  }
}

function applyFavicon(nodes, host, data, changed) {
  for (const node of nodes || []) {
    if (!node.is_folder && node.url && node.favicon !== data && sameSiteHost(node.url, host)) {
      node.favicon = data;
      changed.set(node.id, node.url);
    }
    if (node.children) applyFavicon(node.children, host, data, changed);
  }
}

on("bookmarks.changed", () => load());
on("favicons.changed", (payload) => {
  if (!payload || typeof payload.host !== "string" || typeof payload.data !== "string") return;
  const { host, data } = payload;
  const changed = new Map();
  applyFavicon(tree, host, data, changed);
  applyFavicon(found, host, data, changed);
  for (const [id, url] of changed) {
    const current = visibleRows.get(id)?.querySelector(".favicon");
    if (current) current.replaceWith(favicon(data, url));
  }
});
await load();
