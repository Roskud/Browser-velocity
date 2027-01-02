// velocity://history
import { call, on } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce } from "../lib/dom.js";
import { t, tn } from "../lib/i18n.js";
import { dayKey, dayLabel, formatTime } from "../lib/format.js";
import { initPage, confirmDialog, dialog, emptyState, emptySearch, retryList, link, menuButton, select, showError, toast } from "../lib/page.js";

await initPage("page.history");

const PAGE = 150;
let visits = [];
let query = "";
let exhausted = false;
let loading = false;
let stats = { urls: 0, visits: 0 };
// Several specific, unrelated visits ticked to be removed together - the
// same pattern the Proxies page uses for its own bulk actions.
const selected = new Map();
let anchor = null;
const positions = new Map();

// Use stable visit IDs so removing a row cannot move the range anchor.
function setRange(visit, checked, extend) {
  const end = positions.get(visit.visit_id);
  if (visits[end] !== visit) return;
  const start = extend ? positions.get(anchor) ?? -1 : -1;
  const from = start < 0 ? end : Math.min(start, end);
  for (let i = from; i <= Math.max(start, end); i++) {
    if (start >= 0) {
      const box = visitNodes.get(visits[i])?.querySelector(".check");
      if (box) box.checked = checked;
    }
    if (checked) selected.set(visits[i].visit_id, visits[i].stamp);
    else selected.delete(visits[i].visit_id);
  }
  anchor = visit.visit_id;
  renderBulkBar();
}

const list = h("div.history-list");
const more = h("button.btn", { text: t("hist.more"), hidden: true, onclick: () => load(false) });
const summary = h("span.muted");
const delayedSearch = debounce(() => load(true), 180);
const search = h("input.input", {
  type: "search",
  placeholder: t("hist.search"),
  attrs: { "aria-label": t("hist.search") },
  oninput: () => {
    syncTopSites();
    delayedSearch();
  },
});

const mode = select([["all", t("common.all")], ["url", t("bm.url")], ["host", t("perf.col.site")],
  ["fuzzy", t("common.fuzzy")]], "all", () => {
  delayedSearch.cancel();
  syncTopSites();
  load(true);
});
mode.setAttribute("aria-label", t("common.search_mode"));
const topBar = h("div.top-sites-bar", { hidden: true });
const bulkBar = h("div.bulk-bar");

mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", icon("history"), t("page.history")),
        h("div.actions", h("button.btn", { attrs: { "data-action": "clear" }, onclick: clearDialog }, icon("trash"), t("hist.clear")))
      ),
      h("div.tools", h("div.search-box.grow", icon("search"), search), mode, summary),
      topBar,
      bulkBar,
      list,
      h("div.tools.center", more)
    )
  )
);

function syncTopSites() {
  const host = mode.value === "host" ? search.value.trim().toLowerCase() : "";
  for (const chip of topBar.querySelectorAll("[data-host]")) {
    chip.setAttribute("aria-pressed", String(chip.dataset.host.toLowerCase() === host));
  }
}

let topRevision = 0;
async function loadTopSites() {
  const revision = ++topRevision;
  try {
    const res = await call("history.top_sites", { limit: 8 });
    if (revision !== topRevision) return;
    const sites = Array.isArray(res) ? res : Array.isArray(res?.sites) ? res.sites : [];
    if (!sites.length) {
      topBar.hidden = true;
      return;
    }
    topBar.hidden = false;
    mount(
      topBar,
      h("span.muted", { text: t("hist.top_sites") }),
      ...sites.map((site) =>
        h(
          "button.chip",
          {
            title: `${site.host} (${site.visits})`,
            attrs: { "data-action": "top-site", "data-host": site.host },
            onclick: event => {
              delayedSearch.cancel();
              const clear = event.currentTarget.getAttribute("aria-pressed") === "true";
              search.value = clear ? "" : site.host;
              mode.value = clear ? "all" : "host";
              syncTopSites();
              load(true);
            },
          },
          favicon(site.favicon, site.host),
          h("span", { text: site.host })
        )
      )
    );
    syncTopSites();
  } catch {
    if (revision === topRevision) topBar.hidden = true;
  }
}

const visitNodes = new WeakMap();
function visitRow(visit) {
  const existing = visitNodes.get(visit);
  if (existing) {
    existing.querySelector(".check").checked = selected.has(visit.visit_id);
    return existing;
  }
  const check = h("input.check", {
    type: "checkbox",
    checked: selected.has(visit.visit_id),
    attrs: { "aria-label": (visit.title || visit.url) + " · " + formatTime(visit.visit_time) },
  });
  let extend = false;
  check.addEventListener("click", event => { extend = event.shiftKey; });
  check.addEventListener("change", () => {
    setRange(visit, check.checked, extend);
    extend = false;
  });
  const row = h(
    "div.list-item",
    { dataset: { visit: visit.visit_id } },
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
          onclick: () => forget("history.delete_visit", { id: visit.visit_id, stamp: visit.stamp }, (other) => other.visit_id !== visit.visit_id),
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
            if (ok) await forget("history.delete_url", { id: visit.url_id, url: visit.url }, other => other.url_id !== visit.url_id);
          },
        },
        visit.host
          ? {
              label: t("hist.delete_host"),
              icon: "trash",
              action: "delete-host",
              onclick: async () => {
                const ok = await confirmDialog({
                  title: t("hist.delete_host"),
                  text: t("hist.delete_host.text", { host: visit.host }),
                  confirmLabel: t("common.delete"),
                  danger: true,
                });
                if (ok) {
                  await forget(
                    "history.delete_host",
                    { host: visit.host },
                    (other) => String(other.host || "").toLowerCase() !== String(visit.host).toLowerCase()
                  );
                  loadTopSites();
                }
              },
            }
          : null,
      ].filter(Boolean))
    )
  );
  visitNodes.set(visit, row);
  return row;
}

/** Deletes visits through `command` and drops them from the list. */
async function forget(command, args, keep) {
  try {
    await call(command, args);
    // "Remove all visits to this page" can take more than one visit_id -
    // every one of them, not just `id` itself, leaves the selection too.
    afterRemoval(keep);
  } catch (error) {
    removalFailed(error);
  }
}

let deletingSelection = false;
const removed = new Set();

const selectedCount = h("span", { attrs: { role: "status" } });
const removeSelected = h("button.btn.small.danger", {
  text: t("hist.delete_selected"),
  onclick: () => deleteSelected([...selected.keys()], [...selected.values()]),
});
const clearSelection = h("button.linkish", {
  title: t("hist.clear_selection"),
  attrs: { "aria-label": t("hist.clear_selection") },
  onclick: () => {
    const current = visitNodes.get(visits[positions.get(anchor)])?.querySelector(".check");
    deselect();
    (current || search).focus();
  },
}, icon("close"), h("span", { text: t("hist.clear_selection") }));
bulkBar.hidden = true;
bulkBar.append(selectedCount, removeSelected, clearSelection);

function deselect() {
  selected.clear();
  anchor = null;
  for (const box of list.querySelectorAll(".check:checked")) box.checked = false;
  renderBulkBar();
}

list.addEventListener("keydown", event => {
  if (event.key !== "Escape" || !selected.size || deletingSelection || event.defaultPrevented) return;
  event.preventDefault();
  deselect();
});

function renderBulkBar() {
  bulkBar.hidden = !selected.size;
  if (!selected.size) return;
  selectedCount.textContent = tn("hist.selected", selected.size);
  removeSelected.disabled = deletingSelection;
}

async function deleteSelected(ids, stamps) {
  if (deletingSelection) return;
  const gen = latest;
  const ok = await confirmDialog({
    title: t("hist.delete_selected.title"),
    text: tn("hist.delete_selected.text", ids.length),
    confirmLabel: t("common.delete"),
    danger: true,
  });
  if (!ok || gen !== latest || !selected.size) return;
  // Chromium can blur the disabled button immediately or on the next frame.
  const restoreFocus = document.activeElement === removeSelected || document.activeElement === document.body;
  deletingSelection = true;
  renderBulkBar();
  try {
    await call("history.delete_selected", { ids, stamps });
    for (const id of ids) removed.add(id);
    try { afterRemoval(visit => !removed.has(visit.visit_id), restoreFocus); }
    finally { removed.clear(); }
  } catch (error) {
    removalFailed(error);
  } finally {
    deletingSelection = false;
    renderBulkBar();
    if (restoreFocus && document.activeElement === document.body && !bulkBar.hidden) removeSelected.focus();
  }
}

function afterRemoval(keep, restoreFocus = false) {
  // Retain every unaffected node, including focus and any open menu.
  const active = document.activeElement;
  const fromBulk = restoreFocus && (active === document.body || active === removeSelected);
  let focusIndex = -1;
  let write = 0;
  for (const visit of visits) {
    if (keep(visit)) {
      positions.set(visit.visit_id, write);
      visits[write++] = visit;
      continue;
    }
    selected.delete(visit.visit_id);
    positions.delete(visit.visit_id);
    if (anchor === visit.visit_id) anchor = null;
    const node = visitNodes.get(visit);
    if (node?.contains(active) || (fromBulk && focusIndex < 0)) focusIndex = write;
    const group = node?.parentElement;
    node?.remove();
    if (group && !group.childElementCount) {
      const heading = group.previousElementSibling;
      if (heading?.classList.contains("day-heading")) heading.remove();
      group.remove();
    }
  }
  visits.length = write;
  if (visits.length) renderBulkBar();
  else render();
  if (focusIndex >= 0) {
    const next = visits[Math.min(focusIndex, visits.length - 1)];
    (visitNodes.get(next)?.querySelector("a.title") || search).focus();
  }
  refreshStats();
  // An outstanding query may still contain the deleted visits. Supersede
  // its snapshot, or restart if deleting the last loaded row lost the cursor.
  if (mode.value === "host" || mode.value === "url" || loading || (!visits.length && !exhausted)) load(true);
}

function render(start = 0) {
  // A change broadcast from the host can follow a local removal. Preserve
  // the same visit across that refresh, even if its day group changed.
  const active = document.activeElement;
  const previous = !start && list.contains(active) ? active.closest("[data-visit]") : null;
  if (!start) { positions.clear(); renderBulkBar(); }
  if (visits.length === 0) {
    const state = query
      ? emptySearch(t("hist.no_match"), search, () => {
          delayedSearch.cancel();
          mode.value = "all";
          syncTopSites();
          load(true);
        })
      : emptyState("history", t("hist.empty.title"), t("hist.empty.text"));
    mount(list, state);
  } else {
    const nodes = [];
    // Continue the existing last day instead of recreating every earlier
    // checkbox, icon, event listener and link on every page of results.
    const liveGroup = start && list.lastElementChild?.classList.contains("list") ? list.lastElementChild : null;
    let day = liveGroup ? visits[start - 1].day || dayKey(visits[start - 1].visit_time) : null;
    let group = liveGroup;
    let liveBatch = null;
    for (let i = start; i < visits.length; i++) {
      const visit = visits[i];
      positions.set(visit.visit_id, i);
      const key = visit.day || dayKey(visit.visit_time);
      if (key !== day) {
        day = key;
        nodes.push(h("div.day-heading", { text: dayLabel(visit.visit_time) }));
        group = h("div.list");
        nodes.push(group);
      }
      if (group === liveGroup) {
        if (!liveBatch) liveBatch = document.createDocumentFragment();
        liveBatch.appendChild(visitRow(visit));
      } else {
        group.appendChild(visitRow(visit));
      }
    }
    if (liveBatch) liveGroup.appendChild(liveBatch);
    if (start) {
      if (nodes.length) list.append(...nodes);
    } else {
      mount(list, nodes);
    }
  }
  if (previous) {
    const row = list.querySelector(`[data-visit="${CSS.escape(previous.dataset.visit)}"]`);
    const control = active.matches(".check") ? ".check" : active.matches("button") ? "button" : "a.title";
    (row?.querySelector(control) || search).focus({ preventScroll: true });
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

async function load(reset, summary = false) {
  const revision = statsRevision;
  // The next page continues the list on screen; while that list is still
  // being replaced, there is nothing to continue yet.
  const requested = search.value.trim();
  if (!reset && (loading || requested !== query)) return;
  const mine = ++latest;
  // Input can change before the debounce starts the next request.
  const isCurrent = () => mine === latest && requested === search.value.trim();
  loading = true;
  try {
    // Where the list ends: visits of the same millisecond are told apart
    // by their id, so none is skipped at the edge of a page.
    const end = reset || visits.length === 0 ? null : visits[visits.length - 1];
    const reply = await call("history.query", {
      text: requested,
      before: end ? end.visit_time : null,
      before_id: end ? end.visit_id : null,
      limit: PAGE,
      grouped_icons: true, ...(mode.hidden ? {} : { mode: mode.value, url_refs: true }),
    });
    if (!isCurrent()) return;
    const page = Array.isArray(reply) ? reply : reply?.items || [];
    const icons = !Array.isArray(reply) && reply?.icons && typeof reply.icons === "object" ? reply.icons : null;
    mode.hidden = !Array.isArray(reply?.days);
    for (const [i, owner] of reply?.url_refs || []) page[i].url = page[owner].url;
    const days = reply?.days || [];
    const aliases = reply?.aliases || {};
    let at = 0, day;
    for (let i = 0; i < page.length; i++) {
      if (days[at]?.[0] === i) day = days[at++][1];
      const visit = page[i];
      visit.day = day;
      const host = Object.hasOwn(aliases, visit.host) ? aliases[visit.host] : visit.host;
      if (!visit.favicon && icons && Object.hasOwn(icons, host)) visit.favicon = icons[host];
    }
    const start = reset ? 0 : visits.length;
    if (reset) {
      selected.clear();
      anchor = null;
      visits = page;
    } else {
      visits.push(...page);
    }
    query = requested;
    exhausted = page.length < PAGE;
    if (reply?.stats && revision === statsRevision) {
      statsRevision++;
      stats = reply.stats;
    }
    render(start);
    if (summary && !reply?.stats && revision === statsRevision) await refreshStats();
  } catch (error) {
    if (!isCurrent()) return;
    if (reset) {
      selected.clear();
      anchor = null;
      visits = [];
      positions.clear();
      more.hidden = true;
      renderBulkBar();
      mount(list, retryList(error, () => load(true, summary)));
    } else {
      showError(error);
    }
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
  resetList();
  if (range !== "all") await load(true, true);
}

function removalFailed(error) {
  showError(error);
  if (error.code === "history_changed") {
    resetList();
    load(true);
    refreshStats();
  }
}

// A reply queued before a full clear in another window must not restore
// the old rows, selection or visit count.
function resetList() {
  latest++;
  statsRevision++;
  loading = false;
  visits = [];
  selected.clear();
  anchor = null;
  stats = { urls: 0, visits: 0 };
  exhausted = true;
  render();
}

on("history.cleared", () => {
  resetList();
});
on("history.changed", () => {
  load(true, true);
  loadTopSites();
});
await Promise.all([load(true, true), loadTopSites()]);
