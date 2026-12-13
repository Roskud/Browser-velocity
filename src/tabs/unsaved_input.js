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
  const holdsDraft = (doc) => {
    if (typeof doc.defaultView?.onbeforeunload === "function") return true;
    const body = doc.body;
    if (doc.designMode === "on" && body && (body.textContent || "").trim() !== "") return true;
    for (const field of doc.querySelectorAll("input, textarea")) {
      if (field.type === "file" && field.files.length > 0) return true;
      if (edited(field)) return true;
    }
    // The element being typed into, also inside shadow trees.
    let active = doc.activeElement;
    while (active && active.shadowRoot && active.shadowRoot.activeElement) {
      active = active.shadowRoot.activeElement;
    }
    return typingInto(active);
  };
  try {
    // Visit each accessible document once without a depth cutoff. Cross-origin
    // frames expose a null contentDocument and cannot be inspected here.
    const documents = new Set([document]);
    for (const doc of documents) {
      if (holdsDraft(doc)) return true;
      for (const frame of doc.querySelectorAll("iframe, frame")) {
        const inner = frame.contentDocument;
        if (inner) documents.add(inner);
      }
    }
    return false;
  } catch (_) {
    return true;
  }
})()
