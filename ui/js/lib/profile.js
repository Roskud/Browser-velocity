// How a profile is named in the interface: the toolbar's avatar, the
// profile popup and the profiles page all name it the same way.

import { t } from "./i18n.js";
import { initial } from "./dom.js";

/**
 * The name a profile is shown by. The first profile starts without one (the
 * host keeps its name empty until the user gives it one), and is shown under
 * the default name of the interface's language, as Edge shows "Profile 1".
 * A name the user typed is shown as typed.
 */
export function profileName(profile) {
  const name = profile && typeof profile.name === "string" ? profile.name.trim() : "";
  return name || t("profile.default_name");
}

/** The first character of the name a profile is shown by, for its avatar. */
export function profileInitial(profile) {
  return initial(profileName(profile)) || "?";
}

/** Readable text color (`#ffffff` or `#151515`) for a hex avatar background. */
export function profileContrastColor(color) {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(String(color || "").trim());
  if (!m) return "#ffffff";
  let hex = m[1];
  if (hex.length === 3) hex = hex[0] + hex[0] + hex[1] + hex[1] + hex[2] + hex[2];
  const lum = [0, 2, 4]
    .map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((c) => (c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4)));
  const L = 0.2126 * lum[0] + 0.7152 * lum[1] + 0.0722 * lum[2];
  return (1.05 / (L + 0.05)) >= ((L + 0.05) / 0.0575) ? "#ffffff" : "#151515";
}
