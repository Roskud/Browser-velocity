// The form-filling page script (src/autofill/mod.rs, `page_script`): run in
// the top document of every tab before the page's own scripts, on an engine
// that has no form filling of its own (Servo). It tells the browser which
// kinds of contact and address fields a form of the page has and, with
// CAPTURE, what a form with such fields was sent with. Password, payment
// card and hidden fields, and fields marked autocomplete="off", are never
// read. It changes nothing in the page.
(() => {
  try {
    if (window !== window.top) return;
    if (location.protocol !== "https:" && location.protocol !== "http:") return;
    const wv = (window.chrome && window.chrome.webview) || window.ipc;
    if (!wv || typeof wv.postMessage !== "function") return;
    const post = wv.postMessage.bind(wv);
    const stringify = JSON.stringify;
    const send = (m) => { try { post(stringify({ velocity_autofill: m })); } catch (e) {} };
    const CAPTURE = __CAPTURE__;
    __CLASSIFY__
    const fieldsOf = (scope) => Array.prototype.filter.call((scope || document).querySelectorAll("input,select,textarea"), (el) => shown(el) && kindOf(el));
    let announced = false;
    const announce = () => {
      if (announced || !document.documentElement) return;
      const kinds = [];
      for (const el of fieldsOf(document)) { const kind = kindOf(el); if (kinds.indexOf(kind) < 0) kinds.push(kind); }
      if (kinds.length >= 2) { announced = true; send({ kind: "form", fields: kinds }); }
    };
    let lastSent = "";
    const capture = (scope) => {
      if (!CAPTURE) return;
      const values = {};
      let count = 0;
      for (const el of fieldsOf(scope)) {
        const value = String(el.value || "").trim();
        const kind = kindOf(el);
        if (value && !(kind in values)) { values[kind] = value.slice(0, 200); count++; }
      }
      if (count < 2) return;
      const key = stringify(values);
      if (key === lastSent) return;
      lastSent = key;
      send({ kind: "submit", fields: values });
    };
    document.addEventListener("submit", (e) => capture(e.target && e.target.tagName === "FORM" ? e.target : document), true);
    document.addEventListener("focusin", announce, true);
    document.addEventListener("DOMContentLoaded", () => {
      announce();
      if (announced || typeof MutationObserver !== "function") return;
      let due = 0;
      const seen = new MutationObserver(() => {
        if (announced) { seen.disconnect(); return; }
        if (due) return;
        due = setTimeout(() => { due = 0; announce(); if (announced) seen.disconnect(); }, 400);
      });
      seen.observe(document.documentElement, { childList: true, subtree: true });
      setTimeout(() => seen.disconnect(), 120000);
    });
  } catch (e) {}
})();
