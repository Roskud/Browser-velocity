// velocity://downloads
import { call, on } from "../lib/bridge.js";
import { h, icon, mount, debounce } from "../lib/dom.js";
import { t } from "../lib/i18n.js";
import { fileBadge, finalizing, patchBytes, rateExpiry, reconcileDownloads, retryHandler, stateLine, transferPercent } from "../lib/download-state.js";
import { dayLabel } from "../lib/format.js";
import { select, initPage, confirmDialog, emptyState, emptySearch, retryList, showError, toast, popupMenu } from "../lib/page.js";

await initPage("page.downloads");

let items = [];
let query = "";
const PAGE = 100;
let depth = 1;
let exhausted = true;
const more = h("button.btn", { text: t("hist.more"), hidden: true, onclick: () => load(true) });
const inFlightBytes = new Map();

const list = h("div.list.downloads");
// Clears finished downloads by state or time range using a dropdown menu.
async function runClear(args, titleKey, textKey) {
  const ok = await confirmDialog({
    title: t(titleKey),
    text: t(textKey),
    confirmLabel: t("dl.clear"),
    danger: true,
  });
  if (!ok) return;
  clear.disabled = true;
  try {
    try {
      await call("downloads.clear", args);
    } catch (error) {
      showError(error);
    }
    await load();
  } finally {
    clear.disabled = false;
  }
}

const clear = h(
  "button.btn",
  {
    hidden: true,
    attrs: { "data-action": "clear", "aria-haspopup": "menu" },
    onclick: () =>
      popupMenu(clear, [
        { label: t("dl.clear.completed"), action: "clear-completed", onclick: () => runClear({ state: "completed" }, "dl.clear.completed", "dl.clear.completed.text") },
        { label: t("dl.clear.failed"), action: "clear-failed", onclick: () => runClear({ state: "failed_and_cancelled" }, "dl.clear.failed", "dl.clear.failed.text") },
        "-",
        { label: t("dl.clear.day"), action: "clear-day", onclick: () => runClear({ range: "day" }, "dl.clear.day", "dl.clear.range.text") },
        { label: t("dl.clear.week"), action: "clear-week", onclick: () => runClear({ range: "week" }, "dl.clear.week", "dl.clear.range.text") },
        "-",
        { label: t("dl.clear"), action: "clear-all", danger: true, onclick: () => runClear({}, "dl.clear", "dl.clear.text") },
      ]),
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
    more.hidden = true;
    delayedSearch();
  },
});
const statusFilter = select([
  ["", t("common.all")], ["completed", t("dl.completed_filter")],
  ["interrupted", t("dl.state.interrupted")], ["cancelled", t("dl.state.cancelled")],
  ["in_progress", t("dl.active_filter")], ["paused", t("dl.paused_filter")],
], "", applySearch);
statusFilter.setAttribute("aria-label", t("perf.col.state"));
const extension = h("input.input", { placeholder: ".pdf", title: t("dl.file_extension"), attrs: { "aria-label": t("dl.file_extension"), maxlength: "32" },
  oninput: () => { clear.hidden = more.hidden = true; delayedSearch(); } });
const direction = select([
  ["newest", t("common.newest")], ["oldest", t("common.oldest")],
], "newest", applySearch);
direction.setAttribute("aria-label", t("common.sort"));
function filters() {
  return { state: statusFilter.value, extension: extension.value.trim(), oldest: direction.value === "oldest" };
}
let appliedFilters = "";
const delayedSearch = debounce(applySearch, 180);

function applySearch() {
  delayedSearch.cancel();
  depth = 1;
  return load();
}

const retryFailedBtn = h(
  "button.btn",
  {
    hidden: true,
    attrs: { "data-action": "retry-failed" },
    onclick: async () => {
      retryFailedBtn.disabled = true;
      try {
        const res = await call("downloads.retry_failed");
        toast(t("dl.retry_failed.done", { count: res?.count || 0 }));
      } catch (error) {
        showError(error);
      } finally {
        retryFailedBtn.disabled = false;
      }
    },
  },
  icon("reload"),
  t("dl.retry_failed")
);
mount(
  document.getElementById("app"),
  h(
    "div.main",
    h(
      "div.content",
      h(
        "div.page-header",
        h("h1", icon("download"), t("page.downloads")),
        h(
          "div.actions",
          retryFailedBtn,
          clear,
          h(
            "button.btn",
            { attrs: { "data-action": "open-folder" }, onclick: () => call("downloads.open_dir").catch(showError) },
            icon("folder"),
            t("dl.open_folder")
          )
        )
      ),
      h("div.tools.download-filters", h("div.search-box.grow", icon("search"), search), extension, statusFilter, direction),
      list,
      h("div.tools.center", more)
    )
  )
);

const fileName = (item) => (typeof item === "string" ? item : item.file_name || item.path).split(/[\\/]/).pop() || (typeof item === "string" ? item : item.path);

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
  if (command !== "downloads.open" && command !== "downloads.show") await load();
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
  const value = String(transferPercent(item));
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

function sourceButton(item) {
  const url = item.copyable_url !== undefined ? item.copyable_url : item.url;
  if (!url || !/^https?:\/\//i.test(url)) return null;
  if (item.copyable_url === undefined) {
    try {
      const source = new URL(url);
      if (source.username || source.password) return null;
    } catch {
      return null;
    }
  }
  const label = t("dl.copy_source");
  return h("button.icon-btn", {
    title: label,
    attrs: { "aria-label": label, "data-action": "copy-source" },
    onclick: async () => {
      try {
        await navigator.clipboard.writeText(url);
        toast(t("common.copied"));
      } catch {
        toast(t("error.clipboard_failed"), "danger");
      }
    },
  }, icon("link"));
}

function itemRow(item) {
  const active = item.state === "in_progress" || item.state === "paused";
  const done = item.state === "completed";
  const label = fileName(item);
  const name = h(done ? "button.linkish.title" : "div.title", { text: label, title: label });
  if (done) name.addEventListener("click", () => open(item));
  // Failed, or stopped by the engine and waiting to be resumed (a network
  // failure): the line under it says why, in red.
  const failed = (!active && !done && item.state !== "cancelled") || stopped(item);
  const hiddenSource = item.source_hidden ?? /^(data|blob):/i.test(item.url);
  return h(
    "div.list-item.download",
    { class: item.state },
    fileBadge(item.path, item.badge),
    h(
      "div.grow",
      name,
      h("div.sub", { text: hiddenSource ? t("dl.source_hidden") : item.url,
        title: hiddenSource ? "" : item.url }),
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
      item.state === "in_progress" && !(item.finalizing ?? finalizing(item))
        ? h("button.icon-btn", { title: t("dl.pause"), attrs: { "aria-label": t("dl.pause"), "data-action": "pause-resume" }, onclick: () => act("downloads.pause", item.id) }, icon("pause"))
        : null,
      item.state === "paused"
        ? h("button.icon-btn", { title: t("dl.resume"), attrs: { "aria-label": t("dl.resume"), "data-action": "pause-resume" }, onclick: () => act("downloads.resume", item.id) }, icon("play"))
        : null,
      active ? h("button.icon-btn", { title: t("common.cancel"), attrs: { "aria-label": t("common.cancel"), "data-action": "cancel" }, onclick: () => act("downloads.cancel", item.id) }, icon("close")) : null,
      done ? h("button.icon-btn", { title: t("dl.show"), attrs: { "aria-label": t("dl.show"), "data-action": "show" }, onclick: () => act("downloads.show", item.id) }, icon("folder")) : null,
      // A failed or cancelled download from the web can be started again.
      !active && !done && !!item.retryable
        ? h(
            "button.icon-btn",
            { title: t("dl.retry"), attrs: { "aria-label": t("dl.retry"), "data-action": "retry" }, onclick: retryHandler(item.id, () => act("downloads.retry", item.id)) },
            icon("reload")
          )
        : null,
      sourceButton(item),
      // Only takes it off the list: the file stays where it is.
      !active
        ? h(
            "button.icon-btn",
            {
              title: t("dl.remove"),
              attrs: { "aria-label": t("dl.remove"), "data-action": "remove" },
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
  return (item.total_bytes > 0 ? 1 : 0) | (stopped(item) ? 2 : 0) | (finalizing(item) ? 4 : 0);
}

function captureRowFocus() {
  const active = document.activeElement;
  const action = active && list.contains(active) ? active.dataset?.action : null;
  return action ? { before: active, action, after: null } : { before: null, action: null, after: null };
}

function rowFor(item, focus) {
  const shape = shapeOf(item);
  const known = rows.get(item.id);
  if (known && known.shape === shape && known.state === item.state && known.path === item.path &&
      known.url === item.url && known.danger === item.danger) {
    // The same row: only the bar and the line under it change.
    known.item = item;
    updateProgress(known.bar, item);
    const line = known.line;
    const text = stateLine(item) + (item.danger === "executable" && item.state === "completed" ? ` · ${t("dl.executable")}` : "");
    if (line && line.textContent !== text) line.textContent = text;
    return known.node;
  }
  const node = itemRow(item);
  if (focus.before && known?.node.contains(focus.before)) {
    focus.after =
      node.querySelector(`[data-action="${CSS.escape(focus.action)}"]`) ||
      node.querySelector('[data-action="pause-resume"], [data-action="show"], [data-action="remove"]');
  }
  rows.set(item.id, {
    shape, state: item.state, path: item.path, url: item.url, danger: item.danger, node, item,
    bar: node.querySelector(".bar"),
    line: node.querySelector(".grow > .sub:last-child"),
  });
  return node;
}

const headings = new Map();
let renderedMinute = -1;
function render(hasFinished) {
  // Retain a safe keyboard target when the selected download disappears.
  // Read focus after the IPC reply so typing in another field wins.
  const active = document.activeElement;
  const removing = list.contains(active) && active.dataset.action === "remove"
    ? active.closest(".download") : null;
  const removedIndex = removing ? Array.prototype.indexOf.call(list.getElementsByClassName("download"), removing) : -1;
  if (items.length === 0) {
    rows.clear();
    headings.clear();
    mount(
      list,
      query || extension.value || statusFilter.value ? emptySearch(t("dl.no_match"), search, () => {
        extension.value = statusFilter.value = "";
        applySearch();
      }) : emptyState("download", t("dl.empty.title"), t("dl.empty.text"))
    );
  } else {
    const focus = captureRowFocus();
    const nodes = [];
    const minute = Math.floor(Date.now() / 60000);
    if (minute !== renderedMinute) headings.clear();
    let lastDay;
    for (const item of items) {
      if (item.day && item.day !== lastDay) {
        lastDay = item.day;
        if (!headings.has(lastDay)) headings.set(lastDay, h("div.day-heading", { text: dayLabel(item.started_at) }));
        nodes.push(headings.get(lastDay));
      }
      const known = rows.get(item.id);
      if (minute === renderedMinute && item.cache_key && known?.item === item) nodes.push(known.node);
      else nodes.push(rowFor(item, focus));
    }
    renderedMinute = minute;
    // Compare node identities directly. Progress updates need no second
    // serialization of the entire list of paths and URLs.
    if (nodes.length !== list.childElementCount || nodes.some((node, i) => node !== list.children[i])) {
      if (!list.querySelector(".download")) {
        const batch = document.createDocumentFragment();
        batch.append(...nodes);
        list.replaceChildren(batch);
      } else reconcileDownloads(list, nodes);
      for (const [day, node] of headings) if (!node.isConnected) headings.delete(day);
      focus.after?.focus({ preventScroll: true });
      const present = new Set(items.map((item) => item.id));
      for (const id of rows.keys()) if (!present.has(id)) rows.delete(id);
    }
  }
  if (removing && !removing.isConnected && document.activeElement === document.body) {
    const remaining = list.getElementsByClassName("download");
    const target = remaining[Math.min(removedIndex, remaining.length - 1)];
    (target?.querySelector("button.title, [data-action='copy-source']") || search).focus();
  }
  // Show "Retry all failed" when any retryable failed/cancelled download is visible.
  retryFailedBtn.hidden = !items.some(
    (item) => (item.state === "interrupted" || item.state === "cancelled") && !!item.retryable
  );
  clear.hidden = !(hasFinished ?? items.some((item) => item.state !== "in_progress" && item.state !== "paused"));
  more.hidden = exhausted || search.value.trim() !== query;
}

// Coalesce structural changes. Byte updates use the existing row directly.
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

async function load(append = false) {
  const text = search.value.trim();
  const filter = filters();
  const signature = JSON.stringify(filter);
  if (append && (loading || exhausted || text !== query || signature !== appliedFilters)) return;
  clearTimeout(pending);
  pending = 0;
  loading = true;
  more.disabled = true;
  again = false;
  lastLoad = performance.now();
  const mine = ++latest;
  const current = () => mine === latest && text === search.value.trim() && signature === JSON.stringify(filters());
  inFlightBytes.clear();
  try {
    // One lookahead row avoids an empty last page. Rebuild the loaded
    // window only on structural changes, never on a byte update.
    const next = append ? items.slice() : [];
    const reuse = !append && text === query && signature === appliedFilters;
    const pages = reuse ? depth : 1;
    let end = false;
    let hasFinished = append ? undefined : false;
    for (let i = 0; i < pages; i++) {
      const tail = next.at(-1);
      // Include a few neighbours so a new download at the head does
      // not force the entire history to cross IPC again.
      const known = [];
      if (reuse) {
        const start = Math.max(0, i * PAGE - 4);
        const stop = Math.min(items.length, (i + 1) * PAGE + 4);
        for (let k = start; k < stop; k++) {
          const row = items[k];
          const key = row.cache_key || row.progress_key;
          if (key) known.push([row.id, key]);
        }
      }
      const args = { text, limit: PAGE + 1, before: tail ? [tail.started_at, tail.id] : null };
      if (!direction.hidden) Object.assign(args, { filter, known });
      let answer = await call("downloads.list", args);
      if (!current()) return;
      if (answer?.items?.some(row => typeof row === "number" ? !rows.has(row) : row.progress && !rows.has(row.progress[0]))) {
        // A missing local row invalidates this page only.
        delete args.known;
        answer = await call("downloads.list", args);
      }
      if (!current()) return;
      direction.hidden = extension.hidden = statusFilter.hidden = Array.isArray(answer);
      if (typeof answer?.has_finished === "boolean") hasFinished = answer.has_finished;
      else if (!answer?.queue) hasFinished = undefined;
      else if (answer.queue.finished) hasFinished = true;
      const entries = Array.isArray(answer) ? answer : answer?.items || [];
      const days = answer?.days || [];
      let at = 0, day;
      for (let j = 0; j < Math.min(entries.length, PAGE); j++) {
        if (days[at]?.[0] === j) day = days[at++][1];
        const entry = entries[j];
        let item = typeof entry === "number" ? rows.get(entry)?.item : entry;
        if (entry.progress) {
          const [id, received_bytes, total_bytes] = entry.progress;
          item = { ...rows.get(id).item, received_bytes, total_bytes };
        }
        if (!item) continue;
        next.push(item.day === day ? item : { ...item, day });
      }
      end = entries.length <= PAGE;
      if (end) break;
    }
    if (inFlightBytes.size) {
      for (const item of next) {
        if (patchBytes(item, inFlightBytes.get(item.id))) rates.track(item);
      }
    }
    exhausted = end;
    depth = Math.max(1, Math.ceil(next.length / PAGE));
    appliedFilters = signature;
    query = text;
    items = next;
    render(hasFinished);
  } catch (error) {
    if (!current()) return;
    if (items.length && query === text && signature === appliedFilters) showError(error);
    else {
      items = [];
      rows.clear();
      headings.clear();
      clear.hidden = more.hidden = true;
      mount(list, retryList(error, applySearch));
    }
  } finally {
    if (mine === latest) {
      inFlightBytes.clear();
      more.disabled = false;
      loading = false;
      if (again) requestLoad();
    }
  }
}

const dirtyRows = new Set();
let paint = 0;
function flushProgress() {
  paint = 0;
  for (const id of dirtyRows) {
    const known = rows.get(id);
    if (!known) continue;
    const focus = captureRowFocus();
    const node = rowFor(known.item, focus);
    if (known.node !== node) {
      known.node.replaceWith(node);
      focus.after?.focus({ preventScroll: true });
    }
  }
  dirtyRows.clear();
}

const rates = rateExpiry(id => {
  const item = rows.get(id)?.item;
  if (!item?.bytes_per_second || item.state !== "in_progress") return;
  item.bytes_per_second = 0;
  item.seconds_left = 0;
  dirtyRows.add(id);
  if (!paint) paint = requestAnimationFrame(flushProgress);
});

on("downloads.progress", progress => {
  if (document.hidden) return;
  if (loading) inFlightBytes.set(progress.id, progress);
  const known = rows.get(progress.id);
  if (!patchBytes(known?.item, progress)) return;
  rates.track(known.item);
  dirtyRows.add(progress.id);
  if (!paint) paint = requestAnimationFrame(flushProgress);
});

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) return requestLoad();
  rates.clear();
  for (const { item } of rows.values()) {
    item.bytes_per_second = 0;
    item.seconds_left = 0;
  }
  clearTimeout(pending);
  pending = 0;
  again = false;
});
on("downloads.changed", requestLoad);
await load();
