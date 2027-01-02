// velocity://performance - what the browser measured about itself.
//
// Every number on this page is a measurement taken on this device during
// this session. Nothing is estimated; where a value is not available the
// page says so.
//
// The page is put together once and then brought up to date in place every
// few seconds: rebuilding it would take the focus from a button, lose a
// press that spans a refresh and close a column's tooltip while it is read.
import { call } from "../lib/bridge.js";
import { h, icon, mount } from "../lib/dom.js";
import { t, tn, has } from "../lib/i18n.js";
import { formatBytes, formatDuration, formatMs, formatNumber } from "../lib/format.js";
import { pollWhileVisible, initPage, section, showError, toast } from "../lib/page.js";

await initPage("page.performance");

const main = h("div.content.wide");
mount(document.getElementById("app"), h("div.main", main));

/** Changes what a node says only if it says something else now. */
function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

function setHidden(node, hidden) {
  if (node.hidden !== hidden) node.hidden = hidden;
}

function setTitle(node, text) {
  if (node.title !== text) node.title = text;
}

/** The words for a code, or the code itself when there are none. */
function named(prefix, code) {
  return has(`${prefix}.${code}`) ? t(`${prefix}.${code}`) : code;
}

/** A tile whose value and note change in place. */
function tile(label) {
  const value = h("div.tile-value");
  const note = h("div.tile-note");
  return {
    node: h("div.tile", h("div.tile-label", { text: label }), value, note),
    set(text, detail) {
      setText(value, text);
      setText(note, detail || "");
      setHidden(note, !detail);
    },
  };
}

/**
 * Fills `body` with a row per item and keeps each item's row from one
 * refresh to the next (by `key`), so that its button stays the element under
 * the pointer and the focus. `make(item)` builds a row (`{ node, ... }`),
 * `update(row, item)` brings it up to date.
 */
function syncRows(body, rows, items, key, make, update) {
  if (rows.size === items.length && items.every((item, index) => {
    const row = rows.get(key(item));
    return row && body.children[index] === row.node;
  })) {
    for (const item of items) update(rows.get(key(item)), item);
    return;
  }
  const wanted = items.map((item) => {
    const id = key(item);
    let row = rows.get(id);
    if (!row) {
      row = make(item);
      rows.set(id, row);
    }
    update(row, item);
    return row.node;
  });
  if (!body.childElementCount && rows.size === wanted.length) {
    const fragment = document.createDocumentFragment();
    for (const node of wanted) fragment.appendChild(node);
    body.appendChild(fragment);
    return;
  }
  const keep = new Set(wanted);
  for (const [id, row] of rows) {
    if (!keep.has(row.node)) {
      row.node.remove();
      rows.delete(id);
    }
  }
  // Only a row out of place is moved: moving a row takes the focus from it.
  wanted.forEach((node, index) => {
    if (body.children[index] !== node) body.insertBefore(node, body.children[index] || null);
  });
}

/** A table row with a cell of each class in `classes` ("" for none). */
function cellsRow(classes) {
  const cells = classes.map((name) => h(name ? `td.${name}` : "td"));
  return { node: h("tr", cells), cells };
}

// ---------------------------------------------------------------- layout --

const tiles = {
  uptime: tile(t("perf.uptime")),
  host: tile(t("perf.host_memory")),
  engine: tile(t("perf.engine_memory")),
  tabs: tile(t("perf.tabs")),
};
const counters = {
  webviews: tile(t("perf.webviews")),
  prepared: tile(t("perf.prepared")),
  switches: tile(t("perf.switches")),
  slept: tile(t("perf.slept")),
  blocked: tile(t("perf.blocked")),
  db: tile(t("perf.db")),
};
const graphics = {
  acceleration: tile(t("perf.gpu.acceleration")),
  process: tile(t("perf.gpu.process")),
  failures: tile(t("perf.gpu.failures")),
};
const gpuBody = h("tbody");
const gpuRows = new Map();
const gpuTable = h(
  "table.table.perf-gpu",
  h(
    "thead",
    h(
      "tr",
      h("th", { text: t("perf.gpu.col.adapter") }),
      h("th", { text: t("perf.gpu.col.vendor") }),
      h("th.num", { text: t("perf.gpu.col.memory") })
    )
  ),
  gpuBody
);
const gpuNone = h("p.section-note", { text: t("perf.gpu.none"), hidden: true });
// Shown once the host has said what there is.
const graphicsSection = section(
  t("perf.gpu.title"),
  h("p.section-note", { text: t("perf.gpu.note") }),
  h("div.tiles.gpu-facts", Object.values(graphics).map((fact) => fact.node)),
  tablePanel(gpuTable),
  gpuNone
);
graphicsSection.hidden = true;
const marks = h("div.marks");
const markRows = new Map();
const processBody = h("tbody");
const processRows = new Map();
const tabBody = h("tbody");
const tabRows = new Map();
const navBody = h("tbody");
const navRows = new Map();
const navTable = h(
  "table.table",
  h("thead", h("tr", h("th", { text: t("perf.col.site") }), h("th.num", { text: t("perf.col.load") }), h("th", { text: t("perf.col.result") }))),
  navBody
);
const navNone = h("p.section-note", { text: t("perf.nav.none") });
// The memory of the system, and whether the browser takes it for short.
const memoryNote = h("p.section-note.perf-memory", { hidden: true, attrs: { role: "status" } });
let timelineRevision = null;

function tablePanel(table) {
  return h("div.perf-table-wrap", table);
}

function build() {
  mount(
    main,
    h("div.page-header", h("h1", icon("zap"), t("page.performance"))),
    h("p.page-sub", { text: t("perf.intro") }),
    h("div.tiles", tiles.uptime.node, tiles.host.node, tiles.engine.node, tiles.tabs.node),
    section(t("perf.startup"), h("p.section-note", { text: t("perf.startup.note") }), marks),
    section(
      t("perf.processes.title"),
      tablePanel(
        h(
          "table.table",
          h(
            "thead",
            h(
              "tr",
              h("th", { text: t("perf.col.process") }),
              h("th.num", { text: t("perf.col.pid") }),
              h("th.num", { text: t("perf.col.memory"), title: t("perf.col.memory.hint") }),
              h("th.num", { text: t("perf.col.private"), title: t("perf.col.private.hint") }),
              h("th.num", { text: t("perf.col.cpu"), title: t("perf.col.cpu.hint") })
            )
          ),
          processBody
        )
      )
    ),
    section(
      t("perf.tabs.title"),
      h("p.section-note", { text: t("perf.tabs.note") }),
      memoryNote,
      tablePanel(
        h(
          "table.table.perf-tabs",
          h("thead", h("tr", h("th", { text: t("perf.col.tab") }), h("th.state", { text: t("perf.col.state") }), h("th.action"))),
          tabBody
        )
      )
    ),
    section(t("perf.nav"), tablePanel(navTable), navNone),
    section(
      t("perf.counters"),
      h("div.tiles.counters", Object.values(counters).map((counter) => counter.node))
    ),
    graphicsSection
  );
}

// ---------------------------------------------------------------- update --

async function unload(id) {
  try {
    const result = await call("tabs.discard", { id });
    if (!result.discarded) toast(t("perf.unload.kept"), "warn");
  } catch (error) {
    showError(error);
  }
  samples.refresh();
}

/** The graphics: the acceleration as set and as the engine runs, its
 * graphics process, and the adapters Windows lists. */
function updateGraphics(gpu, usage) {
  setHidden(graphicsSection, !gpu);
  if (!gpu) return;
  const on = (value) => t(value ? "perf.gpu.on" : "perf.gpu.off");
  // The setting holds from the engine's next start: until then the engine
  // runs as it was started, and the tile says what changes after a restart.
  const running = gpu.engine_accelerated === null || gpu.engine_accelerated === undefined ? gpu.acceleration : gpu.engine_accelerated;
  graphics.acceleration.set(
    on(running),
    running !== gpu.acceleration ? t(gpu.acceleration ? "perf.gpu.after_restart_on" : "perf.gpu.after_restart_off") : ""
  );
  graphics.process.set(
    usage?.count ? formatBytes(usage.working_set) : "–",
    usage?.count ? tn("perf.processes", usage.count) : t("perf.gpu.process_none")
  );
  graphics.failures.set(formatNumber(gpu.failures || 0), t("perf.gpu.failures_note"));
  const adapters = gpu.adapters || [];
  setHidden(gpuTable, adapters.length === 0);
  setHidden(gpuNone, adapters.length > 0);
  syncRows(
    gpuBody,
    gpuRows,
    adapters,
    (adapter, index) => `${adapter.vendor_id}:${adapter.device_id}:${adapter.name}:${index}`,
    () => {
      const name = h("span.gpu-name");
      const badges = h("span.gpu-badges");
      const vendor = h("td");
      const memory = h("td.num");
      return { node: h("tr", h("td", name, badges), vendor, memory), name, badges, vendor, memory };
    },
    (row, adapter) => {
      setText(row.name, adapter.name);
      setTitle(row.name, adapter.name);
      const notes = [adapter.primary ? t("perf.gpu.primary") : "", adapter.software ? t("perf.gpu.software") : ""].filter(Boolean);
      setText(row.badges, notes.length ? ` · ${notes.join(" · ")}` : "");
      setText(row.vendor, named("perf.vendor", adapter.vendor));
      const shared = adapter.shared_memory > 0 ? t("perf.gpu.shared", { size: formatBytes(adapter.shared_memory) }) : "";
      setText(row.memory, adapter.dedicated_memory > 0 ? formatBytes(adapter.dedicated_memory) : shared || "–");
      setTitle(row.memory, shared);
    }
  );
}

/** The line about the memory of the system, and what a shortage of it does. */
function updateMemory(memory) {
  setHidden(memoryNote, !memory);
  if (!memory) return;
  const mb = 1024 * 1024;
  const text = t("perf.system_memory", {
    available: formatBytes(memory.available_mb * mb),
    total: formatBytes(memory.total_mb * mb),
  });
  const shown = memory.short ? `${text} ${t("perf.system_memory.short")}` : text;
  if (memoryNote.textContent !== shown) memoryNote.textContent = shown;
  memoryNote.classList.toggle("is-short", !!memory.short);
}

function update(snapshot) {
  const engine = snapshot.engine_processes || [];
  updateGraphics(snapshot.gpu, snapshot.engine_summary.roles.gpu);
  const engineMemory = snapshot.engine_summary.working_set;
  const { rows, live, asleep, unloaded, crashed = 0 } = snapshot.tab_report;

  tiles.uptime.set(formatDuration(snapshot.uptime_ms / 1000));
  tiles.host.set(
    snapshot.process ? formatBytes(snapshot.process.working_set) : "–",
    snapshot.process ? t("perf.private", { size: formatBytes(snapshot.process.private_bytes) }) : ""
  );
  tiles.engine.set(engine.length ? formatBytes(engineMemory) : "–", tn("perf.processes", engine.length));
  const tabDetail = crashed > 0
    ? `${t("perf.tabs.detail", { live, asleep, unloaded })}, ${t("perf.tabs.crashed", { count: crashed })}`
    : t("perf.tabs.detail", { live, asleep, unloaded });
  tiles.tabs.set(String(snapshot.tabs), tabDetail);
  updateMemory(snapshot.system_memory);

  const { timeline } = snapshot;
  if (timeline.startup) {
    syncRows(
      marks,
      markRows,
      timeline.startup,
      (mark) => mark.name,
      (mark) => {
        const fill = h("span");
        const value = h("span.mark-value");
        return { node: h("div.mark", h("span.mark-name", { text: named("perf.mark", mark.name) }), h("div.bar", fill), value), fill, value };
      },
      (row, mark) => {
        const pct = timeline.scale_ms > 0 ? `${Math.min(100, (mark.at_ms / timeline.scale_ms) * 100)}%` : "0%";
        if (row.fill.style.width !== pct) row.fill.style.width = pct;
        setText(row.value, formatMs(mark.at_ms));
      }
    );
  }

  // The browser's own process first, then the engine's by role.
  const processes = [
    ...(snapshot.process
      ? [snapshot.process.kind === "host" ? snapshot.process : { ...snapshot.process, kind: "host" }]
      : []),
    ...engine,
  ];
  syncRows(
    processBody,
    processRows,
    processes,
    (process) => `${process.kind === "host" ? "host" : "engine"}:${process.pid}`,
    () => cellsRow(["", "num", "num", "num", "num"]),
    (row, process) => {
      const [kind, pid, memory, own, cpu] = row.cells;
      setText(kind, named("perf.kind", process.kind));
      setText(pid, String(process.pid));
      setText(memory, formatBytes(process.working_set));
      setText(own, formatBytes(process.private_bytes));
      setText(cpu, formatMs(process.cpu_ms));
    }
  );

  // One line each: a long title or address is cut short, and shown whole
  // on hover.
  syncRows(
    tabBody,
    tabRows,
    rows,
    (tab) => tab.id,
    () => {
      const title = h("div.cell-main");
      const address = h("div.cell-sub");
      const state = h("td");
      const action = h("td.tight");
      return { node: h("tr", h("td", title, address), state, action), title, address, state, action, button: null };
    },
    (row, tab) => {
      const prev = row.last;
      if (prev && prev.title === tab.title && prev.url === tab.url &&
          prev.state === tab.state && prev.can_unload === tab.can_unload) return;
      row.last = tab;
      const name = tab.title || tab.url;
      setText(row.title, name);
      setTitle(row.title, name);
      setText(row.address, tab.url);
      setTitle(row.address, tab.url);
      setText(row.state, named("perf.state", tab.state));
      if (tab.can_unload && !row.button) {
        row.button = h("button.btn.small", { text: t("perf.unload"), title: t("perf.unload.hint"), onclick: () => unload(tab.id) });
        row.action.appendChild(row.button);
      } else if (!tab.can_unload && row.button) {
        row.button.remove();
        row.button = null;
      }
      if (row.button) {
        const label = t("perf.unload") + " — " + name;
        if (row.button.getAttribute("aria-label") !== label) row.button.setAttribute("aria-label", label);
      }
    }
  );

  // Missing sections have not changed. An empty list clears visible history.
  if (timeline.navigations) {
    const entries = timeline.navigations.map((nav, index) => ({ nav, index }));
    syncRows(
      navBody,
      navRows,
      entries,
      (entry) => entry.index,
      () => cellsRow(["", "num", ""]),
      (row, { nav }) => {
        const [site, duration, result] = row.cells;
        setText(site, nav.host || "–");
        setText(duration, formatMs(nav.duration_ms));
        setText(result, nav.success ? t("perf.ok") : t("perf.failed"));
      }
    );
    setHidden(navTable, timeline.navigations.length === 0);
    setHidden(navNone, timeline.navigations.length > 0);
  }

  const counted = snapshot.counters || {};
  counters.webviews.set(
    formatNumber(counted.webviews_created || 0),
    counted.webviews_created ? t("perf.webviews.avg", { avg: formatMs(counted.webview_create_avg_ms), max: formatMs(counted.webview_create_max_ms) }) : ""
  );
  counters.prepared.set(
    formatNumber(counted.prepared_views_used || 0),
    counted.prepared_views_used ? t("perf.prepared.avg", { avg: formatMs(counted.prepared_view_avg_ms) }) : t("perf.prepared.none")
  );
  counters.switches.set(
    formatNumber(counted.tab_switches || 0),
    counted.tab_switches ? t("perf.webviews.avg", { avg: formatMs(counted.tab_switch_avg_ms), max: formatMs(counted.tab_switch_max_ms) }) : ""
  );
  const forMemory = counted.tabs_unloaded_for_memory || 0;
  counters.slept.set(
    formatNumber(counted.tabs_slept || 0),
    forMemory
      ? t("perf.discarded_memory", { n: counted.tabs_discarded || 0, m: forMemory })
      : t("perf.discarded", { n: counted.tabs_discarded || 0 })
  );
  counters.blocked.set(formatNumber(counted.blocked_requests || 0));
  counters.db.set(formatNumber(snapshot.database.jobs), t("perf.db.detail", { max: formatMs(snapshot.database.max_micros / 1000) }));
}

let built = false;
const samples = pollWhileVisible(async () => {
  try {
    const snapshot = await call("perf.snapshot", { timeline: timelineRevision });
    if (document.hidden) return;
    if (!built) {
      build();
      built = true;
    }
    update(snapshot);
    timelineRevision = snapshot.timeline?.revision ?? timelineRevision;
  } catch (error) {
    showError(error);
  }
}, 3000);
window.addEventListener("pagehide", samples.stop);
