// Shared building blocks for the velocity:// pages.

import { call, send, on } from "./bridge.js";
import { h, icon, mount, brandLogo } from "./dom.js";
import { t, has } from "./i18n.js";
import { applyUi } from "./appearance.js";

/**
 * Registers the page with the host and returns its context:
 * `{ ui, profile, version, platform, private, section }`.
 * When the UI language changes the host loads the document again.
 */
export async function initPage(titleKey) {
  if (titleKey) document.title = t(titleKey);
  document.addEventListener("keydown", focusSearchOnSlash);
  const syncHidden = () => document.body.classList.toggle("page-hidden", document.hidden);
  document.addEventListener("visibilitychange", syncHidden);
  syncHidden();
  on("ui.config", applyUi);
  const info = await call("page.init");
  applyUi(info.ui);
  return info;
}

/**
 * "/" puts the cursor in the page's search field, as on many sites; typed
 * into a field, it is the field's.
 */
function focusSearchOnSlash(event) {
  if (event.key !== "/" || event.ctrlKey || event.altKey || event.metaKey || event.defaultPrevented) return;
  const target = event.target;
  if (target && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName))) return;
  // Under an open dialog the page's own field is not the user's to type in.
  if (document.querySelector('[aria-modal="true"]')) return;
  let field = null;
  for (const input of document.querySelectorAll('input[type="search"]')) {
    if (input.offsetParent !== null) {
      field = input;
      break;
    }
  }
  if (!field) return;
  event.preventDefault();
  field.focus();
  field.select();
}

/** Opens a URL through the host. Ctrl/middle click opens a background tab. */
export function openUrl(url, event) {
  let disposition = "current";
  if (event && (event.ctrlKey || event.metaKey || event.button === 1)) disposition = "background";
  else if (event && event.shiftKey) disposition = "foreground";
  send("tabs.open", { url, disposition });
}

/** Addresses a link of a page may carry as its own (see `link`). */
const WEB_URL = /^(https?|ftp):\/\//i;

/**
 * A link that navigates through the host. A web address is also the link's
 * own `href`: that is what the engine reports when the link is
 * right-clicked, so its context menu offers what it does for any link -
 * open in a new tab or window, copy the link address - and the address can
 * be dragged out. A click still goes through the host. Other addresses
 * (the browser's own pages, `javascript:` bookmarklets) never become an
 * `href`.
 */
export function link(url, content, className) {
  const href = typeof url === "string" && WEB_URL.test(url) ? url : "#";
  const node = h("a", { class: className || "", href, title: url }, content);
  node.addEventListener("click", (event) => {
    event.preventDefault();
    openUrl(url, event);
  });
  node.addEventListener("auxclick", (event) => {
    if (event.button === 1) {
      event.preventDefault();
      openUrl(url, event);
    }
  });
  return node;
}

let toastTimer = 0;
let toastNode = null;
let toastRegion = null;

function ensureToastRegion() {
  if (toastRegion && toastRegion.isConnected) return toastRegion;
  toastRegion = h("div.page-toast-region", { attrs: { "aria-live": "polite", "aria-atomic": "true" } });
  document.body.appendChild(toastRegion);
  return toastRegion;
}

/** Shows a transient message at the bottom of the page. */
/**
 * A short notice at the bottom of the page. `action` (`{label, onclick}`),
 * if given, is a button in it - "Undo" - and keeps the notice a little
 * longer.
 */
export function toast(text, kind, action) {
  clearTimeout(toastTimer);
  if (toastNode) toastNode.remove();
  const urgent = kind === "danger" || kind === "warn";
  const region = ensureToastRegion();
  region.setAttribute("aria-live", urgent ? "assertive" : "polite");
  const dismiss = () => {
    clearTimeout(toastTimer);
    if (toastNode) toastNode.remove();
    toastNode = null;
  };
  toastNode = h(
    "div.page-toast",
    {
      class: kind || "",
      attrs: { role: urgent ? "alert" : "status" },
    },
    icon(kind === "danger" ? "alert" : kind === "ok" ? "check" : "info"),
    h("span", { text }),
    action
      ? h("button.linkish.toast-action", {
          text: action.label,
          attrs: { "data-action": "toast-action" },
          onclick: () => {
            dismiss();
            action.onclick();
          },
        })
      : null
  );
  region.appendChild(toastNode);
  toastTimer = setTimeout(dismiss, action ? 7000 : 4200);
}

/**
 * The words for a failed host call: by its code when there are any. The
 * host's own message is English and can be an OS or engine string, so it
 * goes to the console, not to the user.
 */
export function errorText(error) {
  const key = error && error.code ? `error.${error.code}` : "";
  if (key && has(key)) return t(key);
  console.warn("failed:", (error && error.code) || "", (error && error.message) || String(error));
  return t("error.generic");
}

/** Reports a failed host call to the user. */
export function showError(error) {
  toast(errorText(error), "danger");
}

let openMenu = null;

/** Closes the menu opened by `popupMenu` or `contextMenu`, if any. */
export function closeMenu() {
  if (!openMenu) return;
  const { node, anchor, onDown, onKey, opener } = openMenu;
  openMenu = null;
  node.remove();
  if (anchor) {
    anchor.classList.remove("active");
    anchor.setAttribute("aria-expanded", "false");
  }
  window.removeEventListener("mousedown", onDown, true);
  window.removeEventListener("keydown", onKey, true);
  window.removeEventListener("scroll", closeMenu, true);
  window.removeEventListener("resize", closeMenu);
  window.removeEventListener("blur", closeMenu);
  if (opener && opener.isConnected && document.activeElement === document.body) opener.focus();
}

/**
 * Builds and shows a menu. `place(node)` positions it; `anchor` is the
 * button it belongs to, if any.
 */
function showMenu(items, place, anchor, focusFirst) {
  closeMenu();
  const visible = items.filter(Boolean);
  const nodes = visible.map((item) =>
    item === "-"
      ? h("div.page-menu-sep", { attrs: { role: "separator" } })
      : h(
          "button.page-menu-item",
          {
            class: item.danger ? "danger" : "",
            disabled: !!item.disabled,
            attrs: { role: "menuitem", "data-action": item.action || null },
            onclick: () => {
              closeMenu();
              item.onclick();
            },
          },
          item.icon ? icon(item.icon) : null,
          h("span", { text: item.label })
        )
  );
  const buttons = nodes.filter((node) => node.tagName === "BUTTON");
  const node = h("div.page-menu", { attrs: { role: "menu" } }, nodes);
  document.body.appendChild(node);
  place(node);
  const opener = document.activeElement && document.activeElement !== document.body ? document.activeElement : null;
  const onDown = (event) => {
    if (!node.contains(event.target) && !(anchor && anchor.contains(event.target))) closeMenu();
  };
  const onKey = (event) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      closeMenu();
      if (anchor) anchor.focus();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const enabled = buttons.filter((button) => !button.disabled);
      if (enabled.length === 0) return;
      const at = enabled.indexOf(document.activeElement);
      const step = event.key === "ArrowDown" ? 1 : -1;
      enabled[(at + step + enabled.length) % enabled.length].focus();
    } else if (event.key === "Tab") {
      closeMenu();
    }
  };
  openMenu = { node, anchor, onDown, onKey, opener };
  if (anchor) {
    anchor.classList.add("active");
    anchor.setAttribute("aria-expanded", "true");
  }
  window.addEventListener("mousedown", onDown, true);
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("scroll", closeMenu, true);
  window.addEventListener("resize", closeMenu);
  window.addEventListener("blur", closeMenu);
  if (focusFirst) {
    const first = buttons.find((button) => !button.disabled);
    if (first) first.focus();
  }
  return node;
}

/**
 * A small menu under `anchor` (a button). `items`: `[{label, icon, action,
 * onclick, disabled, danger}]` or "-" for a separator. A second click on
 * the anchor, a click elsewhere, Escape or scrolling closes it.
 */
export function popupMenu(anchor, items) {
  if (openMenu && openMenu.anchor === anchor) {
    closeMenu();
    return;
  }
  showMenu(
    items,
    (node) => {
      const box = anchor.getBoundingClientRect();
      const left = Math.max(8, Math.min(box.right - node.offsetWidth, window.innerWidth - node.offsetWidth - 8));
      let top = box.bottom + 4;
      if (top + node.offsetHeight > window.innerHeight - 8) top = Math.max(8, box.top - node.offsetHeight - 4);
      node.style.left = `${left}px`;
      node.style.top = `${top}px`;
    },
    anchor,
    false
  );
}

/**
 * Should a right-click be left to the engine's own menu? Over a field, a
 * link to a web address, or text the user selected, the engine's menu
 * (cut, copy, paste, copy link address...) is what is expected; a page's
 * own menu never takes those away.
 */
export function wantsNativeMenu(event) {
  const target = event.target instanceof Element ? event.target : null;
  if (target && target.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"], a[href^="http"], a[href^="ftp"]')) {
    return true;
  }
  const selection = window.getSelection();
  return !!selection && !selection.isCollapsed && selection.toString().trim() !== "";
}

/**
 * A page's own context menu for one of its objects (a proxy, a rule, a
 * shortcut), opened by the right-click `event` where it happened - or, from
 * the keyboard (the menu key, Shift+F10), under `element`.
 */
export function contextMenu(event, items, element) {
  event.preventDefault();
  event.stopPropagation();
  const fromKeyboard = event.type === "keydown" || (event.clientX === 0 && event.clientY === 0);
  const box = (element || event.currentTarget || document.body).getBoundingClientRect();
  const x = fromKeyboard ? box.left + 8 : event.clientX;
  const y = fromKeyboard ? box.bottom : event.clientY;
  return showMenu(
    items,
    (node) => {
      const left = Math.max(8, Math.min(x, window.innerWidth - node.offsetWidth - 8));
      let top = y;
      if (top + node.offsetHeight > window.innerHeight - 8) top = Math.max(8, y - node.offsetHeight);
      node.style.left = `${left}px`;
      node.style.top = `${top}px`;
    },
    null,
    fromKeyboard
  );
}

/**
 * Opens `items()` as the context menu of `node`: on a right-click (unless
 * the engine's own menu is wanted there, see `wantsNativeMenu`) and from
 * the keyboard. `always` takes the right-click even over a link (a
 * shortcut tile that is one).
 */
export function withContextMenu(node, items, always) {
  node.addEventListener("contextmenu", (event) => {
    if (!always && wantsNativeMenu(event)) return;
    contextMenu(event, items(), node);
  });
  node.addEventListener("keydown", (event) => {
    if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    // A text field keeps its own menu (cut, copy, paste).
    if (event.target instanceof Element && event.target.closest('input:not([type="checkbox"]), textarea, select, [contenteditable]')) return;
    contextMenu(event, items(), node);
  });
  return node;
}

/** An icon button that opens `popupMenu` with what `items()` returns. */
export function menuButton(title, items) {
  const button = h("button.icon-btn", { title, attrs: { "aria-label": title, "aria-haspopup": "menu", "aria-expanded": "false", "data-action": "more" } }, icon("more"));
  button.addEventListener("click", () => popupMenu(button, items()));
  return button;
}

// The dialogs that are open, the topmost last: only it answers the keyboard.
const openDialogs = [];
let dialogIds = 0;

// What Tab can reach inside a dialog.
const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
const SUPPORTS_SELECT_OPEN = typeof CSS !== "undefined" && typeof CSS.supports === "function" && CSS.supports("selector(select:open)");

/**
 * Is `node` a one-line field, where Enter means "go ahead" as in a form? Not
 * a list: there Enter is the list's own key (it opens it), as in Edge.
 */
function submitsOnEnter(node) {
  if (!(node instanceof HTMLInputElement) || node.closest("[data-dialog-disclosure]")) return false;
  return !["checkbox", "radio", "button", "submit", "reset", "file", "image", "range", "color"].includes(node.type);
}

/**
 * Opens a modal dialog. `build(controller)` returns the body node(s);
 * `buttons` is a list of `{label, kind, value, onclick}`. Resolves with the
 * clicked button's `value` (or `null` when dismissed).
 *
 * While a button's `onclick` runs, every button of the footer is disabled,
 * so a second click cannot do the work twice (the host may be slow to
 * answer); they come back when it fails or returns `false`. As in Edge's
 * dialogs, Enter in a one-line field runs the primary button, Tab goes round
 * inside the dialog, and the focus goes back where it was when the dialog
 * closes. A button that deletes or removes (`danger`) answers only when it
 * is pressed itself - clicked, or Enter or Space on it: Enter in a field of
 * such a dialog does nothing, and the focus never starts on that button.
 */
export function dialog({ title, iconName, build, buttons, large }) {
  return new Promise((resolve) => {
    let done = false;
    let busy = false;
    const opener = document.activeElement && document.activeElement !== document.body ? document.activeElement : null;
    const finish = (value) => {
      if (done) return;
      done = true;
      window.removeEventListener("keydown", onKey, true);
      openDialogs.splice(openDialogs.indexOf(backdrop), 1);
      // The focus goes back to the opener - unless it has gone somewhere
      // else on the page already, which it is not taken from.
      const focused = document.activeElement;
      const ours = !focused || focused === document.body || box.contains(focused);
      backdrop.remove();
      if (ours && opener && opener.isConnected && typeof opener.focus === "function") opener.focus();
      resolve(value);
    };
    const controller = { close: finish };
    const body = h("div.dialog-body");
    mount(body, build ? build(controller) : null);
    const footButtons = [];
    const run = async (button, node) => {
      if (busy || done) return;
      if (button.onclick) {
        busy = true;
        // What the dialog's own code had disabled stays disabled afterwards.
        const before = footButtons.map((other) => other.disabled);
        for (const other of footButtons) other.disabled = true;
        node.classList.add("busy");
        node.setAttribute("aria-busy", "true");
        let result;
        try {
          result = await button.onclick(controller);
        } catch (error) {
          showError(error);
          result = false;
        }
        busy = false;
        node.classList.remove("busy");
        node.removeAttribute("aria-busy");
        footButtons.forEach((other, index) => (other.disabled = before[index]));
        if (result === false) {
          // Disabled, the button lost the focus; the action may have put it
          // on a field instead.
          if (!done && !box.contains(document.activeElement)) node.focus();
          return;
        }
      }
      finish(button.value === undefined ? true : button.value);
    };
    const foot = h(
      "div.dialog-foot",
      (buttons || []).map((button) => {
        const node = h("button.btn", {
          class: (button.kind || "") + (button.left ? " left" : ""),
          text: button.label,
          // A name the dialog's own code can find the button by.
          attrs: button.action ? { "data-action": button.action } : {},
          onclick: () => run(button, node),
        });
        footButtons.push(node);
        return node;
      })
    );
    const titleId = `dialog-title-${++dialogIds}`;
    const box = h(
      "div.dialog",
      { class: large ? "large" : "", attrs: { role: "dialog", "aria-modal": "true", "aria-labelledby": titleId } },
      h("div.dialog-head", { id: titleId }, iconName ? icon(iconName) : null, title),
      body,
      foot
    );
    const backdrop = h("div.dialog-backdrop", box);
    backdrop.addEventListener("mousedown", (event) => {
      if (!busy && event.target === backdrop) finish(null);
    });
    const onKey = (event) => {
      if (openDialogs[openDialogs.length - 1] !== backdrop) return;
      if (event.isComposing) return;
      // A customizable select shares the dialog's key events. Let Chromium
      // close its top-layer picker before handling keys in the dialog.
      if (SUPPORTS_SELECT_OPEN && box.querySelector("select:open")) return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        // A disclosure inside the dialog closes before its parent modal.
        const disclosure = event.target instanceof Element
          ? event.target.closest("[data-dialog-disclosure]")?.querySelector("button[aria-expanded=true]")
          : null;
        if (disclosure) {
          if (!event.repeat) {
            disclosure.click();
            disclosure.focus();
          }
          return;
        }
        if (!busy && !event.repeat) finish(null);
      } else if (event.key === "Enter" && event.repeat) {
        // A held key can otherwise activate the next focused footer button.
        if (event.target instanceof HTMLButtonElement || submitsOnEnter(event.target)) event.preventDefault();
      } else if (event.key === "Enter" && box.contains(event.target) && submitsOnEnter(event.target)) {
        event.preventDefault();
        const primary = foot.querySelector(".btn.primary");
        if (primary && !primary.disabled) primary.click();
      } else if (event.key === "Tab") {
        // The page behind is covered by the backdrop; the keyboard cannot
        // get there either.
        const items = [...box.querySelectorAll(FOCUSABLE)].filter((node) => node.getClientRects().length > 0);
        const at = document.activeElement;
        const edge = event.shiftKey ? items[0] : items[items.length - 1];
        if (items.length === 0 || !box.contains(at) || at === edge) {
          event.preventDefault();
          if (items.length) (event.shiftKey ? items[items.length - 1] : items[0]).focus();
        }
      }
    };
    window.addEventListener("keydown", onKey, true);
    document.body.appendChild(backdrop);
    openDialogs.push(backdrop);
    // The first field, else the first button that does not delete: a key
    // pressed at once - or still held from opening the dialog - must not
    // be the answer to a question about deleting.
    const focusable = box.querySelector("input, select, textarea") || footButtons.find((node) => !node.classList.contains("danger"));
    if (focusable) focusable.focus();
    else {
      box.tabIndex = -1;
      box.focus();
    }
  });
}

/** Yes/no confirmation. Resolves to true when confirmed. */
export function confirmDialog({ title, text, confirmLabel, danger, iconName }) {
  return dialog({
    title,
    iconName: iconName || (danger ? "alert" : "info"),
    build: () => h("div", { text }),
    buttons: [
      { label: t("common.cancel"), kind: "ghost", value: false },
      { label: confirmLabel || t("common.ok"), kind: danger ? "danger" : "primary", value: true },
    ],
  }).then((value) => value === true);
}

let rows = 0;

/**
 * A labelled settings row. `control` is a node (or list of nodes). The fields
 * in it that have no name of their own are named by the row's label and
 * described by its description, so that a screen reader says which setting
 * a switch or a list is.
 */
export function row(label, description, control, extraClass) {
  const id = `row-${++rows}`;
  const text = h(
    "div.text",
    h("div.label", { text: label, attrs: { id: `${id}-label` } }),
    description ? h("div.desc", { text: description, attrs: { id: `${id}-desc` } }) : null
  );
  const controls = h("div.control", control);
  for (const field of controls.querySelectorAll("input, select, textarea, [role=radiogroup], [role=group]")) {
    // A check box with words of its own is named by them.
    if (field.closest("label:not(.switch)")) continue;
    if (!field.hasAttribute("aria-label") && !field.hasAttribute("aria-labelledby")) {
      field.setAttribute("aria-labelledby", `${id}-label`);
    }
    if (description) {
      const described = field.getAttribute("aria-describedby");
      field.setAttribute("aria-describedby", described ? `${described} ${id}-desc` : `${id}-desc`);
    }
  }
  return h("div.row", { class: extraClass || "" }, text, controls);
}

/** A toggle switch. */
export function toggle(checked, onChange, disabled) {
  const input = h("input", { type: "checkbox", checked: !!checked, disabled: !!disabled, attrs: { role: "switch" } });
  input.addEventListener("change", () => onChange(input.checked, input));
  const node = h("label.switch", input, h("span.track"));
  node.input = input;
  return node;
}

/** A <select> from `[value, label]` pairs. */
export function select(options, value, onChange) {
  const node = h(
    "select.select",
    options.map(([optionValue, label]) =>
      h("option", { value: String(optionValue), selected: String(optionValue) === String(value), text: label })
    )
  );
  node.addEventListener("change", () => onChange(node.value, node));
  return node;
}

/**
 * A segmented control from `[value, label]` pairs: one choice of a few, so a
 * group of radio buttons to assistive technology. As with radio buttons, Tab
 * reaches the chosen one and the arrow keys choose another.
 */
export function segmented(options, value, onChange) {
  const node = h("div.segmented", { attrs: { role: "radiogroup" } });
  const values = options.map(([optionValue]) => optionValue);
  let active = value;
  const render = (focus) => {
    // Something must take the Tab key even when no choice is made yet.
    const reachable = values.includes(active) ? active : values[0];
    mount(
      node,
      options.map(([optionValue, label]) =>
        h("button", {
          class: optionValue === active ? "active" : "",
          text: label,
          dataset: { choice: optionValue },
          attrs: { role: "radio", "aria-checked": String(optionValue === active), tabindex: optionValue === reachable ? "0" : "-1" },
          onclick: () => choose(optionValue, false),
        })
      )
    );
    // The highlight of the choice moves over to it (see .seg-thumb).
    node.append(thumb);
    placeThumb();
    if (focus) node.querySelector('[tabindex="0"]')?.focus();
  };
  const thumb = h("span.seg-thumb", { attrs: { "aria-hidden": "true" } });
  const placeThumb = () => {
    const chosen = node.querySelector("button.active");
    if (!chosen || !chosen.offsetWidth) {
      thumb.style.opacity = "0";
      return;
    }
    thumb.style.opacity = "";
    thumb.style.width = `${chosen.offsetWidth}px`;
    thumb.style.height = `${chosen.offsetHeight}px`;
    thumb.style.transform = `translate(${chosen.offsetLeft}px, ${chosen.offsetTop}px)`;
  };
  node.classList.add("has-thumb");
  // Placed once it is laid out, and again whenever its size changes; it
  // moves only once it has been placed.
  let thumbFrame = 0;
  const ro = new ResizeObserver(() => {
    if (!node.isConnected) {
      if (thumbFrame) cancelAnimationFrame(thumbFrame);
      thumbFrame = 0;
      ro.disconnect();
      return;
    }
    node.classList.remove("thumb-ready");
    placeThumb();
    if (!thumbFrame) {
      thumbFrame = requestAnimationFrame(() => {
        thumbFrame = 0;
        if (node.isConnected) node.classList.add("thumb-ready");
      });
    }
  });
  ro.observe(node);
  const choose = (optionValue, focus) => {
    active = optionValue;
    render(focus);
    onChange(optionValue);
  };
  node.addEventListener("keydown", (event) => {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    if (!step) return;
    event.preventDefault();
    const at = Math.max(0, values.indexOf(active));
    choose(values[(at + step + values.length) % values.length], true);
  });
  render(false);
  return node;
}

export function section(title, ...children) {
  return h("section.section", title ? h("h2", { text: title }) : null, children);
}

export function emptyState(iconName, headline, text) {
  return h("div.empty-state", icon(iconName), h("div.headline", { text: headline }), text ? h("div", { text }) : null);
}

/** Failed queries must not leave the previous search's actions on screen. */
export function retryList(error, retry) {
  const state = emptyState("alert", errorText(error));
  state.setAttribute("role", "alert");
  state.appendChild(h("button.btn.small", {
    text: t("dl.retry"),
    attrs: { "data-action": "retry-list" },
    onclick: async event => {
      const button = event.currentTarget;
      button.disabled = true;
      try { await retry(); } finally { button.disabled = false; }
    },
  }));
  return state;
}

export function emptySearch(headline, input, refresh) {
  const state = emptyState("search", headline, "");
  state.appendChild(h("button.btn.small", {
    text: t("common.reset_search"),
    onclick: () => {
      input.value = "";
      input.focus();
      refresh();
    },
  }));
  return state;
}

export function notice(kind, content, action) {
  return h(
    "div.notice",
    { class: kind || "" },
    icon(kind === "ok" ? "check" : kind === "warn" || kind === "danger" ? "alert" : "info"),
    h("div.grow", content),
    action || null
  );
}

/** Where pages.css keeps only the icons of the sidebar. */
const NARROW = "(max-width: 760px)";

/**
 * Sidebar navigation. `items`: `[{id, icon, label}]`. Returns `{node, select}`.
 * Selecting an item calls `onSelect(id)`. `top`, if given, goes under the
 * title (the settings put their search box there).
 */
export function sidebar(title, items, initial, onSelect, top) {
  const buttons = new Map();
  const node = h(
    "nav.sidebar",
    { attrs: { "aria-label": title } },
    h("div.sidebar-title", brandLogo(), h("span", { text: title })),
    top || null,
    items.map((item) => {
      if (item === "-") return h("div.nav-sep");
      // Named even where the words are hidden and only the icon is shown.
      const button = h(
        "button.nav-item",
        { attrs: { "aria-label": item.label, "data-section": item.id }, onclick: () => choose(item.id, true) },
        icon(item.icon),
        h("span", { text: item.label })
      );
      button.label = item.label;
      buttons.set(item.id, button);
      return button;
    })
  );
  // Keep native Tab and Enter. Browsing the list must not discard a form
  // or navigate until the user actually activates the focused section.
  node.addEventListener("keydown", event => {
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (!event.target.classList.contains("nav-item")) return;
    const keys = ["ArrowDown", "ArrowUp", "Home", "End"];
    if (!keys.includes(event.key)) return;
    const visible = [...buttons.values()].filter(button => !button.disabled && button.offsetParent !== null);
    const at = visible.indexOf(event.target);
    if (at < 0) return;
    event.preventDefault();
    let next = at;
    if (event.key === "Home") next = 0;
    if (event.key === "End") next = visible.length - 1;
    if (event.key === "ArrowDown") next = (at + 1) % visible.length;
    if (event.key === "ArrowUp") next = (at + visible.length - 1) % visible.length;
    visible[next].focus();
  });
  // A narrow window shows the icons alone: then the name comes up under the
  // pointer. Beside the words it would only repeat them.
  const narrow = window.matchMedia(NARROW);
  const tooltips = () => {
    for (const button of buttons.values()) {
      if (narrow.matches) button.title = button.label;
      else button.removeAttribute("title");
    }
  };
  narrow.addEventListener("change", tooltips);
  tooltips();
  function choose(id, notify) {
    const previous = node.querySelector(".nav-item.active");
    const next = buttons.get(id);
    if (previous && next && previous !== next) {
      next.style.setProperty("--nav-offset", `${previous.offsetTop - next.offsetTop}px`);
    }
    for (const [key, button] of buttons) {
      button.classList.toggle("active", key === id);
      if (key === id) button.setAttribute("aria-current", "page");
      else button.removeAttribute("aria-current");
    }
    if (notify) onSelect(id);
  }
  choose(initial, false);
  return { node, select: (id) => choose(id, false) };
}

/** Downloads `text` as a file chosen by the user (Blob URL, no network). */
export function saveTextFile(filename, text, mime) {
  const blob = new Blob([text], { type: mime || "text/plain" });
  const url = URL.createObjectURL(blob);
  const anchor = h("a", { href: url, download: filename });
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

/** Asks the user for a text file and resolves with its contents. */
export function pickTextFile(accept) {
  return new Promise((resolve) => {
    // WebView2 may not open a file chooser for an input detached from the DOM.
    // Keep the control connected while making it invisible and non-intrusive.
    const input = h("input", { type: "file", accept: accept || "" });
    Object.assign(input.style, {
      position: "fixed",
      left: "-10000px",
      top: "0",
      width: "1px",
      height: "1px",
      opacity: "0",
    });

    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      input.removeEventListener("change", onChange);
      input.removeEventListener("cancel", onCancel);
      input.remove();
      resolve(value);
    };
    const onCancel = () => finish(null);
    const onChange = async () => {
      const file = input.files && input.files[0];
      if (!file) return finish(null);
      // Larger files could not be handed to the host in one message anyway.
      if (file.size > 16 * 1024 * 1024) return finish({ name: file.name, error: "too_large" });
      try {
        finish({ name: file.name, text: await file.text() });
      } catch (error) {
        console.warn("could not read selected file:", error);
        finish({ name: file.name, error: "read_failed" });
      }
    };

    input.addEventListener("change", onChange);
    input.addEventListener("cancel", onCancel);
    document.body.appendChild(input);
    try {
      // Invoke synchronously while the caller still has user activation.
      if (typeof input.showPicker === "function") input.showPicker();
      else input.click();
    } catch (error) {
      console.warn("could not open file picker:", error);
      finish({ error: "picker_failed" });
    }
  });
}

// Schedule the next sample only after this one settles. Coalesce requests
// during a slow sample, including a return from a hidden tab.
export function pollWhileVisible(sample, delay) {
  let timer = 0;
  let running = false;
  let queued = false;
  let stopped = false;

  async function refresh() {
    clearTimeout(timer);
    if (stopped || document.hidden) return;
    if (running) {
      queued = true;
      return;
    }
    running = true;
    queued = false;
    try {
      await sample();
    } finally {
      running = false;
      if (!stopped && !document.hidden) timer = setTimeout(refresh, queued ? 0 : delay);
    }
  }

  function stop() {
    stopped = true;
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", refresh);
  }

  document.addEventListener("visibilitychange", refresh);
  refresh();
  return { refresh, stop };
}
