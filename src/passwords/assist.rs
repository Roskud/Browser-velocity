//! Filling sign-in forms with saved passwords, and offering to save the
//! password a user signs in with.
//!
//! Web pages cannot talk to the browser: the WebView layer drops their
//! messages. The one exception is the page script of this module, which every
//! tab gets ([`page_script`]), and the two messages it sends ([`parse`]):
//!
//! * "this page has a password field" - the browser then looks for saved
//!   passwords of the page's site, and if there are any, offers them in a
//!   bar of the tab. Nothing is put into the page until the user picks an
//!   account there; the page is then filled by [`fill_script`], which
//!   checks first that the document is still on the site the account is for.
//! * "a password was just used to sign in" - the browser offers, in a bar,
//!   to save it (or to replace the one saved), unless it is already saved.
//!
//! Which site a message is about is never taken from the message: it is the
//! address of the document that sent it, as the engine reports it. A page can
//! thus at most make the browser offer to save a password for its own site,
//! or offer to fill its own forms with what is saved for itself.

use crate::security::Secret;

/// The largest message of the page script accepted, in bytes. A user name
/// and a password fit many times over.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;

/// The key of the page script's messages.
const MESSAGE_KEY: &str = "velocity_login";

/// What the page script reports.
#[derive(Clone, PartialEq, Eq)]
pub enum LoginMessage {
    /// The document has a visible password field.
    Form,
    /// The user went into a field for a new password (a sign-up form or a
    /// form to change the password).
    Signup,
    /// The user submitted a sign-in form with this user name and password.
    Submitted { username: String, password: Secret },
}

impl std::fmt::Debug for LoginMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginMessage::Form => f.write_str("Form"),
            LoginMessage::Signup => f.write_str("Signup"),
            LoginMessage::Submitted { .. } => f.write_str("Submitted(***)"),
        }
    }
}

/// Is `body` one of the page script's messages? Anything else - every
/// other message a page may post - is not, and stays dropped.
pub fn is_login_message(body: &str) -> bool {
    body.len() <= MAX_MESSAGE_BYTES && body.starts_with("{\"velocity_login\":")
}

/// Reads a message of the page script. Fields are limited so that a page
/// cannot have the browser keep or show a novel.
pub fn parse(body: &str) -> Option<LoginMessage> {
    if !is_login_message(body) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value.get(MESSAGE_KEY)?;
    match message.get("kind")?.as_str()? {
        "form" => Some(LoginMessage::Form),
        "signup" => Some(LoginMessage::Signup),
        "submit" => {
            let username = message.get("username")?.as_str()?.trim();
            let password = message.get("password")?.as_str()?;
            if password.is_empty()
                || password.chars().count() > 1024
                || username.chars().count() > 256
                || username.chars().any(char::is_control)
            {
                return None;
            }
            Some(LoginMessage::Submitted {
                username: username.to_string(),
                password: Secret::new(password),
            })
        }
        _ => None,
    }
}

/// The site (`scheme://host[:port]`, as saved passwords name it) of the
/// document at `url`, if it is a web page.
pub fn site_of(url: &str) -> Option<String> {
    super::normalize_site(url).ok()
}

/// The sites whose saved passwords a page of `site` may be filled with,
/// the site itself first: the same host with and without a leading "www.",
/// and for an https page also the http spellings of both (a site that moved
/// to https keeps its accounts). Never the other way round: what was saved
/// for an https site is not offered to an http page.
pub fn candidate_sites(site: &str) -> Vec<String> {
    let Ok(url) = url::Url::parse(site) else {
        return Vec::new();
    };
    let Some(raw_host) = url.host_str() else {
        return Vec::new();
    };
    let host = raw_host.trim_end_matches('.');
    if host.is_empty() {
        return Vec::new();
    }
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let other_host = match host.strip_prefix("www.") {
        Some(bare) if bare.contains('.') => Some(bare.to_string()),
        Some(_) => None,
        None if host.contains('.') && host.parse::<std::net::IpAddr>().is_err() => {
            Some(format!("www.{host}"))
        }
        None => None,
    };
    let mut hosts = vec![host.to_string()];
    hosts.extend(other_host);
    let mut schemes = vec![url.scheme().to_string()];
    if url.scheme() == "https" && port.is_empty() {
        schemes.push("http".into());
    }
    let mut sites = Vec::new();
    for scheme in &schemes {
        for host in &hosts {
            let site = format!("{scheme}://{host}{port}");
            if !sites.contains(&site) {
                sites.push(site);
            }
        }
    }
    sites
}

/// The script every document of a tab runs before its own (in its top frame
/// only). It tells the browser when the page has a visible password field,
/// once per document, and - with `capture` - which user name and password
/// a sign-in form was submitted with. It changes nothing in the page.
pub fn page_script(capture: bool) -> String {
    PAGE_SCRIPT.replace("__CAPTURE__", if capture { "true" } else { "false" })
}

const PAGE_SCRIPT: &str = r#"(() => {
  try {
    if (window !== window.top) return;
    if (location.protocol !== "https:" && location.protocol !== "http:") return;
    // CEF attaches `window.ipc` right after running document_scripts in
    // `on_context_created`, so resolve the bridge lazily on first event.
    const transport = () => {
      if (window.ipc && typeof window.ipc.postMessage === "function") return window.ipc;
      const wv = window.chrome && window.chrome.webview;
      return wv && typeof wv.postMessage === "function" ? wv : null;
    };
    const stringify = JSON.stringify;
    let post = null;
    const send = (m) => {
      try {
        if (!post) {
          const bridge = transport();
          if (!bridge) return;
          post = bridge.postMessage.bind(bridge);
        }
        post(stringify({ velocity_login: m }));
      } catch (e) {}
    };
    const CAPTURE = __CAPTURE__;
    const queryAll = (root, sel, depth) => {
      const out = [];
      if (!root || (depth || 0) > 8) return out;
      try {
        const direct = root.querySelectorAll(sel);
        for (let i = 0; i < direct.length; i++) out.push(direct[i]);
        const all = root.querySelectorAll("*");
        for (let i = 0; i < all.length; i++) {
          if (all[i].shadowRoot) {
            const inner = queryAll(all[i].shadowRoot, sel, (depth || 0) + 1);
            for (let j = 0; j < inner.length; j++) out.push(inner[j]);
          }
        }
      } catch (_) {}
      return out;
    };
    const targetOf = (e) => (e && typeof e.composedPath === "function" && e.composedPath()[0]) || (e && e.target) || null;
    const shown = (el) => !!el && !el.disabled && (el.offsetWidth > 0 || el.offsetHeight > 0 || el.getClientRects().length > 0);
    const passwords = (root) => queryAll(root || document, "input[type=password]").filter(shown);
    const LOGIN = "input[type=password],input[autocomplete~=username]";
    let announced = false;
    const announce = (root, deep) => {
      if (announced || !root || !document.documentElement) return;
      const visible = (el) => el.matches(LOGIN) && shown(el);
      if ((root.nodeType === 1 && visible(root)) ||
          Array.prototype.some.call(root.querySelectorAll(LOGIN), shown) ||
          (deep && queryAll(root, LOGIN).some(shown)) ||
          (root.shadowRoot && queryAll(root.shadowRoot, LOGIN).some(shown))) {
        announced = true;
        send({ kind: "form" });
      }
    };
    const TEXTUAL = ["text", "email", "tel", ""];
    const USER_HINT = /(user|login|email|e-mail|mail|phone|tel|account|логин|почт|телефон)/i;
    const notSearch = (el) => {
      if (el.readOnly) return false;
      if ((el.getAttribute("role") || "").toLowerCase() === "searchbox") return false;
      const hint = ((el.name || "") + " " + (el.id || "")).toLowerCase();
      return !/(^|[\s_-])(search|query|q)($|[\s_-])/.test(hint);
    };
    let lastUser = "";
    const rememberUser = (el) => {
      if (!el || el.tagName !== "INPUT" || !el.value) return;
      const type = (el.getAttribute("type") || "").toLowerCase();
      if (TEXTUAL.indexOf(type) < 0 || !notSearch(el)) return;
      const ac = (el.getAttribute("autocomplete") || "").toLowerCase();
      const hint = (el.name || "") + " " + (el.id || "") + " " + (el.placeholder || "");
      if (type === "email" || ac.indexOf("username") >= 0 || ac.indexOf("email") >= 0 || USER_HINT.test(hint)) {
        lastUser = el.value;
      }
    };
    document.addEventListener("change", (e) => rememberUser(targetOf(e)), true);
    document.addEventListener("focusout", (e) => rememberUser(targetOf(e)), true);
    const userField = (pw) => {
      const scope = pw.form || (typeof pw.getRootNode === "function" ? pw.getRootNode() : null) || document;
      const named = queryAll(scope, "input[autocomplete~=username],input[autocomplete~=email],input[type=email]").find((el) => el.value && shown(el));
      if (named) return named;
      const inputs = queryAll(scope, "input");
      for (let i = inputs.indexOf(pw) - 1; i >= 0; i--) {
        const el = inputs[i];
        if (TEXTUAL.indexOf((el.getAttribute("type") || "").toLowerCase()) >= 0 && el.value && shown(el) && notSearch(el)) return el;
      }
      if (scope !== document) {
        const fallback = queryAll(document, "input[autocomplete~=username],input[autocomplete~=email],input[type=email]").find((el) => el.value && shown(el));
        if (fallback) return fallback;
      }
      return null;
    };
    let lastSent = "";
    const capture = (scope) => {
      if (!CAPTURE) return;
      const root = scope || document;
      const named = queryAll(root, "input[autocomplete~=username],input[autocomplete~=email],input[type=email]").find((el) => el.value && shown(el));
      if (named) lastUser = named.value;
      const filled = passwords(root).filter((el) => el.value);
      if (!filled.length) return;
      // A form to change the password (old, new, repeated): the new one.
      let pw = filled[0];
      if (filled.length >= 3) pw = filled[1];
      else if (filled.length === 2 && filled[0].value !== filled[1].value) pw = filled[1];
      const user = userField(filled[0]);
      const username = user ? user.value : lastUser;
      const key = username + "\u0000" + pw.value;
      if (key === lastSent) return;
      lastSent = key;
      send({ kind: "submit", username, password: pw.value });
    };
    const SIGN_IN = /(log ?in|sign ?in|log ?on|continue|next|submit|войти|вход|далее|продолжить|увійти|вхід|далі|продовжити)/i;
    document.addEventListener("submit", (e) => capture(targetOf(e)), true);
    document.addEventListener("click", (e) => {
      const origin = targetOf(e);
      const t = origin && origin.closest ? origin.closest("button,input[type=submit],input[type=image],[role=button],a") : null;
      if (!t) return;
      const type = (t.getAttribute("type") || "").toLowerCase();
      const form = t.form || t.closest("form");
      const submits = (t.tagName === "BUTTON" && form && (type === "" || type === "submit")) || type === "submit" || type === "image";
      if (submits || SIGN_IN.test((t.textContent || t.value || t.getAttribute("aria-label") || "").slice(0, 60))) capture(form || document);
    }, true);
    document.addEventListener("keydown", (e) => {
      const el = targetOf(e);
      if (e.key === "Enter" && el && el.tagName === "INPUT") {
        rememberUser(el);
        // An Enter in a search box or chat must not enumerate every
        // element on the page looking for unrelated shadow trees.
        const root = el.form || el.getRootNode();
        if (el.form || root.querySelector("input[type=password]")) capture(root);
      }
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
      const el = targetOf(e);
      if (el && el.tagName === "INPUT") announce(el.getRootNode(), false);
      if (!offeredNew && isNew(el)) { offeredNew = true; send({ kind: "signup" }); }
    }, true);
    document.addEventListener("DOMContentLoaded", () => {
      announce(document, true);
      if (announced || typeof MutationObserver !== "function") return;
      let due = 0;
      const roots = new Set();
      const seen = new MutationObserver((records) => {
        if (announced) { seen.disconnect(); return; }
        // Coalesce additions, ignoring text edits and removals. Bound
        // retained nodes even if a background tab has throttled timers.
        for (const record of records) {
          if (roots.has(document)) break;
          for (const node of record.addedNodes) {
            if (node.nodeType !== 1) continue;
            roots.add(node);
            if (roots.size > 128) { roots.clear(); roots.add(document); break; }
          }
        }
        if (due || !roots.size) return;
        due = setTimeout(() => {
          due = 0;
          for (const root of roots) {
            if (root.isConnected) announce(root, true);
            if (announced) { seen.disconnect(); break; }
          }
          roots.clear();
        }, 400);
      });
      seen.observe(document.documentElement, { childList: true, subtree: true });
      setTimeout(() => seen.disconnect(), 120000);
    });
  } catch (e) {}
})();"#;

/// The script that fills the sign-in form of the document in the tab with
/// `username` and `password` - only if the document is still on `site`, the
/// site of the page the account was offered to (not the site it was saved
/// for, which may be its "www." or http spelling).
/// It answers "filled", "moved" (another site is on screen) or "no-field".
/// The script holds the password: the caller lets it go right after use.
pub fn fill_script(site: &str, username: &str, password: &Secret) -> String {
    let json = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const site = {site};
  const here = location.protocol + "//" + location.host;
  if (here !== site) return "moved";
  const queryAll = (root, sel, depth) => {{
    const out = [];
    if (!root || (depth || 0) > 8) return out;
    try {{
      const direct = root.querySelectorAll(sel);
      for (let i = 0; i < direct.length; i++) out.push(direct[i]);
      const all = root.querySelectorAll("*");
      for (let i = 0; i < all.length; i++) {{
        if (all[i].shadowRoot) {{
          const inner = queryAll(all[i].shadowRoot, sel, (depth || 0) + 1);
          for (let j = 0; j < inner.length; j++) out.push(inner[j]);
        }}
      }}
    }} catch (_) {{}}
    return out;
  }};
  const shown = (el) => !!el && !el.disabled && !el.readOnly && (el.offsetWidth > 0 || el.offsetHeight > 0 || el.getClientRects().length > 0);
  const pws = queryAll(document, "input[type=password]").filter(shown);
  const set = (el, value) => {{
    const proto = Object.getPrototypeOf(el);
    const desc = Object.getOwnPropertyDescriptor(proto, "value") || Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value");
    el.focus();
    if (desc && desc.set) desc.set.call(el, value); else el.value = value;
    try {{
      el.dispatchEvent(new InputEvent("input", {{ bubbles: true, composed: true, inputType: "insertText", data: value }}));
    }} catch (_) {{
      el.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
    }}
    el.dispatchEvent(new Event("change", {{ bubbles: true, composed: true }}));
  }};
  const TEXTUAL = ["text", "email", "tel", ""];
  const notSearch = (el) => {{
    if ((el.getAttribute("role") || "").toLowerCase() === "searchbox") return false;
    const hint = ((el.name || "") + " " + (el.id || "")).toLowerCase();
    return !/(^|[\s_-])(search|query|q)($|[\s_-])/.test(hint);
  }};
  const userFor = (pw) => {{
    const scope = (pw && (pw.form || (typeof pw.getRootNode === "function" ? pw.getRootNode() : null))) || document;
    const named = queryAll(scope, "input[autocomplete~=username],input[autocomplete~=email],input[type=email]").find(shown);
    if (named) return named;
    const inputs = queryAll(scope, "input");
    const start = pw ? inputs.indexOf(pw) - 1 : inputs.length - 1;
    for (let i = start; i >= 0; i--) {{
      const el = inputs[i];
      if (TEXTUAL.indexOf((el.getAttribute("type") || "").toLowerCase()) >= 0 && shown(el) && notSearch(el)) return el;
    }}
    if (scope !== document) {{
      const fallback = queryAll(document, "input[autocomplete~=username],input[autocomplete~=email],input[type=email]").find(shown);
      if (fallback) return fallback;
    }}
    return null;
  }};
  const username = {username};
  const password = {password};
  const pw = pws[0] || null;
  const user = userFor(pw);
  if (!pw && !user) return "no-field";
  if (user && username) set(user, username);
  if (pw) set(pw, password);
  if (pw) pw.focus();
  return pw ? "filled" : "user-only";
}})()"#,
        site = json(site),
        username = json(username),
        password = json(password.expose()),
    )
}

/// The characters a suggested password is made of: letters and digits
/// that cannot be taken for one another (no 0/O, 1/l/I), and symbols that
/// sites accept almost everywhere.
const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGITS: &[u8] = b"23456789";
const SYMBOLS: &[u8] = b"-_.!?";
/// The length of a suggested password: about 95 bits.
pub const SUGGESTED_LENGTH: usize = 18;

/// A strong random password, with at least one character of each kind (many
/// sites require it), from the operating system's random source.
pub fn suggest_password() -> Option<Secret> {
    suggest_password_with(|bytes| getrandom::fill(bytes).is_ok())
}

fn suggest_password_with(mut fill: impl FnMut(&mut [u8]) -> bool) -> Option<Secret> {
    let all: Vec<u8> = [LOWER, UPPER, DIGITS, SYMBOLS].concat();
    // An unbiased index below `len`, from random bytes.
    let mut pick = |len: usize| -> Option<usize> {
        let limit = 256 - (256 % len);
        loop {
            let mut byte = [0u8; 1];
            if !fill(&mut byte) {
                return None;
            }
            if (byte[0] as usize) < limit {
                return Some(byte[0] as usize % len);
            }
        }
    };
    let mut chars = zeroize::Zeroizing::new(Vec::with_capacity(SUGGESTED_LENGTH));
    for set in [LOWER, UPPER, DIGITS, SYMBOLS] {
        chars.push(set[pick(set.len())?]);
    }
    while chars.len() < SUGGESTED_LENGTH {
        chars.push(all[pick(all.len())?]);
    }
    // Shuffled, so that the required kinds are not always first.
    for i in (1..chars.len()).rev() {
        let j = pick(i + 1)?;
        chars.swap(i, j);
    }
    Some(Secret::new(String::from_utf8_lossy(&chars).into_owned()))
}

/// Local password strength score (`0` = very weak, `4` = strong) computed
/// strictly in Rust without sending the secret anywhere.
pub fn strength_score(password: &str) -> u8 {
    let len = password.chars().count();
    if len == 0 {
        return 0;
    }
    let mut classes = 0u8;
    if password.chars().any(|c| c.is_ascii_lowercase()) {
        classes += 1;
    }
    if password.chars().any(|c| c.is_ascii_uppercase()) {
        classes += 1;
    }
    if password.chars().any(|c| c.is_ascii_digit()) {
        classes += 1;
    }
    if password
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !c.is_whitespace())
    {
        classes += 1;
    }
    let mut score = 0u8;
    if len >= 8 {
        score += 1;
    }
    if len >= 12 {
        score += 1;
    }
    if classes >= 3 {
        score += 1;
    }
    if classes == 4 && len >= 14 {
        score += 1;
    }
    // Single-character or tiny repetition stays weak.
    let mut distinct = std::collections::HashSet::new();
    for ch in password.chars().take(64) {
        distinct.insert(ch);
    }
    if distinct.len() <= 3 {
        score = score.min(1);
    }
    score.min(4)
}

/// The script that puts `password` into every empty field for a new
/// password of the document in the tab (the new one and its repetition),
/// only if the document is still on `site`. It answers "filled", "moved"
/// or "no-field".
pub fn fill_new_password_script(site: &str, password: &Secret) -> String {
    let json = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const site = {site};
  if (location.protocol + "//" + location.host !== site) return "moved";
  const queryAll = (root, sel, depth) => {{
    const out = [];
    if (!root || (depth || 0) > 8) return out;
    try {{
      const direct = root.querySelectorAll(sel);
      for (let i = 0; i < direct.length; i++) out.push(direct[i]);
      const all = root.querySelectorAll("*");
      for (let i = 0; i < all.length; i++) {{
        if (all[i].shadowRoot) {{
          const inner = queryAll(all[i].shadowRoot, sel, (depth || 0) + 1);
          for (let j = 0; j < inner.length; j++) out.push(inner[j]);
        }}
      }}
    }} catch (_) {{}}
    return out;
  }};
  let active = document.activeElement;
  for (let d = 0; d < 8 && active && active.shadowRoot && active.shadowRoot.activeElement; d++) {{
    active = active.shadowRoot.activeElement;
  }}
  const shown = (el) => !!el && !el.disabled && !el.readOnly && (el.offsetWidth > 0 || el.offsetHeight > 0 || el.getClientRects().length > 0);
  const all = queryAll(document, "input[type=password]").filter(shown);
  const marked = all.filter((el) => (el.getAttribute("autocomplete") || "").toLowerCase().indexOf("new-password") >= 0);
  const focused = active && all.indexOf(active) >= 0 ? active : null;
  let targets = marked;
  if (!targets.length) {{
    const scope = (focused && focused.form) || document;
    targets = all.filter((el) => (scope === document || el.form === scope) && !el.value).slice(-2);
  }}
  targets = targets.filter((el) => !el.value || el === focused);
  if (!targets.length) return "no-field";
  const password = {password};
  for (const el of targets) {{
    const proto = Object.getPrototypeOf(el);
    const desc = Object.getOwnPropertyDescriptor(proto, "value") || Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value");
    if (desc && desc.set) desc.set.call(el, password); else el.value = password;
    try {{
      el.dispatchEvent(new InputEvent("input", {{ bubbles: true, composed: true, inputType: "insertText", data: password }}));
    }} catch (_) {{
      el.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
    }}
    el.dispatchEvent(new Event("change", {{ bubbles: true, composed: true }}));
  }}
  return "filled";
}})()"#,
        site = json(site),
        password = json(password.expose()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_page_scripts_messages_are_read() {
        assert_eq!(
            parse(r#"{"velocity_login":{"kind":"form"}}"#),
            Some(LoginMessage::Form)
        );
        let submitted =
            parse(r#"{"velocity_login":{"kind":"submit","username":" alice ","password":"pw"}}"#);
        assert_eq!(
            submitted,
            Some(LoginMessage::Submitted {
                username: "alice".into(),
                password: Secret::new("pw")
            })
        );
        // Not ours, or not well formed.
        assert!(!is_login_message(r#"{"cmd":"tabs.close"}"#));
        assert_eq!(parse(r#"{"cmd":"tabs.close"}"#), None);
        assert_eq!(parse(r#"{"velocity_login":{"kind":"other"}}"#), None);
        assert_eq!(
            parse(r#"{"velocity_login":{"kind":"submit","username":"a","password":""}}"#),
            None
        );
        let long = format!(
            r#"{{"velocity_login":{{"kind":"submit","username":"a","password":"{}"}}}}"#,
            "x".repeat(MAX_MESSAGE_BYTES)
        );
        assert_eq!(parse(&long), None);
        assert_eq!(
            parse(r#"{"velocity_login":{"kind":"submit","username":"a\nb","password":"p"}}"#),
            None
        );
    }

    #[test]
    fn the_message_debug_output_hides_the_password() {
        let message = parse(
            r#"{"velocity_login":{"kind":"submit","username":"alice","password":"hunter2"}}"#,
        )
        .unwrap();
        assert!(!format!("{message:?}").contains("hunter2"));
    }

    #[test]
    fn a_page_is_offered_its_own_site_and_its_www_and_http_spellings() {
        assert_eq!(
            candidate_sites("https://example.com"),
            vec![
                "https://example.com",
                "https://www.example.com",
                "http://example.com",
                "http://www.example.com"
            ]
        );
        assert_eq!(
            candidate_sites("https://www.example.com"),
            vec![
                "https://www.example.com",
                "https://example.com",
                "http://www.example.com",
                "http://example.com"
            ]
        );
        // An http page is never offered what was saved for https.
        assert_eq!(
            candidate_sites("http://example.com"),
            vec!["http://example.com", "http://www.example.com"]
        );
        assert_eq!(
            candidate_sites("https://localhost:8443"),
            vec!["https://localhost:8443"]
        );
        assert_eq!(
            candidate_sites("https://10.0.0.1"),
            vec!["https://10.0.0.1", "http://10.0.0.1"]
        );
        assert!(candidate_sites("not a url").is_empty());
    }

    #[test]
    fn the_site_of_a_page_is_its_scheme_host_and_port() {
        assert_eq!(
            site_of("https://Example.com/login?next=/").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            site_of("http://example.com:8080/a").as_deref(),
            Some("http://example.com:8080")
        );
        assert_eq!(site_of("velocity://settings"), None);
    }

    #[test]
    fn the_fill_script_carries_the_values_as_json_strings() {
        let script = fill_script(
            "https://example.com",
            "al\"ice</script>",
            &Secret::new("p\\w\"\u{2028}"),
        );
        assert!(script.contains(r#"const site = "https://example.com";"#));
        assert!(script.contains(r#"const username = "al\"ice</script>";"#));
        assert!(script.contains(r#"const password = "p\\w\"#));
    }

    #[test]
    fn a_suggested_password_is_long_and_has_every_kind_of_character() {
        for _ in 0..200 {
            let password = suggest_password().unwrap();
            let text = password.expose();
            assert_eq!(text.len(), SUGGESTED_LENGTH);
            for set in [LOWER, UPPER, DIGITS, SYMBOLS] {
                assert!(text.bytes().any(|b| set.contains(&b)), "{set:?}");
            }
            assert!(!text.contains(['0', 'O', '1', 'l', 'I']));
        }
        assert_ne!(suggest_password(), suggest_password());
        // No random source, no password.
        assert_eq!(suggest_password_with(|_| false), None);
    }

    #[test]
    fn a_signup_field_is_reported() {
        assert_eq!(
            parse(r#"{"velocity_login":{"kind":"signup"}}"#),
            Some(LoginMessage::Signup)
        );
        assert!(
            fill_new_password_script("https://a.example", &Secret::new("x\"y"))
                .contains(r#"const password = "x\"y";"#)
        );
    }

    #[test]
    fn the_page_script_captures_only_when_asked() {
        assert!(page_script(true).contains("const CAPTURE = true;"));
        assert!(page_script(false).contains("const CAPTURE = false;"));
        assert!(!page_script(true).contains("__CAPTURE__"));
    }

    #[test]
    fn the_page_script_uses_window_ipc_lazily_with_webview_fallback() {
        let script = page_script(true);
        assert!(script.contains("window.ipc"));
        assert!(script.contains("window.chrome.webview"));
        assert!(!script.contains("if (!wv || typeof wv.postMessage !== \"function\") return;"));
    }

    #[test]
    fn candidate_sites_strips_trailing_dot_and_never_offers_https_to_http() {
        assert_eq!(
            candidate_sites("https://www.example.com."),
            vec![
                "https://www.example.com",
                "https://example.com",
                "http://www.example.com",
                "http://example.com",
            ]
        );
        assert_eq!(
            candidate_sites("http://example.com."),
            vec!["http://example.com", "http://www.example.com"]
        );
    }

    #[test]
    fn scripts_support_two_step_logins_and_input_events() {
        let page = page_script(true);
        assert!(page.contains("input[autocomplete~=username]"));
        assert!(page.contains("lastUser"));
        assert!(page.contains("shadowRoot"));
        assert!(page.contains("composedPath"));
        assert!(page.contains("focusout"));
        let fill = fill_script("https://example.com", "alice", &Secret::new("pw"));
        assert!(fill.contains("new InputEvent("));
        assert!(fill.contains("composed: true"));
        assert!(fill.contains("shadowRoot"));
        let new_pw = fill_new_password_script("https://example.com", &Secret::new("pw"));
        assert!(new_pw.contains("new InputEvent("));
        assert!(new_pw.contains("composed: true"));
        assert!(new_pw.contains("shadowRoot.activeElement"));
    }

    #[test]
    fn strength_score_rates_weak_and_generated_passwords() {
        assert_eq!(strength_score(""), 0);
        assert!(strength_score("123456") <= 1);
        assert!(strength_score("aaaaaaaaaaaa") <= 1);
        assert!(strength_score("Password123") >= 2);
        let generated = suggest_password().unwrap();
        assert_eq!(strength_score(generated.expose()), 4);
    }
}
