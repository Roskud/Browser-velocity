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
const listeners = new Set();

// boot.js leaves the mode it applied here.
let mode = MODES.includes(root.dataset.themeMode) ? root.dataset.themeMode : root.dataset.theme === "light" ? "light" : "dark";

function resolve() {
  const theme = mode === "system" ? (systemLight.matches ? "light" : "dark") : mode;
  root.dataset.themeMode = mode;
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
  if (typeof ui.accent === "string" && /^[a-z]{3,10}$/.test(ui.accent)) root.dataset.accent = ui.accent;
  if (ui.density) root.dataset.density = ui.density === "compact" ? "compact" : "comfortable";
  if (typeof ui.ui_animations === "boolean") root.dataset.animations = ui.ui_animations ? "on" : "off";
  if (typeof ui.floating_tabs === "boolean") root.dataset.floatingTabs = ui.floating_tabs ? "on" : "off";
  if (typeof ui.translucent_surfaces === "boolean") root.dataset.surfaces = ui.translucent_surfaces ? "on" : "off";
  if (typeof ui.tab_animations === "boolean") root.dataset.tabMotion = ui.tab_animations ? "on" : "off";
  if (typeof ui.popup_animations === "boolean") root.dataset.popupMotion = ui.popup_animations ? "on" : "off";
  if (typeof ui.page_animations === "boolean") root.dataset.pageMotion = ui.page_animations ? "on" : "off";
  const pick = (value, allowed) => (allowed.includes(value) ? value : null);
  const font = pick(ui.ui_font_size, ["small", "medium", "large"]);
  if (font) root.dataset.fontSize = font;
  const corners = pick(ui.corner_style, ["square", "rounded", "round"]);
  if (corners) root.dataset.corners = corners;
  if (typeof ui.tinted_chrome === "boolean") root.dataset.tint = ui.tinted_chrome ? "on" : "off";
  const close = pick(ui.tab_close_buttons, ["hover", "always"]);
  if (close) root.dataset.tabClose = close;
  if (typeof ui.thin_scrollbars === "boolean") root.dataset.scrollbars = ui.thin_scrollbars ? "thin" : "wide";
  if (typeof ui.menu_icons === "boolean") root.dataset.menuIcons = ui.menu_icons ? "on" : "off";
  const backdrop = pick(ui.newtab_background, ["plain", "glow", "aurora"]);
  if (backdrop) root.dataset.ntBackground = backdrop;
  if (typeof ui.newtab_clock === "boolean") root.dataset.ntClock = ui.newtab_clock ? "on" : "off";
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
