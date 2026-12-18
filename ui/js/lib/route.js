// The network route in words. The host sends codes and proxy names; the
// toolbar and the popups put them into the user's language here.

import { t, tn, has } from "./i18n.js";

/**
 * The default route as the route chip and the proxy popup name it, from
 * `label_kind` ("proxy", "pool", "direct", "system", "pac", "blocked"),
 * `label` (the proxy's name) and `pool_size`. Empty when there is nothing
 * to name, as while the route waits for a restart.
 */
export function routeName(value) {
  switch (value && value.label_kind) {
    case "pool":
      return tn("proxy.pool", Number(value.pool_size) || 0);
    case "system":
      return t("proxy.system");
    case "pac":
      return t("proxy.pac");
    case "blocked":
      return t("proxy.chip.blocked");
    case "direct":
      return t("proxy.direct");
    default:
      return (value && typeof value.label === "string" && value.label) || "";
  }
}

/** How a site is reached (`{kind, why, name}` from the host), in words. */
export function routeText(route) {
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

// A country is scoped to one subscription. Keep equal names from different
// providers distinct, even if both providers call their list "VPN".
export function countryRows(groups = []) {
  if (!groups.length) return [];
  const names = new Intl.DisplayNames([document.documentElement.lang || "en"], { type: "region" });
  return groups.map(group => {
    const [sub, code] = group.country;
    const label = names.of(code) || code;
    const twins = groups.filter(other => other.country[1] === code);
    const duplicate = twins.some(other => other !== group && other.title === group.title);
    const suffix = duplicate || !group.title ? "#" + sub : group.title;
    return { ...group, code, name: twins.length > 1 ? label + " · " + suffix : label };
  }).sort((a, b) => a.name.localeCompare(b.name, document.documentElement.lang || "en"));
}
