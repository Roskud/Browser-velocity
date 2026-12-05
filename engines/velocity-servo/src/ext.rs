//! Extensions on Servo: the engine's side of the browser's runtime
//! (docs/SERVO-EXTENSIONS.md). The runtime's host (`velocity_browser::
//! extensions::runtime::host`, shared through `runtime::shared`) decides;
//! this layer carries:
//!
//! - **the parts' bridge.** Every view that may hold a part of an extension
//!   (a tab, an extension's window, a background) gets, before its page's
//!   scripts, a transport with the view's own secret: a message goes to the
//!   browser as a prompt with a mark, the secret, the part and the address
//!   the document had when it started, and is answered into the page through
//!   a function that takes the secret. Who sent it is the view and the part
//!   the secret belongs to, never what the message says.
//! - **an extension's pages** (its background, its popup, a page of its in a
//!   tab) ask for their data with one prompt, answered at once with the
//!   extension's id, manifest, messages and permissions - JSON, not code, so
//!   that its pages' policy (no `eval`) is not in the way - and `api.js`
//!   gives them `chrome`.
//! - **content scripts**, put into a tab's top document by the engine
//!   (`evaluate_javascript`, which the page's policy does not stop), each
//!   extension's with a `chrome` of its own, run at their `run_at`. Servo
//!   has no isolated worlds: they share the page's (the runtime gives them
//!   no storage for that reason), and frames get none.
//! - **backgrounds**: a view of the extension's background page, shown
//!   nowhere.
//!
//! What the host asks of the engine ([`Io`]) is kept until the engine's next
//! turn, and done there: the host must not be called back while it asks.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;
use velocity_browser::extensions::runtime::content_scripts::{Injection, RunAt};
use velocity_browser::extensions::runtime::execute::Execution;
use velocity_browser::extensions::runtime::host::PartIo;
use velocity_browser::extensions::runtime::messaging::Endpoint;
use velocity_browser::extensions::runtime::shared;

use crate::bridge;

/// The mark of a part's prompt.
pub const MARK: &str = "\u{1}velocity-ext";

/// The part of a page of the extension's own (its background, a window, a
/// tab of its).
pub const PAGE_PART: &str = "page";

/// The part of one extension's content scripts in a page.
pub fn content_part(extension: &str) -> String {
    format!("cs:{extension}")
}

/// The transport of a view whose secret is `secret`, for its top document.
pub fn transport_script(secret: &str) -> String {
    let secret = serde_json::to_string(secret).unwrap_or_else(|_| "\"\"".into());
    let mark = serde_json::to_string(MARK).unwrap_or_else(|_| "\"\"".into());
    let page_part = serde_json::to_string(PAGE_PART).unwrap_or_default();
    format!(
        r#"(() => {{
  if (window !== window.top || !{secret}) return;
  const send = window.prompt.bind(window);
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const head = {mark} + "\n" + {secret} + "\n";
  const page = String(location.href);
  const handlers = new Map();
  const channel = (part) => Object.freeze({{
    send(message) {{ send(head + part + "\n" + page + "\n" + stringify(message)); }},
    onMessage(fn) {{ handlers.set(part, fn); }},
  }});
  Object.defineProperty(window, "__velocityExtDeliver", {{
    value: (key, part, message) => {{
      if (key !== {secret}) return;
      const fn = handlers.get(part);
      if (fn) fn(message);
    }},
    writable: false,
    configurable: false,
  }});
  Object.defineProperty(window, "__velocityExtChannel", {{
    value: (key, part) => (key === {secret} ? channel(String(part)) : null),
    writable: false,
    configurable: false,
  }});
  // A new document: the parts of the one before are gone.
  try {{
    send(head + {page_part} + "\n" + page + "\n" + stringify({{ type: "document" }}));
  }} catch (error) {{}}
  // The steps of the document for `webNavigation` go by the console, which
  // does not hold the page up as a prompt does (a page that asks for a
  // prompt waits for the browser's answer): the DOM ready, and the address
  // the page changes itself.
  const log = console.debug.bind(console);
  const note = (message) => {{
    try {{
      log(head + {page_part} + "\n" + String(location.href) + "\n" + stringify(message));
    }} catch (error) {{}}
  }};
  document.addEventListener("DOMContentLoaded", () => note({{ type: "nav", step: "dom", url: String(location.href) }}), {{ once: true }});
  for (const name of ["pushState", "replaceState"]) {{
    const original = history[name];
    history[name] = function (...args) {{
      const result = original.apply(this, args);
      note({{ type: "nav", step: "history", url: String(location.href) }});
      return result;
    }};
  }}
  window.addEventListener("hashchange", () => note({{ type: "nav", step: "fragment", url: String(location.href) }}));
  if (location.protocol !== "chrome-extension:") return;
  let data = null;
  try {{
    data = parse(send(head + {page_part} + "\n" + page + "\n" + stringify({{ type: "setup" }})));
  }} catch (error) {{}}
  if (!data || !data.id) return;
  window.__velocityExtensionId = data.id;
  window.__velocityExtensionManifest = data.manifest;
  window.__velocityExtensionMessages = data.messages;
  window.__velocityUiLanguage = data.ui;
  window.__velocityExtensionPermissions = data.permissions;
  window.__velocityExtensionTransport = channel({page_part});
}})();"#
    )
}

/// Is this prompt a part's (whatever its secret)? Never shown.
pub fn is_part_prompt(prompt: &str) -> bool {
    prompt.starts_with(MARK)
}

/// A part's message.
#[derive(Debug, PartialEq)]
pub struct Said {
    /// [`PAGE_PART`], or [`content_part`] of an extension.
    pub part: String,
    /// The address its document had when it started.
    pub page: String,
    pub message: Value,
}

/// Reads a part's prompt of the view with `secret`.
pub fn read(prompt: &str, secret: &str) -> Option<Said> {
    let mut parts = prompt.splitn(5, '\n');
    if parts.next()? != MARK {
        return None;
    }
    if secret.is_empty() || !bridge::same_secret(parts.next()?, secret) {
        return None;
    }
    let part = parts.next()?.to_string();
    let page = parts.next()?.to_string();
    let message = serde_json::from_str(parts.next()?).ok()?;
    Some(Said {
        part,
        page,
        message,
    })
}

/// Is this a page's request for its data?
pub fn is_setup(said: &Said) -> bool {
    said.part == PAGE_PART && said.message.get("type").and_then(Value::as_str) == Some("setup")
}

/// A document's step for `webNavigation` (`{"type": "nav"}`): the step
/// and the address it was at.
pub fn navigation_step(
    said: &Said,
) -> Option<(
    velocity_browser::extensions::runtime::web_navigation::Step,
    String,
)> {
    use velocity_browser::extensions::runtime::web_navigation::Step;
    if said.part != PAGE_PART || said.message.get("type").and_then(Value::as_str) != Some("nav") {
        return None;
    }
    let url = said.message.get("url").and_then(Value::as_str)?.to_string();
    let step = match said.message.get("step").and_then(Value::as_str)? {
        "dom" => Step::DomContentLoaded,
        "history" => Step::HistoryStateUpdated,
        "fragment" => Step::ReferenceFragmentUpdated,
        _ => return None,
    };
    Some((step, url))
}

/// The script that runs an extension's function (`scripting.executeScript`)
/// in a tab's page and reports its result - a promise's once it settles -
/// through the extension's content-script channel there.
pub fn function_script(
    secret: &str,
    extension: &str,
    token: u64,
    source: &str,
    args: &[Value],
) -> String {
    let key = serde_json::to_string(secret).unwrap_or_default();
    let part = serde_json::to_string(&content_part(extension)).unwrap_or_default();
    let args = serde_json::to_string(args).unwrap_or_else(|_| "[]".into());
    format!(
        r#"(() => {{
  const channel = window.__velocityExtChannel && window.__velocityExtChannel({key}, {part});
  if (!channel) return;
  const report = (message) => {{
    try {{ channel.send(message); }}
    catch (error) {{ channel.send({{ type: "executed", token: {token}, error: "The result could not be sent: " + String(error) }}); }}
  }};
  (async () => ({source})(...{args}))().then(
    (result) => report({{ type: "executed", token: {token}, result: result === undefined ? null : result }}),
    (error) => report({{ type: "executed", token: {token}, error: String((error && error.message) || error) }})
  );
}})();"#
    )
}

/// The script that puts `css` into a page, or takes it out again (the
/// first sheet of `extension`'s with that text, as Chrome's `removeCSS`).
pub fn css_script(extension: &str, css: &str, remove: bool) -> String {
    let owner = serde_json::to_string(extension).unwrap_or_default();
    let css = serde_json::to_string(css).unwrap_or_default();
    format!(
        r#"(() => {{
  const css = {css};
  if ({remove}) {{
    for (const sheet of document.querySelectorAll("style[data-velocity-extension]")) {{
      if (sheet.dataset.velocityExtension === {owner} && sheet.textContent === css) {{ sheet.remove(); break; }}
    }}
    return;
  }}
  const sheet = document.createElement("style");
  sheet.dataset.velocityExtension = {owner};
  sheet.textContent = css;
  (document.head || document.documentElement).appendChild(sheet);
}})();"#
    )
}

/// Is this a new document's word that it started (before any part of it)?
pub fn is_new_document(said: &Said) -> bool {
    said.part == PAGE_PART && said.message.get("type").and_then(Value::as_str) == Some("document")
}

/// The script that hands `message` to `part` in a view with `secret`.
pub fn deliver_script(secret: &str, part: &str, message: &Value) -> String {
    let secret = serde_json::to_string(secret).unwrap_or_default();
    let part = serde_json::to_string(part).unwrap_or_default();
    format!(
        "window.__velocityExtDeliver && window.__velocityExtDeliver({secret}, {part}, {message});"
    )
}

/// The script that puts one extension's content scripts into a page: its
/// `chrome` (on an object of its own, over the view's channel for it),
/// its style sheets, and its scripts, at their `run_at`. `files`: the
/// scripts' and the sheets' text, in the manifest's order.
pub fn content_script(
    secret: &str,
    extension: &str,
    address: &str,
    data: &Value,
    injection: &Injection,
    scripts: &[String],
    sheets: &[String],
) -> String {
    let key = serde_json::to_string(secret).unwrap_or_default();
    // The document they are for: run in the view later, the script may meet
    // the document before or the one after (another page, perhaps one the
    // extension may not see), and then does nothing.
    let address =
        serde_json::to_string(address.split('#').next().unwrap_or_default()).unwrap_or_default();
    let part = serde_json::to_string(&content_part(extension)).unwrap_or_default();
    let css = serde_json::to_string(&sheets.join("\n")).unwrap_or_default();
    let code = scripts.join("\n;\n");
    // `api.js` puts `chrome` on the global object it is given: here, an
    // object of this extension's.
    let api = shared::API_SCRIPT.replace(
        "})(globalThis, globalThis.__velocityExtensionTransport);",
        "})(scope, scope.__velocityExtensionTransport);",
    );
    let globals = shared::globals_script("scope", data);
    let run = if injection.main_world {
        // The page's own world, as asked: no `chrome` there.
        format!("const run = () => {{\n{code}\n}};")
    } else {
        format!(
            "const run = () => {{ (function (chrome, browser) {{\n{code}\n}}).call(window, scope.chrome, scope.browser); }};"
        )
    };
    let when = match injection.run_at {
        RunAt::DocumentStart => "run();",
        RunAt::DocumentEnd => {
            "if (document.readyState === \"loading\") document.addEventListener(\"DOMContentLoaded\", run, { once: true }); else run();"
        }
        RunAt::DocumentIdle => {
            "if (document.readyState === \"complete\") run(); else window.addEventListener(\"load\", run, { once: true });"
        }
    };
    format!(
        r#"(() => {{
  if (String(location.href).split('#')[0] !== {address}) return;
  const channel = window.__velocityExtChannel && window.__velocityExtChannel({key}, {part});
  if (!channel) return;
  const scope = {{ __velocityExtensionTransport: channel }};
  {globals}
  {api}
  const css = {css};
  if (css) {{
    const style = document.createElement("style");
    style.textContent = css;
    (document.head || document.documentElement).appendChild(style);
  }}
  {run}
  {when}
}})();"#
    )
}

/// What the host asked of the engine, until its next turn.
#[derive(Default)]
pub struct Asked {
    pub deliver: Vec<(Endpoint, Value)>,
    pub start: Vec<(String, String)>,
    pub stop: Vec<String>,
    /// Pages of extensions kept hidden for `chrome.offscreen`: (extension,
    /// address), and the extensions whose page goes.
    pub offscreen: Vec<(String, String)>,
    pub offscreen_stop: Vec<String>,
    /// Offscreen documents that could not be made yet (no window or no
    /// route), asked again at the next turn.
    pub offscreen_later: Vec<(String, String)>,
    /// (tab, frame, the address of the document they are for, injections)
    pub inject: Vec<(u64, u64, String, Vec<(String, Injection)>)>,
    pub execute: Vec<Execution>,
    /// Code that ran (files, style), to report: by its token.
    pub executed: Vec<(u64, Result<Value, String>)>,
}

impl Asked {
    pub fn is_empty(&self) -> bool {
        self.deliver.is_empty()
            && self.start.is_empty()
            && self.stop.is_empty()
            && self.offscreen.is_empty()
            && self.offscreen_stop.is_empty()
            && self.inject.is_empty()
            && self.execute.is_empty()
            && self.executed.is_empty()
    }
}

/// The engine's side of the host: what it asks is kept, and done at the
/// engine's next turn; the engine's loop is woken for it.
pub struct Io {
    pub asked: Rc<RefCell<Asked>>,
    pub wake: Box<dyn Fn()>,
}

impl PartIo for Io {
    fn deliver(&self, to: &Endpoint, message: &Value) {
        self.asked
            .borrow_mut()
            .deliver
            .push((to.clone(), message.clone()));
        (self.wake)();
    }
    fn start_background(&self, extension: &str, url: &str) {
        self.asked
            .borrow_mut()
            .start
            .push((extension.to_string(), url.to_string()));
        (self.wake)();
    }
    fn stop_background(&self, extension: &str) {
        self.asked.borrow_mut().stop.push(extension.to_string());
        (self.wake)();
    }
    fn start_offscreen(&self, extension: &str, url: &str) -> bool {
        self.asked
            .borrow_mut()
            .offscreen
            .push((extension.to_string(), url.to_string()));
        (self.wake)();
        true
    }
    fn stop_offscreen(&self, extension: &str) {
        self.asked
            .borrow_mut()
            .offscreen_stop
            .push(extension.to_string());
        (self.wake)();
    }
    fn execute(&self, execution: &Execution) {
        self.asked.borrow_mut().execute.push(execution.clone());
        (self.wake)();
    }
    fn inject(&self, tab: u64, frame: u64, address: &str, injections: &[(String, Injection)]) {
        self.asked
            .borrow_mut()
            .inject
            .push((tab, frame, address.to_string(), injections.to_vec()));
        (self.wake)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_part_s_message_is_read_only_with_its_view_s_secret() {
        let prompt = format!(
            "{MARK}\ns\ncs:abc\nhttps://example.com/\n{}",
            json!({"type": "call", "id": 1})
        );
        let said = read(&prompt, "s").unwrap();
        assert_eq!(said.part, "cs:abc");
        assert_eq!(said.page, "https://example.com/");
        assert!(!is_setup(&said));
        assert!(read(&prompt, "t").is_none());
        assert!(is_part_prompt(&prompt));
        let setup =
            format!("{MARK}\ns\npage\nchrome-extension://abc/p.html\n{{\"type\":\"setup\"}}");
        assert!(is_setup(&read(&setup, "s").unwrap()));
    }

    #[test]
    fn a_content_script_gets_a_chrome_of_its_extension_s_own() {
        let injection = Injection {
            js: vec!["c.js".into()],
            css: vec![],
            run_at: RunAt::DocumentIdle,
            main_world: false,
        };
        let script = content_script(
            "s",
            "abc",
            "https://example.com/page#top",
            &json!({"id": "abc"}),
            &injection,
            &["chrome.runtime.sendMessage(1)".into()],
            &[],
        );
        assert!(script.contains("})(scope, scope.__velocityExtensionTransport);"));
        assert!(!script.contains("})(globalThis, globalThis.__velocityExtensionTransport);"));
        assert!(script.contains("__velocityExtChannel(\"s\", \"cs:abc\")"));
        assert!(script.contains("window.addEventListener(\"load\", run"));
        // Only in the document it is for.
        assert!(script.contains(
            "if (String(location.href).split('#')[0] !== \"https://example.com/page\") return;"
        ));
    }

    #[test]
    fn api_js_ends_as_the_content_script_wrapping_expects() {
        assert!(
            shared::API_SCRIPT
                .trim_end()
                .ends_with("})(globalThis, globalThis.__velocityExtensionTransport);")
        );
    }
}
