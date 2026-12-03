//! Text that holds VPN keys: what a user pastes, or what a subscription
//! address returns.
//!
//! It is one link, several of them on lines of their own, or the same in
//! base64 (which is how subscriptions are served). The links are `vless://`
//! or `hysteria2://` (`hy2://`). Every line is judged by itself: a list may
//! mix keys this browser can use with keys of other protocols, and those are
//! named rather than making the whole text unusable.

use base64::Engine;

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

/// Returns whether `text` looks like a subscription payload (plain links,
/// base64-encoded links, Xray/Happ JSON `outbounds`, or Clash YAML `proxies`).
pub fn looks_like_subscription_payload(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed
        .chars()
        .take(256)
        .collect::<String>()
        .to_ascii_lowercase();
    if lower.starts_with("<!doctype") || lower.starts_with("<html") {
        return false;
    }
    if trimmed.contains("://") {
        return true;
    }
    if try_decode_base64_links(trimmed).is_some() {
        return true;
    }
    extract_structured_links(trimmed).is_some()
}

fn try_decode_base64_links(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let compact = compact.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(compact)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(compact))
        .ok()?;
    let inner = String::from_utf8(bytes).ok()?;
    inner.contains("://").then_some(inner)
}

fn pct_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn format_host_port(host: &str, port: u64) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn extract_xray_json_links(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return None;
    }
    let root: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let outbounds = root
        .get("outbounds")
        .and_then(|v| v.as_array())
        .or_else(|| root.as_array())?;
    let mut lines = Vec::new();
    for ob in outbounds {
        let Some(proto) = ob.get("protocol").and_then(|v| v.as_str()) else {
            continue;
        };
        let proto_lc = proto.to_ascii_lowercase();
        if matches!(
            proto_lc.as_str(),
            "freedom" | "blackhole" | "dns" | "direct" | "block"
        ) {
            continue;
        }
        let tag = ob.get("tag").and_then(|v| v.as_str()).unwrap_or("");
        if proto_lc != "vless" {
            lines.push(format!("{proto_lc}://unsupported#{tag}"));
            continue;
        }
        let Some(vnext) = ob.pointer("/settings/vnext/0").and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(address) = vnext.get("address").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(port) = vnext.get("port").and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(user) = vnext
            .get("users")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_object())
        else {
            continue;
        };
        let Some(uuid) = user.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(flow) = user
            .get("flow")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            params.push(("flow", flow.to_string()));
        }
        let stream = ob.get("streamSettings").and_then(|v| v.as_object());
        let net = stream
            .and_then(|s| s.get("network"))
            .and_then(|v| v.as_str())
            .unwrap_or("tcp");
        params.push(("type", net.to_string()));
        let sec = stream
            .and_then(|s| s.get("security"))
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        params.push(("security", sec.to_string()));
        if let Some(tls) = stream
            .and_then(|s| s.get("tlsSettings"))
            .and_then(|v| v.as_object())
        {
            if let Some(sni) = tls
                .get("serverName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("sni", sni.to_string()));
            }
            if let Some(fp) = tls
                .get("fingerprint")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("fp", fp.to_string()));
            }
            if tls.get("allowInsecure").and_then(|v| v.as_bool()) == Some(true) {
                params.push(("allowInsecure", "1".to_string()));
            }
        }
        if let Some(reality) = stream
            .and_then(|s| s.get("realitySettings"))
            .and_then(|v| v.as_object())
        {
            if let Some(sni) = reality
                .get("serverName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("sni", sni.to_string()));
            }
            if let Some(fp) = reality
                .get("fingerprint")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("fp", fp.to_string()));
            }
            if let Some(pbk) = reality
                .get("publicKey")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("pbk", pbk.to_string()));
            }
            if let Some(sid) = reality
                .get("shortId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("sid", sid.to_string()));
            }
        }
        if let Some(grpc) = stream
            .and_then(|s| s.get("grpcSettings"))
            .and_then(|v| v.as_object())
        {
            if let Some(sn) = grpc
                .get("serviceName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("serviceName", sn.to_string()));
            }
        }
        if let Some(xhttp) = stream
            .and_then(|s| s.get("xhttpSettings"))
            .and_then(|v| v.as_object())
        {
            if let Some(path) = xhttp
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("path", path.to_string()));
            }
            if let Some(host) = xhttp
                .get("host")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("host", host.to_string()));
            }
            if let Some(mode) = xhttp
                .get("mode")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                params.push(("mode", mode.to_string()));
            }
        }
        let query = params
            .into_iter()
            .map(|(k, v)| format!("{k}={}", pct_encode_component(&v)))
            .collect::<Vec<_>>()
            .join("&");
        let frag = if tag.is_empty() {
            String::new()
        } else {
            format!("#{}", pct_encode_component(tag))
        };
        lines.push(format!(
            "vless://{}@{}?{}{}",
            pct_encode_component(uuid),
            format_host_port(address, port),
            query,
            frag
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn unquote_yaml(raw: &str) -> &str {
    let s = raw.trim();
    if (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
        || (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn extract_clash_yaml_links(text: &str) -> Option<String> {
    if !text.lines().any(|l| l.trim() == "proxies:") {
        return None;
    }
    let mut in_proxies = false;
    let mut current: Option<std::collections::HashMap<String, String>> = None;
    let mut items = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !in_proxies {
            if trimmed == "proxies:" {
                in_proxies = true;
            }
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') && !trimmed.starts_with('-') {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            if let Some(prev) = current.take() {
                items.push(prev);
            }
            let mut map = std::collections::HashMap::new();
            let rest = rest.trim();
            if let Some((k, v)) = rest.split_once(':') {
                map.insert(k.trim().to_ascii_lowercase(), unquote_yaml(v).to_string());
            }
            current = Some(map);
        } else if let Some(map) = current.as_mut() {
            if let Some((k, v)) = trimmed.split_once(':') {
                map.insert(k.trim().to_ascii_lowercase(), unquote_yaml(v).to_string());
            }
        }
    }
    if let Some(last) = current.take() {
        items.push(last);
    }
    let mut lines = Vec::new();
    for item in items {
        let Some(kind) = item.get("type").map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        let name = item.get("name").map(String::as_str).unwrap_or("");
        let frag = if name.is_empty() {
            String::new()
        } else {
            format!("#{}", pct_encode_component(name))
        };
        let Some(server) = item.get("server").filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(port) = item.get("port").and_then(|p| p.parse::<u64>().ok()) else {
            continue;
        };
        match kind.as_str() {
            "vless" => {
                let Some(uuid) = item.get("uuid").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let mut params: Vec<(&str, String)> = Vec::new();
                let net = item.get("network").map(String::as_str).unwrap_or("tcp");
                params.push(("type", net.to_string()));
                if item.contains_key("public-key") {
                    params.push(("security", "reality".to_string()));
                } else if item.get("tls").is_some_and(|v| v == "true") {
                    params.push(("security", "tls".to_string()));
                } else {
                    params.push(("security", "none".to_string()));
                }
                for (yaml_k, uri_k) in [
                    ("servername", "sni"),
                    ("sni", "sni"),
                    ("client-fingerprint", "fp"),
                    ("flow", "flow"),
                    ("public-key", "pbk"),
                    ("short-id", "sid"),
                    ("grpc-service-name", "serviceName"),
                    ("path", "path"),
                    ("host", "host"),
                ] {
                    if let Some(val) = item.get(yaml_k).filter(|s| !s.is_empty()) {
                        params.push((uri_k, val.clone()));
                    }
                }
                if item.get("skip-cert-verify").is_some_and(|v| v == "true") {
                    params.push(("allowInsecure", "1".to_string()));
                }
                let query = params
                    .into_iter()
                    .map(|(k, v)| format!("{k}={}", pct_encode_component(&v)))
                    .collect::<Vec<_>>()
                    .join("&");
                lines.push(format!(
                    "vless://{}@{}?{}{}",
                    pct_encode_component(uuid),
                    format_host_port(server, port),
                    query,
                    frag
                ));
            }
            "hysteria2" => {
                let Some(pw) = item.get("password").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let mut params: Vec<(&str, String)> = Vec::new();
                if let Some(sni) = item.get("sni").filter(|s| !s.is_empty()) {
                    params.push(("sni", sni.clone()));
                }
                if item.get("skip-cert-verify").is_some_and(|v| v == "true") {
                    params.push(("insecure", "1".to_string()));
                }
                if let Some(pin) = item.get("fingerprint").filter(|s| !s.is_empty()) {
                    params.push(("pinSHA256", pin.clone()));
                }
                let query = if params.is_empty() {
                    String::new()
                } else {
                    format!(
                        "?{}",
                        params
                            .into_iter()
                            .map(|(k, v)| format!("{k}={}", pct_encode_component(&v)))
                            .collect::<Vec<_>>()
                            .join("&")
                    )
                };
                lines.push(format!(
                    "hysteria2://{}@{}{}{}",
                    pct_encode_component(pw),
                    format_host_port(server, port),
                    query,
                    frag
                ));
            }
            other => {
                lines.push(format!("{other}://unsupported{frag}"));
            }
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn extract_structured_links(text: &str) -> Option<String> {
    extract_xray_json_links(text).or_else(|| extract_clash_yaml_links(text))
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
    let decoded;
    let mut text = text.trim();
    if !text.contains("://") {
        // A subscription: base64 list, Xray/Happ JSON, or Clash YAML.
        if let Some(inner) =
            try_decode_base64_links(text).or_else(|| extract_structured_links(text))
        {
            decoded = inner;
            text = decoded.trim();
        } else {
            return KeysRead {
                keys: Vec::new(),
                truncated: false,
            };
        }
    }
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
            format_args!("vless://{ID}@198.51.100.2:443?type=ws&security=tls&path=%2Fws#B"),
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
        assert_eq!(unsupported.subject(), Some("ws"));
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
