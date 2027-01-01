// Browser chrome: tab strip, toolbar, bookmarks bar, find bar and info bars.
//
// This document is a pure view of state owned by the host. The host pushes a
// `state` snapshot whenever something changes; user actions are sent back as
// commands. Nothing here talks to the network.

import { call, send, on } from "../lib/bridge.js";
import { installEditMenu } from "../lib/edit-menu.js";
import { h, icon, mount, $, favicon } from "../lib/dom.js";
import { t, localize, lang } from "../lib/i18n.js";
import { applyUi, shownTheme, onThemeChange } from "../lib/appearance.js";
import { routeName } from "../lib/route.js";
import { profileName, profileInitial, profileContrastColor } from "../lib/profile.js";

const root = document.documentElement;
const REDUCED_MOTION = matchMedia("(prefers-reduced-motion: reduce)");
const els = {
  chrome: $("#chrome"),
  tabs: $("#tabs"),
  tabsLeft: $("#tabs-left"),
  tabsRight: $("#tabs-right"),
  newTab: $("#new-tab"),
  privateBadge: $("#private-badge"),
  back: $("#btn-back"),
  forward: $("#btn-forward"),
  reload: $("#btn-reload"),
  home: $("#btn-home"),
  omnibox: $("#omnibox"),
  siteInfo: $("#site-info"),
  url: $("#url"),
  zoom: $("#zoom-badge"),
  star: $("#btn-star"),
  extPins: $("#ext-pins"),
  extensions: $("#btn-extensions"),
  proxy: $("#proxy-chip"),
  shield: $("#btn-shield"),
  downloads: $("#btn-downloads"),
  profile: $("#btn-profile"),
  menu: $("#btn-menu"),
  progress: $("#progress"),
  bookmarks: $("#bookmarks-bar"),
  findbar: $("#findbar"),
  findInput: $("#find-input"),
  findCount: $("#find-count"),
  infobars: $("#infobars"),
  toast: $("#toast"),
};

/** Latest snapshot from the host. */
let state = null;
/** Favicons by tab id (pushed separately; they are large). */
const favicons = new Map();
/** Tab elements by id, reused across renders. */
const tabNodes = new Map();
/** Whether the strip has shown its tabs once. */
let tabsShown = false;
/** Extension icons by id (pushed separately: the state is resent often). */
let extensionIcons = {};
/** Counts the icon maps received, so a new one redraws the pins. */
let extensionIconsRev = 0;
/** Extension action badges and titles by id, pushed on change. */
const actionsByContext = new Map();
let extensionActionsRev = 0;
/** Buttons of the pinned extensions by id, reused across renders. */
const pinNodes = new Map();
let lastPins = null;

// ---------------------------------------------------------------- helpers --

function rectOf(node) {
  const r = node.getBoundingClientRect();
  return { x: r.left, y: r.top, width: r.width, height: r.height };
}

function openPopup(kind, anchorNode, align, data) {
  send("overlay.open", { kind, anchor: rectOf(anchorNode), align: align || "start", data: data || {} });
}

function run(name) {
  send("command.run", { name });
}

function setIcon(button, name) {
  if (button.dataset.icon === name) return;
  button.dataset.icon = name;
  mount(button, icon(name));
}

// ------------------------------------------------------------------- tabs --

function tabClasses(tab, active) {
  let cls = "tab";
  if (active) cls += " active";
  if (tab.pinned) cls += " pinned";
  if (tab.state === "unloaded") cls += " unloaded";
  if (tab.state === "sleeping") cls += " sleeping";
  if (tab.state === "crashed") cls += " crashed";
  return cls;
}

function createTabNode(id) {
  const iconBox = h("span.tab-icon");
  const title = h("span.tab-title");
  const capture = h("span.tab-capture.hidden", { attrs: { "aria-hidden": "true" } });
  const audio = h("button.tab-audio.hidden", { tabIndex: -1 });
  const close = h("button.tab-close", { tabIndex: -1, title: t("chrome.close_tab"), attrs: { "aria-label": t("chrome.close_tab") } }, icon("close"));
  const node = h("div.tab", { role: "tab", dataset: { id } }, iconBox, title, audio, close, capture);
  node.parts = { iconBox, title, audio, close, capture };

  close.addEventListener("click", (event) => {
    event.stopPropagation();
    send("tabs.close", { id });
  });
  audio.addEventListener("click", (event) => {
    event.stopPropagation();
    send("tabs.mute", { id, muted: audio.dataset.muted !== "1" });
  });
  node.addEventListener("auxclick", (event) => {
    if (event.button === 1) {
      event.preventDefault();
      send("tabs.close", { id });
    }
  });
  node.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    send("overlay.open", {
      kind: "tab_menu",
      anchor: { x: event.clientX, y: event.clientY, width: 0, height: 0 },
      align: "start",
      data: { id },
    });
  });
  node.addEventListener("pointerdown", (event) => {
    hideTabCard();
    beginTabPointer(event, node, id);
  });
  node.addEventListener("pointerenter", (event) => {
    if (event.pointerType === "mouse") tabCardWanted(node, id);
  });
  node.addEventListener("pointerleave", () => tabCardLeft(id));
  node.addEventListener("contextmenu", hideTabCard);
  return node;
}

// ---------------------------------------------------------------- tab card --
// The card of the tab under the pointer: shown after a rest of the pointer
// on a tab, and at once on the next tab while one is shown; it takes no
// keyboard and never the place of a menu (the host sees to both).

const TAB_CARD_DELAY_MS = 600;
/** Pointer left the tab, the card is taken away after this, unless it moves
    onto another tab meanwhile. */
const TAB_CARD_LINGER_MS = 120;
let tabCard = { id: null, shown: false, timer: 0, hideTimer: 0 };

function tabCardWanted(node, id) {
  clearTimeout(tabCard.timer);
  clearTimeout(tabCard.hideTimer);
  if (node.classList.contains("dragging")) return;
  const open = () => {
    tabCard.id = id;
    tabCard.shown = true;
    send("overlay.open", { kind: "tab_card", anchor: rectOf(node), align: "start", data: { id } });
  };
  if (tabCard.shown) {
    if (tabCard.id !== id) open();
  } else {
    tabCard.timer = setTimeout(open, TAB_CARD_DELAY_MS);
  }
}

function tabCardLeft(id) {
  clearTimeout(tabCard.timer);
  if (!tabCard.shown || tabCard.id !== id) return;
  clearTimeout(tabCard.hideTimer);
  tabCard.hideTimer = setTimeout(hideTabCard, TAB_CARD_LINGER_MS);
}

function hideTabCard() {
  clearTimeout(tabCard.timer);
  clearTimeout(tabCard.hideTimer);
  if (tabCard.shown) send("overlay.close", { kind: "tab_card", reason: "the pointer left the tab" });
  tabCard = { id: null, shown: false, timer: 0, hideTimer: 0 };
}

function renderTabIcon(node, tab) {
  const data = favicons.get(tab.id);
  const { loading, state, url, context } = tab;
  const label = tab.title || url;
  // Keep the image reference off the DOM. Only a letter tile depends on the title.
  const prev = node.parts.icon;
  if (prev && prev.loading === loading && prev.state === state && prev.url === url &&
      prev.context === context && prev.data === data &&
      (prev.label === label || loading || state === "crashed" || url.startsWith("velocity://") ||
        node.parts.iconBox.querySelector("img"))) return;
  node.parts.icon = { loading, state, url, context, data, label };
  const box = node.parts.iconBox;
  let content;
  if (tab.loading) content = h("span.spinner");
  else if (tab.state === "crashed") content = icon("alert");
  else if (tab.url.startsWith("velocity://")) content = icon(internalIcon(tab.url));
  else content = favicon(data, label);
  mount(box, content, tab.context !== "default" ? h("span.tab-proxy-dot") : null);
}

function internalIcon(url) {
  const page = url.slice("velocity://".length).split(/[/?#]/)[0];
  return (
    {
      newtab: "tab",
      settings: "settings",
      history: "history",
      bookmarks: "bookmark",
      downloads: "download",
      proxy: "proxy",
      privacy: "shield",
      performance: "zap",
      profiles: "user",
      extensions: "puzzle",
      about: "info",
    }[page] || "globe"
  );
}

function renderTabContents(node, tab) {
  const active = tab.id === state.active;
  const cls = tabClasses(tab, active) + (tabTransitions.has(node) ? " settling" : "");
  // Keep the last values applied to this button. A full snapshot still
  // reconciles order, but unchanged siblings need no DOM attribute reads.
  const parts = node.parts;
  if (parts.cls !== cls && !node.classList.contains("dragging")) {
    node.className = cls;
    parts.cls = cls;
  }
  if (parts.active !== active) {
    parts.active = active;
    node.setAttribute("aria-selected", String(active));
    // Roving tabindex: only the active tab is in the Tab order.
    node.tabIndex = active ? 0 : -1;
  }
  const title = tab.title || tab.url || t("chrome.new_tab");
  const mask = tab.capture || 0;
  if (parts.label !== title || parts.captureMask !== mask) {
    parts.label = title;
    parts.captureMask = mask;
    parts.title.textContent = title;
    const label = mask ? t(["", "chrome.capture_audio", "chrome.capture_video", "chrome.capture_both"][mask]) : "";
    parts.capture.classList.toggle("hidden", !mask);
    parts.capture.dataset.mask = String(mask);
    if (label) node.title = label;
    else node.removeAttribute("title");
    node.setAttribute("aria-label", label ? label + " · " + title : title);
  }
  renderTabIcon(node, tab);

  const audio = parts.audio;
  const showAudio = tab.audible || tab.muted;
  if (parts.showAudio !== showAudio) {
    parts.showAudio = showAudio;
    audio.classList.toggle("hidden", !showAudio);
  }
  if (showAudio && parts.muted !== tab.muted) {
    parts.muted = tab.muted;
    audio.dataset.muted = tab.muted ? "1" : "0";
    audio.title = t(tab.muted ? "chrome.unmute_tab" : "chrome.mute_tab");
    audio.setAttribute("aria-label", audio.title);
    mount(audio, icon(tab.muted ? "volume-off" : "volume"));
  }
}

function renderTabs() {
  let flip = settling;
  settling = null;
  const closing = !drag && tabsShown && state.tabs.length < tabNodes.size && tabMotionOn();
  const before = closing ? captureCloseLayout() : null;
  if (!before && !flip && tabsShown && !drag && tabMotionOn() && tabOrderChanges()) {
    flip = new Map(
      Array.from(els.tabs.querySelectorAll(".tab:not(.leaving)")).map((node) => [node, node.getBoundingClientRect().left])
    );
  }
  const seen = new Set(state.tabs.map(tab => tab.id));
  // Retire missing nodes before reconciling siblings. Moving every later
  // sibling in front of a removed tab used to push its exit to the far end.
  for (const [id, node] of tabNodes) {
    if (!seen.has(id)) {
      tabNodes.delete(id);
      favicons.delete(id);
      closeOut(node, before);
    }
  }
  let previous = null;
  for (const tab of state.tabs) {
    let node = tabNodes.get(tab.id);
    if (!node) {
      node = createTabNode(tab.id);
      tabNodes.set(tab.id, node);
      // A tab opened after the strip first appeared opens out (see
      // .tab[data-opening] in chrome.css); the tabs of the start do not.
      if (tabsShown && tabMotionOn()) {
        node.dataset.opening = "";
        const opened = (event) => {
          if (event.animationName !== "tab-open") return;
          delete node.dataset.opening;
          node.removeEventListener("animationend", opened);
          node.removeEventListener("animationcancel", opened);
          fitTabScroll();
          if (state && state.active === tab.id) revealActiveTab();
          reportTabBounds();
        };
        node.addEventListener("animationend", opened);
        node.addEventListener("animationcancel", opened);
      }
    }
    renderTabContents(node, tab);

    // Keep DOM order equal to the model order with minimal moves; a tab
    // closing out stays where it was until it is gone.
    let expected = previous ? previous.nextSibling : els.tabs.firstChild;
    while (expected && expected.classList.contains("leaving")) expected = expected.nextSibling;
    if (node !== expected) els.tabs.insertBefore(node, expected);
    previous = node;
  }
  // The card of a tab that is gone goes with it.
  if (tabCard.id !== null && !seen.has(tabCard.id)) hideTabCard();
  tabsShown = true;
  if (before) animateCloseLayout(before);
  else if (flip) settleTabs(flip);
  fitTabScroll();
  // Only a tab made active, or one opened or closed, moves the strip: a
  // title that changes elsewhere leaves it where the user scrolled it.
  if (state.active !== revealed.id || state.tabs.length !== revealed.count) revealActiveTab();
}

// Keep close motion separate from drag/reorder transitions. A rapid second
// close starts at the currently painted positions, not the previous targets.
const closeMoves = new Map();

function captureCloseLayout() {
  const strip = els.tabs;
  const origin = strip.getBoundingClientRect().left - strip.scrollLeft;
  const rects = new Map();
  for (const node of [...tabNodes.values(), els.newTab]) {
    rects.set(node, node.getBoundingClientRect());
  }
  for (const animation of closeMoves.values()) animation.cancel();
  closeMoves.clear();
  if (els.tabsLeft.classList.contains("hidden")) strip.classList.add("close-glide");
  return { origin, rects };
}

function animateCloseLayout({ rects }) {
  const moves = [];
  for (const [node, old] of rects) {
    if (!node.isConnected || node.classList.contains("leaving")) continue;
    const rect = node.getBoundingClientRect();
    const dx = old.left - rect.left;
    if (!rect.width || (Math.abs(dx) < 0.25 && Math.abs(old.width - rect.width) < 0.25)) continue;
    moves.push([node, dx, old.width / rect.width]);
  }
  for (const [node, dx, scale] of moves) {
    const animation = node.animate([
      { transformOrigin: "left center", transform: `translateX(${dx}px) scaleX(${scale})` },
      { transformOrigin: "left center", transform: "none" },
    ], { duration: 240, easing: "cubic-bezier(.25,.1,.25,1)" });
    closeMoves.set(node, animation);
    const finish = () => {
      if (closeMoves.get(node) !== animation) return;
      closeMoves.delete(node);
      if (!closeMoves.size) {
        els.tabs.classList.remove("close-glide");
        fitTabScroll();
        reportTabBounds();
      }
    };
    animation.finished.then(finish, finish);
  }
  if (!moves.length) els.tabs.classList.remove("close-glide");
}

/**
 * A closed tab folds away where it was (see .tab.leaving in chrome.css)
 * instead of vanishing; with the animations off, or while the strip is
 * being dragged, it goes at once.
 */
function closeOut(node, before) {
  const rect = before?.rects.get(node) || node.getBoundingClientRect();
  const width = rect.width;
  if (
    !tabMotionOn() ||
    width === 0 ||
    node.classList.contains("dragging") ||
    node.classList.contains("torn-off")
  ) {
    node.remove();
    return;
  }
  // Take the closing tab out of flex layout once. FLIP moves its neighbours.
  const left = before ? rect.left - before.origin : node.offsetLeft;
  const top = node.offsetTop;
  node.inert = true;
  delete node.dataset.opening;
  node.classList.add("leaving");
  node.classList.remove("active");
  node.removeAttribute("role");
  node.setAttribute("aria-hidden", "true");
  Object.assign(node.style, { left: `${left}px`, top: `${top}px`, width: `${width}px` });
  const gone = () => {
    node.remove();
    fitTabScroll();
    reportTabBounds();
  };
  const exit = node.getAnimations().find((animation) => animation.animationName === "tab-close");
  if (exit) exit.finished.then(gone, gone);
  else gone();
}

// ------------------------------------------------------------ tab scroll --

/** The active tab and the number of tabs when the strip last showed it. */
let revealed = { id: null, count: 0 };

function tabsOverflow() {
  return els.tabs.scrollWidth > els.tabs.clientWidth + 1;
}

// With more tabs than fit at their narrowest, the strip scrolls, as in
// Edge: a button at each end, each disabled at its own end of the strip.
// While the buttons are shown, the tabs would have their room too: they
// go only when the tabs fit in it. Nothing is moved otherwise, so a strip
// being scrolled is not stopped by a state that arrives meanwhile.
function fitTabScroll() {
  if (els.tabs.classList.contains("close-glide")) return;
  const shownNow = !els.tabsLeft.classList.contains("hidden");
  const room = shownNow ? els.tabsLeft.offsetWidth + els.tabsRight.offsetWidth : 0;
  const needed = els.tabs.scrollWidth > els.tabs.clientWidth + room + 1;
  if (needed !== shownNow) {
    els.tabsLeft.classList.toggle("hidden", !needed);
    els.tabsRight.classList.toggle("hidden", !needed);
    if (!needed) els.tabs.scrollLeft = 0;
  }
  updateTabScroll();
}

let tabScrollFrame = 0;
function scheduleUpdateTabScroll() {
  if (tabScrollFrame) return;
  tabScrollFrame = requestAnimationFrame(() => {
    tabScrollFrame = 0;
    updateTabScroll();
  });
}

function updateTabScroll() {
  const end = els.tabs.scrollWidth - els.tabs.clientWidth;
  const atStart = els.tabs.scrollLeft <= 0;
  const atEnd = els.tabs.scrollLeft >= end - 1;
  if (els.tabsLeft.disabled !== atStart) els.tabsLeft.disabled = atStart;
  if (els.tabsRight.disabled !== atEnd) els.tabsRight.disabled = atEnd;
}

// A button pages through the tabs: the strip's width less one narrow tab,
// so the tab at the edge stays in view.
function pageTabs(direction) {
  const step = Math.max(els.tabs.clientWidth - 48, 48);
  const smooth = !REDUCED_MOTION.matches;
  els.tabs.scrollBy({ left: direction * step, behavior: smooth ? "smooth" : "auto" });
}

// The active tab is brought into view (not while a tab is dragged: the
// strip is then the user's).
function revealActiveTab() {
  const node = tabNodes.get(state.active);
  if (!node || drag) return;
  revealed = { id: state.active, count: state.tabs.length };
  if (!tabsOverflow()) return;
  const outer = els.tabs.getBoundingClientRect();
  const inner = node.getBoundingClientRect();
  if (inner.left < outer.left) els.tabs.scrollLeft -= outer.left - inner.left;
  else if (inner.right > outer.right) els.tabs.scrollLeft += inner.right - outer.right;
  updateTabScroll();
}

// Tab activation and drag-to-reorder share one pointer gesture.
let drag = null;

function beginTabPointer(event, node, id) {
  if (event.button !== 0 || event.target.closest(".tab-close, .tab-audio")) return;
  // A drag whose end went unseen is over.
  cancelTabPointer();
  send("tabs.activate", { id });
  const siblings = Array.from(els.tabs.querySelectorAll(".tab:not(.leaving)")).filter(
    (other) => other.classList.contains("pinned") === node.classList.contains("pinned")
  );
  drag = {
    id,
    node,
    startX: event.clientX,
    startY: event.clientY,
    lastX: event.clientX,
    lastY: event.clientY,
    // Where the strip was scrolled: the rectangles below are as it was then.
    scroll: els.tabs.scrollLeft,
    stripRect: els.tabs.getBoundingClientRect(),
    frame: 0,
    moved: false,
    siblings,
    rects: siblings.map((other) => other.getBoundingClientRect()),
    from: siblings.indexOf(node),
    to: siblings.indexOf(node),
    pointerId: event.pointerId,
    detached: false,
  };
  node.setPointerCapture(event.pointerId);
  node.addEventListener("pointermove", moveTabPointer);
  node.addEventListener("pointerup", endTabPointer);
  node.addEventListener("pointercancel", endTabPointer);
  // The pointer can go without a pointerup: the Windows key, Alt+Tab or a
  // window taking the pointer. The drag is then called off, not left
  // hanging. (Not on blur: making a tab active gives its page the focus.)
  node.addEventListener("lostpointercapture", endTabPointer);
  document.addEventListener("visibilitychange", cancelTabPointer);
}

function cancelTabPointer() {
  if (drag) endTabPointer({ type: "pointercancel" });
}

// How far above or below the tab strip a dragged tab has to be taken to
// come off it - into a window of its own, or onto another window's tabs.
const DETACH_DISTANCE = 32;
// The native host moves windows. A user agent override cannot change that.
const TEAR_OFF = document.documentElement.dataset.platform === "windows";

function moveTabPointer(event) {
  if (!drag) return;
  // The button was let go where this document did not see it.
  if (event.buttons === 0) {
    cancelTabPointer();
    return;
  }
  drag.lastX = event.clientX;
  drag.lastY = event.clientY;
  const strip = drag.stripRect || els.tabs.getBoundingClientRect();
  const away =
    event.clientY > strip.bottom + DETACH_DISTANCE ||
    event.clientY < strip.top - DETACH_DISTANCE ||
    event.clientX < -DETACH_DISTANCE ||
    event.clientX > window.innerWidth + DETACH_DISTANCE;
  // Pulled off the strip with the button still down: the tab goes to a
  // window of its own at once, which follows the pointer over the whole
  // screen until the button is let go (onto another window's tabs, it goes
  // there).
  if (away && TEAR_OFF) {
    drag.moved = true;
    drag.to = drag.from;
    const { id } = drag;
    endTabPointer({ type: "tearoff" });
    send("tabs.tear_off", { id, x: event.screenX, y: event.screenY });
    return;
  }
  if (away !== drag.detached && (drag.moved || away)) {
    drag.detached = away;
    drag.moved = true;
    if (away) drag.node.classList.add("dragging");
    drag.node.classList.toggle("detaching", away);
    document.documentElement.classList.toggle("tab-detaching", away);
    // The strip clips what leaves it: off it, a copy of the tab follows
    // the pointer over the whole toolbar.
    if (away) {
      // Where the tab stood when it was taken, so the pointer holds the
      // copy by the same spot.
      const box = drag.rects[drag.from];
      const scrolled = els.tabs.scrollLeft - drag.scroll;
      drag.ghost = drag.node.cloneNode(true);
      drag.ghost.className = "tab tab-ghost";
      drag.ghost.removeAttribute("role");
      drag.ghost.removeAttribute("tabindex");
      drag.ghost.setAttribute("aria-hidden", "true");
      drag.ghost.style.cssText = `left:${box.left - scrolled}px;top:${box.top}px;width:${box.width}px;height:${box.height}px`;
      drag.ghostFrom = { x: drag.startX - scrolled, y: drag.startY };
      document.body.append(drag.ghost);
    } else if (drag.ghost) {
      drag.ghost.remove();
      drag.ghost = null;
      send("tabs.drag_card", { id: null });
    }
    // Back on the strip: the tabs are placed again from where it is.
    if (!away) drag.to = -1;
  }
  dragTabTo(event.clientX);
  scrollWhileDragging();
  // Off the strip, a card of the tab follows the pointer over the whole
  // screen, also past this window.
  if (drag.detached) send("tabs.drag_card", { id: drag.id, x: event.screenX, y: event.screenY });
}

// A tab held at an end of a strip that scrolls makes it scroll on, a little
// faster the further past the end, until the pointer moves back or the
// strip reaches its end.
function scrollWhileDragging() {
  if (!drag || !drag.moved || drag.frame || !tabsOverflow()) return;
  const step = () => {
    if (!drag) return;
    drag.frame = 0;
    const box = els.tabs.getBoundingClientRect();
    const edge = 24;
    let speed = 0;
    if (drag.lastX < box.left + edge) speed = -Math.min(18, 4 + (box.left + edge - drag.lastX) / 3);
    else if (drag.lastX > box.right - edge) speed = Math.min(18, 4 + (drag.lastX - box.right + edge) / 3);
    const before = els.tabs.scrollLeft;
    if (speed) els.tabs.scrollLeft += speed;
    if (els.tabs.scrollLeft === before) return;
    dragTabTo(drag.lastX);
    drag.frame = requestAnimationFrame(step);
  };
  drag.frame = requestAnimationFrame(step);
}

function dragTabTo(clientX) {
  // How far the tab has come along the strip, counting what it scrolled.
  const dx = clientX - drag.startX + (els.tabs.scrollLeft - drag.scroll);
  if (!drag.moved) {
    if (Math.abs(dx) < 5) return;
    drag.moved = true;
    drag.node.classList.add("dragging");
  }
  const own = drag.rects[drag.from];
  const first = drag.rects[0];
  const last = drag.rects[drag.rects.length - 1];
  if (drag.detached) {
    // Off the strip the tab follows the pointer, lifted, and the tabs after
    // it close up as if it were gone.
    if (drag.ghost) {
      const gx = drag.lastX - drag.ghostFrom.x;
      const gy = drag.lastY - drag.ghostFrom.y;
      drag.ghost.style.transform = `translate(${gx}px, ${gy}px) rotate(${Math.max(-3, Math.min(3, gx / 60))}deg)`;
    }
    drag.to = drag.from;
    drag.siblings.forEach((other, index) => {
      if (other === drag.node) return;
      other.classList.add("shifting");
      other.style.transform = index > drag.from ? `translateX(${-own.width}px)` : "";
    });
    return;
  }
  const clamped = Math.max(first.left - own.left, Math.min(last.right - own.right, dx));
  drag.node.style.transform = `translateX(${clamped}px)`;
  const center = own.left + own.width / 2 + clamped;
  let target = drag.from;
  for (let i = 0; i < drag.rects.length; i++) {
    const r = drag.rects[i];
    if (center >= r.left && center <= r.right) {
      target = i;
      break;
    }
  }
  if (target === drag.to) return;
  drag.to = target;
  drag.siblings.forEach((other, index) => {
    if (other === drag.node) return;
    other.classList.add("shifting");
    let shift = 0;
    if (drag.from < target && index > drag.from && index <= target) shift = -own.width;
    if (drag.from > target && index >= target && index < drag.from) shift = own.width;
    other.style.transform = shift ? `translateX(${shift}px)` : "";
  });
}

function tabMotionOn() {
  const motion = document.documentElement.dataset;
  return motion.animations === "on" && motion.tabMotion === "on" && !REDUCED_MOTION.matches;
}

// Where each tab was shown when the order was last changed by a drop, for
// the tabs to glide from there into the new order.
let settling = null;

function holdTabsForSettling(nodes) {
  settling = new Map(nodes.map((node) => [node, node.getBoundingClientRect().left]));
  const held = settling;
  // No new order (the host kept the old one): the tabs go back.
  setTimeout(() => {
    if (settling !== held) return;
    settling = null;
    for (const node of held.keys()) node.style.transform = "";
    reportTabBounds();
  }, 500);
}

const tabTransitions = new WeakMap();

// FLIP: each tab is put back where it was seen, then moves to its place.
function settleTabs(from) {
  const moving = [];
  for (const [node, left] of from) {
    if (!node.isConnected || node.classList.contains("leaving")) continue;
    node.style.transition = "none";
    node.style.transform = "";
    moving.push([node, left]);
  }
  const shifts = moving.map(([node, left]) => [node, left - node.getBoundingClientRect().left]);
  for (const [node, dx] of shifts) {
    if (Math.abs(dx) >= 1) node.style.transform = `translateX(${dx}px)`;
  }
  // The positions above are drawn first, then the move.
  void els.tabs.offsetWidth;
  for (const [node, dx] of shifts) {
    node.style.transition = "";
    if (Math.abs(dx) < 1) continue;
    node.classList.add("settling");
    node.style.transform = "";
  }
  // Bind cleanup to this transform. An older move's timeout or a background
  // colour transition must not interrupt a newer move of the same tab.
  for (const [node, dx] of shifts) {
    if (Math.abs(dx) < 1) continue;
    const move = node.getAnimations().find(animation => animation.transitionProperty === "transform");
    tabTransitions.set(node, move);
    const done = () => {
      if (tabTransitions.get(node) !== move) return;
      tabTransitions.delete(node);
      node.classList.remove("settling");
      if (move) reportTabBounds();
    };
    if (move) move.finished.then(done, done);
    else done();
  }
}

// Tabs that change places otherwise (the keyboard, a menu, another window)
// glide too: measured before the order changes.
function tabOrderChanges() {
  const shown = Array.from(els.tabs.children).filter(
    (node) => node.classList.contains("tab") && !node.classList.contains("leaving")
  );
  if (shown.length !== state.tabs.length) return true;
  let changed = false;
  for (let i = 0; i < shown.length; i++) {
    const node = tabNodes.get(state.tabs[i].id);
    if (!node) return false;
    if (node !== shown[i]) changed = true;
  }
  return changed;
}

function endTabPointer(event) {
  if (!drag) return;
  const { node, id, moved, from, to, siblings, pointerId, frame, detached, ghost } = drag;
  node.classList.remove("detaching");
  document.documentElement.classList.remove("tab-detaching");
  if (frame) cancelAnimationFrame(frame);
  node.removeEventListener("pointermove", moveTabPointer);
  node.removeEventListener("pointerup", endTabPointer);
  node.removeEventListener("pointercancel", endTabPointer);
  node.removeEventListener("lostpointercapture", endTabPointer);
  document.removeEventListener("visibilitychange", cancelTabPointer);
  if (node.hasPointerCapture(pointerId)) node.releasePointerCapture(pointerId);
  const away = detached && event && event.type === "pointerup";
  // Dropped at another place: the tabs stay where they are shown until the
  // host's new order comes, then glide into it (settleTabs).
  const reorder = event?.type === "pointerup" && !detached && moved && from !== to;
  const reordering = reorder && tabMotionOn();
  if (reordering) holdTabsForSettling(siblings);
  for (const other of siblings) {
    if (away && other === node) continue;
    other.classList.remove("shifting", "dragging");
    if (!reordering) other.style.transform = "";
  }
  drag = null;
  if (moved && !reordering) reportTabBounds();
  if (detached) send("tabs.drag_card", { id: null });
  if (ghost) {
    // The copy melts away where it was let go while the tab's window opens.
    ghost.classList.add("torn-off");
    setTimeout(() => ghost.remove(), 400);
  }
  if (away) {
    // Should the tab stay in this window after all, it comes back.
    node.classList.add("torn-off");
    setTimeout(() => {
      if (!node.isConnected || node.classList.contains("leaving")) return;
      node.classList.remove("torn-off", "dragging");
      node.style.transform = "";
      reportTabBounds();
    }, 1500);
    // Dropped off the strip: the host puts it where it was dropped - onto
    // another window's tabs, or into a new window there.
    send("tabs.detach", { id, x: event.screenX, y: event.screenY });
    return;
  }
  if (reorder && state) {
    const pinnedCount = state.tabs.filter((tab) => tab.pinned).length;
    const base = node.classList.contains("pinned") ? 0 : pinnedCount;
    send("tabs.move", { id, index: base + to });
  } else if (state && state.active !== revealed.id) {
    // The tab was made active while the button was down: into view now.
    revealActiveTab();
  }
}

// ---------------------------------------------------------------- toolbar --

// Where the host part of a shown address ends: at the first "/", "?" or "#"
// after the scheme, if the address has one ("velocity://settings/...").
function authorityEnd(text) {
  const scheme = /^[a-z][a-z0-9+.-]*:\/\//i.exec(text);
  const from = scheme ? scheme[0].length : 0;
  const cut = text.slice(from).search(/[/?#]/);
  return cut < 0 ? text.length : from + cut;
}

// The site's name is emphasized: it is what tells a real site from a
// lookalike. The host sends its range in UTF-16 units, the units of these
// strings; whatever the range says, the emphasis never runs into the path.
function renderUrl(display) {
  if (!display || !display.short) {
    els.url.classList.add("placeholder");
    mount(els.url, t("omnibox.placeholder"));
    return;
  }
  els.url.classList.remove("placeholder");
  const text = display.short;
  const start = Math.max(0, Math.min(display.host_start, text.length));
  const end = Math.max(start, Math.min(display.host_end, authorityEnd(text)));
  mount(els.url, text.slice(0, start), h("span.host", { text: text.slice(start, end) }), text.slice(end));
}

const SECURITY = {
  secure: { icon: "lock", label: "", title: "security.secure" },
  insecure: { icon: "alert", label: "security.not_secure", title: "security.insecure" },
  certificate_error: { icon: "alert", label: "security.cert_error", title: "security.cert_error_long" },
  internal: { icon: "zap", label: "Velocity", title: "security.internal", raw: true },
  local: { icon: "file", label: "security.file", title: "security.local" },
  neutral: { icon: "search", label: "", title: "security.neutral" },
};

function renderSiteInfo(display) {
  const kind = (display && display.security) || "neutral";
  const info = SECURITY[kind] || SECURITY.neutral;
  const signature = kind + "|" + root.lang;
  if (els.siteInfo.dataset.sig === signature) return;
  els.siteInfo.dataset.sig = signature;
  // In a narrow window the words stay hidden until the toolbar is fitted
  // again; the tooltip says what they say.
  els.siteInfo.className = "site-info " + kind + (els.siteInfo.classList.contains("compact") ? " compact" : "");
  els.siteInfo.title = t(info.title);
  const label = info.label ? (info.raw ? info.label : t(info.label)) : "";
  mount(els.siteInfo, icon(info.icon), label ? h("span", { text: label }) : null);
}

// Why the page in the active tab goes its own way: a rule for its site, a
// local address, or its own proxy in a rotation with a proxy per site.
function pageRouteNote(proxy) {
  if (proxy.via === "rule_proxy_missing") return t("proxy.page.rule_proxy_missing");
  if (proxy.via === "rule_proxy_disabled") return t("proxy.page.rule_proxy_disabled", { name: proxy.label });
  if (proxy.via === "rule") {
    if (proxy.status === "blocked") return t("proxy.page.rule_block");
    if (proxy.status === "down") return t("proxy.page.rule_down", { name: proxy.label });
    return proxy.proxied ? t("proxy.page.rule_proxy", { name: proxy.label }) : t("proxy.page.rule_direct");
  }
  if (proxy.via === "local") return t("proxy.page.local");
  if (proxy.via === "site") return t("proxy.page.site", { name: proxy.label });
  return "";
}

// Keep only the last site and route on the live button. A renamed profile
// is not a switch. A new tab or a different host starts fresh.
function routeNotice(proxy) {
  const parts = tabNodes.get(state.active)?.parts;
  if (!parts || !Object.hasOwn(proxy, "route_id")) return "";
  const url = state.nav.display?.full || "";
  const host = /^https?:/.test(url) ? hostOf(url) : "";
  const previous = parts.route;
  if (previous?.host === host && previous.id === proxy.route_id && previous.isolated === proxy.tab_proxy &&
      previous.status === proxy.status) return previous.notice;
  const id = proxy.route_id;
  const isolated = proxy.tab_proxy;
  let notice = "";
  if (host && previous?.host === host) {
    if (previous.isolated !== isolated || (isolated && id !== previous.id)) {
      notice = "proxy.page.store_changed";
    } else if (previous.id !== id && ["ok", "failover"].includes(proxy.status) &&
               ["ok", "failover"].includes(previous.status)) {
      notice = "proxy.page.server_changed";
    } else if (previous.id === id) {
      notice = previous.notice;
    }
  }
  parts.route = { host, id, isolated, status: proxy.status, notice };
  if (notice && (previous.id !== id || previous.isolated !== isolated) &&
      proxy.mode !== "rotation" && els.toast.classList.contains("hidden")) {
    showToast({ text_key: notice });
  }
  return notice;
}

function proxySignature(proxy, notice) {
  return [
    proxy.status || "",
    proxy.paused ? "1" : "0",
    proxy.proxied ? "1" : "0",
    proxy.via || "",
    proxy.label_kind || "",
    proxy.label || "",
    proxy.pool_size || "",
    proxy.tooltip || "",
    proxy.kill_switch ? "1" : "0",
    proxy.country || "",
    notice,
  ].join("\x1f");
}

function renderProxy(proxy) {
  const notice = routeNotice(proxy);
  const signature = proxySignature(proxy, notice);
  if (els.proxy.dataset.sig === signature) return;
  els.proxy.dataset.sig = signature;
  // The chip says what happens, not what is selected: a route that is not in
  // force, a proxy that is down or traffic that goes out directly all look
  // different from a working proxy.
  const special = {
    restart: {
      cls: "warn",
      icon: "reload",
      label: t(proxy.paused ? "proxy.chip.paused" : "proxy.chip.restart"),
      tip: t(proxy.paused ? "proxy.tip.paused" : "proxy.tip.restart"),
    },
    blocked: { cls: "error", icon: "route-alert", label: t("proxy.chip.blocked"), tip: t("proxy.status.blocked") },
    down: { cls: "error", icon: "route-alert", tip: t("proxy.status.down") },
    fallback: { cls: "error", icon: "globe", label: t("proxy.direct"), tip: t("proxy.status.fallback") },
    failover: { cls: "warn", tip: t("proxy.status.failover") },
  }[proxy.status];
  let cls = "proxy-chip";
  if (special) cls += " " + special.cls;
  else if (proxy.proxied) cls += " proxied";
  // In a narrow window the chip stays its picture until the toolbar is fitted again.
  if (els.proxy.classList.contains("compact")) cls += " compact";
  els.proxy.className = cls;
  els.proxy.dataset.status = proxy.status || "ok";
  els.proxy.dataset.via = proxy.via || "";
  const label = (special && special.label) || routeName(proxy) || t("proxy.direct");
  const reason = pageRouteNote(proxy) || (special && special.tip) || proxy.tooltip || t("chrome.proxy");
  const title = notice ? reason + "\n" + t(notice) : reason;
  // Without its words (a narrow window), the tooltip names the route.
  const named = t("chrome.proxy_named", { name: label });
  els.proxy.titles = { full: title, compact: title === t("chrome.proxy") ? named : `${named}\n${title}` };
  els.proxy.title = els.proxy.titles[els.proxy.classList.contains("compact") ? "compact" : "full"];
  // Routes of its own: the shield next to it is the protection button's.
  const iconName = (special && special.icon) || (proxy.kill_switch ? "route-lock" : proxy.proxied ? "route" : "globe");
  mount(els.proxy, icon(iconName), h("span.label", { text: label }), proxy.country ? h("span.cc", { text: proxy.country }) : null);
}

function renderToolbar() {
  const nav = state.nav;
  els.back.disabled = !nav.can_back;
  els.forward.disabled = !nav.can_forward;
  setIcon(els.reload, nav.loading ? "close" : "reload");
  const reloadTitle = t(nav.loading ? "chrome.stop" : "chrome.reload");
  if (els.reload.title !== reloadTitle) els.reload.title = reloadTitle;
  els.home.classList.toggle("hidden", !state.settings.show_home_button);
  els.progress.classList.toggle("loading", !!nav.loading);

  renderUrl(nav.display);
  renderSiteInfo(nav.display);

  const zoomPercent = Math.round((nav.zoom || 1) * 100);
  els.zoom.classList.toggle("hidden", zoomPercent === 100);
  const zoomText = zoomPercent + "%";
  if (els.zoom.textContent !== zoomText) els.zoom.textContent = zoomText;

  // Bookmarked just now: the star pops.
  const starred = !!nav.bookmarked;
  if (
    starred &&
    els.star.dataset.icon === "star" &&
    document.documentElement.dataset.animations === "on" &&
    !REDUCED_MOTION.matches
  ) {
    els.star.classList.remove("pop");
    void els.star.offsetWidth;
    els.star.classList.add("pop");
  }
  els.star.classList.toggle("on", starred);
  const starTitle = t(nav.bookmarked ? "chrome.bookmark_edit" : "chrome.bookmark");
  if (els.star.title !== starTitle) els.star.title = starTitle;
  const starIcon = nav.bookmarked ? "star-on" : "star";
  if (els.star.dataset.icon !== starIcon) {
    els.star.dataset.icon = starIcon;
    mount(els.star, icon("star", nav.bookmarked ? "filled" : ""));
  }
  els.star.disabled = !nav.can_bookmark;

  renderProxy(state.proxy);

  // Drawn anew only when the glyph or the count changes: the state comes
  // several times a second while a page loads or a file downloads, and a
  // glyph replaced between a press and its release loses the click.
  const blocked = nav.blocked || 0;
  const shieldGlyph = state.privacy && state.privacy.protection ? "shield-check" : "shield";
  const shieldCount = blocked > 0 ? (blocked > 99 ? "99+" : String(blocked)) : "";
  if (els.shield.dataset.icon !== shieldGlyph) {
    els.shield.dataset.icon = shieldGlyph;
    mount(els.shield, icon(shieldGlyph), shieldCount ? h("span.count", { text: shieldCount }) : null);
  } else {
    const count = els.shield.querySelector(".count");
    if (!shieldCount) {
      if (count) count.remove();
    } else if (count) {
      if (count.textContent !== shieldCount) count.textContent = shieldCount;
    } else {
      els.shield.append(h("span.count", { text: shieldCount }));
    }
  }

  // A ring around the arrow fills up with the progress of all downloads;
  // of unknown size, a quarter of it turns.
  const downloads = state.downloads || {};
  const busy = downloads.active > 0;
  const known = busy && typeof downloads.progress === "number";
  els.downloads.classList.toggle("busy", busy);
  els.downloads.classList.toggle("unknown", busy && !known);
  if (known) {
    const dlValue = String(Math.min(1, Math.max(0, downloads.progress)));
    if (els.downloads.dataset.dl !== dlValue) {
      els.downloads.dataset.dl = dlValue;
      els.downloads.style.setProperty("--dl", dlValue);
    }
  } else if (els.downloads.dataset.dl !== "") {
    els.downloads.dataset.dl = "";
    els.downloads.style.removeProperty("--dl");
  }

  const profile = state.profile || {};
  const initial = profileInitial(profile);
  if (els.profile.textContent !== initial) els.profile.textContent = initial;
  const profileTitle = `${t("chrome.profile")}: ${profileName(profile)}`;
  if (els.profile.title !== profileTitle) els.profile.title = profileTitle;
  const nextBg = profile.color || "";
  if (els.profile.dataset.bg !== nextBg) {
    els.profile.dataset.bg = nextBg;
    if (nextBg) {
      els.profile.style.background = nextBg;
      els.profile.style.color = profileContrastColor(nextBg);
    } else {
      els.profile.style.removeProperty("background");
      els.profile.style.removeProperty("color");
    }
  }

  renderExtensions();
}

// ------------------------------------------------------------- extensions --

// The address bar keeps at least this width: pinned extensions that leave it
// less are hidden (they are still in the menu of the puzzle button).
const OMNIBOX_MIN_WIDTH = 280;
// The address itself keeps at least this much room, enough for a site's
// name. It is the address that is measured, not the bar: next to it the bar
// can hold a warning's words ("Not secure"), a zoom level and the star, and
// those are the pages where the name matters most.
const ADDRESS_LEAST_WIDTH = 120;

function createPin(id) {
  const node = h("button.icon-btn.ext-pin", { dataset: { extension: id } });
  // The extension's own window, under its button. An extension without one,
  // or one that cannot run now, gets its menu instead, which says why.
  let pending = false;
  node.addEventListener("click", async () => {
    if (pending) return;
    pending = true;
    const active = state.active;
    try {
      await call("extensions.popup", { id, anchor: rectOf(node) });
    } catch {
      if (node.isConnected && state.active === active) openPopup("extension_menu", node, "end", { id });
    } finally {
      pending = false;
    }
  });
  node.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    openPopup("extension_menu", node, "end", { id });
  });
  return node;
}

function renderExtensions() {
  const extensions = state.extensions || {};
  const shown = !!extensions.shown;
  els.extensions.hidden = !shown;
  els.extPins.hidden = !shown;
  const pinned = shown ? extensions.pins : [];
  // Extensions that cannot run now (a restart, a mandatory proxy waiting
  // for one, an engine error) are drawn dimmed, and stay clickable.
  const stopped = !extensions.running || !!extensions.held;
  // An extension's badge and title for one tab are its page's: the page in
  // front, as in Chrome.
  const activeTab = state.tabs && state.tabs.find((tab) => tab.id === state.active);
  const page = activeTab && typeof activeTab.url === "string" ? activeTab.url : "";
  const context = activeTab?.context || "default";
  const extensionActions = actionsByContext.get(context) || {};
  if (lastPins && lastPins.extensions === extensions && lastPins.icons === extensionIconsRev &&
      lastPins.actions === extensionActionsRev && lastPins.context === context && lastPins.page === page) return;
  lastPins = { extensions, icons: extensionIconsRev, actions: extensionActionsRev, context, page };
  const seen = new Set();
  let previous = null;
  for (const item of pinned) {
    seen.add(item.id);
    let node = pinNodes.get(item.id);
    if (!node) {
      node = createPin(item.id);
      pinNodes.set(item.id, node);
    }
    const every = extensionActions[item.id] || {};
    const own = (every.pages && page && every.pages[page]) || {};
    const action = {
      title: typeof own.title === "string" ? own.title : every.title,
      badge: typeof own.badge === "string" ? own.badge : every.badge,
      color: typeof own.color === "string" ? own.color : every.color,
    };
    const name = action.title || item.name || item.id;
    if (node.title !== name) {
      node.title = name;
      node.setAttribute("aria-label", name);
    }
    // Only a data: image is shown (favicon() checks); else the first letter.
    const face = extensionIcons[item.id] || "";
    const badge = typeof action.badge === "string" ? action.badge : "";
    const color = typeof action.color === "string" ? action.color : "";
    if (node.face !== face || node.faceName !== name || node.badgeText !== badge || node.badgeColor !== color) {
      node.face = face;
      node.faceName = name;
      node.badgeText = badge;
      node.badgeColor = color;
      const badgeEl = badge ? h("span.ext-badge", { text: badge }) : null;
      if (badgeEl && color) badgeEl.style.backgroundColor = color;
      mount(node, [favicon(face, item.name || item.id), badgeEl]);
    }
    node.classList.toggle("dim", stopped || !!item.problem);
    const expected = previous ? previous.nextSibling : els.extPins.firstChild;
    if (node !== expected) els.extPins.insertBefore(node, expected);
    previous = node;
  }
  for (const [id, node] of pinNodes) {
    if (!seen.has(id)) {
      node.remove();
      pinNodes.delete(id);
    }
  }
}

/** Is `node` laid out at all (not hidden, nor inside something hidden)? */
function shown(node) {
  return node.getClientRects().length > 0;
}

function setChipCompact(on) {
  els.proxy.classList.toggle("compact", on);
  if (els.proxy.titles) els.proxy.title = els.proxy.titles[on ? "compact" : "full"];
}

// A narrow window: the toolbar's parts give way, in this order, so that the
// main menu, the profile button and an address with room for a site's name
// always stay in the window (down to its least width, 480 px).
//   1. The pinned extensions, the last first, while the address bar is
//      narrower than 280 px or the address has less than 120 px (they stay
//      in the puzzle button's menu).
//   2. While the address has less than 120 px: the route chip's words (its
//      picture stays, and its tooltip names the route), the words of the
//      address bar's warning ("Not secure", "Certificate error": its
//      picture stays, and its tooltip says it), then the home button
//      (Alt+Home), the puzzle button (Extensions in the main menu), the
//      downloads button (Downloads in the main menu, Ctrl+J) and the
//      protection button (Privacy in the main menu). A running download
//      keeps its button longer than the protection button.
// Each time, everything is put back first and gives way again from the
// start, so a wider window gets it all back.
let lastFitSig = "";
let fitFrame = 0;

function scheduleFitToolbar() {
  if (fitFrame) return;
  fitFrame = requestAnimationFrame(() => {
    fitFrame = 0;
    fitToolbar();
  });
}

function fitToolbar(force) {
  const pins = els.extPins.hidden ? [] : Array.from(els.extPins.children);
  const sig = `${els.chrome.clientWidth}|${pins.length}|${els.siteInfo.dataset.sig || ""}|${els.proxy.dataset.sig || ""}|${els.downloads.classList.contains("busy") ? 1 : 0}|${els.home.classList.contains("hidden") ? 1 : 0}|${els.zoom.classList.contains("hidden") ? 1 : 0}|${els.zoom.textContent}|${els.shield.textContent}|${els.extensions.hidden ? 1 : 0}`;
  if (!force && sig === lastFitSig) return;
  lastFitSig = sig;
  const optional = [els.home, els.extensions, els.downloads, els.shield];
  const width = () => els.omnibox.getBoundingClientRect().width;
  const room = () => els.url.getBoundingClientRect().width;
  const cramped = () => width() < OMNIBOX_MIN_WIDTH || room() < ADDRESS_LEAST_WIDTH;
  const folded = optional.filter((node) => node.classList.contains("folded"));
  const given =
    folded.length > 0 ||
    els.proxy.classList.contains("compact") ||
    els.siteInfo.classList.contains("compact") ||
    pins.some((pin) => pin.hidden);
  if (!given && !cramped()) return;
  for (const pin of pins) pin.hidden = false;
  setChipCompact(false);
  els.siteInfo.classList.remove("compact");
  for (const node of folded) node.classList.remove("folded");

  for (let index = pins.length - 1; index >= 0 && cramped(); index -= 1) pins[index].hidden = true;
  if (room() >= ADDRESS_LEAST_WIDTH) return;
  setChipCompact(true);
  if (room() >= ADDRESS_LEAST_WIDTH) return;
  els.siteInfo.classList.add("compact");
  const busy = els.downloads.classList.contains("busy");
  const order = [els.home, els.extensions, ...(busy ? [els.shield, els.downloads] : [els.downloads, els.shield])];
  for (const node of order) {
    if (room() >= ADDRESS_LEAST_WIDTH) return;
    if (shown(node)) node.classList.add("folded");
  }
}

// ---------------------------------------------------------- bookmarks bar --

// The two folders every profile has: what is on the bar, and everything else.
const BAR_FOLDER = 1;
const OTHER_FOLDER = 2;

// The bookmarks bar as the host last sent it: it comes with a state only
// when it changed, and its sites' icons come apart from its items, by host
// (most of a state's weight was the bar with an icon in every item).
const bar = { items: [], more: false, other: false, icons: {}, rev: -1 };

function takeBookmarks(snapshot) {
  if (!snapshot || !("bookmarks_bar" in snapshot)) return;
  bar.items = Array.isArray(snapshot.bookmarks_bar) ? snapshot.bookmarks_bar : [];
  bar.more = !!snapshot.bookmarks_more;
  bar.other = !!snapshot.bookmarks_other;
  const icons = snapshot.bookmark_icons;
  bar.icons = icons && typeof icons === "object" ? icons : {};
  bar.rev = typeof snapshot.bookmarks_rev === "number" ? snapshot.bookmarks_rev : bar.rev + 1;
}

function hostOf(url) {
  try {
    return new URL(url).hostname.toLowerCase();
  } catch {
    return "";
  }
}

// More than this never fit on a bar, however wide the screen: the rest are
// reached through the chevron, without a button of their own in the page.
const BAR_BUTTONS = 120;

function bookmarkButton(item) {
  const button = h(
    "button.bm-item",
    { title: item.url ? `${item.title}\n${item.url}` : item.title },
    item.is_folder ? icon("folder") : favicon(item.url ? bar.icons[item.host ?? hostOf(item.url)] : null, item.title || item.url),
    h("span.label", { text: item.title || item.url || "" })
  );
  button.addEventListener("click", (event) => {
    if (item.is_folder) {
      openPopup("bookmark_folder", button, "start", { id: item.id });
    } else {
      send("tabs.open", { url: item.url, disposition: event.ctrlKey ? "background" : "current" });
    }
  });
  button.addEventListener("auxclick", (event) => {
    if (event.button === 1 && !item.is_folder) send("tabs.open", { url: item.url, disposition: "background" });
  });
  button.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    send("overlay.open", {
      kind: "bookmark_menu",
      anchor: { x: event.clientX, y: event.clientY, width: 0, height: 0 },
      align: "start",
      data: { id: item.id },
    });
  });
  return button;
}

function renderBookmarks() {
  const visible = !!state.settings.show_bookmarks_bar;
  els.bookmarks.classList.toggle("hidden", !visible);
  if (!visible) return;
  const items = bar.items;
  const other = bar.other;
  const signature = String(bar.rev);
  if (els.bookmarks.dataset.sig === signature) return;
  els.bookmarks.dataset.sig = signature;
  if (items.length === 0 && !other) {
    mount(els.bookmarks, h("span.bm-empty", { text: t("bookmarks.bar_empty") }));
    return;
  }
  // Bookmarks that do not fit are reached through the chevron; bookmarks
  // kept outside the bar, through their folder at the end of it.
  const more = h("button.bm-item.bm-more.hidden", { title: t("bookmarks.more"), "aria-label": t("bookmarks.more") }, icon("more"));
  more.addEventListener("click", () =>
    openPopup("bookmark_folder", more, "end", { id: BAR_FOLDER, skip: Number(more.dataset.skip) || 0 })
  );
  const rest = other
    ? h("button.bm-item.bm-other", { title: t("bookmarks.other") }, icon("folder"), h("span.label", { text: t("bookmarks.other") }))
    : null;
  if (rest) rest.addEventListener("click", () => openPopup("bookmark_folder", rest, "end", { id: OTHER_FOLDER }));
  const list = h("div.bm-list", items.slice(0, BAR_BUTTONS).map(bookmarkButton));
  list.dataset.beyond = String(bar.more || items.length > BAR_BUTTONS);
  mount(els.bookmarks, list, more, rest);
  fitBookmarks();
}

// Shows as many bookmarks as the bar has room for; the chevron stands for
// the rest and knows how many it stands for.
function fitBookmarks() {
  const list = els.bookmarks.querySelector(".bm-list");
  const more = els.bookmarks.querySelector(".bm-more");
  if (!list || !more) return;
  const items = Array.from(list.children);
  // Bookmarks beyond those given a button are behind the chevron in any case.
  const beyond = list.dataset.beyond === "true";
  for (const item of items) item.classList.remove("hidden");
  more.classList.add("hidden");
  if (!beyond && list.scrollWidth <= list.clientWidth) return;
  // The chevron takes room of its own, so the list is measured with it.
  more.classList.remove("hidden");
  const limit = list.clientWidth;
  let skip = items.length;
  for (let index = 0; index < items.length; index += 1) {
    if (items[index].offsetLeft + items[index].offsetWidth > limit) {
      skip = index;
      break;
    }
  }
  for (let index = skip; index < items.length; index += 1) items[index].classList.add("hidden");
  more.dataset.skip = String(skip);
}

// --------------------------------------------------------------- find bar --

let findOpen = false;
let findTimer;
let recentQueries = [];
let recallIndex = -1;
let recallDraft = "";
const findClear = h("button.icon-btn.find-clear", {
  title: t("find.clear"), attrs: { "aria-label": t("find.clear") },
  onclick: () => replaceFind(""),
}, icon("close"));
const findHistory = h("select", {
  title: t("find.recent"), attrs: { "aria-label": t("find.recent") },
  onchange: () => {
    const value = findHistory.value;
    findHistory.selectedIndex = 0;
    if (value === "forget") {
      setFindHistory([]);
      replaceFind("", "find.clear_recent");
    } else if (value !== "") {
      replaceFind(recentQueries[Number(value)]);
    }
  },
});
const findPicker = h("label.icon-btn.find-history.hidden", { title: t("find.recent") }, icon("history"), findHistory);
const findStatus = h("span.find-status", { attrs: { role: "status", "aria-atomic": "true" } });

function setFindHistory(queries) {
  recallIndex = -1;
  recallDraft = "";
  recentQueries = queries;
  findPicker.classList.toggle("hidden", !queries.length);
  mount(findHistory, queries.length ? [
    h("option", { value: "", disabled: true, selected: true, text: t("find.recent") }),
    ...queries.map((text, index) => h("option", { value: String(index), text })),
    h("option", { value: "forget", text: t("find.forget") }),
  ] : []);
}

function replaceFind(text, command = "find.start") {
  if (!findOpen || typeof text !== "string") return;
  cancelFind();
  els.findInput.value = text;
  els.findInput.focus();
  els.findInput.select();
  renderFind();
  if (command === "find.clear_recent") send(command);
  else send(command, { text });
}

function cancelFind() {
  clearTimeout(findTimer);
  findTimer = undefined;
}

function queueFind(event) {
  cancelFind();
  recallIndex = -1;
  recallDraft = "";
  findStatus.textContent = "";
  els.findCount.title = "";
  findClear.classList.toggle("hidden", !els.findInput.value);
  els.findCount.textContent = "";
  els.findCount.classList.remove("none");
  if (event?.isComposing) return;
  findTimer = setTimeout(() => {
    findTimer = undefined;
    if (findOpen) send("find.start", { text: els.findInput.value });
  }, 90);
}

function findCommand(command) {
  cancelFind();
  if (!findOpen) return;
  if (command === "find.stop") send(command);
  else send(command, { text: els.findInput.value });
}

function renderFind() {
  const find = state.find;
  const open = !!(find && find.open);
  if (open !== findOpen) {
    findOpen = open;
    els.findbar.classList.toggle("hidden", !open);
    if (open) {
      els.findInput.value = find.text || "";
      requestAnimationFrame(() => {
        if (!findOpen) return;
        els.findInput.focus();
        els.findInput.select();
      });
    } else {
      setFindHistory([]);
      els.findInput.value = "";
      findStatus.textContent = "";
      els.findCount.title = "";
      els.findCount.textContent = "";
    }
  }
  if (!open) {
    cancelFind();
    return;
  }
  findClear.classList.toggle("hidden", !els.findInput.value);
  const hasText = els.findInput.value.length > 0 && els.findInput.value === find.text;
  const counted = hasText && find.counted;
  const limited = counted && find.matches >= 10000;
  const none = counted && find.matches === 0;
  els.findCount.classList.toggle("none", !!none);
  const summary = !counted ? "" : none ? t("find.none") : limited
    ? t("find.more", { total: find.matches })
    : t("find.position", { active: find.active, total: find.matches });
  if (findStatus.textContent !== summary) {
    findStatus.textContent = summary;
    els.findCount.title = summary;
  }
  const display = counted ? find.active + "/" + find.matches + (limited ? "+" : "") : "";
  if (els.findCount.textContent !== display) els.findCount.textContent = display;
}

// -------------------------------------------------------------- info bars --

let languageNames = null;
let languageNamesLocale = "";

/** The name of a language in the language of the interface. */
function languageName(code) {
  try {
    if (!languageNames || languageNamesLocale !== lang) {
      languageNames = new Intl.DisplayNames([lang], { type: "language" });
      languageNamesLocale = lang;
    }
    return languageNames.of(code) || code;
  } catch {
    return code;
  }
}

/** Parameters of a bar, with languages ("..._lang") by their names. */
function barParams(params) {
  const named = { ...(params || {}) };
  for (const [key, value] of Object.entries(named)) {
    if (key.endsWith("_lang") && typeof value === "string" && value) named[key] = languageName(value);
  }
  return named;
}

const BAR_ICONS = {
  "infobar.translate": "globe",
  "infobar.translate_unknown": "globe",
  "infobar.translating": "globe",
  "infobar.translated": "globe",
  "infobar.password_fill": "key",
  "infobar.password_save": "key",
  "infobar.password_update": "key",
  "infobar.password_suggest": "key",
  "dialog.alert": "info",
  "dialog.confirm": "info",
  "dialog.prompt": "edit",
  "dialog.beforeunload": "alert",
  "login.ask": "key",
  "login.ask_realm": "key",
};

function actionLabel(bar, action) {
  const key = action.label_key || "";
  if (key.startsWith("@")) {
    const value = bar.params && bar.params[key.slice(1)];
    return typeof value === "string" ? value : "";
  }
  return key ? t(key, barParams(bar.params)) : action.label || "";
}

function renderInfobars() {
  const bars = state.infobars || [];
  if (bars.length === 0 && els.infobars.dataset.sig === "[]") return;
  const signature = bars.length === 0 ? "[]" : JSON.stringify(bars);
  if (els.infobars.dataset.sig === signature) return;
  els.infobars.dataset.sig = signature;
  mount(
    els.infobars,
    bars.map((bar) => {
      let checkInput = null;
      const checkNode = bar.checkbox
        ? h(
            "label.infobar-check",
            (checkInput = h("input", {
              type: "checkbox",
              checked: !!bar.checkbox.checked,
            })),
            h("span", {
              text: bar.checkbox.label_key
                ? t(bar.checkbox.label_key, barParams(bar.params))
                : bar.checkbox.label || "",
            })
          )
        : null;
      // A page's prompt, a site's login: what the user answers with.
      const fields = (bar.inputs || []).map((input) => ({
        id: input.id,
        node: h("input.input.infobar-input", {
          type: input.secret ? "password" : "text",
          value: input.value || "",
          placeholder: input.label_key ? t(input.label_key) : "",
          attrs: { "aria-label": input.label_key ? t(input.label_key) : "" },
          onkeydown: (event) => {
            if (event.key === "Enter") sendAction((bar.actions || []).find((action) => action.primary)?.id || "ok");
          },
        }),
      }));
      const sendAction = (actionId) => {
        const payload = { id: bar.id, action: actionId };
        if (checkInput) payload.checked = !!checkInput.checked;
        if (fields.length) payload.values = Object.fromEntries(fields.map((field) => [field.id, field.node.value]));
        send("infobar.action", payload);
      };
      const busy = bar.text_key === "infobar.translating" || !!(bar.params && bar.params.busy);
      const barRole = busy ? "status" : bar.kind === "danger" || bar.kind === "warn" ? "alert" : null;
      return h(
        "div.infobar",
        {
          class: bar.kind || "info",
          attrs: {
            role: barRole,
            "aria-busy": busy ? "true" : null,
          },
        },
        icon(BAR_ICONS[bar.text_key] || (bar.kind === "danger" || bar.kind === "warn" ? "alert" : "info")),
        busy ? h("span.spinner", { attrs: { "aria-hidden": "true" } }) : null,
        h("span.text", { text: bar.text_key ? t(bar.text_key, barParams(bar.params)) : bar.text || "" }),
        fields.map((field) => field.node),
        checkNode,
        h(
          "div.actions",
          (bar.actions || []).map((action) =>
            h("button.btn.small", {
              class: action.primary ? "primary" : "",
              // "@name": the button says a value of the bar itself (a user
              // name), not a string of the dictionary.
              text: actionLabel(bar, action),
              onclick: () => sendAction(action.id),
            })
          )
        ),
        h(
          "button.icon-btn",
          { title: t("common.dismiss"), attrs: { "aria-label": t("common.dismiss") }, onclick: () => sendAction("dismiss") },
          icon("close")
        )
      );
    })
  );
}

// ------------------------------------------------------------------ toast --

let toastTimer = 0;

// Room kept between a notice and what it sits next to.
const TOAST_GAP = 8;
// A free stretch narrower than this does not take a notice cut short.
const TOAST_LEAST_WIDTH = 160;

// How long a notice stays, unless the host says: a zoom level is read at a
// glance, a warning takes longer. A click or a key in the toolbar ends it
// sooner.
function toastDuration(toast) {
  if (toast.duration_ms) return toast.duration_ms;
  if (toast.text_key === "toast.zoom") return 2000;
  return toast.kind === "warn" || toast.kind === "danger" || toast.kind === "error" ? 4000 : 3000;
}

// The user's click or key ends a notice at once; one whose time is up
// fades up and away (at once without animations).
function hideToast(event) {
  clearTimeout(toastTimer);
  if (els.toast.classList.contains("hidden")) return;
  const fade =
    !event &&
    document.documentElement.dataset.animations === "on" &&
    !REDUCED_MOTION.matches;
  if (!fade) {
    els.toast.classList.remove("leaving");
    els.toast.classList.add("hidden");
    return;
  }
  if (els.toast.classList.contains("leaving")) return;
  els.toast.classList.add("leaving");
  toastTimer = setTimeout(() => {
    els.toast.classList.remove("leaving");
    els.toast.classList.add("hidden");
  }, 160);
}

function showToast(toast) {
  clearTimeout(toastTimer);
  const urgent = toast.kind === "danger" || toast.kind === "warn" || toast.kind === "error";
  const kind = toast.kind === "error" ? "danger" : toast.kind || "info";
  els.toast.className = "toast " + kind;
  els.toast.setAttribute("role", urgent ? "alert" : "status");
  els.toast.setAttribute("aria-live", urgent ? "assertive" : "polite");
  const iconName = { ok: "check", warn: "alert", danger: "alert" }[kind] || "info";
  const text = toast.text_key ? t(toast.text_key, toast.params) : toast.text || "";
  // One line; a long name ends in an ellipsis.
  mount(els.toast, icon(iconName), h("span", { text }));
  placeToast(true);
  toastTimer = setTimeout(() => hideToast(), toastDuration(toast));
}

// The free stretches of the toolbar's rows, in the order a notice takes
// them: the end of the address bar after the address, the end of the
// bookmarks bar after its last bookmark, the end of the tab strip after the
// new-tab button.
function toastSlots() {
  const slots = [];
  // Where the address's own text ends (its box fills the address bar).
  const text = document.createRange();
  text.selectNodeContents(els.url);
  const addressEnd = Math.min(text.getBoundingClientRect().right, els.url.getBoundingClientRect().right);
  const actions = els.omnibox.querySelector(".omnibox-actions").getBoundingClientRect();
  slots.push({ row: els.omnibox.getBoundingClientRect(), left: addressEnd + TOAST_GAP, right: actions.left - TOAST_GAP });
  if (shown(els.bookmarks)) {
    const bar = els.bookmarks.getBoundingClientRect();
    const list = els.bookmarks.querySelector(".bm-list");
    const items = Array.from(els.bookmarks.querySelectorAll(".bm-list > .bm-item, .bm-empty")).filter(shown);
    const after = items.length ? items[items.length - 1].getBoundingClientRect().right : bar.left;
    const limit = list ? list.getBoundingClientRect().right : bar.right - TOAST_GAP;
    slots.push({ row: bar, left: after + TOAST_GAP, right: limit - TOAST_GAP });
  }
  slots.push({ row: $("#tabstrip").getBoundingClientRect(), left: els.newTab.getBoundingClientRect().right + TOAST_GAP, right: stripEnd() - TOAST_GAP });
  return slots;
}

// Where the tab strip's free room ends: at the window buttons, if drawn.
function stripEnd() {
  const controls = $("#window-controls");
  return shown(controls) ? controls.getBoundingClientRect().left : $("#tabstrip").getBoundingClientRect().right;
}

// A notice never covers the address. It goes, at the end of its row, to the
// first free stretch wide enough for it; else to the widest one, cut short,
// if that is wide enough to read; else over the bookmarks bar, or without
// one over the tabs (ending before the new-tab button).
let lastToastSig = "";
let toastFrame = 0;

function schedulePlaceToast() {
  if (els.toast.classList.contains("hidden") || toastFrame) return;
  toastFrame = requestAnimationFrame(() => {
    toastFrame = 0;
    placeToast();
  });
}

function placeToast(force) {
  const toast = els.toast;
  if (toast.classList.contains("hidden")) {
    lastToastSig = "";
    return;
  }
  const sig = `${toast.textContent}|${els.chrome.clientWidth}|${els.url.textContent}|${els.zoom.textContent}|${els.siteInfo.dataset.sig || ""}|${els.proxy.dataset.sig || ""}|${shown(els.bookmarks) ? 1 : 0}|${state ? state.tabs.length : 0}`;
  if (!force && sig === lastToastSig) return;
  lastToastSig = sig;
  toast.style.maxWidth = "";
  toast.style.left = "0px";
  toast.style.top = "0px";
  let size = toast.getBoundingClientRect();
  const slots = toastSlots();
  let slot = slots.find((free) => free.right - free.left >= size.width);
  if (!slot) {
    const widest = slots.reduce((best, free) => (free.right - free.left > best.right - best.left ? free : best));
    if (widest.right - widest.left >= TOAST_LEAST_WIDTH) {
      slot = widest;
      toast.style.maxWidth = `${Math.floor(slot.right - slot.left)}px`;
      size = toast.getBoundingClientRect();
    } else {
      if (shown(els.bookmarks)) {
        const row = els.bookmarks.getBoundingClientRect();
        slot = { row, left: row.left, right: row.right - TOAST_GAP };
      } else {
        const row = $("#tabstrip").getBoundingClientRect();
        slot = { row, left: row.left, right: els.newTab.getBoundingClientRect().left - TOAST_GAP };
      }
      // Cut short to end where it should, if it would start before the
      // window's edge otherwise (never so short it cannot be read).
      const room = Math.floor(slot.right - TOAST_GAP);
      if (size.width > room) {
        toast.style.maxWidth = `${Math.max(TOAST_LEAST_WIDTH, room)}px`;
        size = toast.getBoundingClientRect();
      }
    }
  }
  toast.style.left = `${Math.round(Math.max(TOAST_GAP, slot.right - size.width))}px`;
  toast.style.top = `${Math.round(slot.row.top + (slot.row.height - size.height) / 2)}px`;
}

// ----------------------------------------------------------------- render --

let lastHeight = -1;
let lastTheme = "";
let lastBookmarks = -1;

/**
 * Tells the host how tall the toolbar is and which theme it shows, and for
 * which state: `rev` is the number of the state snapshot rendered last, so
 * the host can tell a height that already reflects a change from one
 * measured before it.
 */
function reportLayout() {
  // Until the first state is rendered the toolbar is about to change (the
  // bookmarks bar and the notices come with it): a height measured now
  // would move the page twice. The first state is always reported, as
  // nothing was reported before it - also when it leaves the height as it
  // was, or the host would never hear of the height at all.
  if (!state) return;
  const height = Math.ceil(els.chrome.getBoundingClientRect().height);
  const theme = shownTheme();
  // How many bookmarks the bar shows right now (not counting those behind
  // the chevron): the host's end-to-end check of the bar reads it.
  const bookmarks = els.bookmarks.classList.contains("hidden")
    ? 0
    : els.bookmarks.querySelectorAll(".bm-list > .bm-item:not(.hidden)").length;
  if (height === lastHeight && theme === lastTheme && bookmarks === lastBookmarks) return;
  lastHeight = height;
  lastTheme = theme;
  lastBookmarks = bookmarks;
  send("chrome.layout", {
    height,
    theme,
    lang: root.lang,
    rev: state.rev || 0,
    visible: document.visibilityState === "visible",
    bookmarks,
  });
}

// Where each tab's middle is (logical pixels from the window's left), told
// to the host when it changes: a tab dropped onto this window from another
// one goes between the two it was dropped between.
let lastBounds = null;
let boundsFrame = 0;
function reportTabBounds() {
  if (boundsFrame) return;
  boundsFrame = requestAnimationFrame(() => {
    boundsFrame = 0;
    if (!state) return;
    // Keep the previous numeric snapshot. Most resize notifications leave
    // every midpoint intact and need neither a signature nor an IPC array.
    let tabs = lastBounds?.length === state.tabs.length ? null : [];
    for (let i = 0; i < state.tabs.length; i++) {
      const id = state.tabs[i].id;
      const node = tabNodes.get(id);
      if (!node?.isConnected) return;
      const box = node.getBoundingClientRect();
      const mid = Math.round(box.left + box.width / 2);
      if (!tabs && (lastBounds[i][0] !== id || lastBounds[i][1] !== mid)) {
        tabs = lastBounds.slice(0, i);
      }
      if (tabs) tabs.push([id, mid]);
    }
    if (!tabs) return;
    lastBounds = tabs;
    send("tabs.bounds", { tabs });
  });
}

const popupAnchors = {
  omnibox: [els.omnibox, "cover"],
  main_menu: [els.menu, "end"],
  proxy: [els.proxy, "end"],
  downloads: [els.downloads, "end"],
  bookmark: [els.star, "end"],
  shield: [els.shield, "end"],
  profile: [els.profile, "end"],
  zoom: [els.zoom, "end"],
  site_info: [els.siteInfo, "start"],
  extensions_menu: [els.extensions, "end"],
  tab_search: [els.newTab, "start"],
};
let expandedButton = null;
function renderPopupState(kind) {
  // A tab preview and the tab switcher do not expand any toolbar button.
  const button = popupAnchors[kind]?.[0];
  const next = button?.hasAttribute("aria-haspopup") ? button : null;
  if (expandedButton === next) return;
  expandedButton?.setAttribute("aria-expanded", "false");
  next?.setAttribute("aria-expanded", "true");
  expandedButton = next;
}

function render(updateStrip, changedTabs) {
  if (!state) return;
  root.dataset.maximized = state.window.maximized ? "1" : "0";
  root.dataset.fullscreen = state.window.fullscreen ? "1" : "0";
  if (state.window.private) {
    els.privateBadge.classList.remove("hidden");
    if (!els.privateBadge.firstChild) {
      // In a narrow window only the icon is shown; the words stay in the tooltip.
      mount(els.privateBadge, icon("private"), h("span", { text: t("chrome.private") }));
      els.privateBadge.title = t("chrome.private");
    }
  }
  setIcon($("#wc-max"), state.window.maximized ? "win-restore" : "win-maximize");
  $("#wc-max").title = t(state.window.maximized ? "window.restore" : "window.maximize");
  if (updateStrip || settling || drag || (changedTabs && closeMoves.size)) {
    renderTabs();
    reportTabBounds();
  } else if (changedTabs) {
    for (const [node, tab] of changedTabs) renderTabContents(node, tab);
  }
  renderToolbar();
  renderPopupState(state.overlay);
  renderBookmarks();
  renderFind();
  renderInfobars();
  // The route chip, a pin or a button may have changed what the address
  // bar has left.
  scheduleFitToolbar();
  // A new address may have taken the room a notice was in.
  schedulePlaceToast();
  reportLayout();
}

// ------------------------------------------------------------ interaction --

function wire() {
  setIcon(els.newTab, "plus");
  setIcon(els.tabsLeft, "chevron-left");
  setIcon(els.tabsRight, "chevron-right");
  setIcon(els.back, "back");
  setIcon(els.forward, "forward");
  setIcon(els.home, "home");
  setIcon(els.downloads, "download");
  setIcon(els.extensions, "puzzle");
  setIcon(els.menu, "menu");
  setIcon($("#wc-min"), "win-minimize");
  setIcon($("#wc-close"), "win-close");
  setIcon($("#find-prev"), "chevron-up");
  setIcon($("#find-next"), "chevron-down");
  setIcon($("#find-close"), "close");

  els.newTab.addEventListener("click", () => run("new_tab"));
  els.back.addEventListener("click", () => run("back"));
  els.forward.addEventListener("click", () => run("forward"));
  els.reload.addEventListener("click", (event) => {
    if (state && state.nav.loading) run("stop");
    else run(event.shiftKey || event.ctrlKey ? "hard_reload" : "reload");
  });
  els.home.addEventListener("click", () => run("home"));

  const openOmnibox = () =>
    openPopup("omnibox", els.omnibox, "cover", { text: state ? state.nav.display.full : "" });
  // The popup is opened once the button is let go: a press gives the
  // toolbar's window the keyboard (Windows does, whatever the page says),
  // and a popup given the keyboard before that lost it at once and closed.
  els.omnibox.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || event.target.closest("button")) return;
    event.preventDefault();
  });
  els.omnibox.addEventListener("click", (event) => {
    if (event.button !== 0 || event.target.closest("button")) return;
    openOmnibox();
  });
  els.omnibox.addEventListener("keydown", (event) => {
    if (event.target !== els.omnibox || (event.key !== "Enter" && event.key !== " ")) return;
    event.preventDefault();
    openOmnibox();
  });
  els.omnibox.addEventListener("contextmenu", (event) => {
    if (event.target.closest("button")) return;
    event.preventDefault();
    send("overlay.open", {
      kind: "omnibox_menu",
      anchor: { x: event.clientX, y: event.clientY, width: 0, height: 0 },
      align: "start",
      data: { text: state ? state.nav.display.full : "" },
    });
  });

  els.siteInfo.addEventListener("click", () => openPopup("site_info", els.siteInfo, "start"));
  els.zoom.addEventListener("click", () => openPopup("zoom", els.zoom, "end"));
  els.star.addEventListener("click", () => openPopup("bookmark", els.star, "end"));
  els.extensions.addEventListener("click", () => openPopup("extensions_menu", els.extensions, "end"));
  els.proxy.addEventListener("click", () => openPopup("proxy", els.proxy, "end"));
  els.shield.addEventListener("click", () => openPopup("shield", els.shield, "end"));
  els.downloads.addEventListener("click", () => openPopup("downloads", els.downloads, "end"));
  els.profile.addEventListener("click", () => openPopup("profile", els.profile, "end"));
  els.menu.addEventListener("click", () => openPopup("main_menu", els.menu, "end"));

  // Window controls and frame.
  $("#wc-min").addEventListener("click", () => send("window.minimize"));
  $("#wc-max").addEventListener("click", () => send("window.maximize"));
  $("#wc-close").addEventListener("click", () => send("window.close"));
  for (const grip of document.querySelectorAll(".grip")) {
    grip.addEventListener("mousedown", (event) => {
      if (event.button === 0) send("window.resize", { edge: grip.dataset.edge });
    });
  }
  // Fallback for engines without CSS `app-region` support: drag the window
  // from empty tab-strip space, double-click to maximize.
  const strip = $("#tabstrip");
  strip.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || root.dataset.frame === "native") return;
    if (event.target === strip || event.target === els.tabs) {
      if (event.detail === 2) send("window.maximize");
      else send("window.drag");
    }
  });
  // The mouse wheel over the tab strip scrolls the tabs when they do not
  // fit; as in Edge, it does not switch tabs. A touchpad's sideways swipe
  // scrolls them too.
  strip.addEventListener(
    "wheel",
    (event) => {
      hideTabCard();
      if (!tabsOverflow()) return;
      const delta = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
      if (!delta) return;
      event.preventDefault();
      els.tabs.scrollLeft += event.deltaMode === WheelEvent.DOM_DELTA_LINE ? delta * 40 : delta;
    },
    { passive: false }
  );
  els.tabs.addEventListener("scroll", scheduleUpdateTabScroll, { passive: true });
  els.tabsLeft.addEventListener("click", () => pageTabs(-1));
  els.tabsRight.addEventListener("click", () => pageTabs(1));
  // Roving-tabindex navigation of the strip, like segmented() in lib/page.js.
  els.tabs.addEventListener("keydown", (event) => {
    const current = event.target.closest(".tab");
    if (!current) return;
    const tabs = Array.from(els.tabs.querySelectorAll(".tab:not(.leaving)"));
    const at = tabs.indexOf(current);
    if (at === -1) return;
    let target = -1;
    if (event.key === "ArrowRight") target = (at + 1) % tabs.length;
    else if (event.key === "ArrowLeft") target = (at - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") target = 0;
    else if (event.key === "End") target = tabs.length - 1;
    if (target === -1) return;
    event.preventDefault();
    const next = tabs[target];
    send("tabs.activate", { id: Number(next.dataset.id) });
    next.focus();
  });

  // Find bar.
  els.findInput.before(findPicker);
  els.findCount.after(findClear, findStatus);
  els.findCount.setAttribute("aria-hidden", "true");
  for (const [id, key] of [["prev", "find.previous"], ["next", "find.next"], ["close", "find.close"]]) {
    document.getElementById("find-" + id).setAttribute("aria-label", t(key));
  }
  els.findInput.addEventListener("input", queueFind);
  els.findInput.addEventListener("compositionstart", cancelFind);
  els.findInput.addEventListener("compositionend", queueFind);
  els.findInput.addEventListener("keydown", (event) => {
    if (event.isComposing) return;
    if (event.altKey && !event.ctrlKey && !event.metaKey && recentQueries.length &&
        (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      event.stopPropagation();
      if (recallIndex < 0) recallDraft = els.findInput.value;
      const delta = event.key === "ArrowUp" ? 1 : -1;
      const index = Math.min(recentQueries.length - 1, Math.max(-1, recallIndex + delta));
      if (index !== recallIndex) {
        recallIndex = index;
        replaceFind(index < 0 ? recallDraft : recentQueries[index]);
      }
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      findCommand(event.shiftKey ? "find.prev" : "find.next");
    } else if (event.key === "Escape") {
      event.preventDefault();
      findCommand("find.stop");
    }
  });
  $("#find-prev").addEventListener("click", () => findCommand("find.prev"));
  $("#find-next").addEventListener("click", () => findCommand("find.next"));
  $("#find-close").addEventListener("click", () => findCommand("find.stop"));

  // Keyboard shortcuts typed while the toolbar has focus are resolved by the
  // host with the same table it uses everywhere else.
  window.addEventListener("keydown", (event) => {
    const accelerator = event.ctrlKey || event.altKey || event.metaKey || /^F\d+$/.test(event.key);
    if (!accelerator) return;
    send("chrome.key", {
      vk: event.keyCode,
      ctrl: event.ctrlKey || event.metaKey,
      shift: event.shiftKey,
      alt: event.altKey,
    });
    // Engine defaults that must not run inside the toolbar document.
    if (/^F(5|7)$/.test(event.key) || (event.ctrlKey && /^[rpso]$/i.test(event.key))) {
      event.preventDefault();
    }
  });

  installEditMenu();
  window.addEventListener("contextmenu", (event) => {
    if (!event.target.closest("input, textarea, [contenteditable='true']")) event.preventDefault();
  });
  // A notice is never in the way of what the user does next: it goes at
  // the first button pressed or key typed in the toolbar, and when the
  // address bar takes the focus.
  window.addEventListener("pointerdown", hideToast, true);
  window.addEventListener("keydown", hideToast, true);
  els.omnibox.addEventListener("focus", hideToast);
  // The toolbar's width when it was last fitted to the window.
  let fittedWidth = -1;
  new ResizeObserver(() => {
    const width = els.chrome.clientWidth;
    const resized = width !== fittedWidth;
    fittedWidth = width;
    if (state) {
      // A narrower window may need the tabs to scroll; the active one
      // stays in view. A toolbar that only grows or shrinks (an info bar,
      // the find bar) leaves the strip where the user scrolled it.
      fitTabScroll();
      if (resized) revealActiveTab();
    }
  // A narrower window leaves the address bar less room.
  scheduleFitToolbar();
  schedulePlaceToast();
  reportLayout();
  reportTabBounds();
  }).observe(els.chrome);
  // Scroll and direct tab transforms can move drop targets. An icon or
  // accent animation cannot; opening and closing report on completion.
  els.tabs.addEventListener("scroll", reportTabBounds, { passive: true });
  els.tabs.addEventListener("transitionend", (event) => {
    if (
      event.propertyName === "transform" &&
      !event.pseudoElement &&
      event.target.parentElement === els.tabs &&
      event.target.classList.contains("tab")
    ) reportTabBounds();
  });
  // A wider or narrower window fits a different number of bookmarks.
  new ResizeObserver(() => {
    fitBookmarks();
    reportLayout();
  }).observe(els.bookmarks);
}

// The first state of a document is complete. Each later edit applies only
// to the immediately preceding revision, including bookmark-only updates.
let synchronizing = false;
let deferredState = null;

function receiveState(snapshot, baseline = false) {
  const full = Array.isArray(snapshot.tabs);
  if (state && snapshot.rev <= state.rev) return;
  if (!baseline && synchronizing && snapshot.rev != null) {
    // A delayed ready reply may already include this event. Keep only the
    // newest one; a gap after the reply will request another full state.
    if (!deferredState || snapshot.rev > deferredState.rev) deferredState = snapshot;
    return;
  }
  // Even a full array may omit bookmarks from an earlier revision.
  if (!baseline && state && snapshot.rev > state.rev + 1) return requestSnapshot();
  let updateStrip = true;
  let changedTabs;
  if (!full) {
    if (!state || snapshot.rev !== state.rev + 1 || !Array.isArray(snapshot.tab_changes)) {
      requestSnapshot();
      return;
    }
    const { tab_changes: changes, tab_order: order } = snapshot;
    // Rust addresses flag-only patches against the preceding revision. Validate
    // identity before using cached text, including when tab_order is changing.
    for (let i = 0; i < changes.length; i++) {
      const edit = changes[i];
      if (!edit.flags) continue;
      const previous = state.tabs[edit.at];
      if (!previous || previous.id !== edit.id) return requestSnapshot();
      changes[i] = { ...previous, ...edit.flags };
    }
    const shellChanged = snapshot.active !== state.active ||
      snapshot.window.fullscreen !== state.window.fullscreen ||
      snapshot.window.maximized !== state.window.maximized;
    if (order) {
      const byId = new Map(state.tabs.map(tab => [tab.id, tab]));
      for (const tab of changes) byId.set(tab.id, tab);
      snapshot.tabs = order.map(id => byId.get(id));
      if (snapshot.tabs.some(tab => !tab)) return requestSnapshot();
    } else if (changes.length) {
      const edits = new Map(changes.map(tab => [tab.id, tab]));
      // Tab contents are inline-size-contained; changing a title, icon or
      // audio button cannot move siblings. Pin changes can, as can an
      // activation (scroll) or a window mode change.
      updateStrip = shellChanged || !tabsShown;
      changedTabs = [];
      snapshot.tabs = state.tabs.map(tab => {
        const edit = edits.get(tab.id);
        if (!edit) return tab;
        edits.delete(tab.id);
        if (!updateStrip) {
          const node = tabNodes.get(tab.id);
          if (node?.isConnected && tab.pinned === edit.pinned) changedTabs.push([node, edit]);
          else updateStrip = true;
        }
        return edit;
      });
      if (edits.size) return requestSnapshot();
    } else {
      snapshot.tabs = state.tabs;
      updateStrip = shellChanged;
    }
  }
  // Accept images only after validating the revision and the tab patch.
  for (const { ids, data } of snapshot.tab_icons || []) {
    for (const id of ids) favicons.set(id, data);
  }
  delete snapshot.tab_icons;
  // Extension changes are revisioned like bookmarks. A new baseline
  // cannot inherit pins from a previous document.
  if (!snapshot.extensions && !baseline) snapshot.extensions = state?.extensions;
  if (snapshot.extensions && !snapshot.extensions.pins) {
    // Older hosts send the complete list.
    snapshot.extensions.pins = (snapshot.extensions.items || []).filter(item => item.pinned);
  }
  takeBookmarks(snapshot);
  state = snapshot;
  render(updateStrip, changedTabs);
}

async function requestSnapshot() {
  if (synchronizing) return;
  synchronizing = true;
  try {
    const snapshot = await call("chrome.ready");
    if (!state || state.rev == null || snapshot.rev > state.rev) {
      favicons.clear();
      for (const [id, data] of Object.entries(snapshot.favicons || {})) favicons.set(Number(id), data);
      const icons = snapshot.extension_icons;
      extensionIcons = icons && typeof icons === "object" ? icons : {};
      extensionIconsRev++;
      receiveState(snapshot, true);
    }
  } catch (error) {
    console.error("chrome.ready failed", error);
  } finally {
    synchronizing = false;
  }
  const next = deferredState;
  deferredState = null;
  if (next) receiveState(next);
}

// Host events.
on("state", snapshot => receiveState(snapshot));
// A tab dragged from another window over this one's tabs: a mark shows
// where it would go if let go there.
let dropMark = null;
on("tabs.drop_hint", ({ index }) => {
  if (index === null || index === undefined || !state) {
    dropMark?.remove();
    dropMark = null;
    return;
  }
  const nodes = state.tabs.map((tab) => tabNodes.get(tab.id)).filter((node) => node && node.isConnected);
  if (!nodes.length) return;
  const strip = els.tabs.getBoundingClientRect();
  const before = nodes[Math.min(index, nodes.length - 1)].getBoundingClientRect();
  const x = index >= nodes.length ? before.right : before.left;
  if (!dropMark) {
    dropMark = h("div.tab-drop-mark", { "aria-hidden": "true" });
    document.body.append(dropMark);
  }
  dropMark.style.cssText = `left:${Math.round(x - 1)}px;top:${Math.round(strip.top + 4)}px;height:${Math.round(strip.height - 8)}px`;
});

on("favicon", ({ id, data }) => {
  if (data) favicons.set(id, data);
  else favicons.delete(id);
  const node = tabNodes.get(id);
  const tab = state && state.tabs.find((candidate) => candidate.id === id);
  if (node && tab) renderTabIcon(node, tab);
});
// The icons of the extensions: the whole map, whenever extensions change.
on("extension_icons", (data) => {
  extensionIcons = data && data.icons && typeof data.icons === "object" ? data.icons : {};
  extensionIconsRev += 1;
  if (!state) return;
  renderExtensions();
  fitToolbar();
});
on("extension_actions", (data) => {
  if (typeof data?.context !== "string") return;
  if (data.actions) actionsByContext.set(data.context, data.actions);
  else actionsByContext.delete(data.context);
  extensionActionsRev += 1;
  if (!state) return;
  renderExtensions();
});
on("toast", showToast);
// The user changed the theme, the accent or the density.
on("ui.config", applyUi);
onThemeChange(reportLayout);
on("ui.popup", ({ kind }) => {
  // The host opens a popup (the address bar by Ctrl+L on the page, a menu
  // by its key): the user has moved on from any notice.
  hideToast();
  const entry = popupAnchors[kind];
  if (!entry) return;
  const data = kind === "omnibox" ? { text: state ? state.nav.display.full : "" } : {};
  // A button that is not there (no puzzle button in a private window, or
  // one that gave way in a narrow window): under the main menu's button.
  const button = kind === "zoom" && els.zoom.classList.contains("hidden") ? els.star : entry[0];
  const anchor = shown(button) ? button : els.menu;
  openPopup(kind, anchor, anchor === els.menu ? "end" : entry[1], data);
});
on("find.focus", (payload) => {
  setFindHistory(Array.isArray(payload?.recent) ? payload.recent : []);
  if (typeof payload?.text === "string") {
    cancelFind();
    els.findInput.value = payload.text;
    findClear.classList.toggle("hidden", !els.findInput.value);
  }
  els.findInput.focus();
  els.findInput.select();
});

localize();
wire();
requestSnapshot();
