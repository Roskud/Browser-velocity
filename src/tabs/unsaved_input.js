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
// * the element that has the focus - the user left the tab while typing -
//   if it is a text field or an editable element with text in it (rich text
//   editors are editable elements, not fields);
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
    holdsText(field) &&
    (tracked
      ? field.matches(":user-valid, :user-invalid")
      : field.value !== field.defaultValue);
  const typingInto = (element) =>
    !!element &&
    ((element.isContentEditable && (element.textContent || "").trim() !== "") ||
      (isTextField(element) && !element.disabled && !element.readOnly && holdsText(element)));
  const holdsDraft = (root) => {
    if (typeof root.defaultView?.onbeforeunload === "function") return true;
    if (root.designMode === "on" && root.body && (root.body.textContent || "").trim() !== "") return true;
    if (typingInto(root.activeElement)) return true;
    for (const field of root.querySelectorAll("input, textarea")) {
      if (field.type === "file" && field.files.length > 0) return true;
      if (edited(field)) return true;
    }
    return false;
  };
  try {
    // Selectors cannot cross shadow boundaries. Walk hosts without allocating
    // a list of every element. Cross-origin frames expose no contentDocument.
    const roots = new Set([document]);
    for (const root of roots) {
      if (holdsDraft(root)) return true;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        const shadow = node.shadowRoot;
        if (shadow) roots.add(shadow);
        if (node.localName === "iframe" || node.localName === "frame") {
          try {
            const inner = node.contentDocument;
            if (inner) roots.add(inner);
          } catch (_) {}
        }
      }
    }
    return false;
  } catch (_) {
    return true;
  }
})()
