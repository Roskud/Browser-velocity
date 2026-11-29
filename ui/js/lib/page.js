// Shared building blocks for the velocity:// pages.

import { call, send, on } from "./bridge.js";
import { h, icon, mount } from "./dom.js";
import { t } from "./i18n.js";

const root = document.documentElement;

function applyUi(ui) {
  if (!ui) return;
  let theme = ui.theme;
  if (theme === "system") {
    theme = matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
  }
  root.dataset.theme = theme === "light" ? "light" : "dark";
  if (ui.accent) root.dataset.accent = ui.accent;
  root.dataset.density = ui.density === "compact" ? "compact" : "comfortable";
}

/**
 * Registers the page with the host and returns its context:
 * `{ ui, profile, version, platform, private, section }`.
 * The host reloads the document itself when the UI language changes.
 */
export async function initPage(titleKey) {
  if (titleKey) document.title = t(titleKey);
  on("ui.config", applyUi);
  const info = await call("page.init");
  applyUi(info.ui);
  return info;
}

/** Opens a URL through the host. Ctrl/middle click opens a background tab. */
export function openUrl(url, event) {
  let disposition = "current";
  if (event && (event.ctrlKey || event.metaKey || event.button === 1)) disposition = "background";
  else if (event && event.shiftKey) disposition = "foreground";
  send("tabs.open", { url, disposition });
}

/** An anchor-like element that navigates through the host. */
export function link(url, content, className) {
  const node = h("a", { class: className || "", href: "#", title: url }, content);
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

/** Shows a transient message at the bottom of the page. */
export function toast(text, kind) {
  clearTimeout(toastTimer);
  if (toastNode) toastNode.remove();
  toastNode = h(
    "div.page-toast",
    { class: kind || "" },
    icon(kind === "danger" ? "alert" : kind === "ok" ? "check" : "info"),
    h("span", { text })
  );
  document.body.appendChild(toastNode);
  toastTimer = setTimeout(() => {
    if (toastNode) toastNode.remove();
    toastNode = null;
  }, 4200);
}

/** Reports a failed host call to the user. */
export function showError(error) {
  const code = error && error.code ? `error.${error.code}` : "";
  const translated = code && t(code) !== code ? t(code) : (error && error.message) || String(error);
  toast(translated, "danger");
}

/**
 * Opens a modal dialog. `build(controller)` returns the body node(s);
 * `buttons` is a list of `{label, kind, value, onclick}`. Resolves with the
 * clicked button's `value` (or `null` when dismissed).
 */
export function dialog({ title, iconName, build, buttons, large }) {
  return new Promise((resolve) => {
    let done = false;
    const finish = (value) => {
      if (done) return;
      done = true;
      window.removeEventListener("keydown", onKey, true);
      backdrop.remove();
      resolve(value);
    };
    const controller = { close: finish };
    const body = h("div.dialog-body");
    mount(body, build ? build(controller) : null);
    const foot = h(
      "div.dialog-foot",
      (buttons || []).map((button) =>
        h("button.btn", {
          class: (button.kind || "") + (button.left ? " left" : ""),
          text: button.label,
          // A name the dialog's own code can find the button by.
          attrs: button.action ? { "data-action": button.action } : {},
          onclick: async () => {
            if (button.onclick) {
              try {
                const result = await button.onclick(controller);
                if (result === false) return;
              } catch (error) {
                showError(error);
                return;
              }
            }
            finish(button.value === undefined ? true : button.value);
          },
        })
      )
    );
    const box = h(
      "div.dialog",
      { class: large ? "large" : "", attrs: { role: "dialog", "aria-modal": "true" } },
      h("div.dialog-head", iconName ? icon(iconName) : null, title),
      body,
      foot
    );
    const backdrop = h("div.dialog-backdrop", box);
    backdrop.addEventListener("mousedown", (event) => {
      if (event.target === backdrop) finish(null);
    });
    const onKey = (event) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        finish(null);
      }
    };
    window.addEventListener("keydown", onKey, true);
    document.body.appendChild(backdrop);
    const focusable = box.querySelector("input, select, textarea") || foot.querySelector(".btn.primary, .btn.danger, .btn");
    if (focusable) focusable.focus();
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

/** A labelled settings row. `control` is a node (or list of nodes). */
export function row(label, description, control, extraClass) {
  return h(
    "div.row",
    { class: extraClass || "" },
    h("div.text", h("div.label", { text: label }), description ? h("div.desc", { text: description }) : null),
    h("div.control", control)
  );
}

/** A toggle switch. */
export function toggle(checked, onChange, disabled) {
  const input = h("input", { type: "checkbox", checked: !!checked, disabled: !!disabled });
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

/** A segmented control from `[value, label]` pairs. */
export function segmented(options, value, onChange) {
  const node = h("div.segmented");
  const render = (active) => {
    mount(
      node,
      options.map(([optionValue, label]) =>
        h("button", {
          class: optionValue === active ? "active" : "",
          text: label,
          onclick: () => {
            render(optionValue);
            onChange(optionValue);
          },
        })
      )
    );
  };
  render(value);
  return node;
}

export function section(title, ...children) {
  return h("section.section", title ? h("h2", { text: title }) : null, children);
}

export function emptyState(iconName, headline, text) {
  return h("div.empty-state", icon(iconName), h("div.headline", { text: headline }), text ? h("div", { text }) : null);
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

/**
 * Sidebar navigation. `items`: `[{id, icon, label}]`. Returns `{node, select}`.
 * Selecting an item calls `onSelect(id)`.
 */
export function sidebar(title, items, initial, onSelect) {
  const buttons = new Map();
  const node = h(
    "nav.sidebar",
    h("div.sidebar-title", icon("zap"), h("span", { text: title })),
    items.map((item) => {
      if (item === "-") return h("div.nav-sep");
      const button = h("button.nav-item", { onclick: () => choose(item.id, true) }, icon(item.icon), h("span", { text: item.label }));
      buttons.set(item.id, button);
      return button;
    })
  );
  function choose(id, notify) {
    for (const [key, button] of buttons) button.classList.toggle("active", key === id);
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
    const input = h("input", { type: "file", accept: accept || "" });
    input.addEventListener("change", async () => {
      const file = input.files && input.files[0];
      if (!file) return resolve(null);
      // Larger files could not be handed to the host in one message anyway;
      // reading them into memory first would only delay saying so. (Leaves
      // room for the page to drop what the host does not need, such as the
      // embedded icons of a bookmark export.)
      if (file.size > 16 * 1024 * 1024) return resolve({ name: file.name, error: "too_large" });
      resolve({ name: file.name, text: await file.text() });
    });
    input.click();
  });
}
