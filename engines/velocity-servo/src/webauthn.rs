//! WebAuthn (passkeys, security keys) on Servo, which answers
//! `navigator.credentials` with NotSupported (docs/SERVO-WEBAUTHN.md).
//!
//! The page's side is the browser's `webauthn.js`, over a transport put into
//! the top document before the page's scripts: a ceremony goes to the
//! browser as a prompt with a mark, the view's own secret and the address
//! the document had when it started (read before any script of the page's).
//! The browser checks it (`velocity_browser::security::webauthn`: the
//! relying party against that address, the client data written by the
//! browser), asks the system (`velocity_webauthn`, in a thread of its own:
//! the system's window waits for the user), and answers into the page
//! through a function that takes the secret. Only `window.top`: frames get
//! no transport.

use serde_json::{Value, json};

use crate::bridge;

/// The mark of a ceremony's prompt.
pub const MARK: &str = "\u{1}velocity-webauthn";

/// The transport the page's side speaks through, for a view whose secret
/// is `secret`: `__velocityWebAuthnTransport.request(kind, payload)`, and
/// `__velocityWebAuthnDeliver(secret, id, ok, value)` for the answers.
/// Neither can be replaced by the page; an answer without the secret is
/// dropped.
pub fn transport_script(secret: &str) -> String {
    let secret = serde_json::to_string(secret).unwrap_or_else(|_| "\"\"".into());
    let mark = serde_json::to_string(MARK).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  if (window !== window.top || !{secret} || !/^https?:$/.test(location.protocol)) return;
  const send = window.prompt.bind(window);
  const stringify = JSON.stringify;
  const head = {mark} + "\n" + {secret} + "\n" + String(location.href) + "\n";
  const pending = new Map();
  let next = 1;
  const transport = Object.freeze({{
    request(kind, payload) {{
      return new Promise((resolve, reject) => {{
        const id = next++;
        pending.set(id, {{ resolve, reject }});
        send(head + stringify({{ id, kind: String(kind), payload }}));
      }});
    }},
  }});
  Object.defineProperty(window, "__velocityWebAuthnTransport", {{ value: transport, writable: false, configurable: false }});
  Object.defineProperty(window, "__velocityWebAuthnDeliver", {{
    value: (key, id, ok, value) => {{
      if (key !== {secret}) return;
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) entry.resolve(value);
      else entry.reject(value);
    }},
    writable: false,
    configurable: false,
  }});
}})();"#
    )
}

/// A ceremony a page asked for.
#[derive(Debug, PartialEq)]
pub struct Request {
    /// The transport's number for it, which its answer carries.
    pub id: u64,
    /// "create", "get", "cancel" or "available".
    pub kind: String,
    pub payload: Value,
    /// The address the document had when it started.
    pub page: String,
}

/// Is this prompt a ceremony's (whatever its secret)? Such a prompt is
/// never shown to the user.
pub fn is_webauthn_prompt(prompt: &str) -> bool {
    prompt.starts_with(MARK)
}

/// Reads a ceremony's prompt of the view with `secret`; `None` if it is not
/// one, or not with this secret.
pub fn read(prompt: &str, secret: &str) -> Option<Request> {
    let mut parts = prompt.splitn(4, '\n');
    if parts.next()? != MARK {
        return None;
    }
    if secret.is_empty() || !bridge::same_secret(parts.next()?, secret) {
        return None;
    }
    let page = parts.next()?.to_string();
    let message: Value = serde_json::from_str(parts.next()?).ok()?;
    Some(Request {
        id: message.get("id")?.as_u64()?,
        kind: message.get("kind")?.as_str()?.to_string(),
        payload: message.get("payload").cloned().unwrap_or(Value::Null),
        page,
    })
}

/// What a page is answered: a value, or a refusal (a DOM exception's name,
/// and a message).
pub type Answer = Result<Value, (String, String)>;

/// The script that answers ceremony `id` in the page.
pub fn answer_script(secret: &str, id: u64, answer: &Answer) -> String {
    let (ok, value) = match answer {
        Ok(value) => (true, value.clone()),
        Err((name, message)) => (false, json!({ "name": name, "message": message })),
    };
    let secret = serde_json::to_string(secret).unwrap_or_else(|_| "\"\"".into());
    format!(
        "window.__velocityWebAuthnDeliver && window.__velocityWebAuthnDeliver({secret}, {id}, {ok}, {value});"
    )
}

/// Carries out a ceremony a page of `origin` asked for: checked here, then
/// the system's (blocking: call it off the browser's thread). `private`: a
/// private window's (the system keeps no record of it, where it can);
/// `window`: the browser window's handle, for the system's window to be
/// over it (0: none).
pub fn carry_out(request: &Request, origin: &url::Url, private: bool, window: isize) -> Answer {
    use velocity_browser::security::{webauthn, webauthn_response};
    let refused = |refusal: webauthn::Refusal| (refusal.name.to_string(), refusal.message);
    let system = |refusal: webauthn::Refusal| {
        (
            velocity_webauthn::dom_error_name(refusal.name).to_string(),
            refusal.message,
        )
    };
    // Servo's list of public suffixes, with `localhost` a site of its own
    // (its list counts every single name as a suffix), as other browsers
    // take it.
    let is_public_suffix =
        |domain: &str| domain != "localhost" && net_traits::pub_domains::is_pub_domain(domain);
    let context = velocity_webauthn::Context { window, private };
    let options = request.payload.get("publicKey").unwrap_or(&Value::Null);
    match request.kind.as_str() {
        "available" => Ok(Value::Bool(
            velocity_webauthn::platform_authenticator_available(),
        )),
        "cancel" => {
            velocity_webauthn::cancel_current();
            Ok(Value::Null)
        }
        "create" => {
            let registration =
                webauthn::registration(options, origin, &is_public_suffix).map_err(refused)?;
            let answer =
                velocity_webauthn::make_credential(&registration, context).map_err(system)?;
            Ok(webauthn_response::registration_json(&answer))
        }
        "get" => {
            let assertion =
                webauthn::assertion(options, origin, &is_public_suffix).map_err(refused)?;
            let answer = velocity_webauthn::get_assertion(&assertion, context).map_err(system)?;
            Ok(webauthn_response::assertion_json(&answer))
        }
        other => Err((
            "NotSupportedError".into(),
            format!("\"{other}\" is not a WebAuthn ceremony"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ceremony_is_read_only_with_its_view_s_secret() {
        let prompt = format!(
            "{MARK}\nsecret\nhttps://example.com/login\n{}",
            json!({"id": 3, "kind": "get", "payload": {"id": 1}})
        );
        let request = read(&prompt, "secret").unwrap();
        assert_eq!(request.id, 3);
        assert_eq!(request.kind, "get");
        assert_eq!(request.page, "https://example.com/login");
        assert!(is_webauthn_prompt(&prompt));
        assert!(read(&prompt, "other").is_none());
        assert!(read(&prompt, "").is_none());
        assert!(read("What is your name?", "secret").is_none());
    }

    #[test]
    fn answers_carry_the_secret_and_a_refusal_its_name() {
        let script = answer_script("s", 7, &Err(("NotAllowedError".into(), "no".into())));
        assert!(script.contains("(\"s\", 7, false, {"));
        assert!(script.contains("\"name\":\"NotAllowedError\""));
        assert!(answer_script("s", 1, &Ok(json!(true))).contains("(\"s\", 1, true, true)"));
    }

    #[test]
    fn a_relying_party_the_page_may_not_name_is_refused_before_the_system() {
        let request = Request {
            id: 1,
            kind: "get".into(),
            payload: json!({"id": 1, "publicKey": {
                "rpId": "example.org",
                "challenge": "AAAAAAAAAAAAAAAAAAAAAA",
            }}),
            page: "https://example.com/".into(),
        };
        let origin = url::Url::parse(&request.page).unwrap();
        let answer = carry_out(&request, &origin, false, 0);
        assert_eq!(answer.unwrap_err().0, "SecurityError");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_page_on_localhost_gets_to_the_system_which_here_has_none() {
        let request = Request {
            id: 1,
            kind: "get".into(),
            payload: json!({"id": 1, "publicKey": {"challenge": "AAAAAAAAAAAAAAAAAAAAAA"}}),
            page: "http://localhost:8080/".into(),
        };
        let origin = url::Url::parse(&request.page).unwrap();
        let answer = carry_out(&request, &origin, false, 0);
        assert_eq!(answer.unwrap_err().0, "NotSupportedError");
    }
}
