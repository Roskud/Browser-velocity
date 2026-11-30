// velocity://bookmarks
import { call, on } from "../lib/bridge.js";
import { h, icon, mount, debounce } from "../lib/dom.js";
import { t, tn } from "../lib/i18n.js";
import {
  initPage,
  confirmDialog,
  dialog,
  emptyState,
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
let query = "";
let found = null;

const crumbs = h("div.crumbs");
const list = h("div.list");
const search = h("input.input", {
  type: "search",
  placeholder: t("bm.search"),
  oninput: debounce(async () => {
    query = search.value.trim();
    await runSearch();
    render();
  }, 180),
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

function itemRow(item) {
  const title = item.is_folder
    ? h("button.linkish.title", {
        text: rootName(item),
        onclick: () => {
          folder = item.id;
          query = "";
          search.value = "";
          found = null;
          render();
        },
      })
    : link(item.url, item.title || item.url, "title");
  return h(
    "div.list-item",
    icon(item.is_folder ? "folder" : "bookmark"),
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

function render() {
  const path = find(tree, folder, []) || find(tree, 1, []) || [];
  mount(
    crumbs,
    found
      ? h("span.muted", { text: tn("bm.results", found.length) })
      : path.map((node, index) => [
          index ? h("span.sep", { text: "›" }) : null,
          h("button.linkish", {
            text: rootName(node),
            onclick: () => {
              folder = node.id;
              render();
            },
          }),
        ])
  );
  const current = path[path.length - 1];
  const items = found || (current ? current.children || [] : []);
  // Inside "Bookmarks bar" also offer the other root, so both are reachable
  // (once there is anything in it).
  const extra = !found && current && current.id === 1 ? tree.filter((node) => node.id === 2 && (node.children || []).length > 0) : [];
  if (items.length === 0 && extra.length === 0) {
    mount(list, found ? emptyState("search", t("bm.no_match"), "") : emptyState("bookmark", t("bm.empty.title"), t("bm.empty.text")));
  } else {
    mount(list, [...items, ...extra].map(itemRow));
  }
}

async function runSearch() {
  if (!query) {
    found = null;
    return;
  }
  try {
    found = await call("bookmarks.search", { text: query });
  } catch (error) {
    showError(error);
  }
}

async function load() {
  try {
    tree = await call("bookmarks.tree");
    if (!find(tree, folder, [])) folder = 1;
    await runSearch();
    render();
  } catch (error) {
    showError(error);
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

on("bookmarks.changed", () => load());
await load();
