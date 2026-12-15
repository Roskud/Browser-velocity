// Velocity's search in the page (CEF): the matches are marked with the CSS
// Custom Highlight API, so the page itself is never changed. Called with a
// command; returns {matches, active} (active counts from 1, 0 for none).
(function (command) {
  "use strict";
  const KEY = "__velocityFind";
  const state = window[KEY] || (window[KEY] = { text: "", ranges: [], active: -1 });
  const supported = typeof CSS !== "undefined" && CSS.highlights && typeof Highlight === "function";

  function clear() {
    if (supported) {
      CSS.highlights.delete("velocity-find");
      CSS.highlights.delete("velocity-find-active");
    }
    state.text = "";
    state.ranges = [];
    state.active = -1;
  }

  function ensureStyle(root) {
    if (!root) return;
    const host = root === document ? (document.head || document.documentElement) : root;
    if (!host) return;
    if (root === document && document.getElementById("__velocity-find-style")) return;
    if (root !== document && root.querySelector && root.querySelector("#__velocity-find-style")) return;
    const sheet = document.createElement("style");
    sheet.id = "__velocity-find-style";
    sheet.textContent =
      "::highlight(velocity-find){background-color:rgba(255,200,0,.45);color:inherit}" +
      "::highlight(velocity-find-active){background-color:rgba(255,140,0,.9);color:#000}";
    host.appendChild(sheet);
  }

  function visible(node) {
    const element = node.parentElement;
    if (!element) return false;
    const tag = element.tagName;
    if (tag === "SCRIPT" || tag === "STYLE" || tag === "NOSCRIPT" || tag === "TEMPLATE") return false;
    return element.getClientRects().length > 0;
  }

  function searchRoot(root, needle, rawLen) {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (node.nodeType === Node.ELEMENT_NODE) {
        if (node.shadowRoot) {
          if (searchRoot(node.shadowRoot, needle, rawLen)) return true;
        }
        continue;
      }
      if (!visible(node)) continue;
      const data = node.data;
      const haystack = data.toLocaleLowerCase();
      let at = haystack.indexOf(needle);
      while (at !== -1) {
        // Locale case-folding (e.g. Turkish İ) can shift indices past data.length.
        const start = Math.min(at, data.length);
        const end = Math.min(start + rawLen, data.length);
        if (end > start) {
          try {
            const range = document.createRange();
            range.setStart(node, start);
            range.setEnd(node, end);
            state.ranges.push(range);
            if (root !== document.body && root.nodeType === Node.DOCUMENT_FRAGMENT_NODE) {
              ensureStyle(root);
            }
          } catch (_) {}
        }
        if (state.ranges.length >= 10000) return true;
        at = haystack.indexOf(needle, at + Math.max(needle.length, 1));
      }
    }
    return false;
  }

  function search(text) {
    clear();
    state.text = text;
    if (!text || !document.body) return;
    const needle = text.toLocaleLowerCase();
    searchRoot(document.body, needle, text.length);
  }

  function show() {
    if (!supported || state.ranges.length === 0) return;
    ensureStyle(document);
    const others = state.ranges.filter((_, i) => i !== state.active);
    CSS.highlights.set("velocity-find", new Highlight(...others));
    const active = state.ranges[state.active];
    if (active) {
      CSS.highlights.set("velocity-find-active", new Highlight(active));
      const element = active.startContainer.parentElement;
      if (element) element.scrollIntoView({ block: "center", inline: "nearest" });
    }
  }

  if (command.stop) {
    clear();
    return { matches: 0, active: 0 };
  }
  const stale =
    state.ranges.length > 0 &&
    state.active >= 0 &&
    state.ranges[state.active] &&
    state.ranges[state.active].startContainer &&
    !state.ranges[state.active].startContainer.isConnected;
  const fresh = command.text !== state.text || !command.next || stale;
  if (fresh) {
    search(command.text);
    state.active = state.ranges.length ? (command.backwards ? state.ranges.length - 1 : 0) : -1;
  } else if (state.ranges.length) {
    const step = command.backwards ? -1 : 1;
    state.active = (state.active + step + state.ranges.length) % state.ranges.length;
  }
  show();
  return { matches: state.ranges.length, active: state.active + 1 };
})
