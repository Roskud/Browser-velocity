// The menu of a text field in the browser's own documents (the toolbar, its
// popups, the internal pages): cut, copy, paste and select all, as any
// field has. The engine's own menu is never shown in them, so without this
// a right click on the address bar did nothing.
//
// A strip of buttons beside the pointer rather than a list: it fits the
// lowest of the popups (the address bar's suggestions with one row).

import { h } from "./dom.js";
import { t } from "./i18n.js";

let shown = null;

function hide() {
  if (shown) {
    shown.remove();
    shown = null;
  }
}

const isText = (field) =>
  field instanceof HTMLTextAreaElement ||
  (field instanceof HTMLInputElement && /^(text|search|url|email|tel|password|number|)$/.test(field.type));

function selected(field) {
  if (field.isContentEditable) return String(window.getSelection() || "");
  try {
    return field.value.slice(field.selectionStart ?? 0, field.selectionEnd ?? 0);
  } catch (error) {
    return "";
  }
}

/** Puts `text` in place of the field's selection, as typing it would. */
function insert(field, text) {
  field.focus();
  if (field.isContentEditable) {
    document.execCommand("insertText", false, text);
    return;
  }
  const start = field.selectionStart ?? field.value.length;
  const end = field.selectionEnd ?? start;
  field.setRangeText(text, start, end, "end");
  field.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertFromPaste", data: text }));
}

function remove(field) {
  if (field.isContentEditable) {
    document.execCommand("delete");
    return;
  }
  const start = field.selectionStart ?? 0;
  const end = field.selectionEnd ?? start;
  if (start === end) return;
  field.setRangeText("", start, end, "end");
  field.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "deleteByCut" }));
}

function show(field, x, y) {
  hide();
  const text = selected(field);
  const readOnly = field.readOnly || field.disabled || (field instanceof HTMLInputElement && field.type === "password");
  const secret = field instanceof HTMLInputElement && field.type === "password";
  const act = (name, run, disabled) =>
    h("button.edit-menu-item", {
      type: "button",
      text: t(`edit.${name}`),
      disabled,
      attrs: { "data-edit": name },
      // The field keeps the focus and its selection while the menu is used.
      onmousedown: (event) => event.preventDefault(),
      onclick: () => {
        hide();
        run();
      },
    });
  const menu = h(
    "div.edit-menu",
    { attrs: { role: "menu" } },
    act("cut", () => {
      navigator.clipboard?.writeText(text).catch(() => {});
      remove(field);
    }, !text || readOnly || secret),
    act("copy", () => navigator.clipboard?.writeText(text).catch(() => {}), !text || secret),
    act("paste", () => {
      navigator.clipboard
        ?.readText()
        .then((pasted) => {
          if (pasted) insert(field, field instanceof HTMLInputElement ? pasted.replace(/\r?\n/g, " ") : pasted);
        })
        .catch(() => {});
    }, field.readOnly || field.disabled),
    act("select_all", () => {
      field.focus();
      if (field.isContentEditable) document.execCommand("selectAll");
      else field.select();
    }, false)
  );
  document.body.append(menu);
  shown = menu;
  // Within the document, next to the pointer.
  const width = menu.offsetWidth;
  const height = menu.offsetHeight;
  const left = Math.max(2, Math.min(x, window.innerWidth - width - 2));
  const top = y + height + 4 <= window.innerHeight ? y + 4 : Math.max(2, y - height - 4);
  menu.style.left = `${left}px`;
  menu.style.top = `${top}px`;
}

/** Gives every text field of the document its menu. */
export function installEditMenu() {
  window.addEventListener(
    "contextmenu",
    (event) => {
      const field = event.target.closest?.("input, textarea, [contenteditable='true']");
      if (!field || (!field.isContentEditable && !isText(field))) return;
      event.preventDefault();
      event.stopPropagation();
      show(field, event.clientX, event.clientY);
    },
    true
  );
  window.addEventListener("mousedown", (event) => {
    if (shown && !shown.contains(event.target)) hide();
  }, true);
  window.addEventListener("keydown", (event) => {
    if (shown && event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      hide();
    }
  }, true);
  window.addEventListener("blur", hide);
  window.addEventListener("resize", hide);
}
