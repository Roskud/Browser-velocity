//! `hysteria2://` (and `hy2://`) share links: the "VPN keys" of Hysteria 2
//! servers.
//!
//! ```text
//! hysteria2://<password>@<host>:<port>/?sni=…&insecure=1#name
//! ```
//!
//! The password (`user:password` for a server with users) goes to the
//! server as it is. A link that asks for something this browser does not do
//! is refused with the reason, rather than imported and then failing to
//! connect: obfuscation (`obfs`) and port hopping (ports after the host, or
//! `mport`) are the two such options.

use std::fmt;

use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use rustls::pki_types::ServerName;

use crate::proxy::model::normalize_host;

/// The longest link accepted (links with every option stay well below).
pub const MAX_LINK_BYTES: usize = 4096;

/// The port a link without one means.
const DEFAULT_PORT: u16 = 443;

/// How the server's certificate is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verification {
    /// Against the system's roots, as for any HTTPS site.
    Roots,
    /// Against a fingerprint: the certificate must be exactly the one with
    /// this SHA-256, whoever signed it (`pinSHA256`).
    Pinned([u8; 32]),
    /// Not at all: the link says so (`insecure=1`) and the user agreed.
    Unverified,
}

/// One Hysteria 2 server, as its link describes it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Hysteria2Config {
    /// The server's address: a host name or an IP address, without brackets.
    pub host: String,
    pub port: u16,
    /// The password the server checks, sent in the authentication request.
    /// It is the secret of the profile and is never shown.
    pub auth: String,
    /// The name the certificate is checked against: the `sni` of the link,
    /// or the host.
    pub server_name: String,
    pub verification: Verification,
    /// The name the link gives the server (its fragment), may be empty.
    pub name: String,
}

impl Drop for Hysteria2Config {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.auth);
    }
}

impl fmt::Debug for Hysteria2Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hysteria2Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("auth", &"<hidden>")
            .field("server_name", &self.server_name)
            .field("verification", &self.verification)
            .field("name", &self.name)
            .finish()
    }
}

impl Hysteria2Config {
    /// What the server is, for listings: `host:port`, and what the link says
    /// about the certificate when that is not the usual.
    pub fn summary(&self) -> String {
        let endpoint = crate::proxy::model::format_endpoint(&self.host, self.port);
        match self.verification {
            Verification::Roots => format!("Hysteria 2 · {endpoint}"),
            Verification::Pinned(_) => format!("Hysteria 2 · {endpoint} · pinned certificate"),
            Verification::Unverified => format!("Hysteria 2 · {endpoint} · no certificate check"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("this is not a hysteria2:// or hy2:// link")]
    NotHysteria2,
    #[error("the link is too long")]
    TooLong,
    #[error("the link is not a valid URL")]
    Malformed,
    #[error("the link has no password before '@'")]
    MissingAuth,
    #[error("the password in the link is not valid")]
    BadAuth,
    #[error("the server address in the link is not valid")]
    BadHost,
    #[error("the server port in the link is not valid")]
    BadPort,
    #[error("the link asks for '{0}', which is not supported")]
    UnsupportedOption(&'static str),
    #[error("the link uses the obfuscation '{0}', which is not supported")]
    UnsupportedObfuscation(String),
    #[error("the server name (sni) in the link is not valid")]
    BadServerName,
    #[error("the certificate fingerprint (pinSHA256) in the link is not valid")]
    BadPin,
    #[error("the link switches off the verification of the server's certificate")]
    InsecureNeedsConsent,
}

impl LinkError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            LinkError::NotHysteria2 => "not_hysteria2",
            LinkError::TooLong => "too_long",
            LinkError::Malformed => "bad_link",
            LinkError::MissingAuth | LinkError::BadAuth => "bad_id",
            LinkError::BadHost => "bad_host",
            LinkError::BadPort => "bad_port",
            LinkError::UnsupportedOption(_) => "unsupported_option",
            LinkError::UnsupportedObfuscation(_) => "unsupported_obfuscation",
            LinkError::BadServerName => "bad_server_name",
            LinkError::BadPin => "bad_pin",
            LinkError::InsecureNeedsConsent => "insecure_needs_consent",
        }
    }

    /// What the unsupported thing is, for messages that name it.
    pub fn subject(&self) -> Option<&str> {
        match self {
            LinkError::UnsupportedOption(option) => Some(option),
            LinkError::UnsupportedObfuscation(name) => Some(name),
            _ => None,
        }
    }
}

/// Does `text` begin like a Hysteria 2 link?
pub fn looks_like_link(text: &str) -> bool {
    let text = text.trim_start();
    ["hysteria2://", "hy2://"].iter().any(|scheme| {
        text.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// Parses a link. `allow_insecure` is the user's consent to a link that
/// switches off certificate verification; without it such a link is refused.
pub fn parse(link: &str, allow_insecure: bool) -> Result<Hysteria2Config, LinkError> {
    let link = link.trim();
    if link.len() > MAX_LINK_BYTES {
        return Err(LinkError::TooLong);
    }
    if !looks_like_link(link) {
        return Err(LinkError::NotHysteria2);
    }
    // Port hopping writes several ports after the host. The URL parser would
    // refuse them with a message that does not say why, so this is named.
    let after_scheme = link.split_once("://").map_or("", |(_, rest)| rest);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_and_port)| host_and_port);
    if host_and_port.contains(',') {
        return Err(LinkError::UnsupportedOption("port hopping"));
    }

    let url = url::Url::parse(link).map_err(|_| LinkError::Malformed)?;
    let mut user = zeroize::Zeroizing::new(
        percent_decode_str(url.username())
            .decode_utf8()
            .map_err(|_| LinkError::BadAuth)?
            .into_owned(),
    );
    let mut auth = zeroize::Zeroizing::new(match url.password() {
        Some(password) => {
            let password = zeroize::Zeroizing::new(
                percent_decode_str(password)
                    .decode_utf8()
                    .map_err(|_| LinkError::BadAuth)?
                    .into_owned(),
            );
            format!("{}:{}", user.as_str(), password.as_str())
        }
        None => std::mem::take(&mut *user),
    });
    drop(user);
    if auth.is_empty() {
        return Err(LinkError::MissingAuth);
    }
    // The password becomes an HTTP header value: it must be one.
    if http::HeaderValue::from_bytes(auth.as_bytes()).is_err() {
        return Err(LinkError::BadAuth);
    }

    let host = normalize_host(url.host_str().ok_or(LinkError::BadHost)?)
        .map_err(|_| LinkError::BadHost)?;
    let port = url.port().unwrap_or(DEFAULT_PORT);
    if port == 0 {
        return Err(LinkError::BadPort);
    }

    let mut sni = String::new();
    let mut pin = None;
    let mut insecure = false;
    for (key, value) in url.query_pairs() {
        if key.eq_ignore_ascii_case("obfs") {
            if !value.is_empty() && value != "none" {
                return Err(LinkError::UnsupportedObfuscation(value.into_owned()));
            }
        } else if key.eq_ignore_ascii_case("mport") {
            if !value.is_empty() {
                return Err(LinkError::UnsupportedOption("port hopping"));
            }
        } else if key.eq_ignore_ascii_case("sni") {
            sni = value.trim().to_string();
        } else if key.eq_ignore_ascii_case("insecure") {
            // Any other value than these two means "verify": the safe reading.
            insecure = matches!(value.as_ref(), "1" | "true");
        } else if key.eq_ignore_ascii_case("pinsha256") && !value.trim().is_empty() {
            pin = Some(parse_fingerprint(&value)?);
        }
    }
    let server_name = if sni.is_empty() {
        host.clone()
    } else {
        ServerName::try_from(sni.clone()).map_err(|_| LinkError::BadServerName)?;
        sni
    };

    let verification = match (pin, insecure) {
        // A pinned certificate is the check the link asks for; `insecure`
        // alongside it would only switch off the one that is there.
        (Some(pin), _) => Verification::Pinned(pin),
        (None, true) if allow_insecure => Verification::Unverified,
        (None, true) => return Err(LinkError::InsecureNeedsConsent),
        (None, false) => Verification::Roots,
    };

    let name = url
        .fragment()
        .map(|fragment| {
            percent_decode_str(fragment)
                .decode_utf8_lossy()
                .trim()
                .to_string()
        })
        .unwrap_or_default();

    Ok(Hysteria2Config {
        host,
        port,
        auth: std::mem::take(&mut *auth),
        server_name,
        verification,
        name,
    })
}

/// A SHA-256 fingerprint: 64 hex digits, either contiguous or in 32
/// colon-separated byte pairs.
fn parse_fingerprint(text: &str) -> Result<[u8; 32], LinkError> {
    let text = text.trim();
    let hex_digit = |byte: u8| {
        (byte as char)
            .to_digit(16)
            .map(|value| value as u8)
            .ok_or(LinkError::BadPin)
    };
    let mut out = [0u8; 32];
    if text.contains(':') {
        let mut pairs = text.split(':');
        for slot in &mut out {
            let pair = pairs.next().ok_or(LinkError::BadPin)?.as_bytes();
            if pair.len() != 2 {
                return Err(LinkError::BadPin);
            }
            *slot = (hex_digit(pair[0])? << 4) | hex_digit(pair[1])?;
        }
        if pairs.next().is_some() {
            return Err(LinkError::BadPin);
        }
        return Ok(out);
    }
    let digits = text.as_bytes();
    if digits.len() != 64 {
        return Err(LinkError::BadPin);
    }
    for (slot, pair) in out.iter_mut().zip(digits.chunks(2)) {
        *slot = (hex_digit(pair[0])? << 4) | hex_digit(pair[1])?;
    }
    Ok(out)
}

/// The link that describes `config`: what `parse` reads back as the same
/// server. The password is in it, so it is the profile's secret.
pub fn format(config: &Hysteria2Config) -> String {
    let auth = utf8_percent_encode(&config.auth, NON_ALPHANUMERIC);
    let host = if config.host.contains(':') {
        format!("[{}]", config.host)
    } else {
        config.host.clone()
    };
    let mut link = format!("hysteria2://{auth}@{host}:{}/", config.port);
    let mut query = Vec::new();
    if config.server_name != config.host {
        let sni = utf8_percent_encode(&config.server_name, NON_ALPHANUMERIC);
        query.push(format!("sni={sni}"));
    }
    match config.verification {
        Verification::Roots => {}
        Verification::Pinned(pin) => {
            let hex: String = pin.iter().map(|byte| format!("{byte:02x}")).collect();
            query.push(format!("pinSHA256={hex}"));
        }
        Verification::Unverified => query.push("insecure=1".to_string()),
    }
    if !query.is_empty() {
        link.push('?');
        link.push_str(&query.join("&"));
    }
    if !config.name.is_empty() {
        let name = utf8_percent_encode(&config.name, NON_ALPHANUMERIC);
        link.push('#');
        link.push_str(&name.to_string());
    }
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "s3cret-password";

    fn link(query: &str) -> String {
        format!("hysteria2://{PASSWORD}@198.51.100.7:8443/{query}#Office")
    }

    #[test]
    fn a_plain_link_names_the_server_and_its_password() {
        let config = parse(&link(""), false).unwrap();
        assert_eq!(config.host, "198.51.100.7");
        assert_eq!(config.port, 8443);
        assert_eq!(config.auth, PASSWORD);
        assert_eq!(config.server_name, "198.51.100.7");
        assert_eq!(config.verification, Verification::Roots);
        assert_eq!(config.name, "Office");
    }

    #[test]
    fn hy2_is_the_same_scheme() {
        let config = parse("hy2://pw@example.com/?sni=cdn.example.com", false).unwrap();
        assert_eq!(config.host, "example.com");
        assert_eq!(config.port, 443);
        assert_eq!(config.server_name, "cdn.example.com");
    }

    #[test]
    fn a_password_with_a_colon_is_user_and_password() {
        let config = parse("hysteria2://alice:p%40ss@example.com/", false).unwrap();
        assert_eq!(config.auth, "alice:p@ss");
    }

    #[test]
    fn a_link_without_a_password_is_refused() {
        assert_eq!(
            parse("hysteria2://example.com:443/", false),
            Err(LinkError::MissingAuth)
        );
    }

    #[test]
    fn insecure_needs_the_users_consent() {
        let text = link("?insecure=1");
        assert_eq!(parse(&text, false), Err(LinkError::InsecureNeedsConsent));
        assert_eq!(
            parse(&text, true).unwrap().verification,
            Verification::Unverified
        );
        // Any other value than 1 or true means verify.
        let safe = parse(&link("?insecure=0"), false).unwrap();
        assert_eq!(safe.verification, Verification::Roots);
    }

    #[test]
    fn a_pinned_certificate_is_read_and_wins_over_insecure() {
        let pin = "AB:".repeat(31) + "AB";
        let config = parse(&link(&format!("?pinSHA256={pin}&insecure=1")), false).unwrap();
        assert_eq!(config.verification, Verification::Pinned([0xab; 32]));
        let compact = "ab".repeat(32);
        assert_eq!(
            parse(&link(&format!("?pinSHA256={compact}")), false)
                .unwrap()
                .verification,
            Verification::Pinned([0xab; 32])
        );
        assert!(parse(&link("?pinSHA256=abcd"), false).is_err_and(|err| err == LinkError::BadPin));
        assert!(parse(&link(&format!("?pinSHA256=::{compact}")), false)
            .is_err_and(|err| err == LinkError::BadPin));
        assert!(
            parse(&link(&format!("?pinSHA256=a:b:{}", "ab".repeat(31))), false)
                .is_err_and(|err| err == LinkError::BadPin)
        );
    }

    #[test]
    fn options_this_browser_does_not_do_are_refused_by_name() {
        assert_eq!(
            parse(&link("?obfs=salamander&obfs-password=x"), true),
            Err(LinkError::UnsupportedObfuscation("salamander".into()))
        );
        // `obfs=none` is no obfuscation at all.
        assert!(parse(&link("?obfs=none"), false).is_ok());
        assert_eq!(
            parse(&link("?mport=20000-30000"), false),
            Err(LinkError::UnsupportedOption("port hopping"))
        );
        assert_eq!(
            parse("hysteria2://pw@example.com:443,20000-30000/", false),
            Err(LinkError::UnsupportedOption("port hopping"))
        );
    }

    #[test]
    fn a_link_round_trips_through_format() {
        for query in ["", "?sni=cdn.example.com", "?insecure=1", "?pinSHA256=00"] {
            let text = link(query);
            let Ok(config) = parse(&text, true) else {
                continue;
            };
            let again = parse(&format(&config), true).unwrap();
            assert_eq!(again, config, "from {text}");
        }
        let config = parse("hysteria2://pw@[2001:db8::1]:444/?sni=a.example#n", false).unwrap();
        assert_eq!(config.host, "2001:db8::1");
        assert_eq!(parse(&format(&config), false).unwrap(), config);
    }

    #[test]
    fn the_debug_text_does_not_show_the_password() {
        let config = parse(&link(""), false).unwrap();
        assert!(!format!("{config:?}").contains(PASSWORD));
    }

    #[test]
    fn query_keys_are_case_insensitive() {
        let pin = "AB:".repeat(31) + "AB";
        let config = parse(&link(&format!("?pinsha256={pin}&SNI=alt.example")), false).unwrap();
        assert_eq!(config.verification, Verification::Pinned([0xab; 32]));
        assert_eq!(config.server_name, "alt.example");
        assert_eq!(
            parse(&link("?OBFS=salamander"), true),
            Err(LinkError::UnsupportedObfuscation("salamander".into()))
        );
        assert_eq!(
            parse(&link("?MPORT=20000-30000"), false),
            Err(LinkError::UnsupportedOption("port hopping"))
        );
        assert_eq!(
            parse(&link("?INSECURE=1"), false),
            Err(LinkError::InsecureNeedsConsent)
        );
    }

    #[test]
    fn what_is_not_a_hysteria_link_is_said_so() {
        assert_eq!(parse("vless://x@h:1", false), Err(LinkError::NotHysteria2));
        assert!(looks_like_link("  HY2://pw@h"));
        assert!(!looks_like_link("hyper://x"));
    }
}
