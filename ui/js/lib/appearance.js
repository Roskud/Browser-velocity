// The look of a UI document: theme, accent, density.
//
// The host sends it with the document (in the URL, applied before first paint
// by boot.js) and again whenever the user changes it (`ui.config`). Every UI
// document - toolbar, popups, pages - applies it through this module, so a
// change of theme shows everywhere at once.
//
// The theme the user chose is one of "dark", "light" and "system". "system"
// follows the operating system and keeps following it while the document is
// open.

const root = document.documentElement;
const systemLight = matchMedia("(prefers-color-scheme: light)");
const MODES = ["dark", "light", "system"];
const ALLOWED_FONTS = ["small", "medium", "large"];
const ALLOWED_CORNERS = ["square", "rounded", "round"];
const ALLOWED_CLOSE = ["hover", "always"];
const ALLOWED_BACKDROPS = ["plain", "glow", "aurora"];
const ACCENT_RE = /^[a-z]{3,10}$/;
const listeners = new Set();

function setDataset(key, value) {
  if (root.dataset[key] !== value) root.dataset[key] = value;
}

// boot.js leaves the mode it applied here.
let mode = MODES.includes(root.dataset.themeMode) ? root.dataset.themeMode : root.dataset.theme === "light" ? "light" : "dark";

function resolve() {
  const theme = mode === "system" ? (systemLight.matches ? "light" : "dark") : mode;
  setDataset("themeMode", mode);
  if (root.dataset.theme === theme) return;
  root.dataset.theme = theme;
  for (const listener of listeners) listener(theme);
}

systemLight.addEventListener("change", resolve);

/**
 * Applies `{ theme, accent, density, ui_animations, floating_tabs,
 * translucent_surfaces, tab_animations, popup_animations, page_animations,
 * ui_font_size, corner_style, tinted_chrome, tab_close_buttons,
 * thin_scrollbars, menu_icons, newtab_background, newtab_clock }` as sent by the host.
 */
export function applyUi(ui) {
  if (!ui) return;
  if (MODES.includes(ui.theme)) mode = ui.theme;
  if (typeof ui.accent === "string" && ACCENT_RE.test(ui.accent)) setDataset("accent", ui.accent);
  if (ui.density) setDataset("density", ui.density === "compact" ? "compact" : "comfortable");
  if (typeof ui.ui_animations === "boolean") setDataset("animations", ui.ui_animations ? "on" : "off");
  if (typeof ui.floating_tabs === "boolean") setDataset("floatingTabs", ui.floating_tabs ? "on" : "off");
  if (typeof ui.translucent_surfaces === "boolean") setDataset("surfaces", ui.translucent_surfaces ? "on" : "off");
  if (typeof ui.tab_animations === "boolean") setDataset("tabMotion", ui.tab_animations ? "on" : "off");
  if (typeof ui.popup_animations === "boolean") setDataset("popupMotion", ui.popup_animations ? "on" : "off");
  if (typeof ui.page_animations === "boolean") setDataset("pageMotion", ui.page_animations ? "on" : "off");
  if (ALLOWED_FONTS.includes(ui.ui_font_size)) setDataset("fontSize", ui.ui_font_size);
  if (ALLOWED_CORNERS.includes(ui.corner_style)) setDataset("corners", ui.corner_style);
  if (typeof ui.tinted_chrome === "boolean") setDataset("tint", ui.tinted_chrome ? "on" : "off");
  if (ALLOWED_CLOSE.includes(ui.tab_close_buttons)) setDataset("tabClose", ui.tab_close_buttons);
  if (typeof ui.thin_scrollbars === "boolean") setDataset("scrollbars", ui.thin_scrollbars ? "thin" : "wide");
  if (typeof ui.menu_icons === "boolean") setDataset("menuIcons", ui.menu_icons ? "on" : "off");
  if (ALLOWED_BACKDROPS.includes(ui.newtab_background)) setDataset("ntBackground", ui.newtab_background);
  if (typeof ui.newtab_clock === "boolean") setDataset("ntClock", ui.newtab_clock ? "on" : "off");
  resolve();
}

/** What the user chose: "dark", "light" or "system". */
export function themeMode() {
  return mode;
}

/** What the document shows now: "dark" or "light". */
export function shownTheme() {
  return root.dataset.theme === "light" ? "light" : "dark";
}

/** Calls `listener(theme)` whenever the shown theme changes. */
export function onThemeChange(listener) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}
