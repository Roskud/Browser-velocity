// Velocity Browser - links with `download` on an engine that does not mark
// them (Servo). Put into top documents before the page's own scripts, over
// the bridge of the engine's layer:
//   transport.request("download", {url, name}) - synchronous for the page.
//
// It never downloads anything itself: when such a link is followed, it
// tells the browser first (`expect_download`), and the navigation the link
// makes anyway is then saved instead of shown. A page that cancels the
// click cancels the navigation, and nothing is saved.
//
// As in Chrome, only links to the page's own site (http and https), opened
// in the same tab; any other `download` is an ordinary link.
(function install(global, transport) {
  "use strict";
  if (!transport || global.__velocityDownloadLinks) return;
  Object.defineProperty(global, "__velocityDownloadLinks", { value: true });

  function linkOf(event) {
    const path = typeof event.composedPath === "function" ? event.composedPath() : [event.target];
    for (const node of path) {
      if (node && (node.localName === "a" || node.localName === "area") && node.hasAttribute("download")) {
        return node;
      }
    }
    return null;
  }

  function expect(event) {
    // Only what would navigate this tab: the main button, no keys that
    // open the link elsewhere.
    if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const link = linkOf(event);
    if (!link || !link.href) return;
    const target = (link.getAttribute("target") || "").toLowerCase();
    if (target && target !== "_self" && target !== "_top") return;
    let address;
    try {
      address = new URL(link.href, global.location.href);
    } catch (error) {
      return;
    }
    if (!/^https?:$/.test(address.protocol) || address.origin !== global.location.origin) return;
    transport.request("download", {
      url: address.href,
      name: link.getAttribute("download") || null,
    });
  }

  // First, before the page's own listeners: the browser must know before
  // the navigation starts. If the page then cancels the click, there is no
  // navigation, and the browser's word lapses unused.
  global.addEventListener("click", expect, true);
})(globalThis, globalThis.__velocityDownloadTransport);
