// velocity://history
import { call } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce } from "../lib/dom.js";
import { t, tn } from "../lib/i18n.js";
import { dayKey, dayLabel, formatTime } from "../lib/format.js";
import { initPage, dialog, emptyState, link, select, showError, toast } from "../lib/page.js";

await initPage("page.history");

const PAGE = 150;
let visits = [];
let query = "";
let exhausted = false;
let loading = false;
let stats = { urls: 0, visits: 0 };

const list = h("div.history-list");
const more = h("button.btn", { text: t("hist.more"), hidden: true, onclick: () => load(false) });
const summary = h("span.muted");
const search = h("input.input", {
  type: "search",
  placeholder: t("hist.search"),
  oninput: debounce(() => {
    query = search.value.trim();
    load(true);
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
        h("h1", { text: t("page.history") }),
        h("div.actions", h("button.btn.danger", { onclick: clearDialog }, icon("trash"), t("hist.clear")))
      ),
      h("div.tools", h("div.search-box.grow", icon("search"), search), summary),
      list,
      h("div.tools.center", more)
    )
  )
);

function visitRow(visit) {
  const row = h(
    "div.list-item",
    h("span.time", { text: formatTime(visit.visit_time) }),
    favicon(visit.favicon, visit.host),
    h(
      "div.grow",
      link(visit.url, visit.title || visit.url, "title"),
      h("div.sub", { text: visit.host || visit.url })
    ),
    h(
      "div.row-actions",
      h(
        "button.icon-btn",
        {
          title: t("hist.delete_site"),
          onclick: async () => {
            try {
              await call("history.delete_url", { id: visit.url_id });
              visits = visits.filter((other) => other.url_id !== visit.url_id);
              render();
              refreshStats();
            } catch (error) {
              showError(error);
            }
          },
        },
        icon("globe")
      ),
      h(
        "button.icon-btn",
        {
          title: t("hist.delete_visit"),
          onclick: async () => {
            try {
              await call("history.delete_visit", { id: visit.visit_id });
              visits = visits.filter((other) => other.visit_id !== visit.visit_id);
              render();
              refreshStats();
            } catch (error) {
              showError(error);
            }
          },
        },
        icon("close")
      )
    )
  );
  return row;
}

function render() {
  if (visits.length === 0) {
    mount(
      list,
      query
        ? emptyState("search", t("hist.no_match"), "")
        : emptyState("history", t("hist.empty.title"), t("hist.empty.text"))
    );
  } else {
    const nodes = [];
    let day = null;
    let group = null;
    for (const visit of visits) {
      const key = dayKey(visit.visit_time);
      if (key !== day) {
        day = key;
        nodes.push(h("div.day-heading", { text: dayLabel(visit.visit_time) }));
        group = h("div.list");
        nodes.push(group);
      }
      group.appendChild(visitRow(visit));
    }
    mount(list, nodes);
  }
  more.hidden = exhausted || visits.length === 0;
  summary.textContent = tn("hist.summary", stats.visits, { urls: stats.urls });
}

async function load(reset) {
  if (loading) return;
  loading = true;
  try {
    const before = reset || visits.length === 0 ? null : visits[visits.length - 1].visit_time;
    const page = await call("history.query", { text: query, before, limit: PAGE });
    visits = reset ? page : visits.concat(page);
    exhausted = page.length < PAGE;
    render();
  } catch (error) {
    showError(error);
  } finally {
    loading = false;
  }
}

async function refreshStats() {
  try {
    stats = await call("history.stats");
    summary.textContent = tn("hist.summary", stats.visits, { urls: stats.urls });
  } catch (error) {
    showError(error);
  }
}

async function clearDialog() {
  let range = "hour";
  const ok = await dialog({
    title: t("hist.clear.title"),
    iconName: "trash",
    build: () =>
      h(
        "div.form",
        h(
          "label.field",
          h("span.field-label", { text: t("hist.clear.range") }),
          select(
            ["hour", "day", "week", "month", "all"].map((value) => [value, t(`hist.range.${value}`)]),
            range,
            (value) => (range = value)
          )
        ),
        h("div.hint", { text: t("hist.clear.note") })
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      { label: t("hist.clear"), kind: "danger", value: true },
    ],
  });
  if (ok !== true) return;
  try {
    await call("history.clear", { range });
    toast(t("hist.cleared"), "ok");
  } catch (error) {
    showError(error);
  }
  await load(true);
  await refreshStats();
}

await refreshStats();
await load(true);
