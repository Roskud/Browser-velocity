// Popup document: address-bar palette, menus and bubbles.
//
// One hidden WebView hosts every popup. The host sends `overlay.show` with
// the popup kind; this document renders it, reports the size it needs, and
// the host then places the WebView under its anchor and reveals it.

import { call, send, on } from "../lib/bridge.js";
import { h, icon, mount, favicon, debounce } from "../lib/dom.js";
import { t, tn, localize } from "../lib/i18n.js";
import { formatBytes, formatMs } from "../lib/format.js";
import { applyUi, themeMode } from "../lib/appearance.js";

const popup = document.getElementById("popup");
let current = null; // { kind, data, limits, cleanup[] }
let generation = 0;

/** Closes the popup. `reason` ("blur", "escape") only goes to the host's log. */
function close(reason) {
  send("overlay.close", { reason: reason || "done" });
}

function runCommand(name) {
  send("command.run", { name });
  close();
}

function openPage(url, disposition) {
  send("tabs.open", { url, disposition: disposition || "foreground" });
  close();
}

/**
 * Reports the popup's natural size to the host.
 *
 * The popup is measured against the limits the host sent, not against the
 * viewport: this document's window still has the size the previous popup
 * needed, and a popup measured inside that comes out clipped.
 */
function reportSize() {
  if (!current) return;
  const limits = current.limits;
  const maxWidth = Math.max(1, Math.floor(limits.max_width));
  popup.style.setProperty("--max-w", maxWidth + "px");
  popup.style.maxHeight = limits.max_height + "px";
  popup.style.width = current.fill ? Math.min(Math.ceil(limits.anchor_width), maxWidth) + "px" : "";
  const rect = popup.getBoundingClientRect();
  send("overlay.resize", {
    width: Math.max(1, Math.min(Math.ceil(rect.width), maxWidth)),
    height: Math.max(1, Math.min(Math.ceil(rect.height), limits.max_height)),
    generation: current.generation,
  });
}

// ------------------------------------------------------------------ menus --

function menuItem(spec) {
  if (spec === "-") return h("div.menu-sep");
  if (spec.title) return h("div.menu-title", { text: spec.title });
  const button = h(
    "button.menu-item",
    { class: spec.danger ? "danger" : "", disabled: !!spec.disabled },
    spec.checked !== undefined
      ? spec.checked
        ? icon("check", "check-mark")
        : h("span.icon")
      : icon(spec.icon || "dot"),
    h("span.label", { text: spec.label }),
    spec.hint ? h("span.hint", { text: spec.hint }) : null
  );
  button.addEventListener("click", () => {
    if (spec.command) runCommand(spec.command);
    else if (spec.action) spec.action();
  });
  return button;
}

function menu(items) {
  return h("div.menu", items.filter(Boolean).map(menuItem));
}

/** Arrow-key navigation over `.menu-item` / `.suggestion` rows. */
function enableRowKeys(container, selector) {
  let index = -1;
  const rows = () => Array.from(container.querySelectorAll(selector)).filter((row) => !row.disabled);
  const select = (next) => {
    const list = rows();
    if (list.length === 0) return;
    index = (next + list.length) % list.length;
    list.forEach((row, i) => row.classList.toggle("selected", i === index));
    list[index].scrollIntoView({ block: "nearest" });
  };
  const handler = (event) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      select(index + 1);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      select(index <= 0 ? rows().length - 1 : index - 1);
    } else if (event.key === "Enter" && index >= 0) {
      event.preventDefault();
      rows()[index]?.click();
    }
  };
  window.addEventListener("keydown", handler);
  current.cleanup.push(() => window.removeEventListener("keydown", handler));
}

/** The bubble that renames a bookmark, moves it to a folder or removes it. */
function bookmarkEditor(bookmark, folders, created) {
  const name = h("input.input", { type: "text", value: bookmark.title || "", spellcheck: false });
  const folder = h(
    "select.select",
    folders.map((f) =>
      h("option", { value: String(f.id), selected: f.id === bookmark.parent_id, text: " ".repeat(f.depth * 2) + f.title })
    )
  );
  const save = () => {
    send("bookmarks.update", { id: bookmark.id, title: name.value, parent_id: Number(folder.value) });
    close();
  };
  name.addEventListener("keydown", (event) => {
    if (event.key === "Enter") save();
  });
  setTimeout(() => {
    name.focus();
    name.select();
  }, 0);
  return h(
    "div.bubble",
    h("div.bubble-title", icon("star", "filled"), t(created ? "bookmark.added" : "bookmark.edit")),
    h("div.field", h("label", { text: t("bookmark.name") }), name),
    h("div.field", h("label", { text: t("bookmark.folder") }), folder),
    h(
      "div.bubble-actions",
      h("button.btn.ghost", {
        text: t("bookmark.remove"),
        onclick: () => {
          send("bookmarks.remove", { id: bookmark.id });
          close();
        },
      }),
      h("button.btn.primary", { text: t("common.done"), onclick: save })
    )
  );
}

const isMac = false;
const mod = isMac ? "⌘" : "Ctrl+";

// ------------------------------------------------------------------ views --

const views = {
  async main_menu(data) {
    const zoom = h("span.value", { text: Math.round((data.zoom || 1) * 100) + "%" });
    const zoomBy = async (dir) => {
      const result = await call("tabs.zoom", { dir });
      zoom.textContent = Math.round(result.zoom * 100) + "%";
    };
    const zoomRow = h(
      "div.menu-zoom",
      h("span.label", icon("zoom-in"), t("menu.zoom")),
      h("button.icon-btn", { title: t("menu.zoom_out"), onclick: () => zoomBy("out") }, icon("minus")),
      zoom,
      h("button.icon-btn", { title: t("menu.zoom_in"), onclick: () => zoomBy("in") }, icon("plus")),
      h("button.icon-btn", { title: t("menu.fullscreen"), onclick: () => runCommand("toggle_fullscreen") }, icon("win-maximize"))
    );
    const node = menu([
      { icon: "plus", label: t("menu.new_tab"), hint: mod + "T", command: "new_tab" },
      { icon: "window", label: t("menu.new_window"), hint: mod + "N", command: "new_window" },
      { icon: "private", label: t("menu.new_private_window"), hint: mod + "Shift+N", command: "new_private_window" },
      "-",
      { icon: "history", label: t("menu.history"), hint: mod + "H", command: "open_history" },
      { icon: "download", label: t("menu.downloads"), hint: mod + "J", command: "open_downloads" },
      { icon: "bookmark", label: t("menu.bookmarks"), hint: mod + "Shift+O", command: "open_bookmarks" },
      {
        label: t("menu.bookmarks_bar"),
        hint: mod + "Shift+B",
        checked: !!data.show_bookmarks_bar,
        command: "toggle_bookmarks_bar",
      },
      "-",
      { icon: "proxy", label: t("menu.proxy_manager"), command: "open_proxy_manager" },
      { icon: "shield", label: t("menu.privacy"), command: "open_privacy" },
      { icon: "user", label: t("menu.profiles"), command: "open_profiles" },
      { icon: "plug", label: t("menu.extensions"), command: "open_extensions" },
      "-",
      { icon: "search", label: t("menu.find"), hint: mod + "F", command: "find" },
      { icon: "globe", label: t("menu.translate"), command: "translate_page", disabled: !data.web_page },
      { icon: "printer", label: t("menu.print"), hint: mod + "P", command: "print" },
      { icon: "code", label: t("menu.devtools"), hint: "F12", command: "devtools", disabled: !data.devtools },
      { icon: "trash", label: t("menu.clear_data"), hint: mod + "Shift+Del", command: "clear_browsing_data" },
      "-",
      { icon: "settings", label: t("menu.settings"), command: "open_settings" },
      { icon: "info", label: t("menu.about"), command: "open_about" },
    ]);
    // The theme, switched on the spot: the menu stays open and repaints
    // with everything else.
    const themeButtons = [
      ["dark", "moon"],
      ["light", "sun"],
      ["system", "monitor"],
    ].map(([mode, glyph]) => {
      const label = t("set.theme." + mode);
      const button = h("button.icon-btn", { title: label, dataset: { mode }, attrs: { "aria-label": label } }, icon(glyph));
      button.addEventListener("click", async () => {
        const result = await call("ui.set_theme", { theme: mode }).catch(() => null);
        if (result) markTheme(result.theme);
      });
      return button;
    });
    const markTheme = (mode) => {
      for (const button of themeButtons) {
        const on = button.dataset.mode === mode;
        button.classList.toggle("active", on);
        button.setAttribute("aria-pressed", on ? "true" : "false");
      }
    };
    markTheme(data.theme || themeMode());
    const themeRow = h("div.menu-zoom.menu-theme", h("span.label", icon("moon"), t("set.theme")), themeButtons);
    // Zoom and theme form a group of their own, ahead of the page tools.
    const tools = node.children[14];
    node.insertBefore(zoomRow, tools);
    node.insertBefore(themeRow, tools);
    node.insertBefore(h("div.menu-sep"), tools);
    return node;
  },

  async tab_menu(data) {
    const { tabs, closed_count: closedCount } = await call("tabs.list");
    const tab = tabs.find((candidate) => candidate.id === data.id);
    if (!tab) return null;
    const act = (cmd, args) => () => {
      send(cmd, { id: tab.id, ...args });
      close();
    };
    const proxyState = await call("proxy.state").catch(() => ({ proxies: [] }));
    const proxyItems = (proxyState.proxies || []).slice(0, 12).map((proxy) => ({
      label: proxy.name,
      checked: tab.context === "proxy:" + proxy.id,
      action: act("tabs.set_proxy", { proxy_id: proxy.id }),
    }));
    return menu([
      { icon: "reload", label: t("tab.reload"), hint: mod + "R", action: act("tabs.reload") },
      { icon: "copy", label: t("tab.duplicate"), action: act("tabs.duplicate") },
      {
        icon: "pin",
        label: t(tab.pinned ? "tab.unpin" : "tab.pin"),
        action: act("tabs.pin", { pinned: !tab.pinned }),
      },
      {
        icon: tab.muted ? "volume" : "volume-off",
        label: t(tab.muted ? "tab.unmute" : "tab.mute"),
        action: act("tabs.mute", { muted: !tab.muted }),
      },
      proxyItems.length ? "-" : null,
      proxyItems.length ? { title: t("tab.proxy_for_tab") } : null,
      proxyItems.length
        ? {
            label: t("tab.proxy_default"),
            checked: tab.context === "default",
            action: act("tabs.set_proxy", { proxy_id: null }),
          }
        : null,
      ...proxyItems,
      "-",
      { icon: "close", label: t("tab.close"), hint: mod + "W", action: act("tabs.close") },
      { label: t("tab.close_others"), icon: "dot", action: act("tabs.close_others"), disabled: tabs.length < 2 },
      { label: t("tab.close_right"), icon: "dot", action: act("tabs.close_right") },
      "-",
      {
        icon: "history",
        label: t("tab.reopen_closed"),
        hint: mod + "Shift+T",
        command: "reopen_closed_tab",
        disabled: !closedCount,
      },
    ]);
  },

  // The page's context menu. The host decides what is in it (its own
  // entries first, then the web engine's); a row answers either with one of
  // the host's entries (`custom`, an index) or with an engine command (`id`).
  async page_menu(data) {
    const choose = (item) => () => {
      const own = item.custom !== null && item.custom !== undefined;
      send("contextmenu.select", own ? { request_id: data.request_id, custom: item.custom } : { request_id: data.request_id, id: item.id });
      close();
    };
    const items = (data.items || []).map((item) => {
      if (item.kind === "separator") return "-";
      if (item.kind === "title") return { title: item.label };
      return {
        label: item.label,
        hint: item.hint || "",
        icon: item.icon || "dot",
        checked: item.checked === null || item.checked === undefined ? undefined : !!item.checked,
        disabled: item.enabled === false,
        action: choose(item),
      };
    });
    return menu(items);
  },

  // A folder of bookmarks as a menu. Folders inside it open in place, with a
  // row that leads back; `skip` leaves out the first bookmarks (those that
  // fit on the bookmarks bar).
  async bookmark_folder(data) {
    const box = h("div.menu.bm-menu");
    const trail = []; // the folders entered from the first one
    let shown = false;
    const row = (item) => {
      const button = h(
        "button.menu-item",
        { title: item.url || item.title || "" },
        item.is_folder ? icon("folder") : favicon(item.favicon, item.title || item.url),
        h("span.label", { text: item.title || item.url || "" }),
        item.is_folder ? icon("chevron-right", "into") : null
      );
      button.addEventListener("click", (event) => {
        if (item.is_folder) {
          trail.push({ id: item.id, title: item.title });
          show(item.id, 0);
        } else {
          openPage(item.url, event.ctrlKey ? "background" : "current");
        }
      });
      button.addEventListener("auxclick", (event) => {
        if (event.button === 1 && !item.is_folder) openPage(item.url, "background");
      });
      return button;
    };
    const show = async (id, skip) => {
      const children = (await call("bookmarks.children", { id })).slice(skip);
      const rows = [];
      if (trail.length) {
        const back = h(
          "button.menu-item.bm-back",
          {},
          icon("chevron-left"),
          h("span.label", { text: trail[trail.length - 1].title || t("bookmark.folder") })
        );
        back.addEventListener("click", () => {
          trail.pop();
          const parent = trail[trail.length - 1];
          show(parent ? parent.id : data.id, parent ? 0 : data.skip || 0);
        });
        rows.push(back, h("div.menu-sep"));
      }
      if (children.length === 0) rows.push(h("div.empty", { text: t("bookmarks.folder_empty") }));
      else rows.push(...children.map(row));
      mount(box, rows);
      if (shown) reportSize();
    };
    await show(data.id, data.skip || 0);
    shown = true;
    return box;
  },

  // The menu of one bookmark of the bookmarks bar.
  async bookmark_menu(data) {
    const item = await call("bookmarks.item", { id: data.id }).catch(() => null);
    if (!item) return null;
    const manage = { icon: "bookmark", label: t("bookmarks.manage"), action: () => openPage("velocity://bookmarks") };
    if (item.is_folder) {
      // A folder is emptied and deleted in the bookmarks manager, where the
      // question about its contents is asked.
      return menu([manage]);
    }
    return menu([
      { icon: "tab", label: t("bookmarks.open_new_tab"), action: () => openPage(item.url, "foreground") },
      { icon: "external", label: t("bookmarks.open_background"), action: () => openPage(item.url, "background") },
      "-",
      {
        icon: "edit",
        label: t("bookmarks.edit"),
        action: async () => {
          const folders = await call("bookmarks.folders");
          mount(popup, bookmarkEditor(item, folders, false));
          reportSize();
        },
      },
      {
        icon: "trash",
        label: t("bookmark.remove"),
        danger: true,
        action: () => {
          send("bookmarks.remove", { id: item.id });
          close();
        },
      },
      "-",
      manage,
    ]);
  },

  async zoom() {
    const state = await call("tabs.zoom", { dir: "none" });
    const value = h("span.value", { text: Math.round(state.zoom * 100) + "%" });
    const step = async (dir) => {
      const result = await call("tabs.zoom", { dir });
      value.textContent = Math.round(result.zoom * 100) + "%";
    };
    return h(
      "div.menu",
      h(
        "div.menu-zoom",
        h("span.label", icon("zoom-in"), t("menu.zoom")),
        h("button.icon-btn", { onclick: () => step("out") }, icon("minus")),
        value,
        h("button.icon-btn", { onclick: () => step("in") }, icon("plus")),
        h("button.btn.small", { text: t("zoom.reset"), onclick: () => step("reset") })
      )
    );
  },

  async bookmark() {
    const [bookmark, folders] = await Promise.all([call("tabs.bookmark"), call("bookmarks.folders")]);
    return bookmarkEditor(bookmark, folders, bookmark.created);
  },

  async proxy() {
    const state = await call("proxy.state");
    const note = h("div.bubble-note.hidden");
    const apply = async (cmd, args) => {
      try {
        const result = await call(cmd, args);
        if (result && (result.restart || result.restart_required)) {
          note.classList.remove("hidden");
          mount(
            note,
            t("proxy.restart_needed"),
            " ",
            h("button.btn.small.primary", { text: t("common.restart_now"), onclick: () => send("app.restart") })
          );
          reportSize();
          return;
        }
        close();
      } catch (error) {
        note.classList.remove("hidden");
        note.textContent = error.message;
        reportSize();
      }
    };
    const option = (label, active, meta, onclick, dotClass) =>
      h(
        "button.proxy-option",
        { class: active ? "active" : "", onclick },
        h("span.dot", { class: dotClass || "" }),
        h("span.name", { text: label }),
        meta ? h("span.meta", { text: meta }) : null
      );
    // Favorites first; the popup is a quick switch, the full list lives in
    // the Proxy Manager.
    const all = (state.proxies || []).slice().sort((a, b) => Number(b.favorite) - Number(a.favorite));
    const proxies = all.slice(0, 12);
    const current = all.find((proxy) => proxy.id === state.current_id) || null;
    const statusKey = state.paused
      ? "proxy.status.paused"
      : { blocked: "proxy.status.blocked", fallback: "proxy.status.fallback", failover: "proxy.status.failover", restart: "proxy.tip.restart" }[state.status];
    const detail = [
      current
        ? `${current.kind === "vless" ? t("pm.key.kind") : current.kind.toUpperCase()} · ${current.host.includes(":") ? `[${current.host}]` : current.host}:${current.port}`
        : "",
      statusKey ? t(statusKey) : "",
    ]
      .filter(Boolean)
      .join(" — ");
    // The list below chooses the route of every site without a rule of its
    // own; the page in the active tab may have one, and then it is said.
    const page = state.page || {};
    const pageNote =
      page.via === "rule_proxy_missing"
        ? t("proxy.page.rule_proxy_missing")
        : page.via === "rule"
          ? page.status === "blocked"
            ? t("proxy.page.rule_block")
            : page.status === "down"
              ? t("proxy.page.rule_down", { name: page.label })
              : page.proxied
                ? t("proxy.page.rule_proxy", { name: page.label })
                : t("proxy.page.rule_direct")
          : page.via === "local"
            ? t("proxy.page.local")
            : page.via === "site"
              ? t("proxy.page.site", { name: page.label })
              : "";
    const rows = [
      option(t("proxy.direct"), state.mode === "direct", "", () => apply("proxy.set_mode", { mode: "direct" })),
      option(t("proxy.system"), state.mode === "system", "", () => apply("proxy.set_mode", { mode: "system" })),
    ];
    if (all.length > 1) {
      rows.push(
        option(
          t("proxy.rotation"),
          state.mode === "rotation",
          tn("proxy.pool", (state.pool || []).length),
          () => apply("proxy.set_mode", { mode: "rotation" })
        )
      );
    }
    for (const proxy of proxies) {
      const check = proxy.last_check;
      const meta = [check && check.country, check && check.ok ? formatMs(check.latency_ms) : ""].filter(Boolean).join(" · ");
      const dot = !check ? "" : check.ok ? "ok" : "danger";
      rows.push(
        option(proxy.name, state.mode === "fixed" && state.active_id === proxy.id, meta, () => apply("proxy.activate", { id: proxy.id }), dot)
      );
    }
    // The site in the active tab: sent through a proxy by a rule of its own
    // in one click, or taken back out of the rules.
    const siteBlock = (() => {
      const site = state.site;
      if (!site || site.bound) return null;
      const usable = all.filter((proxy) => proxy.enabled !== false);
      const head = h("div.proxy-site-head", icon("globe"), h("span.proxy-site-name", { text: site.site, title: site.host }));
      if (!site.rules_apply) {
        return h("div.proxy-site", head, h("div.bubble-note", { text: t("proxy.site.not_in_mode") }));
      }
      const rule = site.rule;
      if (rule) {
        const via = all.find((proxy) => proxy.id === rule.proxy_id);
        const words =
          rule.action === "proxy"
            ? t("proxy.site.rule_proxy", { name: via ? via.name : "—" })
            : rule.action === "direct"
              ? t("proxy.site.rule_direct")
              : t("proxy.site.rule_block");
        return h(
          "div.proxy-site",
          head,
          h(
            "div.proxy-site-row",
            h("span.grow.bubble-note", { text: rule.own ? words : `${words} (${rule.pattern})` }),
            rule.own
              ? h("button.btn.small", {
                  attrs: { "data-action": "site-clear" },
                  text: t("proxy.site.remove"),
                  onclick: () => apply("proxy.site_route", { site: site.site }),
                })
              : null
          )
        );
      }
      if (!usable.length) {
        return h("div.proxy-site", head, h("div.bubble-note", { text: t("proxy.site.no_proxies") }));
      }
      const preferred = usable.find((proxy) => proxy.id === state.current_id) || usable[0];
      const chooser =
        usable.length > 1
          ? h(
              "select.select.small",
              { attrs: { "aria-label": t("proxy.site.choose") } },
              usable.map((proxy) => h("option", { value: String(proxy.id), selected: proxy.id === preferred.id, text: proxy.name }))
            )
          : null;
      return h(
        "div.proxy-site",
        head,
        h("div.bubble-note", { text: chooser ? t("proxy.site.via") : t("proxy.site.via_one", { name: preferred.name }) }),
        h(
          "div.proxy-site-row",
          chooser || h("span.grow"),
          h("button.btn.small.primary", {
            attrs: { "data-action": "site-proxy" },
            text: t("proxy.site.add"),
            onclick: () => apply("proxy.site_route", { site: site.site, proxy_id: chooser ? Number(chooser.value) : preferred.id }),
          })
        )
      );
    })();
    return h(
      "div.bubble.wide",
      h("div.bubble-title", icon("proxy"), t("proxy.title")),
      h(
        "div.proxy-current",
        h("span.dot", { class: state.status === "blocked" ? "danger" : state.status === "ok" ? "ok" : "warn" }),
        h(
          "div.grow",
          h("div.name", { text: state.label || t(state.mode === "direct" ? "proxy.direct" : "proxy.title") }),
          detail ? h("div.bubble-note", { text: detail }) : null,
          state.kill_switch ? h("div.proxy-flag", { title: t("proxy.kill_switch_tip") }, icon("lock"), h("span", { text: t("proxy.kill_switch_short") })) : null
        )
      ),
      pageNote ? h("div.bubble-note.proxy-page", { text: pageNote }) : null,
      siteBlock,
      h("div.proxy-list", rows),
      all.length > proxies.length
        ? h("div.bubble-note", { text: t("proxy.more_in_manager", { n: all.length - proxies.length }) })
        : null,
      note,
      h(
        "div.bubble-actions",
        state.mode === "rotation"
          ? h("button.btn.small", { onclick: () => apply("proxy.rotate_now") }, icon("rotate"), t("proxy.rotate_now"))
          : null,
        h("button.btn.small", { text: t("proxy.open_manager"), onclick: () => openPage("velocity://proxy") })
      )
    );
  },

  async downloads() {
    const list = h("div.dl-list");
    const render = (items) => {
      if (items.length === 0) {
        mount(list, h("div.empty", { text: t("downloads.empty") }));
        return;
      }
      mount(
        list,
        items.map((item) => {
          const name = item.path.split(/[\\/]/).pop();
          const active = item.state === "in_progress" || item.state === "paused";
          const fraction = item.total_bytes > 0 ? item.received_bytes / item.total_bytes : 0;
          const sub = active
            ? `${formatBytes(item.received_bytes)}${item.total_bytes > 0 ? " / " + formatBytes(item.total_bytes) : ""}`
            : t("downloads.state." + item.state);
          return h(
            "div.dl-item",
            icon(item.danger === "executable" ? "alert" : "file"),
            h(
              "div.info",
              h("div.name", { text: name, title: item.path }),
              h("div.sub", { text: sub }),
              active ? h("div.dl-bar", h("span", { style: { width: Math.round(fraction * 100) + "%" } })) : null
            ),
            active
              ? h("button.icon-btn", { title: t("downloads.cancel"), onclick: () => send("downloads.cancel", { id: item.id }) }, icon("close"))
              : item.state === "completed"
                ? [
                    h("button.icon-btn", { title: t("downloads.open"), onclick: () => send("downloads.open", { id: item.id }) }, icon("external")),
                    h("button.icon-btn", { title: t("downloads.show"), onclick: () => send("downloads.show", { id: item.id }) }, icon("folder")),
                  ]
                : null
          );
        })
      );
    };
    const refresh = async () => {
      render(await call("downloads.list", { limit: 8 }));
      reportSize();
    };
    current.cleanup.push(on("downloads.changed", debounce(refresh, 150)));
    render(await call("downloads.list", { limit: 8 }));
    return h(
      "div.bubble.wide",
      h("div.bubble-title", icon("download"), t("downloads.title")),
      list,
      h("div.bubble-actions", h("button.btn.small", { text: t("downloads.show_all"), onclick: () => openPage("velocity://downloads") }))
    );
  },

  async shield() {
    const site = await call("privacy.site_state");
    const toggle = h("input", { type: "checkbox", checked: !!site.protection, disabled: !site.host });
    toggle.addEventListener("change", () => {
      send("privacy.set_site_protection", { host: site.host, protect: toggle.checked });
    });
    return h(
      "div.bubble",
      h("div.bubble-title", icon("shield-check"), t("shield.title")),
      site.host ? h("div.bubble-note.selectable", { text: site.host }) : h("div.bubble-note", { text: t("shield.no_site") }),
      h(
        "div.bubble-row",
        h("div.grow", t("shield.protection")),
        h("label.switch", toggle, h("span.track"))
      ),
      h(
        "dl.kv",
        h("dt", { text: t("shield.blocked_here") }),
        h("dd", { text: String(site.blocked || 0) }),
        h("dt", { text: t("shield.tracking") }),
        h("dd", { text: t("tracking." + (site.tracking_level || "balanced")) }),
        h("dt", { text: t("shield.adblock") }),
        h("dd", { text: t(site.adblock_enabled ? "common.on" : "common.off") })
      ),
      h(
        "div.bubble-actions",
        site.host
          ? h("button.btn.small", {
              text: t("shield.clear_site"),
              onclick: () => {
                send("privacy.clear_site", { host: site.host });
                close();
              },
            })
          : null,
        h("button.btn.small", { text: t("shield.open_privacy"), onclick: () => openPage("velocity://privacy") })
      )
    );
  },

  async site_info() {
    const site = await call("privacy.site_state");
    const key = "security." + (site.security || "neutral") + "_long";
    return h(
      "div.bubble",
      h("div.bubble-title", icon(site.security === "secure" ? "lock" : "info"), site.host || t("security.neutral")),
      h("div.bubble-note", { text: t(key) }),
      site.route ? h("dl.kv", h("dt", { text: t("site.route") }), h("dd", { text: site.route })) : null,
      h(
        "div.bubble-actions",
        h("button.btn.small", { text: t("shield.open_privacy"), onclick: () => openPage("velocity://privacy/permissions") })
      )
    );
  },

  async profile() {
    const { profiles, current: currentId } = await call("profiles.list");
    const rows = profiles.map((profile) =>
      h(
        "button.proxy-option",
        {
          class: profile.id === currentId ? "active" : "",
          onclick: () => {
            if (profile.id !== currentId) send("profiles.open", { id: profile.id });
            close();
          },
        },
        h("span.avatar", { style: { background: profile.color }, text: profile.name.charAt(0) }),
        h("span.name", { text: profile.name }),
        profile.id === currentId ? h("span.meta", { text: t("profile.current") }) : null
      )
    );
    return h(
      "div.bubble",
      h("div.bubble-title", icon("user"), t("profile.title")),
      h("div.proxy-list", rows),
      h(
        "div.bubble-actions",
        h("button.btn.small", { onclick: () => runCommand("new_private_window") }, icon("private"), t("menu.new_private_window")),
        h("button.btn.small", { text: t("profile.manage"), onclick: () => openPage("velocity://profiles") })
      )
    );
  },

  async omnibox(data) {
    current.fill = true;
    const input = h("input.palette-input", {
      type: "text",
      spellcheck: false,
      autocomplete: "off",
      placeholder: t("omnibox.placeholder"),
      value: data.text || "",
    });
    const list = h("div.palette-list");
    let items = [];
    let selected = 0;
    let typed = data.text || "";
    let querySeq = 0;

    const ICON = { nav: "globe", search: "search", history: "history", bookmark: "star", tab: "tab", page: "zap" };
    const renderList = () => {
      mount(
        list,
        items.map((item, index) => {
          const row = h(
            "button.suggestion",
            { class: index === selected ? "selected" : "", tabIndex: -1 },
            item.favicon ? favicon(item.favicon, item.title) : icon(ICON[item.type] || "globe"),
            h(
              "span.text",
              h("span.title", { text: item.title || item.url || "" }),
              item.detail ? h("span.detail", { text: item.detail }) : null
            ),
            item.type === "tab" ? h("span.kind", { text: t("omnibox.switch_tab") }) : null,
            item.type === "search" ? h("span.kind", { text: item.engine || "" }) : null
          );
          row.addEventListener("mousedown", (event) => {
            event.preventDefault();
            commit(item, event.ctrlKey || event.button === 1);
          });
          return row;
        })
      );
      reportSize();
    };

    const commit = (item, newTab) => {
      if (!item) return;
      if (item.type === "tab") send("tabs.activate", { id: item.tab_id });
      else send("nav.go", { input: item.url || item.query || typed, disposition: newTab ? "foreground" : "current", typed: true });
      close();
    };

    const query = async (allowAutocomplete) => {
      const seq = ++querySeq;
      const text = typed;
      const result = await call("omnibox.query", { text });
      if (seq !== querySeq || !current) return;
      items = result.items || [];
      selected = 0;
      // Inline completion of the host when the user is typing forward.
      const completion = result.autocomplete;
      if (allowAutocomplete && completion && completion.toLowerCase().startsWith(text.toLowerCase()) && input.value === text) {
        input.value = text + completion.slice(text.length);
        input.setSelectionRange(text.length, input.value.length);
      }
      renderList();
    };

    input.addEventListener("input", (event) => {
      typed = input.value;
      query(event.inputType && event.inputType.startsWith("insert"));
    });
    input.addEventListener("keydown", (event) => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        if (items.length === 0) return;
        // The user is now navigating this list: results still in flight for
        // earlier keystrokes must not replace it under the cursor.
        querySeq++;
        selected = (selected + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
        const item = items[selected];
        input.value = item.type === "search" ? item.query || typed : item.url || typed;
        renderList();
      } else if (event.key === "Enter") {
        event.preventDefault();
        const text = input.value.trim();
        const item = items[selected];
        // Enter on the first row means "what I typed" (including an accepted
        // inline completion); other rows mean that row.
        if (selected > 0 && item) commit(item, event.altKey);
        else if (text) {
          send("nav.go", { input: text, disposition: event.altKey ? "foreground" : "current", typed: true });
          close();
        }
      } else if (event.key === "Escape") {
        event.preventDefault();
        close();
      }
    });

    setTimeout(() => {
      input.focus();
      input.select();
    }, 0);
    query(false);
    return h("div.palette", h("div.palette-input-row", icon("search"), input), list);
  },
};

// -------------------------------------------------------------- lifecycle --

function teardown() {
  if (!current) return;
  for (const cleanup of current.cleanup) {
    try {
      cleanup();
    } catch (error) {
      console.error(error);
    }
  }
  current = null;
  mount(popup);
  popup.className = "popup";
  popup.style.width = "";
}

on("overlay.show", async (payload) => {
  teardown();
  const mine = ++generation;
  current = {
    kind: payload.kind,
    generation: payload.generation,
    limits: {
      max_width: payload.max_width || 800,
      max_height: payload.max_height || 600,
      anchor_width: payload.anchor_width || 480,
    },
    cleanup: [],
    fill: false,
  };
  const view = views[payload.kind];
  let node = null;
  try {
    node = view ? await view(payload.data || {}) : null;
  } catch (error) {
    console.error("popup failed", payload.kind, error);
  }
  if (mine !== generation) return; // superseded while loading
  if (!node) {
    close();
    return;
  }
  popup.classList.toggle("fill", !!current.fill);
  mount(popup, node);
  if (!current.fill && payload.kind.endsWith("menu")) enableRowKeys(popup, ".menu-item");
  reportSize();
});

on("overlay.hide", teardown);
// The user changed the theme, the accent or the density.
on("ui.config", applyUi);

// Losing focus dismisses the popup.
window.addEventListener("blur", () => {
  if (current) close("blur");
});
window.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    event.preventDefault();
    close("escape");
    return;
  }
  if (event.ctrlKey || event.altKey || event.metaKey || /^F\d+$/.test(event.key)) {
    const editing = event.target instanceof HTMLInputElement && /^[acvxzy]$/i.test(event.key) && event.ctrlKey;
    if (!editing) {
      send("overlay.key", { vk: event.keyCode, ctrl: event.ctrlKey || event.metaKey, shift: event.shiftKey, alt: event.altKey });
    }
    if (/^F(5|7)$/.test(event.key) || (event.ctrlKey && /^[rpso]$/i.test(event.key))) event.preventDefault();
  }
});
window.addEventListener("contextmenu", (event) => {
  if (!(event.target instanceof HTMLInputElement)) event.preventDefault();
});

localize();
send("overlay.ready");
