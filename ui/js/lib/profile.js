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
