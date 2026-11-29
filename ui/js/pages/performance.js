// velocity://performance - what the browser measured about itself.
//
// Every number on this page is a measurement taken on this device during
// this session. Nothing is estimated; where a value is not available the
// page says so.
import { call } from "../lib/bridge.js";
import { h, mount } from "../lib/dom.js";
import { t, tn } from "../lib/i18n.js";
import { formatBytes, formatDuration, formatMs, formatNumber } from "../lib/format.js";
import { initPage, section, showError } from "../lib/page.js";

await initPage("page.performance");

const main = h("div.content.wide");
mount(document.getElementById("app"), h("div.main", main));

function tile(label, value, note) {
  return h("div.tile", h("div.tile-label", { text: label }), h("div.tile-value", { text: value }), note ? h("div.tile-note", { text: note }) : null);
}

const KIND_ORDER = ["browser", "renderer", "gpu", "utility", "engine"];

function render(snapshot, tabs) {
  const engine = snapshot.engine_processes || [];
  const engineMemory = engine.reduce((sum, process) => sum + (process.working_set || 0), 0);
  const marks = snapshot.startup || [];
  const longest = Math.max(1, ...marks.map((mark) => mark.at_ms));
  const counters = snapshot.counters || {};
  const live = tabs.tabs.filter((tab) => tab.state === "live").length;
  const asleep = tabs.tabs.filter((tab) => tab.state === "sleeping").length;
  const unloaded = tabs.tabs.filter((tab) => tab.state === "unloaded").length;
  const navigations = (snapshot.navigations || []).slice(-15).reverse();
  mount(
    main,
    h("div.page-header", h("h1", { text: t("page.performance") })),
    h("p.page-sub", { text: t("perf.intro") }),
    h(
      "div.tiles",
      tile(t("perf.uptime"), formatDuration(snapshot.uptime_ms / 1000)),
      tile(
        t("perf.host_memory"),
        snapshot.process ? formatBytes(snapshot.process.working_set) : "–",
        snapshot.process ? t("perf.private", { size: formatBytes(snapshot.process.private_bytes) }) : ""
      ),
      tile(t("perf.engine_memory"), engine.length ? formatBytes(engineMemory) : "–", tn("perf.processes", engine.length)),
      tile(t("perf.tabs"), String(tabs.tabs.length), t("perf.tabs.detail", { live, asleep, unloaded }))
    ),
    section(
      t("perf.startup"),
      h("p.section-note", { text: t("perf.startup.note") }),
      h(
        "div.marks",
        marks.map((mark) =>
          h(
            "div.mark",
            h("span.mark-name", { text: t(`perf.mark.${mark.name}`) === `perf.mark.${mark.name}` ? mark.name : t(`perf.mark.${mark.name}`) }),
            h("div.bar", h("span", { style: { width: `${(mark.at_ms / longest) * 100}%` } })),
            h("span.mark-value", { text: formatMs(mark.at_ms) })
          )
        )
      )
    ),
    section(
      t("perf.processes.title"),
      h(
        "table.table",
        h(
          "thead",
          h(
            "tr",
            h("th", { text: t("perf.col.process") }),
            h("th.num", { text: "PID" }),
            h("th.num", { text: t("perf.col.memory"), title: t("perf.col.memory.hint") }),
            h("th.num", { text: t("perf.col.private"), title: t("perf.col.private.hint") }),
            h("th.num", { text: t("perf.col.cpu"), title: t("perf.col.cpu.hint") })
          )
        ),
        h(
          "tbody",
          snapshot.process
            ? h(
                "tr",
                h("td", { text: t("perf.kind.host") }),
                h("td.num", { text: String(snapshot.process.pid) }),
                h("td.num", { text: formatBytes(snapshot.process.working_set) }),
                h("td.num", { text: formatBytes(snapshot.process.private_bytes) }),
                h("td.num", { text: formatMs(snapshot.process.cpu_ms) })
              )
            : null,
          engine
            .slice()
            .sort((a, b) => KIND_ORDER.indexOf(a.kind) - KIND_ORDER.indexOf(b.kind) || b.working_set - a.working_set)
            .map((process) =>
              h(
                "tr",
                h("td", { text: t(`perf.kind.${process.kind}`) === `perf.kind.${process.kind}` ? process.kind : t(`perf.kind.${process.kind}`) }),
                h("td.num", { text: String(process.pid) }),
                h("td.num", { text: formatBytes(process.working_set) }),
                h("td.num", { text: formatBytes(process.private_bytes) }),
                h("td.num", { text: formatMs(process.cpu_ms) })
              )
            )
        )
      )
    ),
    section(
      t("perf.tabs.title"),
      h("p.section-note", { text: t("perf.tabs.note") }),
      h(
        "table.table.perf-tabs",
        h("thead", h("tr", h("th", { text: t("perf.col.tab") }), h("th.state", { text: t("perf.col.state") }), h("th.action"))),
        h(
          "tbody",
          tabs.tabs.map((tab) =>
            h(
              "tr",
              // One line each: a long title or address is cut short, and
              // shown whole on hover.
              h("td", h("div.cell-main", { text: tab.title || tab.url, title: tab.title || tab.url }), h("div.cell-sub", { text: tab.url, title: tab.url })),
              h("td", { text: t(`perf.state.${tab.state}`) === `perf.state.${tab.state}` ? tab.state : t(`perf.state.${tab.state}`) }),
              h(
                "td.tight",
                tab.id !== tabs.active && tab.state !== "unloaded"
                  ? h("button.btn.small", {
                      text: t("perf.unload"),
                      title: t("perf.unload.hint"),
                      onclick: async () => {
                        try {
                          await call("tabs.discard", { id: tab.id });
                        } catch (error) {
                          showError(error);
                        }
                        refresh();
                      },
                    })
                  : null
              )
            )
          )
        )
      )
    ),
    section(
      t("perf.nav"),
      navigations.length
        ? h(
            "table.table",
            h("thead", h("tr", h("th", { text: t("perf.col.site") }), h("th.num", { text: t("perf.col.load") }), h("th", { text: t("perf.col.result") }))),
            h(
              "tbody",
              navigations.map((nav) =>
                h(
                  "tr",
                  h("td", { text: nav.host || "–" }),
                  h("td.num", { text: formatMs(nav.duration_ms) }),
                  h("td", { text: nav.success ? t("perf.ok") : t("perf.failed") })
                )
              )
            )
          )
        : h("p.section-note", { text: t("perf.nav.none") })
    ),
    section(
      t("perf.counters"),
      h(
        "div.tiles.counters",
        tile(t("perf.webviews"), formatNumber(counters.webviews_created || 0), counters.webviews_created ? t("perf.webviews.avg", { avg: formatMs(counters.webview_create_avg_ms), max: formatMs(counters.webview_create_max_ms) }) : ""),
        tile(
          t("perf.prepared"),
          formatNumber(counters.prepared_views_used || 0),
          counters.prepared_views_used ? t("perf.prepared.avg", { avg: formatMs(counters.prepared_view_avg_ms) }) : t("perf.prepared.none")
        ),
        tile(
          t("perf.switches"),
          formatNumber(counters.tab_switches || 0),
          counters.tab_switches ? t("perf.webviews.avg", { avg: formatMs(counters.tab_switch_avg_ms), max: formatMs(counters.tab_switch_max_ms) }) : ""
        ),
        tile(t("perf.slept"), formatNumber(counters.tabs_slept || 0), t("perf.discarded", { n: counters.tabs_discarded || 0 })),
        tile(t("perf.blocked"), formatNumber(counters.blocked_requests || 0)),
        tile(
          t("perf.db"),
          formatNumber(snapshot.database.jobs),
          t("perf.db.detail", { max: formatMs(snapshot.database.max_micros / 1000) })
        )
      )
    )
  );
}

async function refresh() {
  try {
    const [snapshot, tabs] = await Promise.all([call("perf.snapshot"), call("tabs.list")]);
    render(snapshot, tabs);
  } catch (error) {
    showError(error);
  }
}

await refresh();
// Refresh while the page is visible; an inactive tab costs nothing.
setInterval(() => {
  if (!document.hidden) refresh();
}, 3000);
