// Velocity's search in the page (CEF): the matches are marked with the CSS
// Custom Highlight API, so the page itself is never changed. Called with a
// command; returns {matches, active} (active counts from 1, 0 for none).
(function (command) {
  "use strict";
  const KEY = "__velocityFind";
  const state = window[KEY] || (window[KEY] = { text: "", ranges: [], active: -1 });
  const supported = typeof CSS !== "undefined" && CSS.highlights && typeof Highlight === "function";

  function clear() {
    state.observer?.disconnect();
    if (supported) {
      CSS.highlights.delete("velocity-find");
      CSS.highlights.delete("velocity-find-active");
    }
    state.text = "";
    state.ranges = [];
    state.active = -1;
  }

  const FIND_CSS =
    "::highlight(velocity-find){background-color:rgba(255,200,0,.45);color:inherit}" +
    "::highlight(velocity-find-active){background-color:rgba(255,140,0,.9);color:#000}";

  function ensureStyle(root) {
    if (!root) return;
    if (typeof CSSStyleSheet === "function" && Array.isArray(root.adoptedStyleSheets)) {
      try {
        if (!state.sheet) {
          state.sheet = new CSSStyleSheet();
          state.sheet.replaceSync(FIND_CSS);
        }
        if (!root.adoptedStyleSheets.includes(state.sheet)) {
          root.adoptedStyleSheets = [...root.adoptedStyleSheets, state.sheet];
        }
        return;
      } catch (_) {}
    }
    const host = root === document ? (document.head || document.documentElement) : root;
    if (!host) return;
    if (root === document && document.getElementById("__velocity-find-style")) return;
    if (root !== document && root.querySelector && root.querySelector("#__velocity-find-style")) return;
    const sheet = document.createElement("style");
    sheet.id = "__velocity-find-style";
    sheet.textContent = FIND_CSS;
    host.appendChild(sheet);
  }

  // Search a run of inline text as one string. Keep DOM offsets, including
  // when case-insensitive matching follows a character such as İ. Never
  // lowercase a copy and use the expanded string's indices in the original.
  function searchRoot(root, pattern, roots) {
    roots.push(root);
    let parts = [];
    let length = 0;
    function flush() {
      if (!parts.length) return;
      const data = parts.map(p => p.node.data).join("");
      pattern.lastIndex = 0;
      let first = 0;
      for (let match; (match = pattern.exec(data)) && state.ranges.length < 10000;) {
        const at = match.index;
        const start = Math.min(at, data.length);
        const end = Math.min(start + match[0].length, data.length);
        while (parts[first].end <= start) first++;
        let last = first;
        while (parts[last].end < end) last++;
        const range = document.createRange();
        range.setStart(parts[first].node, start - parts[first].start);
        range.setEnd(parts[last].node, end - parts[last].start);
        state.ranges.push(range);
        first = last;
      }
      parts = [];
      length = 0;
    }

    // Visit elements in document order, flushing both on entry and exit
    // of a block. An explicit stack also handles deeply nested pages.
    const stack = [{ node: root.firstChild, boundary: false, visible: true }];
    while (stack.length && state.ranges.length < 10000) {
      const frame = stack[stack.length - 1];
      const node = frame.node;
      if (!node) {
        if (frame.boundary) flush();
        stack.pop();
        continue;
      }
      frame.node = node.nextSibling;
      if (node.nodeType === Node.TEXT_NODE) {
        if (node.length && frame.visible) {
          parts.push({ node, start: length, end: length + node.length });
          length += node.length;
        }
        continue;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) continue;
      if (["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE"].includes(node.tagName)) continue;
      const style = getComputedStyle(node);
      if (style.display === "none" || style.contentVisibility === "hidden") continue;
      const visible = style.visibility === "visible";
      const shadow = node.shadowRoot;
      const boundary = !!shadow || !visible || ["BR", "HR", "IMG", "INPUT", "IFRAME"].includes(node.tagName)
        || (style.display !== "inline" && style.display !== "contents");
      if (boundary) flush();
      if (shadow) {
        roots.push(shadow);
        stack.push({ node: shadow.firstChild, boundary: true, visible });
      }
      if (node.firstChild) stack.push({ node: node.firstChild, boundary, visible });
    }
    flush();
  }

  function search(text) {
    clear();
    state.text = text;
    state.stale = false;
    if (!text || !document.body) return;
    const roots = [];
    const pattern = new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "giu");
    searchRoot(document.body, pattern, roots);
    if (supported && state.ranges.length) {
      for (const root of new Set(state.ranges.map(r => r.startContainer.getRootNode()))) ensureStyle(root);
    }
    // SPA results can arrive after a zero-match search. Invalidate once
    // and defer the next scan to the user's next command, never on a timer.
    state.observer = new MutationObserver(() => {
      state.stale = true;
      state.observer.disconnect();
    });
    for (const root of roots) state.observer.observe(root, {
      subtree: true, childList: true, characterData: true,
      attributes: true, attributeFilter: ["hidden", "style", "class"],
    });
  }

  function show() {
    if (!supported || state.ranges.length === 0) return;
    const all = new Highlight();
    for (let i = 0; i < state.ranges.length; i++) {
      if (i !== state.active) all.add(state.ranges[i]);
    }
    CSS.highlights.set("velocity-find", all);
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
  const previous = state.ranges[state.active];
  const advance = command.text === state.text && command.next;
  if (!advance || (previous && !previous.startContainer.isConnected) || state.stale
      || state.observer?.takeRecords().length) {
    search(command.text);
    // Preserve Next/Previous when unrelated content (e.g. a clock) changed.
    state.active = advance && previous ? state.ranges.findIndex(range =>
      range.startContainer === previous.startContainer && range.startOffset === previous.startOffset
    ) : -1;
  }
  if (state.ranges.length && state.active < 0) {
    state.active = command.backwards ? state.ranges.length - 1 : 0;
  } else if (state.ranges.length) {
    const step = command.backwards ? -1 : 1;
    state.active = (state.active + step + state.ranges.length) % state.ranges.length;
  }
  show();
  return { matches: state.ranges.length, active: state.active + 1 };
})
