// velocity://downloads
import { call, on } from "../lib/bridge.js";
import { h, icon, mount, debounce } from "../lib/dom.js";
import { t } from "../lib/i18n.js";
import { fileBadge, finalizing, reconcileDownloads, retryHandler, stateLine } from "../lib/download-state.js";
import { initPage, confirmDialog, emptyState, emptySearch, showError, toast } from "../lib/page.js";

await initPage("page.downloads");

let items = [];
let query = "";
let timer = 0;

const list = h("div.list.downloads");
// Clears what has finished; there is nothing to clear while only running
// downloads (or none) are listed. Like the other pages' header buttons, it
// has an icon: the bin of "clear history".
const clear = h(
  "button.btn",
  {
    hidden: true,
    attrs: { "data-action": "clear" },
    onclick: async () => {
      const ok = await confirmDialog({
        title: t("dl.clear"),
        text: t("dl.clear.text"),
        confirmLabel: t("dl.clear"),
        danger: true,
      });
      if (!ok) return;
      clear.disabled = true;
      try {
        await call("downloads.clear");
      } catch (error) {
        showError(error);
      }
      await load();
      clear.disabled = false;
    },
  },
  icon("trash"),
  t("dl.clear")
);
const search = h("input.input", {
  type: "search",
  placeholder: t("dl.search"),
  attrs: { "aria-label": t("dl.search") },
  oninput: () => {
    clear.hidden = true;
    delayedSearch();
  },
});
const delayedSearch = debounce(applySearch, 180);

function applySearch() {
  query = search.value.trim();
  load();
}

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", { text: t("page.downloads") }),
        h(
          "div.actions",
          clear,
          h(
            "button.btn",
            { attrs: { "data-action": "open-folder" }, onclick: () => call("downloads.open_dir").catch(showError) },
            icon("folder"),
            t("dl.open_folder")
          )
        )
      ),
      h("div.tools", h("div.search-box.grow", icon("search"), search)),
      list
    )
  )
);

const fileName = (path) => path.split(/[\\/]/).pop() || path;

/** Runs a command on one download: "done", "confirm" (asks first) or "failed". */
async function act(command, id, extra) {
  let outcome = "done";
  try {
    await call(command, { id, ...extra });
  } catch (error) {
    if (error && error.code === "confirm_required") return "confirm";
    showError(error);
    outcome = "failed";
  }
  await load();
  return outcome;
}

async function open(item) {
  const outcome = await act("downloads.open", item.id);
  if (outcome !== "confirm") return;
  // Programs and scripts are only opened after an explicit yes.
  const ok = await confirmDialog({
    title: t("dl.confirm.title"),
    text: t("dl.confirm.text", { name: fileName(item.path) }),
    confirmLabel: t("dl.confirm.open"),
    danger: true,
  });
  if (ok) await act("downloads.open", item.id, { confirmed: true });
}

/** A download the engine stopped (not the user), that can be resumed. */
function stopped(item) {
  return item.state === "paused" && !!item.error;
}

function updateProgress(bar, item) {
  if (!bar || !(item.total_bytes > 0)) return;
  const percent = Math.max(0, Math.min(100, 100 * item.received_bytes / item.total_bytes));
  const value = String(Math.floor(percent));
  if (bar.getAttribute("aria-valuenow") === value) return;
  bar.setAttribute("aria-valuenow", value);
  bar.firstElementChild.style.width = value + "%";
  bar.nextElementSibling.textContent = value + "%";
}

function progress(item) {
  const known = item.total_bytes > 0;
  const bar = h("div.bar", {
    class: known ? "" : "indeterminate",
    attrs: { role: "progressbar", "aria-label": fileName(item.path) },
  }, h("span"));
  const meter = h("div.download-meter", bar, known ? h("span", { attrs: { "aria-hidden": "true" } }) : null);
  updateProgress(bar, item);
  return meter;
}

function itemRow(item) {
  const active = item.state === "in_progress" || item.state === "paused";
  const done = item.state === "completed";
  const name = h(done ? "button.linkish.title" : "div.title", { text: fileName(item.path), title: fileName(item.path) });
  if (done) name.addEventListener("click", () => open(item));
  // Failed, or stopped by the engine and waiting to be resumed (a network
  // failure): the line under it says why, in red.
  const failed = (!active && !done && item.state !== "cancelled") || stopped(item);
  return h(
    "div.list-item.download",
    { class: item.state },
    fileBadge(item.path),
    h(
      "div.grow",
      name,
      h("div.sub", { text: item.url, title: item.url }),
      // Of unknown size: a moving stripe while data arrives.
      active ? progress(item) : null,
      h(
        "div.sub",
        { class: failed ? "danger-text" : "" },
        stateLine(item),
        item.danger === "executable" && done ? ` · ${t("dl.executable")}` : ""
      )
    ),
    h(
      "div.row-actions.always",
      item.state === "in_progress" && !finalizing(item)
        ? h("button.icon-btn", { title: t("dl.pause"), attrs: { "data-action": "pause-resume" }, onclick: () => act("downloads.pause", item.id) }, icon("pause"))
        : null,
      item.state === "paused"
        ? h("button.icon-btn", { title: t("dl.resume"), attrs: { "data-action": "pause-resume" }, onclick: () => act("downloads.resume", item.id) }, icon("play"))
        : null,
      active ? h("button.icon-btn", { title: t("common.cancel"), onclick: () => act("downloads.cancel", item.id) }, icon("close")) : null,
      done ? h("button.icon-btn", { title: t("dl.show"), onclick: () => act("downloads.show", item.id) }, icon("folder")) : null,
      // A failed or cancelled download from the web can be started again.
      !active && !done && /^https?:/i.test(item.url || "")
        ? h(
            "button.icon-btn",
            { title: t("dl.retry"), attrs: { "data-action": "retry" }, onclick: retryHandler(item.id, () => act("downloads.retry", item.id)) },
            icon("reload")
          )
        : null,
      // Only takes it off the list: the file stays where it is.
      !active
        ? h(
            "button.icon-btn",
            {
              title: t("dl.remove"),
              attrs: { "data-action": "remove" },
              onclick: async () => {
                if ((await act("downloads.remove", item.id)) === "done") toast(t("dl.removed"));
              },
            },
            icon("close")
          )
        : null
    )
  );
}

// Rows by download, with what they were made from: progress updates a row
// in place, so a button under the pointer is not replaced in the middle of
// a click.
const rows = new Map();

/** What a row is made of, apart from its progress. */
function shapeOf(item) {
  return [item.state, item.path, item.url, item.danger, item.total_bytes > 0, stopped(item), finalizing(item)].join("|");
}

function rowFor(item, focus) {
  const shape = shapeOf(item);
  const known = rows.get(item.id);
  if (known && known.shape === shape) {
    // The same row: only the bar and the line under it change.
    updateProgress(known.bar, item);
    const line = known.line;
    const text = stateLine(item) + (item.danger === "executable" && item.state === "completed" ? ` · ${t("dl.executable")}` : "");
    if (line && line.textContent !== text) line.textContent = text;
    return known.node;
  }
  const node = itemRow(item);
  if (focus.before && known?.node.contains(focus.before)) {
    focus.after = node.querySelector('[data-action="pause-resume"]');
  }
  rows.set(item.id, {
    shape, node,
    bar: node.querySelector(".bar"),
    line: node.querySelector(".grow > .sub:last-child"),
  });
  return node;
}

function render() {
  if (items.length === 0) {
    rows.clear();
    mount(
      list,
      query ? emptySearch(t("dl.no_match"), search, applySearch) : emptyState("download", t("dl.empty.title"), t("dl.empty.text"))
    );
  } else {
    const active = document.activeElement;
    const focus = { before: active?.matches('[data-action="pause-resume"]') ? active : null, after: null };
    const nodes = items.map(item => rowFor(item, focus));
    // Compare node identities directly. Progress updates need no second
    // serialization of the entire list of paths and URLs.
    if (nodes.length !== list.childElementCount || nodes.some((node, i) => node !== list.children[i])) {
      reconcileDownloads(list, nodes);
      focus.after?.focus({ preventScroll: true });
      const present = new Set(items.map((item) => item.id));
      for (const id of rows.keys()) if (!present.has(id)) rows.delete(id);
    }
  }
  // A search shows part of the list; what "clear" would clear is all of it.
  clear.hidden = !!query || !!search.value.trim() || !items.some((item) => item.state !== "in_progress" && item.state !== "paused");
  // Progress is polled only while something is running.
  clearTimeout(timer);
  if (!document.hidden && items.some((item) => item.state === "in_progress")) timer = setTimeout(requestLoad, 1000);
}

// One request at a time, and not more often than every LOAD_GAP: every
// running download reports its progress several times a second.
const LOAD_GAP = 150;
let loading = false;
let again = false;
let lastLoad = 0;
let pending = 0;

function requestLoad() {
  if (document.hidden) return;
  if (loading) {
    again = true;
    return;
  }
  // Keep the first deadline even under a continuous stream of updates.
  if (!pending) pending = setTimeout(load, Math.max(0, lastLoad + LOAD_GAP - performance.now()));
}

// A load asked for directly (a search, a button) may overlap one that was
// already running: only the answer to the latest is shown.
let latest = 0;

async function load() {
  clearTimeout(pending);
  pending = 0;
  loading = true;
  again = false;
  lastLoad = performance.now();
  const mine = ++latest;
  try {
    const answer = await call("downloads.list", { text: query, limit: 300 });
    if (mine === latest) {
      items = answer;
      render();
    }
  } catch (error) {
    if (mine === latest) showError(error);
  } finally {
    if (mine === latest) {
      loading = false;
      if (again) requestLoad();
    }
  }
}

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) return requestLoad();
  clearTimeout(timer);
  clearTimeout(pending);
  pending = 0;
  again = false;
});
on("downloads.changed", requestLoad);
await load();
