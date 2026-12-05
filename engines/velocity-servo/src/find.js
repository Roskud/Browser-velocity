// Find in page on Servo, which has no find of its own: the matches of a
// text in what the page shows, case aside; the active one selected and
// scrolled to. The same text again moves on (or back). Answers
// [active (from 1, 0: none), matches].
(function (text, backwards) {
  "use strict";
  const KEY = "__velocityFind";
  const LIMIT = 1000;
  let state = window[KEY];
  const fresh =
    !state || state.text !== text || state.ranges.some((range) => !range.startContainer.isConnected);
  if (fresh) {
    const ranges = [];
    const wanted = text.toLocaleLowerCase();
    const root = document.body || document.documentElement;
    if (wanted && root) {
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
          const parent = node.parentElement;
          if (!parent || /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(parent.tagName)) {
            return NodeFilter.FILTER_REJECT;
          }
          return NodeFilter.FILTER_ACCEPT;
        },
      });
      // Only what is shown: not in a hidden part of the page (Servo gives
      // no boxes for a range, so its element's are asked).
      const shown = (element) => {
        const style = getComputedStyle(element);
        return element.getClientRects().length > 0 && style.visibility !== "hidden";
      };
      let node;
      while ((node = walker.nextNode()) && ranges.length < LIMIT) {
        if (!shown(node.parentElement)) continue;
        const data = node.data.toLocaleLowerCase();
        let at = data.indexOf(wanted);
        while (at >= 0 && ranges.length < LIMIT) {
          const range = document.createRange();
          range.setStart(node, at);
          range.setEnd(node, at + wanted.length);
          ranges.push(range);
          at = data.indexOf(wanted, at + wanted.length);
        }
      }
    }
    state = window[KEY] = { text, ranges, active: -1 };
  }
  const count = state.ranges.length;
  if (count === 0) {
    state.active = -1;
    return [0, 0];
  }
  if (fresh) {
    state.active = backwards ? count - 1 : 0;
  } else {
    state.active = (state.active + (backwards ? count - 1 : 1)) % count;
  }
  const range = state.ranges[state.active];
  const selection = window.getSelection();
  if (selection) {
    selection.removeAllRanges();
    selection.addRange(range);
  }
  const element = range.startContainer.parentElement;
  if (element && element.scrollIntoView) {
    element.scrollIntoView({ block: "center", inline: "nearest" });
  }
  return [state.active + 1, count];
})
