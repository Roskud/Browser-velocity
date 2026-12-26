// Velocity's page tools, in the top frame of every web page (see
// src/browser/page_tools.rs, which puts the settings in):
//
//  - Link Peek: a link under the pointer while the chosen key (Shift or
//    Alt) is held is reported, for the browser to preview it over the page;
//  - Smart Selection: text the user selected is reported with where it is
//    on the screen, for the browser to show its bar of actions there; the
//    selection gone (or the page scrolled, or Escape) is reported too.
//
// The browser decides what to do with a report: a page that sent one of its
// own could at most have its own link previewed (the browser checks that the
// key is really held) or the bar shown over its own text.
(() => {
  try {
    if (window !== window.top) return;
    if (location.protocol !== "https:" && location.protocol !== "http:") return;
    if (window.__velocityPageTools) return;
    window.__velocityPageTools = true;
    const PEEK = __PEEK__;
    const PEEK_KEY = __PEEK_KEY__;
    const SELECT = __SELECT__;
    const stringify = JSON.stringify;
    const transport = () => {
      if (window.ipc && typeof window.ipc.postMessage === "function") return window.ipc;
      const wv = window.chrome && window.chrome.webview;
      return wv && typeof wv.postMessage === "function" ? wv : null;
    };
    let post = null;
    const send = (m) => {
      try {
        if (!post) {
          const bridge = transport();
          if (!bridge) return;
          post = bridge.postMessage.bind(bridge);
        }
        post(stringify({ velocity_tools: m }));
      } catch (e) {}
    };
    const listen = (target, type, fn, options) => EventTarget.prototype.addEventListener.call(target, type, fn, options);

    // ---------------------------------------------------------- Link Peek --
    if (PEEK) {
      const KEY = PEEK_KEY === "alt" ? "Alt" : "Shift";
      const held = (e) => (KEY === "Alt" ? e.altKey : e.shiftKey) && !e.ctrlKey && !e.metaKey && !(KEY === "Shift" ? e.altKey : e.shiftKey);
      let hovered = null;
      let timer = 0;
      let sent = "";
      const linkOf = (node) => {
        const el = node && node.nodeType === 1 ? node : node && node.parentElement;
        const a = el && el.closest ? el.closest("a[href], area[href]") : null;
        if (!a) return null;
        const href = a.href;
        return typeof href === "string" && /^https?:/i.test(href) ? a : null;
      };
      const cancel = () => {
        if (timer) clearTimeout(timer);
        timer = 0;
      };
      // Held for a moment over the same link: not every Shift pressed to
      // type a capital letter, nor a link merely crossed on the way.
      const arm = () => {
        cancel();
        if (!hovered) return;
        const link = hovered;
        // A virtual list can reuse the same element for another article.
        const url = link.href;
        timer = setTimeout(() => {
          timer = 0;
          if (hovered !== link || !link.isConnected) return;
          if (url !== link.href || url === sent) return;
          sent = url;
          send({ kind: "peek", url });
        }, 350);
      };
      listen(document, "mouseover", (e) => {
        // The visible target can be an icon inside a custom element
        // inside a link, or a link inside an open shadow tree.
        const path = e.composedPath?.();
        hovered = linkOf(e.target);
        if (!hovered && path && path[0] !== e.target) {
          hovered = linkOf(path.find(node => node.matches?.("a[href], area[href]")));
        }
        if (hovered && held(e) && !e.buttons) arm();
        else cancel();
      }, true);
      listen(document, "mouseout", (e) => {
        if (hovered && !(e.relatedTarget && hovered.contains(e.relatedTarget))) {
          hovered = null;
          cancel();
        }
      }, true);
      listen(window, "keydown", (e) => {
        if (e.key === KEY && !e.repeat && hovered && held(e)) arm();
        else if (e.key !== KEY) cancel();
      }, true);
      listen(window, "keyup", (e) => {
        if (e.key === KEY) {
          cancel();
          sent = "";
        }
      }, true);
      listen(window, "blur", () => {
        cancel();
        sent = "";
      });
      // Shift+click (a link in a new window) and Alt+click are clicks, not
      // a look: a press of the mouse before the preview is asked for
      // cancels it.
      listen(document, "mousedown", cancel, true);
      listen(window, "pagehide", () => {
        cancel();
        hovered = null;
        sent = "";
      });
    }

    // ---------------------------------------------------- Smart Selection --
    if (SELECT) {
      let shown = false;
      let pending = 0;
      let scrollX = 0;
      let scrollY = 0;
      const editable = (node) => {
        const el = node && node.nodeType === 1 ? node : node && node.parentElement;
        return !!(el && el.closest && el.closest("input, textarea, [contenteditable=''], [contenteditable='true'], [contenteditable='plaintext-only']"));
      };
      const hide = () => {
        if (pending) clearTimeout(pending);
        pending = 0;
        if (!shown) return;
        shown = false;
        send({ kind: "unselect" });
      };
      const report = () => {
        const selection = document.getSelection();
        if (!selection || selection.isCollapsed || !selection.rangeCount) return hide();
        const text = String(selection).trim();
        if (!text || text.length > 5000) return hide();
        if (editable(selection.anchorNode) || editable(selection.focusNode)) return hide();
        // Windows often includes a following space on double-click, even
        // across an inline element. Measure the trimmed text on a copy so
        // the page and the clipboard still see the user's original range.
        const range = selection.getRangeAt(0).cloneRange();
        const { startContainer: start, endContainer: end, startOffset, endOffset } = range;
        if (start.nodeType === Node.TEXT_NODE) {
          const limit = start === end ? endOffset : start.length;
          const part = start.substringData(startOffset, limit - startOffset);
          const offset = limit - part.trimStart().length;
          if (offset === start.length) range.setStartAfter(start);
          else if (offset !== startOffset) range.setStart(start, offset);
        }
        if (end.nodeType === Node.TEXT_NODE) {
          const base = start === end ? startOffset : 0;
          const offset = base + end.substringData(base, endOffset - base).trimEnd().length;
          if (offset === 0) range.setEndBefore(end);
          else if (offset !== endOffset) range.setEnd(end, offset);
        }
        const rects = range.getClientRects();
        const box = rects.length ? rects[rects.length - 1] : range.getBoundingClientRect();
        const first = rects.length ? rects[0] : box;
        const left = Math.max(0, Math.min(first.left, box.left));
        const top = Math.max(0, first.top);
        const right = Math.min(window.innerWidth, Math.max(first.right, box.right));
        const bottom = Math.min(window.innerHeight, box.bottom);
        if (!(right > left) || !(bottom > top)) return hide();
        shown = true;
        send({ kind: "select", text: text.slice(0, 2000), rect: [left, top, right - left, bottom - top] });
      };
      const later = () => {
        if (pending) clearTimeout(pending);
        scrollX = window.scrollX;
        scrollY = window.scrollY;
        pending = setTimeout(() => {
          pending = 0;
          report();
        }, 60);
      };
      listen(document, "mouseup", (e) => {
        if (e.button === 0) later();
      }, true);
      listen(document, "keyup", (e) => {
        if (e.key === "Escape") return;
        if (e.shiftKey || e.key === "Shift" || ((e.ctrlKey || e.metaKey) && (e.key === "a" || e.key === "A"))) later();
      }, true);
      listen(document, "selectionchange", () => {
        if (!shown) return;
        const selection = document.getSelection();
        if (!selection || selection.isCollapsed || !String(selection).trim()) hide();
      });
      listen(window, "scroll", event => {
        // A scroll that brought the word into view before the click may
        // arrive after mouseup. Keep a new selection at the same position.
        if (pending && !shown && event.target === document &&
            scrollX === window.scrollX && scrollY === window.scrollY) return;
        hide();
      }, { capture: true, passive: true });
      listen(window, "resize", hide, { passive: true });
      listen(window, "keydown", (e) => {
        if (e.key === "Escape") hide();
      }, true);
      listen(document, "mousedown", (e) => {
        if (e.button === 0) hide();
      }, true);
      listen(window, "pagehide", hide);
    }
  } catch (e) {}
})();
