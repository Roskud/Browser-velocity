//! Links marked `download` on Servo, which shows what such a link opens
//! instead of saving it. The browser's `download_links.js` (agent B) tells
//! the browser, as the link is followed, that the navigation it makes is to
//! be saved; it speaks through a transport put into the top document
//! before the page's scripts: a prompt with a mark, the view's secret and
//! the address the document had when it started. The browser takes the
//! word only for a link to that address's own site (`downloads::
//! expect_link`), and before the prompt returns, so before the navigation.

use crate::bridge;

/// The mark of the transport's prompt.
pub const MARK: &str = "\u{1}velocity-download";

/// The transport for a view whose secret is `secret`:
/// `__velocityDownloadTransport.request(kind, payload)`, synchronous for the
/// page. The page cannot replace it.
pub fn transport_script(secret: &str) -> String {
    let secret = serde_json::to_string(secret).unwrap_or_else(|_| "\"\"".into());
    let mark = serde_json::to_string(MARK).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  if (window !== window.top || !{secret} || !/^https?:$/.test(location.protocol)) return;
  const send = window.prompt.bind(window);
  const stringify = JSON.stringify;
  const head = {mark} + "\n" + {secret} + "\n" + String(location.href) + "\n";
  const transport = Object.freeze({{
    request(kind, payload) {{ send(head + stringify({{ kind: String(kind), payload }})); }},
  }});
  Object.defineProperty(window, "__velocityDownloadTransport", {{ value: transport, writable: false, configurable: false }});
}})();"#
    )
}

/// Is this prompt the transport's (whatever its secret)? Never shown.
pub fn is_download_prompt(prompt: &str) -> bool {
    prompt.starts_with(MARK)
}

/// A link to save: the address the page's document started at, the link's
/// address, and the name it gives.
#[derive(Debug, PartialEq)]
pub struct Link {
    pub page: String,
    pub url: String,
    pub name: Option<String>,
}

/// Reads the transport's prompt of the view with `secret`.
pub fn read(prompt: &str, secret: &str) -> Option<Link> {
    let mut parts = prompt.splitn(4, '\n');
    if parts.next()? != MARK {
        return None;
    }
    if secret.is_empty() || !bridge::same_secret(parts.next()?, secret) {
        return None;
    }
    let page = parts.next()?.to_string();
    let message: serde_json::Value = serde_json::from_str(parts.next()?).ok()?;
    if message.get("kind")?.as_str()? != "download" {
        return None;
    }
    let payload = message.get("payload")?;
    Some(Link {
        page,
        url: payload.get("url")?.as_str()?.to_string(),
        name: payload
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_read_only_with_its_view_s_secret() {
        let prompt = format!(
            "{MARK}\ns\nhttps://example.com/\n{}",
            serde_json::json!({"kind": "download", "payload": {"url": "https://example.com/a.pdf", "name": "a.pdf"}})
        );
        assert_eq!(
            read(&prompt, "s"),
            Some(Link {
                page: "https://example.com/".into(),
                url: "https://example.com/a.pdf".into(),
                name: Some("a.pdf".into()),
            })
        );
        assert!(is_download_prompt(&prompt));
        assert_eq!(read(&prompt, "t"), None);
    }
}
