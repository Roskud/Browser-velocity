// velocity://downloads
import { call, on } from "../lib/bridge.js";
import { h, icon, mount, debounce } from "../lib/dom.js";
import { t } from "../lib/i18n.js";
import { formatBytes, relativeTime } from "../lib/format.js";
import { initPage, confirmDialog, emptyState, showError, toast } from "../lib/page.js";

await initPage("page.downloads");

let items = [];
let query = "";
let timer = 0;

const list = h("div.list.downloads");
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
          h("button.btn", {
            text: t("dl.clear"),
            onclick: async () => {
              try {
                await call("downloads.clear");
              } catch (error) {
                showError(error);
              }
              await load();
            },
          }),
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

async function act(command, id, extra) {
  try {
    await call(command, { id, ...extra });
  } catch (error) {
    if (error && error.code === "confirm_required") return "confirm";
    showError(error);
  }
  await load();
  return null;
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

function stateLine(item) {
  const size = item.total_bytes > 0 ? formatBytes(item.total_bytes) : "";
  switch (item.state) {
    case "in_progress":
      return item.total_bytes > 0
        ? t("dl.state.progress", { done: formatBytes(item.received_bytes), total: size })
        : t("dl.state.progress_unknown", { done: formatBytes(item.received_bytes) });
    case "paused":
      return t("dl.state.paused", { done: formatBytes(item.received_bytes) });
    case "completed":
      return [size, relativeTime(item.ended_at || item.started_at)].filter(Boolean).join(" · ");
    case "cancelled":
      return t("dl.state.cancelled");
    default:
      return t("dl.state.failed") + (item.error ? ` - ${item.error}` : "");
  }
}

function itemRow(item) {
  const active = item.state === "in_progress" || item.state === "paused";
  const done = item.state === "completed";
  const percent = item.total_bytes > 0 ? Math.min(100, (item.received_bytes / item.total_bytes) * 100) : 0;
  const name = h(done ? "button.linkish.title" : "div.title", { text: fileName(item.path) });
  if (done) name.addEventListener("click", () => open(item));
  return h(
    "div.list-item.download",
    { class: item.state },
    icon(item.danger === "executable" ? "alert" : "file"),
    h(
      "div.grow",
      name,
      h("div.sub", { text: item.url, title: item.url }),
      active ? h("div.bar", h("span", { style: { width: `${percent}%` } })) : null,
      h(
        "div.sub",
        { class: item.state === "failed" ? "danger-text" : "" },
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
      !active
        ? h(
            "button.icon-btn",
            {
              title: t("dl.remove"),
              onclick: async () => {
                await act("downloads.remove", item.id);
                toast(t("dl.removed"));
              },
            },
            icon("trash")
          )
        : null
    )
  );
}

function render() {
  if (items.length === 0) {
    mount(
      list,
      query ? emptyState("search", t("dl.no_match"), "") : emptyState("download", t("dl.empty.title"), t("dl.empty.text"))
    );
  } else {
    mount(list, items.map(itemRow));
  }
  // Progress is polled only while something is running.
  clearTimeout(timer);
  if (items.some((item) => item.state === "in_progress")) timer = setTimeout(load, 1000);
}

async function load() {
  try {
    items = await call("downloads.list", { text: query, limit: 300 });
    render();
  } catch (error) {
    showError(error);
  }
}

on("downloads.changed", () => load());
await load();
