//! Text that holds VPN keys: what a user pastes, or what a subscription
//! address returns.
//!
//! It is one `vless://` link, several of them on lines of their own, or the
//! same in base64 (which is how subscriptions are served). Every line is
//! judged by itself: a list may mix keys this browser can use with keys of
//! other protocols, and those are named rather than making the whole text
//! unusable.

use base64::Engine;

use super::link::{self, LinkError, VlessConfig};

/// Most keys taken from one text.
pub const MAX_KEYS: usize = 200;
/// The largest text looked at.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// One line of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// Number of the line it came from, counting from one.
    pub line: usize,
    pub outcome: Result<VlessConfig, KeyError>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error(transparent)]
    Link(#[from] LinkError),
    #[error("the key is for the protocol '{0}', which is not supported (VLESS is)")]
    OtherProtocol(String),
    #[error("this line is not a key")]
    NotAKey,
}

impl KeyError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            KeyError::Link(error) => error.code(),
            KeyError::OtherProtocol(_) => "other_protocol",
            KeyError::NotAKey => "not_a_key",
        }
    }

    /// What exactly is not supported, for messages that name it.
    pub fn subject(&self) -> Option<&str> {
        match self {
            KeyError::Link(error) => error.subject(),
            KeyError::OtherProtocol(protocol) => Some(protocol),
            KeyError::NotAKey => None,
        }
    }
}

/// Does `text` name a place to fetch keys from rather than hold keys?
pub fn subscription_address(text: &str) -> Option<url::Url> {
    let text = text.trim();
    if text.contains(char::is_whitespace) || text.len() > 2048 {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    (matches!(url.scheme(), "https" | "http") && url.host_str().is_some()).then_some(url)
}

/// Reads the keys in `text`. `allow_insecure` is the user's consent to
/// links that switch off certificate verification.
///
/// Returns nothing for a text that holds no key at all.
pub fn read(text: &str, allow_insecure: bool) -> Vec<Key> {
    if text.len() > MAX_TEXT_BYTES {
        return Vec::new();
    }
    let decoded;
    let mut text = text.trim();
    if !text.contains("://") {
        // A subscription: the list in base64, in either alphabet, with or
        // without padding, possibly wrapped.
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let compact = compact.trim_end_matches('=');
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(compact)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(compact));
        match bytes.ok().and_then(|bytes| String::from_utf8(bytes).ok()) {
            Some(inner) if inner.contains("://") => {
                decoded = inner;
                text = decoded.trim();
            }
            _ => return Vec::new(),
        }
    }
    let mut keys = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if keys.len() >= MAX_KEYS {
            break;
        }
        let outcome = if link::looks_like_link(line) {
            link::parse(line, allow_insecure).map_err(KeyError::from)
        } else {
            match line.split_once("://") {
                Some((scheme, _))
                    if !scheme.is_empty()
                        && scheme.len() <= 16
                        && scheme.chars().all(|c| c.is_ascii_alphanumeric()) =>
                {
                    Err(KeyError::OtherProtocol(scheme.to_ascii_lowercase()))
                }
                _ => Err(KeyError::NotAKey),
            }
        };
        keys.push(Key {
            line: index + 1,
            outcome,
        });
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::vless::link::{Flow, Security};

    const ID: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const PBK: &str = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";

    fn reality(host: &str, name: &str) -> String {
        format!("vless://{ID}@{host}:443?type=tcp&security=reality&pbk={PBK}&fp=chrome&sni=www.example.com&sid=6ba85179&flow=xtls-rprx-vision#{name}")
    }

    #[test]
    fn one_link() {
        let keys = read(&format!("  {}\n", reality("198.51.100.1", "One")), false);
        assert_eq!(keys.len(), 1);
        let config = keys[0].outcome.as_ref().unwrap();
        assert_eq!(config.name, "One");
        assert_eq!(config.flow, Flow::Vision);
        assert!(matches!(config.security, Security::Reality { .. }));
    }

    #[test]
    fn a_list_with_keys_of_other_protocols() {
        let text = format!(
            "{}\n\n# a comment\nvmess://eyJ2IjoiMiJ9\n{}\nss://YWVzLTI1Ni1nY206cGFzcw@198.51.100.3:8388#S\ngarbage line\n{}",
            reality("198.51.100.1", "A"),
            format_args!("vless://{ID}@198.51.100.2:443?type=ws&security=tls&path=%2Fws#B"),
            reality("198.51.100.4", "C"),
        );
        let keys = read(&text, false);
        let lines: Vec<usize> = keys.iter().map(|key| key.line).collect();
        assert_eq!(lines, vec![1, 4, 5, 6, 7, 8]);
        assert!(keys[0].outcome.is_ok());
        assert_eq!(
            keys[1].outcome,
            Err(KeyError::OtherProtocol("vmess".into()))
        );
        let unsupported = keys[2].outcome.as_ref().unwrap_err();
        assert_eq!(unsupported.code(), "unsupported_transport");
        assert_eq!(unsupported.subject(), Some("ws"));
        assert_eq!(
            keys[3].outcome.as_ref().unwrap_err().code(),
            "other_protocol"
        );
        assert_eq!(keys[4].outcome, Err(KeyError::NotAKey));
        assert_eq!(keys[5].outcome.as_ref().unwrap().host, "198.51.100.4");
    }

    #[test]
    fn a_subscription_in_base64() {
        let list = format!(
            "{}\n{}\n",
            reality("198.51.100.1", "A"),
            reality("198.51.100.2", "B")
        );
        for engine in [
            &base64::engine::general_purpose::STANDARD,
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        ] {
            let encoded = engine.encode(list.as_bytes());
            // Served wrapped at 76 columns by some panels.
            let wrapped: String = encoded
                .as_bytes()
                .chunks(76)
                .map(|chunk| std::str::from_utf8(chunk).unwrap())
                .collect::<Vec<_>>()
                .join("\r\n");
            let keys = read(&wrapped, false);
            assert_eq!(keys.len(), 2, "{wrapped}");
            assert_eq!(keys[1].outcome.as_ref().unwrap().name, "B");
        }
    }

    #[test]
    fn text_without_keys() {
        assert!(read("", false).is_empty());
        assert!(read("hello world", false).is_empty());
        assert!(read("aGVsbG8gd29ybGQ=", false).is_empty());
        assert!(read(&"a".repeat(MAX_TEXT_BYTES + 1), false).is_empty());
    }

    #[test]
    fn consent_is_asked_per_key() {
        let careless = format!("vless://{ID}@vpn.example.org:443?security=tls&allowInsecure=1");
        let text = format!("{careless}\n{}", reality("198.51.100.1", "A"));
        let keys = read(&text, false);
        assert_eq!(
            keys[0].outcome.as_ref().unwrap_err().code(),
            "insecure_needs_consent"
        );
        assert!(keys[1].outcome.is_ok());
        let keys = read(&text, true);
        assert!(keys.iter().all(|key| key.outcome.is_ok()));
    }

    #[test]
    fn a_long_list_is_cut() {
        let list: String = (0..MAX_KEYS + 50)
            .map(|index| {
                format!(
                    "{}\n",
                    reality(&format!("198.51.{}.{}", index / 250, index % 250 + 1), "K")
                )
            })
            .collect();
        assert_eq!(read(&list, false).len(), MAX_KEYS);
    }

    #[test]
    fn subscription_addresses_are_told_from_keys() {
        assert!(subscription_address(" https://198.51.100.1:2096/sub/abcdef ").is_some());
        assert!(subscription_address("http://sub.example/x").is_some());
        assert!(subscription_address(&reality("198.51.100.1", "A")).is_none());
        assert!(subscription_address("https://a.example/x\nhttps://b.example/y").is_none());
        assert!(subscription_address("ftp://a.example/x").is_none());
        assert!(subscription_address("just text").is_none());
    }
}
