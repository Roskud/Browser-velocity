// Does the page hold unsent text or selected attachments? The browser asks
// (`tabs::lifecycle`) before it puts a background tab to sleep or unloads
// it: a tab that does is never unloaded on a timer, because loading its page
// again would lose what was typed.
//
// It only reads; nothing in the page is changed. The answer is `true` or
// `false`; anything else (an error, no answer) is taken as `true` - keeping
// a tab costs memory, unloading it could cost the user their work.
//
// What counts:
// * any selected file, even in a hidden picker. Reloading a page cannot
//   restore that selection. Only the count is needed, never names or data;
// * a text field or text area the user has edited and that still holds
//   text. "Edited" is what the engine itself tracks for `:user-valid` and
//   `:user-invalid` (the user changed the value, not a script). Where the
//   engine has no such selector, a value that differs from the one the page
//   was loaded with stands in for it;
// * a changed checkbox, radio button or selection, and intentional
//   deletion of an existing value, before the form is reset;
// * the element that has the focus - the user left the tab while typing -
//   if it is a text field or an editable element with text in it (rich text
//   editors are editable elements, not fields);
// * rich chat textboxes and plaintext-only editors even after focus moves
//   to the toolbar, a mention menu or a different part of the site;
// * a page that says it would ask before it is left (`onbeforeunload`);
// * the same, in frames of the page's own site (others cannot be read).
//
// The test page `ui-tests/tests/unsaved-input.spec.js` runs this very file in
// Chromium against typed, scripted and empty fields.
(() => {
  // Not text that someone typed, or not worth keeping a page loaded for: a
  // password is typed again, and so is a search.
  const NOT_TEXT = new Set([
    "hidden", "submit", "button", "reset", "image", "file", "range", "color",
    "checkbox", "radio", "password", "search",
  ]);
  let tracked = true;
  try {
    document.documentElement.matches(":user-valid, :user-invalid");
  } catch (_) {
    tracked = false;
  }
  const isTextField = (element) =>
    element.localName === "textarea" ||
    (element.localName === "input" && !NOT_TEXT.has(String(element.type).toLowerCase()));
  const holdsText = (element) =>
    typeof element.value === "string" && element.value.trim() !== "";
  const edited = (field) =>
    isTextField(field) &&
    !field.disabled &&
    !field.readOnly &&
    (holdsText(field) || field.defaultValue !== "") &&
    (tracked
      ? field.matches(":user-valid, :user-invalid")
      : field.value !== field.defaultValue);
  const changedChoice = (field) => {
    const toggle = field.type === "checkbox" || field.type === "radio";
    if ((!toggle && field.localName !== "select") || field.disabled) return false;
    if (tracked && !field.matches(":user-valid, :user-invalid")) return false;
    if (toggle) {
      return field.checked !== field.defaultChecked;
    }
    // A single dropdown with no explicit default selects its first
    // enabled option. A multiple select or a list box can start empty.
    let first = -1;
    let selected = -1;
    for (const option of field.options) {
      if (field.multiple) {
        if (option.selected !== option.defaultSelected) return true;
      } else {
        if (option.defaultSelected) selected = option.index;
        if (first < 0 && field.size <= 1 && !option.matches(":disabled")) first = option.index;
      }
    }
    return !field.multiple && field.selectedIndex !== (selected < 0 ? first : selected);
  };
  const typingInto = (element) =>
    !!element &&
    ((element.isContentEditable && (element.textContent || "").trim() !== "") ||
      (isTextField(element) && !element.disabled && !element.readOnly && holdsText(element)));
  const holdsDraft = (root) => {
    if (typeof root.defaultView?.onbeforeunload === "function") return true;
    if (root.pictureInPictureElement) return true;
    for (const video of root.querySelectorAll("video")) {
      if (!video.paused && !video.ended && video.readyState >= 2) return true;
    }
    if (root.designMode === "on" && root.body && (root.body.textContent || "").trim() !== "") return true;
    if (typingInto(root.activeElement)) return true;
    for (const field of root.querySelectorAll("input, textarea, select")) {
      if (field.type === "file" && field.files.length > 0) return true;
      if (changedChoice(field) || edited(field)) return true;
    }
    // A blurred contenteditable article can be an entire published page.
    // Only keep controls with explicit editing semantics. Read no HTML,
    // transmit no content, and let an empty editor containing <br> go.
    for (const box of root.querySelectorAll('[role~="textbox" i], [contenteditable="plaintext-only" i]')) {
      if (box.isContentEditable && !box.matches('[aria-readonly="true" i], [aria-disabled="true" i]') &&
          (box.textContent || "").trim()) return true;
    }
    return false;
  };
  try {
    // Selectors cannot cross shadow boundaries. Walk hosts without allocating
    // a list of every element. Cross-origin frames expose no contentDocument.
    const MAX_WALKED_ELEMENTS = 5000;
    let walked = 0;
    const roots = new Set([document]);
    for (const root of roots) {
      if (holdsDraft(root)) return true;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (let node = walker.nextNode(); node && walked < MAX_WALKED_ELEMENTS; node = walker.nextNode()) {
        walked += 1;
        const shadow = node.shadowRoot;
        if (shadow) roots.add(shadow);
        if (node.localName === "iframe" || node.localName === "frame") {
          try {
            const inner = node.contentDocument;
            if (inner) roots.add(inner);
          } catch (_) {}
        }
      }
      if (walked >= MAX_WALKED_ELEMENTS) return true;
    }
    return false;
  } catch (_) {
    return true;
  }
})()
