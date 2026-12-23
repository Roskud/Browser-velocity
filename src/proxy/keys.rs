//! Text that holds VPN keys: what a user pastes, or what a subscription
//! address returns.
//!
//! It is one link, several of them on lines of their own, or the same in
//! base64 (which is how subscriptions are served). The links are `vless://`
//! or `hysteria2://` (`hy2://`). Every line is judged by itself: a list may
//! mix keys this browser can use with keys of other protocols, and those are
//! named rather than making the whole text unusable.

use super::hysteria2::{self, link::Hysteria2Config};
use super::model::ProxyKind;
use super::vless::{self, link::VlessConfig};

/// Most keys taken from one text.
pub const MAX_KEYS: usize = 1000;
/// The largest text looked at.
pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// A key this browser can use: the server a link names, for either protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerKey {
    Vless(VlessConfig),
    Hysteria2(Hysteria2Config),
}

impl ServerKey {
    /// The kind of profile the key is stored as.
    pub fn kind(&self) -> ProxyKind {
        match self {
            ServerKey::Vless(_) => ProxyKind::Vless,
            ServerKey::Hysteria2(_) => ProxyKind::Hysteria2,
        }
    }

    pub fn host(&self) -> &str {
        match self {
            ServerKey::Vless(config) => &config.host,
            ServerKey::Hysteria2(config) => &config.host,
        }
    }

    pub fn port(&self) -> u16 {
        match self {
            ServerKey::Vless(config) => config.port,
            ServerKey::Hysteria2(config) => config.port,
        }
    }

    /// The name the link gives the server; may be empty.
    pub fn name(&self) -> &str {
        match self {
            ServerKey::Vless(config) => &config.name,
            ServerKey::Hysteria2(config) => &config.name,
        }
    }

    /// The link that describes the key. It holds the secret of the key, so
    /// it is only ever stored in the vault.
    pub fn link(&self) -> String {
        match self {
            ServerKey::Vless(config) => vless::link::format(config),
            ServerKey::Hysteria2(config) => hysteria2::link::format(config),
        }
    }

    /// What the key is, for listings.
    pub fn summary(&self) -> String {
        match self {
            ServerKey::Vless(config) => config.summary(),
            ServerKey::Hysteria2(config) => config.summary(),
        }
    }

    /// What the key says about its connection, for the page to show.
    pub fn notes(&self) -> Vec<&'static str> {
        match self {
            ServerKey::Vless(config) => super::model::vless_notes(config),
            ServerKey::Hysteria2(config) => super::model::hysteria2_notes(config),
        }
    }
}

/// One line of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// Number of the line it came from, counting from one.
    pub line: usize,
    pub outcome: Result<ServerKey, KeyError>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error(transparent)]
    Vless(#[from] vless::link::LinkError),
    #[error(transparent)]
    Hysteria2(#[from] hysteria2::link::LinkError),
    #[error(
        "the key is for the protocol '{0}', which is not supported (VLESS and Hysteria 2 are)"
    )]
    OtherProtocol(String),
    #[error("this line is not a key")]
    NotAKey,
}

impl KeyError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            KeyError::Vless(error) => error.code(),
            KeyError::Hysteria2(error) => error.code(),
            KeyError::OtherProtocol(_) => "other_protocol",
            KeyError::NotAKey => "not_a_key",
        }
    }

    /// What exactly is not supported, for messages that name it.
    pub fn subject(&self) -> Option<&str> {
        match self {
            KeyError::Vless(error) => error.subject(),
            KeyError::Hysteria2(error) => error.subject(),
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

/// Parsed keys from a text together with whether more key lines remained past
/// [`MAX_KEYS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysRead {
    pub keys: Vec<Key>,
    pub truncated: bool,
}

/// Reads the keys in `text`. `allow_insecure` is the user's consent to
/// links that switch off certificate verification.
///
/// Returns nothing for a text that holds no key at all.
pub fn read(text: &str, allow_insecure: bool) -> Vec<Key> {
    read_limited(text, allow_insecure).keys
}

/// Does `text` hold a list of servers in any form a subscription comes in
/// (see [`super::subformat`])? An HTML page, a notice or an empty answer
/// does not.
pub fn looks_like_subscription_payload(text: &str) -> bool {
    super::subformat::links(text).is_some()
}

/// What the body of a subscription says about it (Happ's comment lines).
pub fn body_metadata(text: &str) -> super::subformat::BodyMeta {
    super::subformat::body_meta(text)
}

/// Like [`read`], and also reports whether more non-empty lines remained
/// beyond [`MAX_KEYS`].
pub fn read_limited(text: &str, allow_insecure: bool) -> KeysRead {
    if text.len() > MAX_TEXT_BYTES {
        return KeysRead {
            keys: Vec::new(),
            truncated: false,
        };
    }
    // A subscription in any of its forms, turned into a list of links; a
    // text that is none of them is read line by line as it is (keys pasted
    // by hand, with whatever else came with them).
    let decoded;
    let text = match super::subformat::links(text) {
        Some(list) => {
            decoded = zeroize::Zeroizing::new(list);
            decoded.as_str()
        }
        None if text.contains("://") => text.trim(),
        None => {
            return KeysRead {
                keys: Vec::new(),
                truncated: false,
            }
        }
    };
    let mut keys = Vec::new();
    let mut truncated = false;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if keys.len() >= MAX_KEYS {
            truncated = true;
            break;
        }
        let outcome = if vless::link::looks_like_link(line) {
            vless::link::parse(line, allow_insecure)
                .map(ServerKey::Vless)
                .map_err(KeyError::from)
        } else if hysteria2::link::looks_like_link(line) {
            hysteria2::link::parse(line, allow_insecure)
                .map(ServerKey::Hysteria2)
                .map_err(KeyError::from)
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
    KeysRead { keys, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::vless::link::{Flow, Security};
    use base64::Engine;

    const ID: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const PBK: &str = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";

    fn reality(host: &str, name: &str) -> String {
        format!("vless://{ID}@{host}:443?type=tcp&security=reality&pbk={PBK}&fp=chrome&sni=www.example.com&sid=6ba85179&flow=xtls-rprx-vision#{name}")
    }

    fn hysteria(host: &str, name: &str) -> String {
        format!("hysteria2://secret-password@{host}:443/?sni=cdn.example.com#{name}")
    }

    #[test]
    fn one_link() {
        let keys = read(&format!("  {}\n", reality("198.51.100.1", "One")), false);
        assert_eq!(keys.len(), 1);
        let ServerKey::Vless(config) = keys[0].outcome.as_ref().unwrap() else {
            panic!("a vless link is read as a vless key");
        };
        assert_eq!(config.name, "One");
        assert_eq!(config.flow, Flow::Vision);
        assert!(matches!(config.security, Security::Reality { .. }));
    }

    #[test]
    fn a_hysteria_link_is_a_key_of_its_own() {
        let keys = read(&hysteria("198.51.100.9", "Fast"), false);
        let key = keys[0].outcome.as_ref().unwrap();
        assert_eq!(key.kind(), ProxyKind::Hysteria2);
        assert_eq!(key.host(), "198.51.100.9");
        assert_eq!(key.port(), 443);
        // The link it is stored as reads back as the same key.
        assert_eq!(read(&key.link(), false)[0].outcome.as_ref().unwrap(), key);
    }

    #[test]
    fn a_list_with_keys_of_other_protocols() {
        let text = format!(
            "{}\n\n# a comment\nvmess://eyJ2IjoiMiJ9\n{}\nss://YWVzLTI1Ni1nY206cGFzcw@198.51.100.3:8388#S\ngarbage line\n{}\n{}",
            reality("198.51.100.1", "A"),
            format_args!("vless://{ID}@198.51.100.2:443?type=kcp&security=tls#B"),
            reality("198.51.100.4", "C"),
            hysteria("198.51.100.5", "D"),
        );
        let keys = read(&text, false);
        let lines: Vec<usize> = keys.iter().map(|key| key.line).collect();
        assert_eq!(lines, vec![1, 4, 5, 6, 7, 8, 9]);
        assert!(keys[0].outcome.is_ok());
        assert_eq!(
            keys[1].outcome,
            Err(KeyError::OtherProtocol("vmess".into()))
        );
        let unsupported = keys[2].outcome.as_ref().unwrap_err();
        assert_eq!(unsupported.code(), "unsupported_transport");
        assert_eq!(unsupported.subject(), Some("kcp"));
        assert_eq!(
            keys[3].outcome.as_ref().unwrap_err().code(),
            "other_protocol"
        );
        assert_eq!(keys[4].outcome, Err(KeyError::NotAKey));
        assert_eq!(keys[5].outcome.as_ref().unwrap().host(), "198.51.100.4");
        assert_eq!(
            keys[6].outcome.as_ref().unwrap().kind(),
            ProxyKind::Hysteria2
        );
    }

    #[test]
    fn a_subscription_in_base64() {
        let list = format!(
            "{}\n{}\n",
            reality("198.51.100.1", "A"),
            hysteria("198.51.100.2", "B")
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
            assert_eq!(keys[0].outcome.as_ref().unwrap().kind(), ProxyKind::Vless);
            assert_eq!(keys[1].outcome.as_ref().unwrap().name(), "B");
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

        let careless = "hysteria2://pw@vpn.example.org/?insecure=1";
        let keys = read(careless, false);
        assert_eq!(
            keys[0].outcome.as_ref().unwrap_err().code(),
            "insecure_needs_consent"
        );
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
        assert!(subscription_address(&hysteria("198.51.100.1", "A")).is_none());
        assert!(subscription_address("https://a.example/x\nhttps://b.example/y").is_none());
        assert!(subscription_address("ftp://a.example/x").is_none());
        assert!(subscription_address("just text").is_none());
    }

    #[test]
    fn reads_streamed_and_wrapped_xray_profiles_with_both_reality_key_names() {
        let config = |name: &str, field: &str| {
            serde_json::json!({
                "remarks":name,
                "outbounds":[{"protocol":"vless","tag":"proxy",
                    "settings":{"address":"shared.example","port":443,"id":ID},
                    "streamSettings":{"network":"raw","security":"reality",
                        "realitySettings":{"serverName":"example.org",field:PBK,"shortId":"6ba85179","fingerprint":"chrome"}}
                }]
            })
        };
        let a = config("One", "password");
        let b = config("Two", "publicKey");
        for text in [
            format!("{a}\n{b}"),
            serde_json::json!({"configs":[a,b]}).to_string(),
        ] {
            let keys = read(&text, false);
            assert_eq!(keys.len(), 2);
            assert_eq!(keys[0].outcome.as_ref().unwrap().name(), "One");
            assert_eq!(keys[1].outcome.as_ref().unwrap().name(), "Two");
            assert_eq!(
                keys[0].outcome.as_ref().unwrap().link(),
                keys[1].outcome.as_ref().unwrap().link()
            );
        }
    }

    #[test]
    fn reads_xray_json_and_clash_yaml_subscriptions() {
        let json_sub = format!(
            r#"{{"outbounds":[
                {{"tag":"Node 1","protocol":"vless","settings":{{"vnext":[{{"address":"198.51.100.10","port":443,"users":[{{"id":"{ID}","flow":"xtls-rprx-vision"}}]}}]}},"streamSettings":{{"network":"tcp","security":"reality","realitySettings":{{"serverName":"www.example.com","fingerprint":"chrome","publicKey":"{PBK}","shortId":"6ba85179"}}}}}},
                {{"tag":"Direct","protocol":"freedom"}}
            ]}}"#
        );
        assert!(looks_like_subscription_payload(&json_sub));
        let json_keys = read(&json_sub, false);
        assert_eq!(json_keys.len(), 1);
        let first = json_keys[0].outcome.as_ref().unwrap();
        assert_eq!(first.host(), "198.51.100.10");
        assert_eq!(first.name(), "Node 1");

        let yaml_sub = format!(
            "proxies:\n  - name: 'YAML VLESS'\n    type: vless\n    server: 198.51.100.11\n    port: 443\n    uuid: {ID}\n    network: tcp\n    tls: true\n    servername: cdn.example.com\n  - name: 'YAML Hy2'\n    type: hysteria2\n    server: 198.51.100.12\n    port: 8443\n    password: secret\n    sni: cdn.example.com\n"
        );
        assert!(looks_like_subscription_payload(&yaml_sub));
        let yaml_keys = read(&yaml_sub, false);
        assert_eq!(yaml_keys.len(), 2);
        assert_eq!(yaml_keys[0].outcome.as_ref().unwrap().name(), "YAML VLESS");
        assert_eq!(
            yaml_keys[1].outcome.as_ref().unwrap().kind(),
            ProxyKind::Hysteria2
        );

        assert!(!looks_like_subscription_payload(
            "<!DOCTYPE html><html><body>Hi</body></html>"
        ));
    }
}
