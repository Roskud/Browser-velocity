// velocity://downloads
import { call, on } from "../lib/bridge.js";
import { h, icon, mount, debounce } from "../lib/dom.js";
import { t, has } from "../lib/i18n.js";
import { formatBytes, relativeTime } from "../lib/format.js";
import { initPage, confirmDialog, emptyState, showError, toast } from "../lib/page.js";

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
    attrs: { "data-action": "clear" },
    onclick: async () => {
      try {
        await call("downloads.clear");
      } catch (error) {
        showError(error);
      }
      await load();
    },
  },
  icon("trash"),
  t("dl.clear")
);
const search = h("input.input", {
  type: "search",
  placeholder: t("dl.search"),
  oninput: debounce(() => {
    query = search.value.trim();
    load();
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

// Why the engine stopped a download (COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
// sent as "interrupt_reason_<n>"), in a few plain words.
const INTERRUPT_REASONS = {
  1: "file",
  2: "access_denied",
  3: "disk_full",
  4: "name_too_long",
  5: "too_large",
  6: "virus",
  7: "file",
  8: "policy",
  9: "security_check",
  10: "file",
  11: "file",
  12: "network",
  13: "timeout",
  14: "network",
  15: "server",
  16: "network",
  17: "server",
  18: "server_file",
  19: "server_file",
  20: "no_permission",
  21: "certificate",
  22: "no_permission",
  23: "server",
  24: "server",
  25: "server_file",
  27: "browser_closed",
  29: "crashed",
};

function failureReason(error) {
  if (!error) return "";
  const number = /^interrupt_reason_(\d+)$/.exec(error);
  const reason = number ? INTERRUPT_REASONS[number[1]] : error;
  return reason && has(`dl.error.${reason}`) ? t(`dl.error.${reason}`) : "";
}

function stateLine(item) {
  const size = item.total_bytes > 0 ? formatBytes(item.total_bytes) : "";
  const done = formatBytes(item.received_bytes);
  switch (item.state) {
    case "in_progress":
      return size ? t("dl.state.progress", { done, total: size }) : t("dl.state.progress_unknown", { done });
    case "paused":
      return size ? t("dl.state.paused", { done, total: size }) : t("dl.state.paused_unknown", { done });
    case "completed":
      return [size, relativeTime(item.ended_at || item.started_at)].filter(Boolean).join(" · ");
    case "cancelled":
      return t("dl.state.cancelled");
    default: {
      const reason = failureReason(item.error);
      return reason ? t("dl.state.failed_reason", { reason }) : t("dl.state.failed");
    }
  }
}

function itemRow(item) {
  const active = item.state === "in_progress" || item.state === "paused";
  const done = item.state === "completed";
  const percent = done ? 100 : item.total_bytes > 0 ? Math.min(100, (item.received_bytes / item.total_bytes) * 100) : 0;
  const name = h(done ? "button.linkish.title" : "div.title", { text: fileName(item.path), title: fileName(item.path) });
  if (done) name.addEventListener("click", () => open(item));
  const failed = !active && !done && item.state !== "cancelled";
  return h(
    "div.list-item.download",
    { class: item.state },
    icon("file"),
    h(
      "div.grow",
      name,
      h("div.sub", { text: item.url, title: item.url }),
      // Of unknown size: a moving stripe while data arrives.
      active ? h("div.bar", { class: item.total_bytes > 0 ? "" : "indeterminate" }, h("span", { style: { width: `${percent}%` } })) : null,
      h(
        "div.sub",
        { class: failed ? "danger-text" : "" },
        stateLine(item),
        item.danger === "executable" && done ? ` · ${t("dl.executable")}` : ""
      )
    ),
    h(
      "div.row-actions.always",
      item.state === "in_progress"
        ? h("button.icon-btn", { title: t("dl.pause"), onclick: () => act("downloads.pause", item.id) }, icon("pause"))
        : null,
      item.state === "paused"
        ? h("button.icon-btn", { title: t("dl.resume"), onclick: () => act("downloads.resume", item.id) }, icon("play"))
        : null,
      active ? h("button.icon-btn", { title: t("common.cancel"), onclick: () => act("downloads.cancel", item.id) }, icon("close")) : null,
      done ? h("button.icon-btn", { title: t("dl.show"), onclick: () => act("downloads.show", item.id) }, icon("folder")) : null,
      // A failed or cancelled download from the web can be started again.
      !active && !done && /^https?:/i.test(item.url || "")
        ? h(
            "button.icon-btn",
            { title: t("dl.retry"), attrs: { "data-action": "retry" }, onclick: () => act("downloads.retry", item.id) },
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
  return [item.state, item.path, item.url, item.danger, item.total_bytes > 0].join("|");
}

function rowFor(item) {
  const shape = shapeOf(item);
  const known = rows.get(item.id);
  if (known && known.shape === shape) {
    // The same row: only the bar and the line under it change.
    const percent = item.state === "completed" ? 100 : item.total_bytes > 0 ? Math.min(100, (item.received_bytes / item.total_bytes) * 100) : 0;
    const bar = known.node.querySelector(".bar > span");
    if (bar) bar.style.width = `${percent}%`;
    const lines = known.node.querySelectorAll(".grow > .sub");
    const line = lines[lines.length - 1];
    const text = stateLine(item) + (item.danger === "executable" && item.state === "completed" ? ` · ${t("dl.executable")}` : "");
    if (line && line.textContent !== text) line.textContent = text;
    return known.node;
  }
  const node = itemRow(item);
  rows.set(item.id, { shape, node });
  return node;
}

let shownOrder = "";

function render() {
  if (items.length === 0) {
    rows.clear();
    shownOrder = "";
    mount(
      list,
      query ? emptyState("search", t("dl.no_match"), "") : emptyState("download", t("dl.empty.title"), t("dl.empty.text"))
    );
  } else {
    const nodes = items.map(rowFor);
    const order = items.map((item) => `${item.id}:${shapeOf(item)}`).join(",");
    // The list itself is put together again only when rows came, went or
    // changed what they are; otherwise the rows were updated in place.
    if (order !== shownOrder) {
      shownOrder = order;
      mount(list, nodes);
      const present = new Set(items.map((item) => item.id));
      for (const id of rows.keys()) if (!present.has(id)) rows.delete(id);
    }
  }
  // A search shows part of the list; what "clear" would clear is all of it.
  if (!query) clear.hidden = !items.some((item) => item.state !== "in_progress" && item.state !== "paused");
  // Progress is polled only while something is running.
  clearTimeout(timer);
  if (items.some((item) => item.state === "in_progress")) timer = setTimeout(requestLoad, 1000);
}

// One request at a time, and not more often than every LOAD_GAP: every
// running download reports its progress several times a second.
const LOAD_GAP = 150;
let loading = false;
let again = false;
let lastLoad = 0;
let pending = 0;

function requestLoad() {
  if (loading) {
    again = true;
    return;
  }
  clearTimeout(pending);
  pending = setTimeout(load, Math.max(0, lastLoad + LOAD_GAP - Date.now()));
}

// A load asked for directly (a search, a button) may overlap one that was
// already running: only the answer to the latest is shown.
let latest = 0;

async function load() {
  loading = true;
  lastLoad = Date.now();
  const mine = ++latest;
  try {
    const answer = await call("downloads.list", { text: query, limit: 300 });
    if (mine === latest) {
      items = answer;
      render();
    }
  } catch (error) {
    showError(error);
  } finally {
    loading = false;
    if (again) {
      again = false;
      requestLoad();
    }
  }
}

on("downloads.changed", () => requestLoad());
await load();
