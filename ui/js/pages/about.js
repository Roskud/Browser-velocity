// velocity://about
//
// "About Velocity" is a section of the settings, where the browser takes
// that address itself; this page only passes an address that still names
// it on to the section.
import { send } from "../lib/bridge.js";

send("tabs.open", { url: "velocity://settings/about", disposition: "current" });
