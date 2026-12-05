// The password page script (src/passwords/assist.rs, `page_script`): run in
// the top document of every tab before the page's own scripts. It tells the
// browser when the page has a visible password field and, with CAPTURE,
// which user name and password a sign-in form was submitted with. It
// changes nothing in the page.
(() => {
  try {
    if (window !== window.top) return;
    if (location.protocol !== "https:" && location.protocol !== "http:") return;
    // The engine's channel to the browser, taken before the page's scripts
    // run: WebView2's own, or the bridge's `window.ipc` (Servo).
    const wv = (window.chrome && window.chrome.webview) || window.ipc;
    if (!wv || typeof wv.postMessage !== "function") return;
    const post = wv.postMessage.bind(wv);
    const stringify = JSON.stringify;
    const send = (m) => { try { post(stringify({ velocity_login: m })); } catch (e) {} };
    const CAPTURE = __CAPTURE__;
    const shown = (el) => !!el && !el.disabled && (el.offsetWidth > 0 || el.offsetHeight > 0 || el.getClientRects().length > 0);
    const passwords = (root) => Array.prototype.filter.call((root || document).querySelectorAll("input[type=password]"), shown);
    let announced = false;
    const announce = () => {
      if (announced || !document.documentElement) return;
      if (passwords(document).length) { announced = true; send({ kind: "form" }); }
    };
    const TEXTUAL = ["text", "email", "tel", ""];
    const userField = (pw) => {
      const scope = pw.form || document;
      const inputs = Array.prototype.slice.call(scope.querySelectorAll("input"));
      for (let i = inputs.indexOf(pw) - 1; i >= 0; i--) {
        const el = inputs[i];
        if (TEXTUAL.indexOf((el.getAttribute("type") || "").toLowerCase()) >= 0 && el.value && shown(el)) return el;
      }
      const named = scope.querySelector("input[autocomplete~=username],input[autocomplete~=email]");
      return named && named.value ? named : null;
    };
    let lastSent = "";
    const capture = (scope) => {
      if (!CAPTURE) return;
      const filled = passwords(scope || document).filter((el) => el.value);
      if (!filled.length) return;
      // A form to change the password (old, new, repeated): the new one.
      let pw = filled[0];
      if (filled.length >= 3) pw = filled[1];
      else if (filled.length === 2 && filled[0].value !== filled[1].value) pw = filled[1];
      const user = userField(filled[0]);
      const username = user ? user.value : "";
      const key = username + "\u0000" + pw.value;
      if (key === lastSent) return;
      lastSent = key;
      send({ kind: "submit", username, password: pw.value });
    };
    const SIGN_IN = /(log ?in|sign ?in|log ?on|continue|next|submit|войти|вход|далее|продолжить|увійти|вхід|далі|продовжити)/i;
    document.addEventListener("submit", (e) => capture(e.target), true);
    document.addEventListener("click", (e) => {
      const t = e.target && e.target.closest ? e.target.closest("button,input[type=submit],input[type=image],[role=button],a") : null;
      if (!t) return;
      const type = (t.getAttribute("type") || "").toLowerCase();
      const form = t.form || t.closest("form");
      const submits = (t.tagName === "BUTTON" && form && (type === "" || type === "submit")) || type === "submit" || type === "image";
      if (submits || SIGN_IN.test((t.textContent || t.value || t.getAttribute("aria-label") || "").slice(0, 60))) capture(form || document);
    }, true);
    document.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && e.target && e.target.tagName === "INPUT") capture(e.target.form || document);
    }, true);
    // A field for a new password: one the page marks so, or one of two or
    // more empty password fields of a form (new and repeated).
    const isNew = (el) => {
      if (!el || el.tagName !== "INPUT" || el.type !== "password") return false;
      if ((el.getAttribute("autocomplete") || "").toLowerCase().indexOf("new-password") >= 0) return true;
      if ((el.getAttribute("autocomplete") || "").toLowerCase().indexOf("current-password") >= 0) return false;
      const all = passwords(el.form || document);
      return all.length >= 2 && all.every((field) => !field.value);
    };
    let offeredNew = false;
    document.addEventListener("focusin", (e) => {
      announce();
      if (!offeredNew && isNew(e.target)) { offeredNew = true; send({ kind: "signup" }); }
    }, true);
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
