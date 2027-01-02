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

let regionNames = null;
let regionNamesLocale = "";

// A country is scoped to one subscription. Keep equal names from different
// providers distinct, even if both providers call their list "VPN".
export function countryRows(groups = []) {
  if (!groups.length) return [];
  const locale = document.documentElement.lang || "en";
  if (!regionNames || regionNamesLocale !== locale) {
    regionNames = new Intl.DisplayNames([locale], { type: "region" });
    regionNamesLocale = locale;
  }
  return groups.map(group => {
    const [, code] = group.country;
    const label = group.provider_pool ? group.pool_name : regionNames.of(code) || code;
    return { ...group, code: group.provider_pool ? "" : code, name: group.suffix ? label + " · " + group.suffix : label };
  }).sort((a, b) => a.name.localeCompare(b.name, locale));
}

// Both the manager and the toolbar use the same Rust-scoped rule identity.
export function ruleGroups(countries) {
  return countries.flatMap(group => {
    const [subscription_id, code] = group.country;
    if (!Number.isSafeInteger(subscription_id) || subscription_id <= 0 || typeof code !== "string") return [];
    if (group.provider_pool ? !code.startsWith("pool:") : !/^[A-Z]{2}$/.test(code)) return [];
    return [{ ...group, target: { subscription_id, code } }];
  });
}
