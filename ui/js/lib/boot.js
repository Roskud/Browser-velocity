// Runs synchronously in <head>, before first paint: applies theme, accent,
// density, language and frame mode from the document URL so the UI never
// flashes in the wrong colors. Classic script on purpose (modules are deferred).
(function () {
  "use strict";
  var params = new URLSearchParams(location.search);
  var root = document.documentElement;
  // "system" follows the operating system; js/lib/appearance.js keeps
  // following it after this first paint.
  var theme = params.get("theme") || "dark";
  root.dataset.themeMode = theme === "light" || theme === "system" ? theme : "dark";
  if (theme === "system") {
    theme = matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
  }
  root.dataset.theme = theme === "light" ? "light" : "dark";
  var accent = params.get("accent");
  if (accent && /^[a-z]{3,10}$/.test(accent)) root.dataset.accent = accent;
  root.dataset.density = params.get("density") === "compact" ? "compact" : "comfortable";
  var lang = params.get("lang");
  root.lang = lang === "ru" || lang === "uk" ? lang : "en";
  root.dataset.frame = params.get("frame") === "native" ? "native" : "custom";
  if (params.get("private") === "1") root.dataset.private = "1";
  root.dataset.platform = params.get("platform") === "windows" ? "windows" : "other";
  root.dataset.animations = params.get("animations") === "0" ? "off" : "on";
  root.dataset.floatingTabs = params.get("floating_tabs") === "0" ? "off" : "on";
  root.dataset.surfaces = params.get("surfaces") === "0" ? "off" : "on";
  // Which animations of their own are on: t(abs), p(opups), (pa)g(es).
  var motion = params.get("motion");
  if (motion === null) motion = "tpg";
  root.dataset.tabMotion = motion.indexOf("t") >= 0 ? "on" : "off";
  root.dataset.popupMotion = motion.indexOf("p") >= 0 ? "on" : "off";
  root.dataset.pageMotion = motion.indexOf("g") >= 0 ? "on" : "off";
})();
