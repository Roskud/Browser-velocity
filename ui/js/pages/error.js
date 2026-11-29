// velocity://error - shown in place of a page that failed to load.
//
// The failed URL and error code arrive in the query string and are therefore
// attacker-influenced: they are only ever rendered as text.

import { call, send } from "../lib/bridge.js";
import { h, icon, mount } from "../lib/dom.js";
import { t, has } from "../lib/i18n.js";
import { initPage, openUrl } from "../lib/page.js";

await initPage("page.error");
const app = document.getElementById("app");

const params = new URLSearchParams(location.search);
const failedUrl = params.get("url") || "";
const code = /^[a-z_]{1,32}$/.test(params.get("code") || "") ? params.get("code") : "unknown";
const detail = (params.get("detail") || "").slice(0, 200);

let host = "";
try {
  host = new URL(failedUrl).host;
} catch (_) {
  host = failedUrl;
}

const info = await call("error.info", { url: failedUrl, code }).catch(() => ({}));
// The tab is held back until the browser has been restarted (the proxy
// settings forbid direct connections, and the proxy is not in place yet).
const paused = code === "proxy_restart";
// A site's own error answer says nothing about the route it came by.
const proxyRelated = paused || code === "proxy_blocked" || code === "proxy_auth" || (info.via_proxy && !["dns", "certificate", "http_error"].includes(code));

const ICONS = {
  proxy_restart: "shield",
  dns: "search",
  offline: "globe",
  certificate: "lock",
  proxy_blocked: "shield",
  proxy_auth: "proxy",
  timeout: "timer",
};

const titleKey = has(`neterror.${code}.title`) ? `neterror.${code}.title` : "neterror.unknown.title";
const textKey = has(`neterror.${code}.text`) ? `neterror.${code}.text` : "neterror.unknown.text";
document.title = host || t("page.error");

const retry = h("button.btn.primary", { onclick: () => send("nav.retry", { url: failedUrl }) }, icon("reload"), t("neterror.retry"));
// Trying again changes nothing before the restart.
const actions = paused ? [] : [retry];
if (info.http_fallback) {
  actions.push(
    h("button.btn", {
      text: t("neterror.try_http"),
      title: info.http_fallback,
      onclick: () => send("nav.retry", { url: info.http_fallback }),
    })
  );
}
if (proxyRelated) {
  actions.push(h("button.btn", { onclick: (event) => openUrl("velocity://proxy", event) }, icon("proxy"), t("neterror.open_proxy")));
}

const facts = [];
if (info.route) facts.push([t("neterror.route"), info.route]);
if (info.proxy_error) facts.push([t("neterror.proxy_error"), info.proxy_error]);
if (detail) facts.push([t("neterror.detail"), detail]);
facts.push([t("neterror.code"), code]);

mount(
  app,
  h(
    "main.err",
    h("div.err-icon", icon(ICONS[code] || "alert")),
    h("h1", { text: t(titleKey) }),
    h("p.err-host.selectable", { text: host }),
    h("p.err-text", { text: t(textKey, { host }) }),
    paused
      ? h("p.err-note", icon("reload"), t("neterror.restart_hint"))
      : info.kill_switch_active
        ? h("p.err-note", icon("shield-check"), t("neterror.kill_switch_note"))
        : null,
    h("div.err-actions", actions),
    h(
      "details.err-details",
      h("summary", { text: t("neterror.details") }),
      h(
        "dl",
        facts.map(([label, value]) => [h("dt", { text: label }), h("dd.selectable", { text: value })]),
        h("dt", { text: "URL" }),
        h("dd.selectable.mono", { text: failedUrl })
      )
    )
  )
);
