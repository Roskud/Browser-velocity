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
  proxy_restart: "route-lock",
  dns: "search",
  offline: "globe",
  certificate: "lock",
  proxy_blocked: "route-alert",
  proxy_auth: "proxy",
  timeout: "timer",
};

// "status 13", "gateway 503", "HTTP 404": only the number is worth showing,
// next to the code, as other browsers do ("ERR_TIMED_OUT").
const number = /^(?:status|gateway|HTTP) (\d{1,4})$/.exec(detail);
const codeText = code.toUpperCase() + (number ? ` (${number[1]})` : "");

/**
 * What a site's error answer without a document is called, by its status,
 * as in Edge: a missing page is not a broken server.
 */
function httpKind(status) {
  if (status === 404 || status === 410) return "http_not_found";
  if (status === 401 || status === 403) return "http_denied";
  if (status === 429) return "http_too_many";
  if (status >= 500 && status <= 599) return "http_server";
  if (status >= 400 && status <= 499) return "http_client";
  return code;
}

const wording = code === "http_error" && number ? httpKind(Number(number[1])) : code;
const titleKey = has(`neterror.${wording}.title`) ? `neterror.${wording}.title` : "neterror.unknown.title";
const textKey = has(`neterror.${wording}.text`) ? `neterror.${wording}.text` : "neterror.unknown.text";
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

/** The route in words: the host sends codes and the proxy's name. */
function routeText(route) {
  if (!route || typeof route.kind !== "string") return "";
  const name = typeof route.name === "string" ? route.name : "";
  if (route.kind === "proxy") {
    const key = `route.proxy.${route.why}`;
    return route.why && has(key) ? t(key, { name }) : name;
  }
  const qualified = `route.${route.kind}.${route.why}`;
  if (route.why && has(qualified)) return t(qualified);
  return has(`route.${route.kind}`) ? t(`route.${route.kind}`) : "";
}

// The gateway's own words for these repeat the headline; the route only
// needs explaining when it was the route that failed.
const BLOCKED = ["kill_switch", "blocked_by_rule", "rule_proxy_unavailable", "tab_proxy_unavailable", "proxy_error"];

/** Why the gateway could not connect, in words: by its code. */
function problemText(problem) {
  if (!problem || typeof problem.code !== "string") return "";
  const proxy = typeof problem.proxy === "string" ? problem.proxy : "";
  if (problem.code === "kill_switch" && !proxy) return t("neterror.problem.kill_switch_none");
  if (BLOCKED.includes(problem.code)) return t(`neterror.problem.${problem.code}`, { proxy });
  // Anything else is about a proxy; without one, it was the site itself,
  // which the headline already says.
  if (!proxy) return "";
  const key = `neterror.problem.${problem.code}`;
  return t(has(key) ? key : "neterror.problem.other", { proxy });
}

const facts = [];
const route = routeText(info.route);
if (route) facts.push([t("neterror.route"), route]);
const problem = problemText(info.problem);
if (problem) facts.push([t("neterror.problem"), problem]);
facts.push([t("neterror.code"), codeText]);

/** The explanation, with the site's name in bold where it occurs. */
function explanation() {
  const marker = "\u0000";
  const parts = t(textKey, { host: marker }).split(marker);
  const nodes = [];
  parts.forEach((part, index) => {
    if (index > 0) nodes.push(h("strong.selectable", { text: host }));
    if (part) nodes.push(part);
  });
  return nodes;
}

mount(
  app,
  h(
    "main.err",
    h("div.err-icon", icon(ICONS[code] || "alert")),
    h("h1", { text: t(titleKey) }),
    h("p.err-text", explanation()),
    paused
      ? h("p.err-note", icon("reload"), h("span", { text: t("neterror.restart_hint") }))
      : // Only where the route was the trouble, and not repeating the text
        // of a page that already says so.
        info.kill_switch_active && proxyRelated && code !== "proxy_blocked"
        ? h("p.err-note", icon("route-lock"), h("span", { text: t("neterror.kill_switch_note") }))
        : null,
    h("div.err-actions", actions),
    h(
      "details.err-details",
      h("summary", { text: t("neterror.details") }),
      h(
        "dl",
        facts.map(([label, value]) => [h("dt", { text: label }), h("dd.selectable", { text: value })]),
        h("dt", { text: t("neterror.url") }),
        h("dd.selectable.mono", { text: failedUrl })
      )
    )
  )
);
