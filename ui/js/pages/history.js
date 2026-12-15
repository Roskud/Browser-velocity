// velocity://history
import { call } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce } from "../lib/dom.js";
import { t, tn } from "../lib/i18n.js";
import { dayKey, dayLabel, formatTime } from "../lib/format.js";
import { initPage, confirmDialog, dialog, emptyState, emptySearch, link, menuButton, select, showError, toast } from "../lib/page.js";

await initPage("page.history");

const PAGE = 150;
let visits = [];
let query = "";
let exhausted = false;
let loading = false;
let stats = { urls: 0, visits: 0 };
// Several specific, unrelated visits ticked to be removed together - the
// same pattern the Proxies page uses for its own bulk actions.
const selected = new Set();

const list = h("div.history-list");
const more = h("button.btn", { text: t("hist.more"), hidden: true, onclick: () => load(false) });
const summary = h("span.muted");
const search = h("input.input", {
  type: "search",
  placeholder: t("hist.search"),
  attrs: { "aria-label": t("hist.search") },
  oninput: debounce(() => {
    load(true);
  }, 180),
});

const bulkBar = h("div.bulk-bar");

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", { text: t("page.history") }),
        h("div.actions", h("button.btn", { attrs: { "data-action": "clear" }, onclick: clearDialog }, icon("trash"), t("hist.clear")))
      ),
      h("div.tools", h("div.search-box.grow", icon("search"), search), summary),
      bulkBar,
      list,
      h("div.tools.center", more)
    )
  )
);

function visitRow(visit) {
  const check = h("input.check", {
    type: "checkbox",
    checked: selected.has(visit.visit_id),
    attrs: { "aria-label": (visit.title || visit.url) + " · " + formatTime(visit.visit_time) },
  });
  check.addEventListener("change", () => {
    if (check.checked) selected.add(visit.visit_id);
    else selected.delete(visit.visit_id);
    renderBulkBar();
  });
  const row = h(
    "div.list-item",
    check,
    h("span.time", { text: formatTime(visit.visit_time) }),
    favicon(visit.favicon, visit.host),
    h(
      "div.grow",
      link(visit.url, visit.title || visit.url, "title"),
      h("div.sub", { text: visit.host || visit.url })
    ),
    h(
      "div.row-actions",
      // One visit comes off the list (a cross, as for a download); all of a
      // page's visits are deleted (the bin).
      menuButton(t("common.more"), () => [
        {
          label: t("hist.delete_visit"),
          icon: "close",
          action: "delete-visit",
          onclick: () => forget("history.delete_visit", visit.visit_id, (other) => other.visit_id !== visit.visit_id),
        },
        {
          label: t("hist.delete_site"),
          icon: "trash",
          action: "delete-site",
          onclick: async () => {
            const ok = await confirmDialog({
              title: t("hist.delete_site"),
              text: t("hist.delete_site.text", { url: visit.url }),
              confirmLabel: t("common.delete"),
              danger: true,
            });
            if (ok) await forget("history.delete_url", visit.url_id, other => other.url_id !== visit.url_id);
          },
        },
      ])
    )
  );
  return row;
}

/** Deletes visits through `command` and drops them from the list. */
async function forget(command, id, keep) {
  try {
    await call(command, { id });
    // "Remove all visits to this page" can take more than one visit_id -
    // every one of them, not just `id` itself, leaves the selection too.
    for (const visit of visits) if (!keep(visit)) selected.delete(visit.visit_id);
    visits = visits.filter(keep);
    afterRemoval();
  } catch (error) {
    showError(error);
  }
}

function renderBulkBar() {
  const ids = [...selected];
  if (ids.length === 0) {
    bulkBar.hidden = true;
    return;
  }
  bulkBar.hidden = false;
  mount(
    bulkBar,
    h("span", { text: tn("hist.selected", ids.length) }),
    h("button.btn.small.danger", { text: t("hist.delete_selected"), onclick: () => deleteSelected(ids) }),
    h("button.linkish", {
      text: t("hist.clear_selection"),
      onclick: () => {
        selected.clear();
        render();
      },
    })
  );
}

/** Deletes several specific visits in one confirmation, each through the
 * same command a single row's "Remove from history" uses. */
async function deleteSelected(ids) {
  const ok = await confirmDialog({
    title: t("hist.delete_selected.title"),
    text: tn("hist.delete_selected.text", ids.length),
    confirmLabel: t("common.delete"),
    danger: true,
  });
  if (!ok) return;
  const outcomes = await Promise.allSettled(ids.map((id) => call("history.delete_visit", { id })));
  const failed = outcomes.some((outcome) => outcome.status === "rejected");
  const removed = new Set(ids.filter((id, index) => outcomes[index].status === "fulfilled"));
  visits = visits.filter((visit) => !removed.has(visit.visit_id));
  for (const id of removed) selected.delete(id);
  if (failed) showError(outcomes.find((outcome) => outcome.status === "rejected").reason);
  afterRemoval();
}

function afterRemoval() {
  render();
  refreshStats();
  // An outstanding query may still contain the deleted visits. Supersede
  // its snapshot, or restart if deleting the last loaded row lost the cursor.
  if (loading || (!visits.length && !exhausted)) load(true);
}

function render() {
  renderBulkBar();
  if (visits.length === 0) {
    const state = query
      ? emptySearch(t("hist.no_match"), search, () => load(true))
      : emptyState("history", t("hist.empty.title"), t("hist.empty.text"));
    mount(list, state);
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
  more.hidden = exhausted;
  showStats();
}

function showStats() {
  summary.hidden = !stats.visits;
  summary.textContent = stats.visits ? tn("hist.summary", stats.visits) : "";
}

// Every load is numbered: a search typed while an earlier one is still on
// its way replaces it, and only the answer to the latest is shown.
let latest = 0;

async function load(reset) {
  // The next page continues the list on screen; while that list is still
  // being replaced, there is nothing to continue yet.
  const requested = search.value.trim();
  if (!reset && (loading || requested !== query)) return;
  const mine = ++latest;
  loading = true;
  try {
    // Where the list ends: visits of the same millisecond are told apart
    // by their id, so none is skipped at the edge of a page.
    const end = reset || visits.length === 0 ? null : visits[visits.length - 1];
    const page = await call("history.query", {
      text: requested,
      before: end ? end.visit_time : null,
      before_id: end ? end.visit_id : null,
      limit: PAGE,
    });
    if (mine !== latest) return;
    if (reset) selected.clear();
    query = requested;
    visits = reset ? page : visits.concat(page);
    exhausted = page.length < PAGE;
    render();
  } catch (error) {
    if (mine === latest) showError(error);
  } finally {
    if (mine === latest) loading = false;
  }
}

let statsRevision = 0;
async function refreshStats() {
  const revision = ++statsRevision;
  try {
    const next = await call("history.stats");
    if (revision !== statsRevision) return;
    stats = next;
    showStats();
  } catch (error) {
    if (revision === statsRevision) showError(error);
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
    return;
  }
  // Do not keep cleared history on screen if the follow-up read fails.
  visits = [];
  selected.clear();
  stats = { urls: 0, visits: 0 };
  exhausted = false;
  render();
  await Promise.all([load(true), refreshStats()]);
}

await refreshStats();
await load(true);
