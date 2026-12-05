//! `window.ipc.postMessage` on Servo: how a document of a view talks to the
//! browser, as it does in the WebView2 browser.
//!
//! Servo has no message channel from a page to its embedder; a `prompt()`
//! reaches the embedder, synchronously, with the view it came from. The
//! bridge script below - run in every document before the page's own
//! scripts, kept to the top document of the view - sends each message as a
//! prompt carrying a mark, the view's secret, the address of the document
//! as it was when the document started, and the message. The browser
//! answers such a prompt at once (nobody sees it) and decides about the
//! message as for WebView2 (`ContentShared::accept_message`): the address
//! is the sender's, the secret says the prompt came through the bridge.
//!
//! Why this holds: the secret and the saved `prompt` live in the bridge's
//! closure, which a page's scripts cannot read (a function's source shows
//! names, not values, and the secret is not in `postMessage`'s source); the
//! address is read before any script of the page runs; frames get no
//! bridge, so a frame of another site cannot speak for the page around it.
//! What the browser does with a message is decided by the address, as with
//! WebView2: a web page can send only what a web page may.

use servo::JSValue;

/// What a bridge prompt's message starts with.
pub const MARK: &str = "\u{1}velocity-ipc";

/// A secret for a view's bridge: 128 random bits, as hex.
pub fn new_secret() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No randomness: no secret anyone could guess either - the bridge
        // of this view takes nothing.
        return String::new();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The bridge script for a view with `secret`.
pub fn script(secret: &str) -> String {
    let secret = serde_json::to_string(secret).unwrap_or_else(|_| "\"\"".into());
    let mark = serde_json::to_string(MARK).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  if (window !== window.top || !{secret}) return;
  const send = window.prompt.bind(window);
  const head = {mark} + "\n" + {secret} + "\n" + String(location.href) + "\n";
  const ipc = Object.freeze({{
    postMessage(message) {{ send(head + String(message)); }},
  }});
  Object.defineProperty(window, "ipc", {{ value: ipc, writable: false, configurable: false }});
}})();"#
    )
}

/// A message the bridge sent: the document's address and the message.
#[derive(Debug, PartialEq)]
pub struct Message {
    pub source_url: String,
    pub body: String,
}

/// Reads a prompt's text as a bridge message of the view with `secret`.
/// `None`: not the bridge's (a page's own prompt), or a wrong secret.
pub fn read(prompt: &str, secret: &str) -> Option<Message> {
    let mut parts = prompt.splitn(4, '\n');
    if parts.next()? != MARK {
        return None;
    }
    let given = parts.next()?;
    if secret.is_empty() || !constant_time_eq(given.as_bytes(), secret.as_bytes()) {
        return None;
    }
    let source_url = parts.next()?.to_string();
    let body = parts.next()?.to_string();
    Some(Message { source_url, body })
}

/// Is this prompt meant to be the bridge's (whatever its secret)? Such a
/// prompt is never shown to the user.
pub fn is_bridge_prompt(prompt: &str) -> bool {
    prompt.starts_with(MARK)
}

/// Is `given` the view's `secret`? (In constant time.)
pub fn same_secret(given: &str, secret: &str) -> bool {
    constant_time_eq(given.as_bytes(), secret.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A number as `JSON.stringify` writes it: a whole number without a
/// fraction (`1`, not `1.0`), and `null` for what JSON has no number for.
fn number(value: f64) -> serde_json::Value {
    // Whole numbers JSON readers take as integers exactly (2^53).
    const EXACT: f64 = 9_007_199_254_740_992.0;
    if value.fract() == 0.0 && value.abs() <= EXACT {
        // -0 is written as 0, as `JSON.stringify` does.
        return serde_json::Value::from(value as i64);
    }
    serde_json::Number::from_f64(value)
        .map(serde_json::Value::Number)
        .unwrap_or(serde_json::Value::Null)
}

/// A script's result as JSON, as WebView2 hands it over.
pub fn to_json(value: &JSValue) -> serde_json::Value {
    match value {
        JSValue::Undefined | JSValue::Null => serde_json::Value::Null,
        JSValue::Boolean(value) => serde_json::Value::Bool(*value),
        JSValue::Number(value) => number(*value),
        JSValue::String(value) => serde_json::Value::String(value.clone()),
        // Nodes and windows have no JSON of their own: `{}`, as
        // `JSON.stringify` gives for them.
        JSValue::Element(_) | JSValue::ShadowRoot(_) | JSValue::Frame(_) | JSValue::Window(_) => {
            serde_json::Value::Object(Default::default())
        }
        JSValue::Array(items) => serde_json::Value::Array(items.iter().map(to_json).collect()),
        JSValue::Object(entries) => serde_json::Value::Object(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), to_json(value)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_of_the_bridge_is_read_with_its_secret_only() {
        let secret = new_secret();
        assert_eq!(secret.len(), 32);
        let prompt = format!(
            "{MARK}\n{secret}\nvelocity-ui://localhost/chrome.html\n{{\"cmd\":\"x\"}}\nmore"
        );
        assert_eq!(
            read(&prompt, &secret),
            Some(Message {
                source_url: "velocity-ui://localhost/chrome.html".into(),
                body: "{\"cmd\":\"x\"}\nmore".into(),
            })
        );
        assert!(is_bridge_prompt(&prompt));
        // Another view's secret, none, or a page's own prompt.
        assert_eq!(read(&prompt, &new_secret()), None);
        assert_eq!(read(&prompt, ""), None);
        assert_eq!(read("What is your name?", &secret), None);
        assert!(!is_bridge_prompt("What is your name?"));
        let forged = format!("{MARK}\nguess\nvelocity-ui://localhost/chrome.html\n{{}}");
        assert_eq!(read(&forged, &secret), None);
    }

    #[test]
    fn the_script_keeps_the_secret_out_of_the_function_a_page_can_read() {
        let secret = "0123456789abcdef0123456789abcdef";
        let script = script(secret);
        let function = script
            .split("postMessage(message)")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap();
        assert!(!function.contains(secret));
        assert!(script.contains("window !== window.top"));
    }

    #[test]
    fn script_results_are_json_as_with_webview2() {
        let value = JSValue::Array(vec![
            JSValue::Number(1.5),
            JSValue::String("a".into()),
            JSValue::Undefined,
            JSValue::Boolean(true),
        ]);
        assert_eq!(to_json(&value).to_string(), r#"[1.5,"a",null,true]"#);
        assert_eq!(to_json(&JSValue::Number(f64::NAN)).to_string(), "null");
        assert_eq!(to_json(&JSValue::Number(f64::INFINITY)).to_string(), "null");
    }

    #[test]
    fn whole_numbers_are_written_as_json_stringify_writes_them() {
        let number = |value: f64| to_json(&JSValue::Number(value)).to_string();
        assert_eq!(number(3.0), "3");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(-12.0), "-12");
        assert_eq!(number(0.25), "0.25");
        assert_eq!(to_json(&JSValue::Number(2.0)).as_u64(), Some(2));
    }
}
