// velocity://proxy - Velocity Proxy Manager.
//
// Everything shown here comes from the host (`proxy.state`); the page keeps
// no copy of its own beyond the current filter and selection. Passwords are
// write-only: they go from an input field to the host and never come back.

import { call, on, send } from "../lib/bridge.js";
import { h, icon, mount, debounce, queryParam } from "../lib/dom.js";
import { t, tn, has } from "../lib/i18n.js";
import { formatBytes, formatMs, relativeTime } from "../lib/format.js";
import {
  initPage,
  sidebar,
  section,
  row,
  toggle,
  select,
  segmented,
  dialog,
  confirmDialog,
  notice,
  emptyState,
  toast,
  showError,
  saveTextFile,
  pickTextFile,
} from "../lib/page.js";

const info = await initPage("page.proxy");

const KINDS = [
  ["http", "HTTP"],
  ["https", "HTTPS"],
  ["socks5", "SOCKS5"],
];
const DEFAULT_PORT = { http: 8080, https: 443, socks5: 1080 };

let state = null;
let current = ["proxies", "rules", "rotation", "safety", "tools"].includes(info.section)
  ? info.section
  : "proxies";
const filter = { text: "", group: "", favorites: false };
const selected = new Set();
/** Result of the last route inspection, kept across re-renders. */
let explained = null;

const main = h("div.content.wide");
const nav = sidebar(
  t("page.proxy"),
  [
    { id: "proxies", icon: "proxy", label: t("pm.nav.proxies") },
    { id: "rules", icon: "filter", label: t("pm.nav.rules") },
    { id: "rotation", icon: "shuffle", label: t("pm.nav.rotation") },
    { id: "safety", icon: "shield", label: t("pm.nav.safety") },
    { id: "tools", icon: "activity", label: t("pm.nav.tools") },
  ],
  current,
  (id) => {
    current = id;
    render();
  }
);
mount(document.getElementById("app"), nav.node, h("div.main", main));

// ---------------------------------------------------------------- helpers --

function proxyById(id) {
  return state.proxies.find((proxy) => proxy.id === id) || null;
}

function endpoint(proxy) {
  const host = proxy.host.includes(":") ? `[${proxy.host}]` : proxy.host;
  return `${host}:${proxy.port}`;
}

async function setSetting(key, value) {
  try {
    await call("settings.set", { key, value });
  } catch (error) {
    showError(error);
  }
  await reload();
}

function restartButton() {
  return h("button.btn.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") });
}

/** Text for a check status code. */
function statusText(status) {
  const key = `pm.status.${status}`;
  return t(key) === key ? status : t(key);
}

/** The "last check" cell of a proxy. */
function checkCell(proxy) {
  if (proxy.checking) {
    return h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") }));
  }
  if (proxy.password_unreadable) {
    return h("div.probe.bad", icon("alert"), h("span", { text: t("pm.password_unreadable") }));
  }
  const check = proxy.last_check;
  if (!check) return h("div.probe.none", { text: t("pm.never_checked") });
  const when = h("span.when", { text: relativeTime(check.checked_at), title: new Date(check.checked_at).toLocaleString() });
  if (!check.ok) {
    return h(
      "div.probe.bad",
      { title: check.error || "" },
      icon("alert"),
      h("div", h("div", { text: statusText(check.status) }), when)
    );
  }
  const facts = [];
  if (check.latency_ms !== null) facts.push(formatMs(check.latency_ms));
  if (check.external_ip) facts.push(check.external_ip);
  // The country is quoted from the check service, never derived here.
  if (check.country) facts.push(check.country);
  return h(
    "div.probe.good",
    {
      title: t("pm.check_detail", {
        connect: check.connect_ms === null ? "–" : formatMs(check.connect_ms),
        tunnel: check.tunnel_ms === null ? "–" : formatMs(check.tunnel_ms),
        latency: check.latency_ms === null ? "–" : formatMs(check.latency_ms),
        source: check.source || "–",
      }),
    },
    icon("check"),
    h("div", h("div", { text: facts.join(" · ") || t("pm.status.ok") }), when)
  );
}

function reliabilityCell(proxy) {
  const percent = proxy.reliability_percent;
  if (percent === null || percent === undefined) return h("span.muted", { text: "–" });
  const kind = percent >= 90 ? "good" : percent >= 50 ? "fair" : "bad";
  return h(
    "div.reliability",
    { class: kind, title: t("pm.reliability_hint", { ok: proxy.reliability.ok, total: proxy.reliability.total }) },
    h("div.bar", h("span", { style: { width: `${percent}%` } })),
    h("span", { text: `${percent}%` })
  );
}

// --------------------------------------------------------------- notices --

function statusNotices() {
  const out = [];
  const gateway = state.gateway;
  if (state.paused) {
    out.push(notice("danger", t("pm.notice.paused"), restartButton()));
  } else if (state.restart_pending || state.restart_needed || (gateway.wanted && !gateway.running)) {
    out.push(notice("warn", t("pm.notice.restart"), restartButton()));
  }
  if (state.blocked) {
    out.push(notice("danger", t("pm.notice.blocked")));
  } else if (state.direct_fallback) {
    out.push(notice("warn", t("pm.notice.direct_fallback")));
  } else if (state.failed_over) {
    const active = proxyById(state.active_id);
    const now = proxyById(state.current_id);
    out.push(
      notice("warn", t("pm.notice.failed_over", { primary: active ? active.name : "?", backup: now ? now.name : "?" }))
    );
  }
  if (state.mode === "fixed" && state.active_id === null) {
    out.push(notice("", t(state.kill_switch ? "pm.notice.choose_proxy_blocked" : "pm.notice.choose_proxy")));
  }
  if (state.mode === "rotation" && state.pool.length === 0) {
    out.push(notice("warn", t("pm.notice.empty_pool")));
  }
  if (state.proxies.some((proxy) => proxy.password_unreadable)) {
    out.push(notice("warn", t("pm.notice.passwords_unreadable")));
  }
  if (!state.vault.persistent) {
    out.push(notice("", t("pm.notice.vault_session")));
  }
  return out;
}

function modeControl() {
  const modes = [
    ["direct", t("proxy.direct")],
    ["system", t("proxy.system")],
    ["fixed", t("pm.mode.fixed")],
    ["rotation", t("proxy.rotation")],
    ["pac", t("proxy.pac")],
  ];
  return h(
    "div.mode-card",
    h(
      "div.mode-head",
      h("div", h("div.mode-title", { text: t("pm.mode.title") }), h("div.mode-desc", { text: t(`pm.mode.desc.${state.mode}`) })),
      segmented(modes, state.mode, async (mode) => {
        if (mode === "pac" && !state.pac_url) {
          toast(t("pm.pac_needs_url"), "danger");
          current = "safety";
          nav.select("safety");
          render();
          return;
        }
        try {
          await call("proxy.set_mode", { mode });
        } catch (error) {
          showError(error);
        }
        await reload();
      })
    ),
    statusNotices()
  );
}

// --------------------------------------------------------------- proxies --

function visibleProxies() {
  const needle = filter.text.trim().toLowerCase();
  return state.proxies.filter((proxy) => {
    if (filter.favorites && !proxy.favorite) return false;
    if (filter.group && proxy.group !== filter.group) return false;
    if (!needle) return true;
    return [proxy.name, proxy.host, String(proxy.port), proxy.group, proxy.username, proxy.kind, proxy.notes]
      .join(" ")
      .toLowerCase()
      .includes(needle);
  });
}

function proxyRow(proxy) {
  const isCurrent = state.current_id === proxy.id && (state.mode === "fixed" || state.mode === "rotation");
  const isSelected = state.active_id === proxy.id && state.mode === "fixed";
  const badges = [];
  if (isCurrent) badges.push(h("span.badge.accent", { text: t("pm.badge.in_use") }));
  else if (isSelected) badges.push(h("span.badge.warn", { text: t("pm.badge.selected_down") }));
  if (proxy.down) badges.push(h("span.badge.danger", { text: t("pm.badge.down"), title: proxy.error || "" }));
  const check = h("input.check", { type: "checkbox", checked: selected.has(proxy.id) });
  check.addEventListener("change", () => {
    if (check.checked) selected.add(proxy.id);
    else selected.delete(proxy.id);
    renderBulkBar();
  });
  return h(
    "tr",
    { class: isCurrent ? "current" : "" },
    h("td.tight", check),
    h(
      "td.tight",
      h(
        "button.icon-btn.star",
        {
          class: proxy.favorite ? "on" : "",
          title: t(proxy.favorite ? "pm.unfavorite" : "pm.favorite"),
          onclick: () => mutate("proxy.set_favorite", { ids: [proxy.id], favorite: !proxy.favorite }),
        },
        icon("star")
      )
    ),
    h(
      "td",
      h("div.cell-main", h("span", { text: proxy.name }), badges),
      h(
        "div.cell-sub",
        {
          text:
            endpoint(proxy) +
            (proxy.username ? ` · ${proxy.username}` : "") +
            (proxy.detail ? ` · ${keyDetail(proxy.detail)}` : "") +
            (proxy.group ? ` · ${proxy.group}` : ""),
        }
      )
    ),
    h("td.tight", h("span.kind", { class: proxy.kind, text: kindLabel(proxy.kind) })),
    h("td", checkCell(proxy)),
    h("td.tight", reliabilityCell(proxy)),
    h(
      "td.tight.actions",
      isCurrent && state.mode === "fixed"
        ? null
        : h("button.btn.small", {
            text: t("pm.use"),
            title: t("pm.use_hint"),
            onclick: () => activate(proxy),
          }),
      h("button.icon-btn", { title: t("pm.test"), onclick: () => test([proxy.id]) }, icon("activity")),
      h("button.icon-btn", { title: t("common.edit"), onclick: () => editProxy(proxy) }, icon("edit")),
      h("button.icon-btn", { title: t("common.delete"), onclick: () => removeProxies([proxy.id]) }, icon("trash"))
    )
  );
}

const bulkBar = h("div.bulk-bar");

function renderBulkBar() {
  const ids = [...selected].filter((id) => proxyById(id));
  if (ids.length === 0) {
    bulkBar.hidden = true;
    return;
  }
  bulkBar.hidden = false;
  mount(
    bulkBar,
    h("span", { text: tn("pm.selected", ids.length) }),
    h("button.btn.small", { text: t("pm.test"), onclick: () => test(ids) }),
    h("button.btn.small", {
      text: t("pm.favorite"),
      onclick: () => mutate("proxy.set_favorite", { ids, favorite: true }),
    }),
    h("button.btn.small", { text: t("pm.set_group"), onclick: () => setGroup(ids) }),
    h("button.btn.small", { text: t("common.export"), onclick: () => exportDialog(ids) }),
    h("button.btn.small.danger", { text: t("common.delete"), onclick: () => removeProxies(ids) }),
    h("button.linkish", {
      text: t("pm.clear_selection"),
      onclick: () => {
        selected.clear();
        render();
      },
    })
  );
}

function proxiesView() {
  const visible = visibleProxies();
  const search = h("input.input", {
    type: "search",
    placeholder: t("pm.search"),
    dataset: { keep: "search" },
    value: filter.text,
    oninput: debounce(() => {
      filter.text = search.value;
      renderTable();
    }, 120),
  });
  const table = h("div.table-wrap");
  const renderTable = () => {
    const rows = visibleProxies();
    if (state.proxies.length === 0) {
      mount(table, emptyState("proxy", t("pm.empty.title"), t("pm.empty.text")));
    } else if (rows.length === 0) {
      mount(table, emptyState("search", t("pm.no_match"), ""));
    } else {
      const all = h("input.check", { type: "checkbox", checked: rows.every((proxy) => selected.has(proxy.id)) });
      all.addEventListener("change", () => {
        for (const proxy of rows) {
          if (all.checked) selected.add(proxy.id);
          else selected.delete(proxy.id);
        }
        renderTable();
        renderBulkBar();
      });
      mount(
        table,
        h(
          "table.table.proxy-table",
          h(
            "thead",
            h(
              "tr",
              h("th.tight", all),
              h("th.tight"),
              h("th", { text: t("pm.col.proxy") }),
              h("th.tight", { text: t("pm.col.type") }),
              h("th", { text: t("pm.col.check") }),
              h("th.tight", { text: t("pm.col.reliability"), title: t("pm.col.reliability_hint") }),
              h("th.tight")
            )
          ),
          h("tbody", rows.map(proxyRow))
        )
      );
    }
  };
  renderTable();
  renderBulkBar();
  const groups = [["", t("pm.all_groups")], ...state.groups.map((group) => [group, group])];
  return [
    h(
      "div.page-header",
      h("h1", { text: t("page.proxy") }),
      h(
        "div.actions",
        h("button.btn", { onclick: () => importDialog() }, icon("upload"), t("common.import")),
        h(
          "button.btn",
          { disabled: state.proxies.length === 0, onclick: () => exportDialog([]) },
          icon("download"),
          t("common.export")
        ),
        h(
          "button.btn",
          { disabled: state.proxies.length === 0, onclick: () => test([]) },
          icon("activity"),
          t("pm.test_all")
        ),
        h("button.btn", { onclick: () => keyDialog() }, icon("shield-check"), t("pm.key.add")),
        h("button.btn.primary", { onclick: () => editProxy(null) }, icon("plus"), t("pm.add"))
      )
    ),
    modeControl(),
    h(
      "div.tools",
      h("div.search-box", icon("search"), search),
      state.groups.length
        ? select(groups, filter.group, (value) => {
            filter.group = value;
            renderTable();
          })
        : null,
      h(
        "label.check-row",
        h("input.check", {
          type: "checkbox",
          checked: filter.favorites,
          onchange: (event) => {
            filter.favorites = event.target.checked;
            renderTable();
          },
        }),
        h("span", { text: t("pm.only_favorites") })
      ),
      h("div.spacer"),
      h("span.muted", { text: tn("proxy.pool", visible.length) })
    ),
    bulkBar,
    table,
  ];
}

async function mutate(command, args) {
  try {
    const result = await call(command, args);
    await reload();
    return result;
  } catch (error) {
    showError(error);
    return null;
  }
}

async function activate(proxy) {
  try {
    const result = await call("proxy.activate", { id: proxy.id });
    toast(result.restart ? t("proxy.restart_needed") : t("toast.proxy_switched", { name: proxy.name }), "ok");
  } catch (error) {
    showError(error);
  }
  await reload();
}

async function test(ids) {
  try {
    const result = await call("proxy.test", { ids });
    if (result.started.length === 0) toast(t("pm.nothing_to_test"));
  } catch (error) {
    showError(error);
  }
  await reload();
}

async function removeProxies(ids) {
  const names = ids.map((id) => proxyById(id)).filter(Boolean);
  if (names.length === 0) return;
  const usedByRules = state.rules.filter((rule) => ids.includes(rule.proxy_id)).length;
  const text =
    (names.length === 1 ? t("pm.delete.one", { name: names[0].name }) : tn("pm.delete.many", names.length)) +
    (usedByRules ? " " + tn("pm.delete.rules", usedByRules) : "") +
    (ids.includes(state.active_id) ? " " + t("pm.delete.active") : "") +
    " " +
    t("pm.delete.stores");
  const ok = await confirmDialog({
    title: t("pm.delete.title"),
    text,
    confirmLabel: t("common.delete"),
    danger: true,
  });
  if (!ok) return;
  for (const id of ids) selected.delete(id);
  await mutate("proxy.delete", { ids });
}

async function setGroup(ids) {
  const input = h("input.input", { type: "text", maxLength: 40, placeholder: t("pm.group_placeholder"), attrs: { list: "pm-groups" } });
  const ok = await dialog({
    title: t("pm.set_group"),
    iconName: "folder",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("pm.field.group") }), input, groupList()),
        h("div.hint", { text: t("pm.group_hint") })
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      { label: t("common.apply"), kind: "primary", value: true },
    ],
  });
  if (ok === true) await mutate("proxy.set_group", { ids, group: input.value });
}

function groupList() {
  return h("datalist", { id: "pm-groups" }, state.groups.map((group) => h("option", { value: group })));
}

/** How each thing the host can say about a proxy's safety is shown. */
const NOTE_CLASS = {
  link_encrypted: "ok",
  link_unencrypted: "warn",
  credentials_cleartext: "warn",
  vless_unencrypted: "warn",
  vless_certificate_unverified: "warn",
  vless_tls_fingerprint: "",
  operator_sees_destinations: "",
};

function safetyNotes(codes) {
  return codes.map((code) => {
    const kindClass = NOTE_CLASS[code] || "";
    return h("div.safety-note", { class: kindClass }, icon(kindClass === "ok" ? "lock" : "info"), h("span", { text: t(`pm.note.${code}`) }));
  });
}

function noteList(kind, hasAuth) {
  // Mirrors `security_notes` of the host; shown while editing, before the
  // proxy exists.
  const notes = [];
  if (kind === "https") notes.push("link_encrypted");
  else {
    notes.push("link_unencrypted");
    if (hasAuth) notes.push("credentials_cleartext");
  }
  notes.push("operator_sees_destinations");
  return safetyNotes(notes);
}

/** "HTTP", "SOCKS5" - and "VPN" for a key. */
function kindLabel(kind) {
  return kind === "vless" ? t("pm.key.kind") : kind.toUpperCase();
}

/** What protects a key's connection, in the user's language. */
function keyDetail(detail) {
  return detail
    .replace("TLS, certificate not verified", t("pm.key.detail.unverified"))
    .replace("no encryption", t("pm.key.detail.none"));
}

function checkSummary(result) {
  if (!result.ok) {
    return notice("danger", h("div", h("b", { text: statusText(result.status) }), result.error ? h("div", { text: result.error }) : null));
  }
  const lines = [
    [t("pm.result.connect"), result.connect_ms === null ? "–" : formatMs(result.connect_ms)],
    [t("pm.result.tunnel"), result.tunnel_ms === null ? "–" : formatMs(result.tunnel_ms)],
    [t("pm.result.latency"), result.latency_ms === null ? "–" : formatMs(result.latency_ms)],
    [t("pm.result.ip"), result.external_ip || t("pm.result.not_reported")],
    [
      t("pm.result.country"),
      result.country ? t("pm.result.country_by", { country: result.country, source: result.source || "" }) : t("pm.result.not_reported"),
    ],
  ];
  return notice(
    "ok",
    h("div.result-grid", lines.map(([label, value]) => [h("span.muted", { text: label }), h("span", { text: value })]))
  );
}

// ---------------------------------------------------------------- VPN keys --

/** Why a line of pasted keys cannot be used. */
function keyProblem(key) {
  const known = `pm.key.error.${key.code}`;
  return has(known) ? t(known, { what: key.subject || "" }) : key.message || key.code;
}

/** What a text of keys holds, as the host read it. */
function keyPreview(preview) {
  if (!preview || preview.total === 0) return [];
  const rows = preview.keys.map((key) =>
    key.ok
      ? h(
          "div.key-row.ok",
          icon("check"),
          h(
            "div.grow",
            h("div.key-name", { text: key.name || `${key.host.includes(":") ? `[${key.host}]` : key.host}:${key.port}` }),
            h("div.key-sub", { text: `${key.host.includes(":") ? `[${key.host}]` : key.host}:${key.port} · ${keyDetail(key.summary)}` })
          )
        )
      : h("div.key-row.bad", icon("alert"), h("div.grow", { text: t("pm.key.line", { line: key.line, reason: keyProblem(key) }) }))
  );
  return [
    h("div.key-count", { text: t("pm.key.usable", { usable: preview.usable, total: preview.total }) }),
    h("div.key-list", rows),
  ];
}

/**
 * Adds VPN keys: a `vless://` link, several of them, or a subscription
 * address the keys are fetched from. `initial` is text to start with.
 */
async function keyDialog(initial) {
  const text = h("textarea.textarea.mono", { rows: 4, spellcheck: false, placeholder: t("pm.key.placeholder") });
  text.value = initial || "";
  const group = h("input.input", { type: "text", maxLength: 40, attrs: { list: "pm-groups" } });
  const consent = h("input.check", { type: "checkbox" });
  const consentRow = h("label.check-row.hidden", consent, h("span", { text: t("pm.key.consent") }));
  const status = h("div.key-status");
  const preview = h("div.key-preview");
  // Keys fetched from a subscription address, and the address they are
  // from: what is added is then the fetched text, not the address.
  let fetched = null;
  let usable = 0;
  let addButton = null;

  const source = () => (fetched && fetched.address === text.value.trim() ? fetched.text : text.value);
  const refresh = async () => {
    const value = text.value.trim();
    if (!value) {
      mount(status, null);
      mount(preview, null);
      usable = 0;
    } else {
      const result = await call("proxy.key_preview", { text: source(), allow_insecure: consent.checked });
      if (text.value.trim() !== value) return;
      usable = result.usable;
      consentRow.classList.toggle("hidden", result.needs_consent === 0 && !consent.checked);
      if (result.subscription && !(fetched && fetched.address === value)) {
        mount(
          status,
          notice(
            "info",
            t("pm.key.subscription"),
            h("button.btn.small.primary", { attrs: { "data-action": "fetch" }, onclick: () => fetchKeys(value) }, t("pm.key.fetch"))
          )
        );
        mount(preview, null);
      } else if (result.total === 0) {
        mount(status, notice("warn", t("pm.key.none")));
        mount(preview, null);
      } else {
        if (!(fetched && fetched.address === value)) mount(status, null);
        mount(preview, keyPreview(result));
      }
    }
    if (addButton) addButton.disabled = usable === 0;
  };
  const fetchKeys = async (address, trusted) => {
    mount(status, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.key.fetching") })));
    try {
      const answer = await call("proxy.key_fetch", trusted ? { url: address, trusted } : { url: address });
      if (text.value.trim() !== address) return;
      if (answer.untrusted) {
        // Not fetched: the user decides about exactly this certificate.
        mount(
          status,
          notice(
            "warn",
            h(
              "div",
              h("b", { text: t("pm.key.untrusted.title") }),
              h("div", { text: t("pm.key.untrusted.text") }),
              h("div.mono.fingerprint", { text: answer.untrusted.fingerprint }),
              h(
                "button.btn.small",
                { attrs: { "data-action": "trust" }, onclick: () => fetchKeys(address, answer.untrusted.fingerprint) },
                t("pm.key.untrusted.accept")
              )
            )
          )
        );
        return;
      }
      fetched = { address, text: answer.text };
      mount(status, answer.unprotected ? notice("warn", t("pm.key.unprotected")) : notice("ok", t("pm.key.fetched")));
      await refresh();
    } catch (error) {
      if (text.value.trim() !== address) return;
      mount(status, notice("danger", t("pm.key.fetch_failed", { reason: (error && error.message) || String(error) })));
    }
  };
  const later = debounce(() => refresh().catch(showError), 250);
  text.addEventListener("input", later);
  consent.addEventListener("change", () => refresh().catch(showError));

  const added = await dialog({
    title: t("pm.key.title"),
    iconName: "shield-check",
    large: true,
    build: () => {
      setTimeout(() => {
        addButton = document.querySelector('.dialog [data-action="add-keys"]');
        refresh().catch(showError);
      }, 0);
      return h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("pm.key.field") }), text),
        h("div.hint", { text: t("pm.key.hint", { vault: state.vault.description }) }),
        status,
        preview,
        consentRow,
        h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList()),
        h("div.hint", { text: t("pm.key.supported") })
      );
    },
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("pm.key.add_button"),
        kind: "primary",
        action: "add-keys",
        onclick: async () => {
          const report = await call("proxy.key_add", { text: source(), allow_insecure: consent.checked, group: group.value });
          toast(t("pm.key.done", { added: report.added, updated: report.updated, existing: report.existing, rejected: report.rejected }), "ok");
        },
      },
    ],
  });
  if (added) await reload();
}

/** A key is what its link says: only how it is listed can be changed. */
async function editKey(proxy) {
  const name = h("input.input", { type: "text", maxLength: 80, value: proxy.name });
  const group = h("input.input", { type: "text", maxLength: 40, value: proxy.group, attrs: { list: "pm-groups" } });
  const notes = h("input.input", { type: "text", maxLength: 500, value: proxy.notes || "" });
  const favorite = h("input.check", { type: "checkbox", checked: proxy.favorite });
  const result = h("div.test-result");
  await dialog({
    title: t("pm.key.edit"),
    iconName: "shield-check",
    large: true,
    build: () =>
      h(
        "div.form",
        notice("info", h("div", h("b", { text: `${endpoint(proxy)} · ${keyDetail(proxy.detail || "")}` }), h("div", { text: t("pm.key.edit_hint") }))),
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.field.name") }), name),
          h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList())
        ),
        h("label.field", h("span.field-label", { text: t("pm.field.notes") }), notes),
        h("label.check-row", favorite, h("span", { text: t("pm.field.favorite") })),
        h("div.safety-notes", safetyNotes(proxy.safety || [])),
        result
      ),
    buttons: [
      {
        label: t("pm.test"),
        kind: "ghost",
        left: true,
        onclick: async () => {
          mount(result, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") })));
          try {
            const checked = await call("proxy.test_draft", {
              id: proxy.id,
              proxy: { name: proxy.name, kind: "vless", host: proxy.host, port: proxy.port },
            });
            mount(result, checkSummary(checked));
          } catch (error) {
            mount(result, notice("danger", (error && error.message) || String(error)));
          }
          return false;
        },
      },
      { label: t("pm.key.replace"), kind: "ghost", value: "replace" },
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          await call("proxy.update", {
            id: proxy.id,
            proxy: { name: name.value, kind: "vless", host: proxy.host, port: proxy.port, group: group.value, favorite: favorite.checked, notes: notes.value },
          });
        },
      },
    ],
  }).then((value) => (value === "replace" ? keyDialog() : null));
  await reload();
}

async function editProxy(proxy) {
  if (proxy && proxy.kind === "vless") return editKey(proxy);
  const editing = !!proxy;
  const name = h("input.input", { type: "text", maxLength: 80, value: proxy ? proxy.name : "", placeholder: t("pm.field.name_placeholder") });
  const host = h("input.input", { type: "text", value: proxy ? proxy.host : "", placeholder: "proxy.example.com", spellcheck: false });
  const port = h("input.input", { type: "number", min: 1, max: 65535, value: proxy ? proxy.port : "" });
  const username = h("input.input", { type: "text", value: proxy ? proxy.username : "", autocomplete: "off", spellcheck: false });
  const password = h("input.input", {
    type: "password",
    autocomplete: "new-password",
    placeholder: proxy && proxy.has_password ? t("pm.field.password_kept") : "",
  });
  const clearPassword = h("input.check", { type: "checkbox" });
  const group = h("input.input", { type: "text", maxLength: 40, value: proxy ? proxy.group : "", attrs: { list: "pm-groups" } });
  const notes = h("input.input", { type: "text", maxLength: 500, value: proxy ? proxy.notes : "" });
  const favorite = h("input.check", { type: "checkbox", checked: proxy ? proxy.favorite : false });
  const safety = h("div.safety-notes");
  const result = h("div.test-result");
  const kind = select(KINDS, proxy ? proxy.kind : "http", (value) => {
    if (!port.value || Object.values(DEFAULT_PORT).includes(Number(port.value))) port.value = DEFAULT_PORT[value];
    refreshNotes();
  });
  const refreshNotes = () => mount(safety, noteList(kind.value, !!username.value.trim()));
  username.addEventListener("input", refreshNotes);
  refreshNotes();

  const collect = () => {
    const input = {
      name: name.value,
      kind: kind.value,
      host: host.value,
      port: Number(port.value) || 0,
      username: username.value,
      group: group.value,
      favorite: favorite.checked,
      notes: notes.value,
    };
    // Absent = keep the stored password; "" = remove it.
    if (clearPassword.checked) input.password = "";
    else if (password.value) input.password = password.value;
    else if (!editing) input.password = "";
    return input;
  };

  await dialog({
    title: t(editing ? "pm.edit" : "pm.add"),
    iconName: "proxy",
    large: true,
    build: () =>
      h(
        "div.form",
        h(
          "div.form-row",
          h("label.field.fixed", h("span.field-label", { text: t("pm.field.type") }), kind),
          h("label.field", h("span.field-label", { text: t("pm.field.host") }), host),
          h("label.field.fixed.port", h("span.field-label", { text: t("pm.field.port") }), port)
        ),
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.field.username") }), username),
          h("label.field", h("span.field-label", { text: t("pm.field.password") }), password)
        ),
        editing && proxy.has_password
          ? h("label.check-row", clearPassword, h("span", { text: t("pm.field.clear_password") }))
          : null,
        h("div.hint", { text: t("pm.field.password_hint", { vault: state.vault.description }) }),
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.field.name") }), name),
          h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList())
        ),
        h("label.field", h("span.field-label", { text: t("pm.field.notes") }), notes),
        h("label.check-row", favorite, h("span", { text: t("pm.field.favorite") })),
        safety,
        result
      ),
    buttons: [
      {
        label: t("pm.test"),
        kind: "ghost",
        left: true,
        onclick: async () => {
          mount(result, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") })));
          try {
            mount(result, checkSummary(await call("proxy.test_draft", { id: proxy ? proxy.id : null, proxy: collect() })));
          } catch (error) {
            mount(result, notice("danger", (error && error.message) || String(error)));
          }
          return false;
        },
      },
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          await call(editing ? "proxy.update" : "proxy.add", { id: proxy ? proxy.id : null, proxy: collect() });
        },
      },
    ],
  });
  await reload();
}

// --------------------------------------------------------- import/export --

const LIST_FORMATS = [
  ["host_port", "host:port"],
  ["host_port_user_pass", "host:port:user:password"],
  ["user_pass_at_host_port", "user:password@host:port"],
  ["url", "scheme://user:password@host:port"],
  ["json", "Velocity JSON"],
];

async function importDialog() {
  const text = h("textarea.textarea.mono", { rows: 9, spellcheck: false, placeholder: t("pm.import.placeholder") });
  const group = h("input.input", { type: "text", maxLength: 40, attrs: { list: "pm-groups" } });
  const preview = h("div.import-preview");
  let formatValue = "host_port";
  let kindValue = "http";
  const refresh = debounce(async () => {
    if (!text.value.trim()) return mount(preview, null);
    try {
      const report = await call("proxy.import_preview", {
        text: text.value,
        format: formatValue,
        kind: kindValue,
        group: group.value,
      });
      mount(preview, importReport(report, false));
    } catch (error) {
      mount(preview, notice("danger", (error && error.message) || String(error)));
    }
  }, 250);
  text.addEventListener("input", refresh);
  const format = select(LIST_FORMATS, formatValue, (value) => {
    formatValue = value;
    kind.disabled = value === "json";
    refresh();
  });
  const kind = select(KINDS, kindValue, (value) => {
    kindValue = value;
    refresh();
  });
  await dialog({
    title: t("pm.import.title"),
    iconName: "upload",
    large: true,
    build: () =>
      h(
        "div.form",
        h(
          "div.form-row",
          h("label.field", h("span.field-label", { text: t("pm.import.format") }), format),
          h("label.field.fixed", h("span.field-label", { text: t("pm.import.kind") }), kind),
          h("label.field", h("span.field-label", { text: t("pm.field.group") }), group, groupList())
        ),
        h("div.hint", { text: t("pm.import.format_hint") }),
        text,
        h(
          "div.tools",
          h(
            "button.btn.small",
            {
              onclick: async () => {
                const file = await pickTextFile(".txt,.csv,.json,.list,text/plain,application/json");
                if (!file) return;
                if (file.error) return toast(t("pm.import.too_large"), "danger");
                text.value = file.text;
                if (file.name.toLowerCase().endsWith(".json")) {
                  formatValue = "json";
                  format.value = "json";
                  kind.disabled = true;
                }
                refresh();
              },
            },
            icon("file"),
            t("pm.import.from_file")
          )
        ),
        preview
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.import"),
        kind: "primary",
        onclick: async () => {
          if (!text.value.trim()) return false;
          const report = await call("proxy.import", {
            text: text.value,
            format: formatValue,
            kind: kindValue,
            group: group.value,
          });
          toast(
            t("pm.import.done", { added: report.added, existing: report.existing, rejected: report.rejected_count }),
            report.added ? "ok" : ""
          );
          return true;
        },
      },
    ],
  });
  await reload();
}

function importReport(report) {
  const parts = [
    notice(
      report.accepted ? "ok" : "warn",
      t("pm.import.summary", {
        accepted: report.accepted,
        duplicates: report.duplicates,
        rejected: report.rejected_count,
      })
    ),
  ];
  if (report.truncated) parts.push(notice("warn", t("pm.import.truncated", { n: report.truncated })));
  if (report.sample.length) {
    parts.push(
      h(
        "div.sample",
        report.sample.map((item) =>
          h("div.mono", {
            text:
              `${item.kind}  ${item.host}:${item.port}` +
              (item.username ? `  ${item.username}` : "") +
              (item.has_password ? "  ••••••" : ""),
          })
        )
      )
    );
  }
  if (report.rejected.length) {
    parts.push(
      h(
        "div.rejected",
        report.rejected.map((line) => h("div", { text: t("pm.import.line", { line: line.line, message: line.message }) }))
      )
    );
  }
  return parts;
}

async function exportDialog(ids) {
  let formatValue = "host_port";
  const formats = [
    ["host_port", "host:port"],
    ["host_port_user_pass", "host:port:user:password"],
    ["url", "scheme://user:password@host:port"],
    ["json", "Velocity JSON"],
  ];
  const passwords = h("input.check", { type: "checkbox" });
  const warning = h("div.export-warning");
  // Passwords are never handed to this page. With them included, the browser
  // asks for confirmation in its own bar and writes the file itself - so
  // there is nothing to copy here.
  const copyButton = () => document.querySelector(".dialog [data-action='copy-export']");
  passwords.addEventListener("change", () => {
    mount(warning, passwords.checked ? notice("danger", t("pm.export.password_warning")) : null);
    const copy = copyButton();
    if (copy) copy.disabled = passwords.checked;
  });
  const fetchText = async () =>
    call("proxy.export", { ids, format: formatValue, include_passwords: passwords.checked });
  await dialog({
    title: ids.length ? tn("pm.export.title_selected", ids.length) : t("pm.export.title"),
    iconName: "download",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("pm.import.format") }), select(formats, formatValue, (value) => (formatValue = value))),
        h("label.check-row", passwords, h("span", { text: t("pm.export.include_passwords") })),
        warning
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.copy"),
        kind: "ghost",
        action: "copy-export",
        onclick: async () => {
          if (passwords.checked) return;
          const result = await fetchText();
          await navigator.clipboard.writeText(result.text);
          toast(t("common.copied"), "ok");
        },
      },
      {
        label: t("pm.export.save"),
        kind: "primary",
        onclick: async () => {
          const result = await fetchText();
          if (result.confirm) {
            // The browser took it from here.
            toast(t("pm.export.confirm_in_bar"), "ok");
            return;
          }
          saveTextFile(`velocity-proxies.${result.extension}`, result.text, result.extension === "json" ? "application/json" : "text/plain");
        },
      },
    ],
  });
}

// ------------------------------------------------------------------ rules --

const ACTIONS = () => [
  ["proxy", t("pm.rule.action.proxy")],
  ["direct", t("pm.rule.action.direct")],
  ["block", t("pm.rule.action.block")],
];

function ruleRow(rule, index, count) {
  const proxy = rule.proxy_id === null ? null : proxyById(rule.proxy_id);
  const target =
    rule.action === "proxy"
      ? h("span.rule-target.proxy", icon("proxy"), h("span", { text: proxy ? proxy.name : t("pm.rule.proxy_missing") }))
      : rule.action === "direct"
        ? h("span.rule-target.direct", icon("globe"), h("span", { text: t("pm.rule.action.direct") }))
        : h("span.rule-target.block", icon("close"), h("span", { text: t("pm.rule.action.block") }));
  // A rule may list many domains. Only the first few are shown; the rest
  // open on demand, so a long rule does not take over the list.
  const patterns = rule.pattern.split("\n").filter((p) => p);
  const SHOWN = 3;
  const patternsBox = h("div.title.mono.rule-patterns");
  let expanded = false;
  const drawPatterns = () => {
    const nodes = (expanded ? patterns : patterns.slice(0, SHOWN)).map((p) => h("div.rule-pattern", { text: p }));
    if (patterns.length > SHOWN) {
      nodes.push(
        h("button.rule-more", {
          text: expanded ? t("pm.rule.collapse") : t("pm.rule.more", { count: patterns.length - SHOWN }),
          onclick: () => {
            expanded = !expanded;
            drawPatterns();
          },
        })
      );
    }
    mount(patternsBox, ...nodes);
  };
  drawPatterns();
  return h(
    "div.list-item.rule",
    { class: rule.enabled ? "" : "disabled" },
    h("span.rule-index", { text: String(index + 1) }),
    h("div.grow", patternsBox, rule.note ? h("div.sub", { text: rule.note }) : null),
    target,
    toggle(rule.enabled, (enabled) =>
      mutate("proxy.rule_update", {
        id: rule.id,
        rule: { pattern: rule.pattern, action: rule.action, proxy_id: rule.proxy_id, enabled, note: rule.note },
      })
    ),
    h(
      "div.row-actions.always",
      h(
        "button.icon-btn",
        { title: t("pm.rule.up"), disabled: index === 0, onclick: () => mutate("proxy.rule_move", { id: rule.id, index: index - 1 }) },
        icon("back", "rot90")
      ),
      h(
        "button.icon-btn",
        {
          title: t("pm.rule.down"),
          disabled: index === count - 1,
          onclick: () => mutate("proxy.rule_move", { id: rule.id, index: index + 1 }),
        },
        icon("forward", "rot90")
      ),
      h("button.icon-btn", { title: t("common.edit"), onclick: () => editRule(rule) }, icon("edit")),
      h("button.icon-btn", { title: t("common.delete"), onclick: () => mutate("proxy.rule_delete", { id: rule.id }) }, icon("trash"))
    )
  );
}

async function editRule(rule) {
  const pattern = h("textarea.textarea.mono", {
    rows: 3,
    value: rule ? rule.pattern : "",
    placeholder: "example.com\nyoutube.com\n*.googlevideo.com",
    spellcheck: false,
  });
  const note = h("input.input", { type: "text", maxLength: 200, value: rule ? rule.note : "" });
  let action = rule ? rule.action : state.proxies.length ? "proxy" : "direct";
  const proxySelect = select(
    state.proxies.map((proxy) => [proxy.id, `${proxy.name} (${proxy.kind.toUpperCase()})`]),
    rule && rule.proxy_id !== null ? rule.proxy_id : state.proxies.length ? state.proxies[0].id : "",
    () => {}
  );
  const proxyField = h("label.field", h("span.field-label", { text: t("pm.rule.proxy") }), proxySelect);
  const sync = () => (proxyField.hidden = action !== "proxy");
  sync();
  await dialog({
    title: t(rule ? "pm.rule.edit" : "pm.rule.add"),
    iconName: "filter",
    build: () =>
      h(
        "div.form",
        h("label.field", h("span.field-label", { text: t("pm.rule.pattern") }), pattern),
        h("div.hint.pre", { text: t("pm.rule.syntax") }),
        h(
          "div.field",
          h("span.field-label", { text: t("pm.rule.action") }),
          segmented(ACTIONS(), action, (value) => {
            action = value;
            sync();
          })
        ),
        proxyField,
        h("label.field", h("span.field-label", { text: t("pm.rule.note") }), note)
      ),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      {
        label: t("common.save"),
        kind: "primary",
        onclick: async () => {
          const body = {
            pattern: pattern.value,
            action,
            proxy_id: action === "proxy" && proxySelect.value ? Number(proxySelect.value) : null,
            enabled: rule ? rule.enabled : true,
            note: note.value,
          };
          await call(rule ? "proxy.rule_update" : "proxy.rule_add", { id: rule ? rule.id : null, rule: body });
        },
      },
    ],
  });
  await reload();
}

function explainLine(result) {
  const why = t(`pm.why.${result.why}`) === `pm.why.${result.why}` ? result.why : t(`pm.why.${result.why}`);
  const route =
    result.route === "proxy"
      ? t("pm.explain.proxy", { name: result.proxy ? result.proxy.name : "?" })
      : result.route === "direct"
        ? t("pm.explain.direct")
        : t("pm.explain.block");
  const rule = result.rule_id === null ? null : state.rules.find((candidate) => candidate.id === result.rule_id);
  return notice(
    result.route === "block" ? "danger" : result.route === "proxy" ? "ok" : "",
    h(
      "div",
      h("div", h("b.mono", { text: result.host }), " → ", h("b", { text: route })),
      h("div.muted", { text: rule ? t("pm.explain.by_rule", { why, pattern: rule.pattern }) : why }),
      result.effective ? null : h("div.muted", { text: t("pm.explain.not_effective") })
    )
  );
}

function rulesView() {
  const hostInput = h("input.input.mono", {
    type: "text",
    placeholder: "www.example.com",
    spellcheck: false,
    dataset: { keep: "inspect" },
  });
  const output = h("div.explain-output");
  if (explained) mount(output, explainLine(explained));
  const inspect = async () => {
    if (!hostInput.value.trim()) return;
    try {
      explained = await call("proxy.explain", { host: hostInput.value });
      mount(output, explainLine(explained));
    } catch (error) {
      showError(error);
    }
  };
  hostInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") inspect();
  });
  const native = state.mode === "system" || state.mode === "pac";
  return [
    h(
      "div.page-header",
      h("h1", { text: t("pm.nav.rules") }),
      h("div.actions", h("button.btn.primary", { onclick: () => editRule(null) }, icon("plus"), t("pm.rule.add")))
    ),
    h("p.page-sub", { text: t("pm.rule.intro") }),
    native ? notice("warn", t("pm.rule.native_mode")) : null,
    !native && state.rules.some((rule) => rule.enabled) && !state.gateway.running
      ? notice("warn", t("pm.notice.restart"), restartButton())
      : null,
    notice("", t("pm.rule.scope")),
    state.rules.length
      ? h("div.list", state.rules.map((rule, index) => ruleRow(rule, index, state.rules.length)))
      : emptyState("filter", t("pm.rule.empty.title"), t("pm.rule.empty.text")),
    section(
      t("pm.explain.title"),
      h("p.section-note", { text: t("pm.explain.intro") }),
      h("div.tools", h("div.search-box.grow", icon("search"), hostInput), h("button.btn", { text: t("pm.explain.check"), onclick: inspect })),
      output
    ),
  ];
}

// --------------------------------------------------------------- rotation --

function numberInput(value, min, max, onChange) {
  const input = h("input.input.number", { type: "number", min, max, value });
  input.addEventListener("change", () => {
    const number = Math.min(max, Math.max(min, Math.round(Number(input.value) || 0)));
    input.value = number;
    onChange(number);
  });
  return input;
}

function proxyChecklist(ids, onChange) {
  if (state.proxies.length === 0) return h("div.muted", { text: t("pm.empty.title") });
  const chosen = new Set(ids);
  return h(
    "div.checklist",
    state.proxies.map((proxy) => {
      const input = h("input.check", { type: "checkbox", checked: chosen.has(proxy.id) });
      input.addEventListener("change", () => {
        if (input.checked) chosen.add(proxy.id);
        else chosen.delete(proxy.id);
        // Keep the list in display order.
        onChange(state.proxies.map((candidate) => candidate.id).filter((id) => chosen.has(id)));
      });
      return h("label.check-row", input, h("span", { text: proxy.name }), h("span.muted", { text: endpoint(proxy) }));
    })
  );
}

function rotationView() {
  const rotation = state.rotation;
  const update = (patch) => setSetting("proxy_rotation", { ...rotation, ...patch });
  const pool = rotation.pool;
  const poolKinds = [
    ["all", t("pm.rot.pool.all")],
    ["favorites", t("pm.rot.pool.favorites")],
    ["group", t("pm.rot.pool.group")],
    ["list", t("pm.rot.pool.list")],
  ];
  const times = h(
    "div.times",
    rotation.schedule.map((time, index) =>
      h(
        "span.chip",
        h("span", { text: time }),
        h(
          "button.icon-btn",
          {
            title: t("common.remove"),
            onclick: () => update({ schedule: rotation.schedule.filter((_, other) => other !== index) }),
          },
          icon("close")
        )
      )
    )
  );
  const timeInput = h("input.input.time", { type: "time" });
  return [
    h(
      "div.page-header",
      h("h1", { text: t("pm.nav.rotation") }),
      h(
        "div.actions",
        h(
          "button.btn",
          {
            disabled: state.mode !== "rotation",
            onclick: async () => {
              try {
                const result = await call("proxy.rotate_now");
                toast(result.name ? t("toast.proxy_rotated", { name: result.name }) : t("pm.rot.nothing"), result.name ? "ok" : "");
              } catch (error) {
                showError(error);
              }
              await reload();
            },
          },
          icon("rotate"),
          t("proxy.rotate_now")
        )
      )
    ),
    h("p.page-sub", { text: t("pm.rot.intro") }),
    state.mode === "rotation"
      ? notice(
          "ok",
          t("pm.rot.active", {
            n: state.pool.length,
            current: proxyById(state.current_id) ? proxyById(state.current_id).name : "–",
          })
        )
      : notice(
          "",
          t("pm.rot.inactive"),
          h("button.btn", {
            text: t("pm.rot.enable"),
            onclick: async () => {
              await mutate("proxy.set_mode", { mode: "rotation" });
            },
          })
        ),
    section(
      t("pm.rot.pool"),
      h(
        "div.group",
        row(
          t("pm.rot.pool.label"),
          t("pm.rot.pool.desc"),
          select(poolKinds, pool.kind, (kind) => {
            if (kind === "group") update({ pool: { kind, group: state.groups[0] || "" } });
            else if (kind === "list") update({ pool: { kind, ids: state.proxies.map((proxy) => proxy.id) } });
            else update({ pool: { kind } });
          })
        ),
        pool.kind === "group"
          ? row(
              t("pm.field.group"),
              "",
              select(
                state.groups.map((group) => [group, group]),
                pool.group,
                (group) => update({ pool: { kind: "group", group } })
              ),
              "sub"
            )
          : null,
        pool.kind === "list"
          ? h("div.row.stack.sub", proxyChecklist(pool.ids || [], (ids) => update({ pool: { kind: "list", ids } })))
          : null,
        row(
          t("pm.rot.strategy"),
          t(`pm.rot.strategy.desc.${rotation.strategy}`),
          select(
            [
              ["round_robin", t("pm.rot.strategy.round_robin")],
              ["random", t("pm.rot.strategy.random")],
              ["lowest_latency", t("pm.rot.strategy.lowest_latency")],
            ],
            rotation.strategy,
            (strategy) => update({ strategy })
          )
        ),
        row(t("pm.rot.skip_unhealthy"), t("pm.rot.skip_unhealthy.desc"), toggle(rotation.skip_unhealthy, (skip_unhealthy) => update({ skip_unhealthy })))
      )
    ),
    section(
      t("pm.rot.when"),
      h(
        "div.group",
        row(
          t("pm.rot.interval"),
          t("pm.rot.interval.desc"),
          [
            numberInput(Math.round(rotation.interval_secs / 60), 0, 1440, (minutes) => update({ interval_secs: minutes * 60 })),
            h("span.unit", { text: t("unit.min") }),
          ]
        ),
        h(
          "div.row",
          h("div.text", h("div.label", { text: t("pm.rot.schedule") }), h("div.desc", { text: t("pm.rot.schedule.desc") }), times),
          h(
            "div.control",
            timeInput,
            h("button.btn", {
              text: t("common.add"),
              onclick: () => {
                if (!timeInput.value || rotation.schedule.includes(timeInput.value)) return;
                update({ schedule: [...rotation.schedule, timeInput.value].sort() });
              },
            })
          )
        ),
        row(t("pm.rot.on_failure"), t("pm.rot.on_failure.desc"), toggle(rotation.on_failure, (on_failure) => update({ on_failure }))),
        row(
          t("pm.rot.connections"),
          t("pm.rot.connections.desc"),
          numberInput(rotation.every_connections, 0, 100000, (every_connections) => update({ every_connections }))
        ),
        row(t("pm.rot.per_site"), t("pm.rot.per_site.desc"), toggle(rotation.sticky_per_site, (sticky_per_site) => update({ sticky_per_site })))
      )
    ),
    notice("", t("pm.rot.transfers")),
  ];
}

// ----------------------------------------------------------------- safety --

function safetyView() {
  const failover = state.failover;
  const updateFailover = (patch) => setSetting("proxy_failover", { ...failover, ...patch });
  const checkUrl = h("input.input.wide", { type: "url", value: state.check_url, spellcheck: false, dataset: { keep: "check-url" } });
  const pacUrl = h("input.input.wide", {
    type: "url",
    value: state.pac_url,
    placeholder: "https://example.com/proxy.pac",
    spellcheck: false,
    dataset: { keep: "pac-url" },
  });
  return [
    h("div.page-header", h("h1", { text: t("pm.nav.safety") })),
    section(
      t("pm.safe.kill"),
      h(
        "div.group",
        row(
          t("pm.safe.kill.label"),
          t("pm.safe.kill.desc"),
          toggle(state.kill_switch, (value) => setSetting("proxy_kill_switch", value))
        ),
        row(t("pm.safe.lan"), t("pm.safe.lan.desc"), toggle(state.bypass_lan, (value) => setSetting("proxy_bypass_lan", value)))
      ),
      state.kill_switch ? null : notice("warn", t("pm.safe.kill.off_warning"))
    ),
    section(
      t("pm.safe.failover"),
      h(
        "div.group",
        row(t("pm.safe.failover.label"), t("pm.safe.failover.desc"), toggle(failover.enabled, (enabled) => updateFailover({ enabled }))),
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("pm.safe.backups") }), h("div.desc", { text: t("pm.safe.backups.desc") })),
          proxyChecklist(failover.backups, (backups) => updateFailover({ backups }))
        ),
        row(t("pm.safe.use_group"), t("pm.safe.use_group.desc"), toggle(failover.use_group, (use_group) => updateFailover({ use_group }))),
        row(
          t("pm.safe.threshold"),
          t("pm.safe.threshold.desc"),
          numberInput(failover.failure_threshold, 1, 10, (failure_threshold) => updateFailover({ failure_threshold }))
        ),
        row(
          t("pm.safe.retest"),
          t("pm.safe.retest.desc"),
          [numberInput(failover.retest_secs, 15, 3600, (retest_secs) => updateFailover({ retest_secs })), h("span.unit", { text: t("unit.s") })]
        ),
        row(
          t("pm.safe.return"),
          t("pm.safe.return.desc"),
          toggle(failover.return_to_primary, (return_to_primary) => updateFailover({ return_to_primary }))
        )
      )
    ),
    section(
      t("pm.safe.advanced"),
      h(
        "div.group",
        row(
          t("pm.safe.engine"),
          t("pm.safe.engine.desc"),
          select(
            [
              ["auto", t("pm.safe.engine.auto")],
              ["always", t("pm.safe.engine.always")],
            ],
            state.engine,
            (value) => setSetting("proxy_engine", value)
          )
        ),
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("pm.safe.check_url") }), h("div.desc", { text: t("pm.safe.check_url.desc") })),
          h("div.tools", checkUrl, h("button.btn", { text: t("common.save"), onclick: () => setSetting("proxy_check_url", checkUrl.value.trim()) }))
        ),
        h(
          "div.row.stack",
          h("div.text", h("div.label", { text: t("pm.safe.pac_url") }), h("div.desc", { text: t("pm.safe.pac_url.desc") })),
          h("div.tools", pacUrl, h("button.btn", { text: t("common.save"), onclick: () => setSetting("proxy_pac_url", pacUrl.value.trim()) }))
        )
      )
    ),
    section(
      t("pm.safe.facts"),
      h(
        "div.facts",
        ["credentials", "gateway", "tabs", "limits", "anonymity"].map((key) =>
          h("div.fact", icon(key === "anonymity" || key === "limits" ? "info" : "shield"), h("div", { text: t(`pm.safe.fact.${key}`) }))
        )
      )
    ),
  ];
}

// ------------------------------------------------------------------ tools --

function toolsView() {
  const directResult = h("div.test-result");
  const pacOutput = h("pre.pac", { hidden: true });
  const rows = state.proxies
    .filter((proxy) => proxy.traffic.connections || proxy.traffic.failures)
    .map((proxy) =>
      h(
        "tr",
        h("td", { text: proxy.name }),
        h("td.num", { text: String(proxy.traffic.connections) }),
        h("td.num", { text: String(proxy.traffic.failures) }),
        h("td.num", { text: formatBytes(proxy.traffic.bytes_up) }),
        h("td.num", { text: formatBytes(proxy.traffic.bytes_down) })
      )
    );
  const direct = state.direct_traffic;
  if (direct.connections || direct.failures) {
    rows.push(
      h(
        "tr",
        h("td", { text: t("proxy.direct") }),
        h("td.num", { text: String(direct.connections) }),
        h("td.num", { text: String(direct.failures) }),
        h("td.num", { text: formatBytes(direct.bytes_up) }),
        h("td.num", { text: formatBytes(direct.bytes_down) })
      )
    );
  }
  return [
    h("div.page-header", h("h1", { text: t("pm.nav.tools") })),
    section(
      t("pm.tools.traffic"),
      h("p.section-note", {
        text: state.gateway.running
          ? t("pm.tools.traffic.note", { n: state.open_connections, port: state.gateway.port })
          : t("pm.tools.traffic.native"),
      }),
      rows.length
        ? h(
            "table.table",
            h(
              "thead",
              h(
                "tr",
                h("th", { text: t("pm.tools.route") }),
                h("th.num", { text: t("pm.tools.connections") }),
                h("th.num", { text: t("pm.tools.failures") }),
                h("th.num", { text: t("pm.tools.sent") }),
                h("th.num", { text: t("pm.tools.received") })
              )
            ),
            h("tbody", rows)
          )
        : null
    ),
    section(
      t("pm.tools.direct"),
      h("p.section-note", { text: t("pm.tools.direct.note") }),
      h(
        "div.tools",
        h("button.btn", {
          text: t("pm.tools.direct.check"),
          onclick: async () => {
            const mandatory = state.kill_switch && ["fixed", "rotation", "pac"].includes(state.mode);
            if (mandatory) {
              const ok = await confirmDialog({
                title: t("pm.tools.direct.confirm_title"),
                text: t("pm.tools.direct.confirm"),
                confirmLabel: t("pm.tools.direct.check"),
                danger: true,
              });
              if (!ok) return;
            }
            mount(directResult, h("div.probe.pending", h("span.spinner"), h("span", { text: t("pm.checking") })));
            try {
              mount(directResult, checkSummary(await call("proxy.check_direct")));
            } catch (error) {
              mount(directResult, notice("danger", (error && error.message) || String(error)));
            }
          },
        })
      ),
      directResult
    ),
    section(
      t("pm.tools.pac"),
      h("p.section-note", { text: t("pm.tools.pac.note") }),
      h(
        "div.tools",
        h("button.btn", {
          text: t("pm.tools.pac.show"),
          onclick: async () => {
            try {
              pacOutput.textContent = (await call("proxy.pac")).text;
              pacOutput.hidden = false;
            } catch (error) {
              showError(error);
            }
          },
        }),
        h("button.btn", {
          text: t("pm.export.save"),
          onclick: async () => {
            try {
              saveTextFile("velocity-rules.pac", (await call("proxy.pac")).text, "application/x-ns-proxy-autoconfig");
            } catch (error) {
              showError(error);
            }
          },
        })
      ),
      pacOutput
    ),
  ];
}

// ----------------------------------------------------------------- render --

function render() {
  if (!state) return;
  const views = { proxies: proxiesView, rules: rulesView, rotation: rotationView, safety: safetyView, tools: toolsView };
  const scroll = document.querySelector(".main");
  const top = scroll ? scroll.scrollTop : 0;
  // The host pushes updates at any time (a check finishing, a failover).
  // Re-rendering must not eat what the user is typing: fields marked
  // `data-keep` get their text, focus and caret back.
  const kept = new Map();
  for (const node of main.querySelectorAll("[data-keep]")) {
    kept.set(node.dataset.keep, {
      value: node.value,
      focused: node === document.activeElement,
      start: node.selectionStart,
      end: node.selectionEnd,
    });
  }
  mount(main, views[current]());
  for (const node of main.querySelectorAll("[data-keep]")) {
    const before = kept.get(node.dataset.keep);
    if (!before) continue;
    node.value = before.value;
    if (before.focused) {
      node.focus();
      try {
        node.setSelectionRange(before.start, before.end);
      } catch (error) {
        // Not a text field with a caret (number, time).
      }
    }
  }
  if (scroll) scroll.scrollTop = top;
}

let loading = null;
async function reload() {
  // Coalesce bursts (a batch of checks finishing, several settings saved).
  if (!loading) {
    loading = (async () => {
      try {
        state = await call("proxy.state");
        render();
      } catch (error) {
        showError(error);
      } finally {
        loading = null;
      }
    })();
  }
  return loading;
}

on("proxy.changed", () => reload());
on("proxy.checked", ({ id, result }) => {
  const proxy = state && proxyById(id);
  if (proxy) {
    proxy.checking = false;
    proxy.last_check = result;
  }
  reload();
});

if (queryParam("section")) nav.select(current);
await reload();
