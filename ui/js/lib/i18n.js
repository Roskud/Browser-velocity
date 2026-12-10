// Localization. The language is fixed for the lifetime of a document (set on
// <html lang> by boot.js from the URL the host navigated to).

// Only the document's own language is loaded: each dictionary is some
// 145 KB of script, and every page of the browser (the toolbar, popups,
// internal pages) would otherwise parse all three. The languages have the
// same keys (the UI tests check it), so none falls back to another.
const loaders = {
  en: () => import("../../i18n/en.js"),
  ru: () => import("../../i18n/ru.js"),
  uk: () => import("../../i18n/uk.js"),
};

export const lang = Object.hasOwn(loaders, document.documentElement.lang) ? document.documentElement.lang : "en";
const dict = (await loaders[lang]()).default;
const pluralRules = new Intl.PluralRules(lang);

function interpolate(text, params) {
  if (!params) return text;
  return text.replace(/\{(\w+)\}/g, (match, name) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match
  );
}

/** Translates `key`, replacing `{name}` placeholders from `params`. */
export function t(key, params) {
  const text = dict[key];
  if (text === undefined) return key;
  return interpolate(text, params);
}

/** True if a translation exists for `key`. */
export function has(key) {
  return dict[key] !== undefined;
}

/**
 * Plural-aware translation: looks up `key#one`, `key#few`, `key#many`,
 * `key#other` according to the language's plural rules. `{n}` is the count.
 */
export function tn(key, count, params) {
  const category = pluralRules.select(count);
  const text = dict[`${key}#${category}`] ?? dict[`${key}#other`];
  if (text === undefined) return `${count} ${key}`;
  return interpolate(text, { n: count, ...params });
}

/** Applies translations to static markup: `data-i18n`, `data-i18n-title`, `data-i18n-placeholder`. */
export function localize(root) {
  const scope = root || document;
  for (const node of scope.querySelectorAll("[data-i18n]")) node.textContent = t(node.dataset.i18n);
  for (const node of scope.querySelectorAll("[data-i18n-title]")) node.title = t(node.dataset.i18nTitle);
  for (const node of scope.querySelectorAll("[data-i18n-placeholder]")) {
    node.placeholder = t(node.dataset.i18nPlaceholder);
  }
  for (const node of scope.querySelectorAll("[data-i18n-aria]")) {
    node.setAttribute("aria-label", t(node.dataset.i18nAria));
  }
}
