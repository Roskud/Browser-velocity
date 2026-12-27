//! Proxy profiles: what is stored, what is accepted as input, and what the
//! browser tells the user about the safety of each kind of proxy.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::security::Secret;

/// Protocol spoken with the proxy server.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    /// HTTP proxy (`CONNECT` for HTTPS, absolute-URI requests for HTTP).
    #[default]
    Http,
    /// HTTP proxy reached over TLS.
    Https,
    /// SOCKS version 5 (RFC 1928), names resolved by the proxy.
    Socks5,
    /// A VLESS server named by a `vless://` link (a "VPN key"). Everything
    /// about it - the user id, how the connection is protected - is in the
    /// link, which is what the vault keeps as this profile's secret.
    Vless,
    /// A Hysteria 2 server named by a `hysteria2://` link (a "VPN key"). As
    /// with VLESS, the link - which holds the password - is the secret.
    Hysteria2,
}

impl ProxyKind {
    pub const ALL: [ProxyKind; 5] = [
        ProxyKind::Http,
        ProxyKind::Https,
        ProxyKind::Socks5,
        ProxyKind::Vless,
        ProxyKind::Hysteria2,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ProxyKind::Http => "http",
            ProxyKind::Https => "https",
            ProxyKind::Socks5 => "socks5",
            ProxyKind::Vless => "vless",
            ProxyKind::Hysteria2 => "hysteria2",
        }
    }

    /// Parses a scheme name as users write it.
    pub fn parse(value: &str) -> Option<ProxyKind> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("http") {
            Some(ProxyKind::Http)
        } else if value.eq_ignore_ascii_case("https") {
            Some(ProxyKind::Https)
        } else if value.eq_ignore_ascii_case("socks5")
            || value.eq_ignore_ascii_case("socks5h")
            || value.eq_ignore_ascii_case("socks")
        {
            Some(ProxyKind::Socks5)
        } else if value.eq_ignore_ascii_case("vless") {
            Some(ProxyKind::Vless)
        } else if value.eq_ignore_ascii_case("hysteria2") || value.eq_ignore_ascii_case("hy2") {
            Some(ProxyKind::Hysteria2)
        } else {
            None
        }
    }

    pub const fn default_port(self) -> u16 {
        match self {
            ProxyKind::Http => 8080,
            ProxyKind::Https => 443,
            ProxyKind::Socks5 => 1080,
            ProxyKind::Vless => 443,
            ProxyKind::Hysteria2 => 443,
        }
    }

    /// Is the profile a VPN key: a server whose link is all there is to it?
    pub const fn is_key(self) -> bool {
        matches!(self, ProxyKind::Vless | ProxyKind::Hysteria2)
    }

    /// Can a plain-HTTP request be handed to this proxy as it is (in
    /// absolute form)? The others only carry tunnels.
    pub const fn forwards_http(self) -> bool {
        matches!(self, ProxyKind::Http | ProxyKind::Https)
    }

    /// Is the profile described by an address, a user name and a password
    /// that can be typed into a form? A VPN key is not: it is its link.
    pub const fn has_form(self) -> bool {
        !self.is_key()
    }
}

/// Outcome category of a proxy check.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    /// The proxy host name does not resolve.
    DnsFailure,
    /// Nothing is listening on the proxy address.
    Refused,
    /// The proxy address cannot be reached at all.
    Unreachable,
    /// No answer in time.
    Timeout,
    /// The proxy demands credentials and none are configured.
    AuthRequired,
    /// The proxy rejected the configured credentials.
    AuthFailed,
    /// The server does not behave like a proxy of the configured kind.
    ProtocolError,
    /// TLS to the proxy or to the check service failed (certificate, protocol).
    TlsError,
    /// The proxy works but could not reach the check service.
    TargetUnreachable,
    /// The proxy refuses to connect to the check service.
    TargetBlocked,
    /// The check service answered with something unusable.
    BadResponse,
    /// The stored password cannot be decrypted on this device.
    SecretUnavailable,
}

impl CheckStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            CheckStatus::Ok => "ok",
            CheckStatus::DnsFailure => "dns_failure",
            CheckStatus::Refused => "refused",
            CheckStatus::Unreachable => "unreachable",
            CheckStatus::Timeout => "timeout",
            CheckStatus::AuthRequired => "auth_required",
            CheckStatus::AuthFailed => "auth_failed",
            CheckStatus::ProtocolError => "protocol_error",
            CheckStatus::TlsError => "tls_error",
            CheckStatus::TargetUnreachable => "target_unreachable",
            CheckStatus::TargetBlocked => "target_blocked",
            CheckStatus::BadResponse => "bad_response",
            CheckStatus::SecretUnavailable => "secret_unavailable",
        }
    }
}

/// Result of one proxy check. Every number is a measurement taken during the
/// check; fields the check could not determine are `None`, never estimated.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CheckResult {
    /// Unix time in milliseconds.
    pub checked_at: i64,
    pub ok: bool,
    pub status: CheckStatus,
    /// TCP connection to the proxy server.
    pub connect_ms: Option<u32>,
    /// Until the tunnel through the proxy was ready (includes `connect_ms`).
    pub tunnel_ms: Option<u32>,
    /// Request sent -> first byte of the answer, through the proxy.
    pub latency_ms: Option<u32>,
    /// Whole check.
    pub total_ms: u32,
    /// Address the check service saw the request coming from.
    pub external_ip: Option<String>,
    /// Country *as reported by the check service*. Velocity has no
    /// geolocation database and never derives a country itself.
    pub country: Option<String>,
    /// Host of the service that reported `external_ip` / `country`.
    pub source: Option<String>,
    /// Safe human-readable detail (never contains credentials).
    pub error: Option<String>,
}

/// The history dialog needs only the public result columns. Keep rounding
/// identical to Math.round on nonnegative timings and exclude failed checks.
pub fn check_history(checks: &[CheckResult]) -> serde_json::Value {
    use serde_json::json;
    let (mut ok, mut samples, mut sum) = (0usize, 0u64, 0u64);
    let rows: Vec<_> = checks
        .iter()
        .map(|check| {
            if check.ok {
                ok += 1;
                if let Some(ms) = check.latency_ms {
                    sum += u64::from(ms);
                    samples += 1;
                }
            }
            json!({
                "checked_at": check.checked_at, "ok": check.ok, "status": check.status,
                "latency_ms": check.latency_ms, "external_ip": check.external_ip,
                "country": check.country, "error": check.error,
            })
        })
        .collect();
    let average = (sum + samples / 2).checked_div(samples);
    json!({ "checks": rows, "ok": ok, "average": average })
}

impl CheckResult {
    pub fn failed(status: CheckStatus, error: impl Into<String>, total_ms: u32) -> CheckResult {
        CheckResult {
            checked_at: crate::storage::now_ms(),
            ok: false,
            status,
            connect_ms: None,
            tunnel_ms: None,
            latency_ms: None,
            total_ms,
            external_ip: None,
            country: None,
            source: None,
            error: Some(error.into()),
        }
    }
}

/// Share of recent checks that succeeded.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Reliability {
    pub ok: u32,
    pub total: u32,
}

impl Reliability {
    /// Percentage, or `None` when the proxy has never been checked.
    pub fn percent(self) -> Option<u32> {
        if self.total == 0 {
            return None;
        }
        let ok = u64::from(self.ok);
        let total = u64::from(self.total);
        Some(((ok.saturating_mul(100).saturating_add(total / 2)) / total).min(100) as u32)
    }
}

/// A saved proxy as shown to the UI. The password is never part of it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ProxyProfile {
    pub id: i64,
    pub name: String,
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
    pub group: String,
    pub favorite: bool,
    pub notes: String,
    pub position: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_check: Option<CheckResult>,
    pub reliability: Reliability,
    /// What protects the connection of a VLESS profile and how it carries
    /// data ("REALITY + Vision"), read from its link when the profiles are
    /// loaded. Empty for other kinds, and nothing secret.
    pub detail: String,
    /// Switched on. A proxy the user switched off stays saved - with its
    /// check history and the rules that name it - but carries no traffic:
    /// a rule or a tab that names it is refused (never sent directly),
    /// and rotation and failover pass it by. Not the same as deleted,
    /// temporarily down (the router's health) or failing its check.
    pub enabled: bool,
    /// The subscription the key came from, which keeps it up to date.
    pub subscription_id: Option<i64>,
    /// The subscription's last list no longer had this key. It is kept
    /// (with its rules) until the user deletes it.
    pub subscription_missing: bool,
}

impl ProxyProfile {
    /// `host:port`, with brackets around IPv6 literals.
    pub fn endpoint(&self) -> String {
        format_endpoint(&self.host, self.port)
    }

    pub fn has_auth(&self) -> bool {
        !self.username.is_empty() || self.has_password
    }

    /// Identity used to detect duplicates.
    pub fn identity(&self) -> (ProxyKind, String, u16, String) {
        (
            self.kind,
            self.host.clone(),
            self.port,
            self.username.clone(),
        )
    }
}

pub(crate) fn unbracket_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
}

pub fn format_endpoint(host: &str, port: u16) -> String {
    let bare = unbracket_host(host);
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

/// What to do with the stored password when saving a profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PasswordChange {
    /// Leave whatever is stored.
    #[default]
    Keep,
    Clear,
    Set(Secret),
}

/// Validated input for creating or updating a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyDraft {
    pub name: String,
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: PasswordChange,
    pub group: String,
    pub favorite: bool,
    pub notes: String,
}

/// Unvalidated input as the UI sends it.
#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct ProxyInput {
    pub name: String,
    pub kind: Option<ProxyKind>,
    pub host: String,
    pub port: u32,
    pub username: String,
    /// `null`/absent keeps the stored password, `""` removes it.
    pub password: Option<String>,
    pub group: String,
    pub favorite: bool,
    pub notes: String,
}

impl std::fmt::Debug for ProxyInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyInput")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("the proxy address is empty")]
    EmptyHost,
    #[error("'{0}' is not a valid host name or IP address")]
    BadHost(String),
    #[error("the port must be between 1 and 65535")]
    BadPort,
    #[error("the user name is too long or contains characters a proxy cannot accept")]
    BadUsername,
    #[error("the password is too long or contains characters a proxy cannot accept")]
    BadPassword,
    #[error("a password needs a user name")]
    PasswordWithoutUsername,
    #[error("the {0} is too long")]
    TooLong(&'static str),
}

impl ModelError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            ModelError::EmptyHost => "empty_host",
            ModelError::BadHost(_) => "bad_host",
            ModelError::BadPort => "bad_port",
            ModelError::BadUsername => "bad_username",
            ModelError::BadPassword => "bad_password",
            ModelError::PasswordWithoutUsername => "password_without_username",
            ModelError::TooLong(_) => "too_long",
        }
    }
}

pub const MAX_NAME: usize = 80;
pub const MAX_GROUP: usize = 40;
pub const MAX_NOTES: usize = 500;
/// RFC 1929 limits both fields to 255 bytes; the same cap is applied to HTTP
/// proxies so a profile can change kind without becoming invalid.
pub const MAX_CREDENTIAL_BYTES: usize = 255;

/// Normalizes and validates a proxy host: a DNS name, an IPv4 address or an
/// IPv6 address (brackets optional). Rejects anything that carries a scheme,
/// a path, credentials or whitespace.
pub fn normalize_host(input: &str) -> Result<String, ModelError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ModelError::EmptyHost);
    }
    let bad = || ModelError::BadHost(trimmed.chars().take(80).collect());
    if trimmed.len() > 253 + 2 {
        return Err(bad());
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'));
    if let Some(inner) = unbracketed {
        return match inner.parse::<IpAddr>() {
            Ok(IpAddr::V6(v6)) => Ok(v6.to_string()),
            _ => Err(bad()),
        };
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "/\\@?#:[]%".contains(c))
    {
        return Err(bad());
    }
    match url::Host::parse(trimmed) {
        Ok(url::Host::Domain(domain)) => {
            let valid_labels = domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
            // All-numeric names ("1234", "1.2.3") are malformed addresses,
            // not host names.
            let numeric = domain.chars().all(|c| c.is_ascii_digit() || c == '.');
            if valid_labels && !numeric && domain.len() <= 253 {
                Ok(domain)
            } else {
                Err(bad())
            }
        }
        // Canonical addresses were handled above. What is left are the
        // shorthand spellings ("1234", "0x7f.1") that URL parsers accept;
        // in a proxy list they are far more likely to be mistakes.
        Ok(url::Host::Ipv4(_)) | Ok(url::Host::Ipv6(_)) | Err(_) => Err(bad()),
    }
}

fn credential_ok(value: &str) -> bool {
    value.len() <= MAX_CREDENTIAL_BYTES && !value.chars().any(|c| c.is_control())
}

/// Credentials must never be able to break out of a header line or a SOCKS
/// field, whatever a proxy list contains.
pub fn validate_credentials(
    kind: ProxyKind,
    username: &str,
    password: Option<&str>,
) -> Result<(), ModelError> {
    if !credential_ok(username) {
        return Err(ModelError::BadUsername);
    }
    // RFC 7617: the user-id of Basic authentication cannot contain a colon.
    if kind != ProxyKind::Socks5 && username.contains(':') {
        return Err(ModelError::BadUsername);
    }
    if let Some(password) = password {
        if !credential_ok(password) {
            return Err(ModelError::BadPassword);
        }
        if !password.is_empty() && username.is_empty() {
            return Err(ModelError::PasswordWithoutUsername);
        }
    }
    Ok(())
}

fn clean_text(value: &str, max: usize, what: &'static str) -> Result<String, ModelError> {
    let trimmed = value.trim();
    if trimmed.chars().take(max + 1).count() > max {
        return Err(ModelError::TooLong(what));
    }
    if trimmed.chars().any(char::is_control) {
        Ok(trimmed
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect())
    } else {
        Ok(trimmed.to_string())
    }
}

impl ProxyInput {
    /// Validates the input into a draft that is safe to store and to use.
    pub fn validate(mut self) -> Result<ProxyDraft, ModelError> {
        let mut password = self.password.take();
        let result = (|| {
            let kind = self.kind.unwrap_or_default();
            let host = normalize_host(&self.host)?;
            let port = u16::try_from(self.port)
                .ok()
                .filter(|p| *p != 0)
                .ok_or(ModelError::BadPort)?;
            let username = self.username.trim().to_string();
            validate_credentials(kind, &username, password.as_deref())?;
            let change = match password.take() {
                None => PasswordChange::Keep,
                Some(p) if p.is_empty() => PasswordChange::Clear,
                Some(p) => PasswordChange::Set(Secret::new(p)),
            };
            let mut name = clean_text(&self.name, MAX_NAME, "name")?;
            if name.is_empty() {
                name = format_endpoint(&host, port);
            }
            Ok(ProxyDraft {
                name,
                kind,
                host,
                port,
                username,
                password: change,
                group: clean_text(&self.group, MAX_GROUP, "group name")?,
                favorite: self.favorite,
                notes: clean_text(&self.notes, MAX_NOTES, "note")?,
            })
        })();
        if let Some(mut leftover) = password {
            zeroize::Zeroize::zeroize(&mut leftover);
        }
        result
    }
}

/// Things the user should know before trusting a proxy of this kind. The UI
/// shows the text for each code; the list is what the browser can state as
/// fact from the configuration alone.
pub fn security_notes(kind: ProxyKind, has_auth: bool) -> Vec<&'static str> {
    let mut notes = Vec::new();
    match kind {
        ProxyKind::Http => {
            // The hop to the proxy is plain TCP.
            notes.push("link_unencrypted");
            if has_auth {
                notes.push("credentials_cleartext");
            }
        }
        ProxyKind::Socks5 => {
            notes.push("link_unencrypted");
            if has_auth {
                notes.push("credentials_cleartext");
            }
        }
        ProxyKind::Https => notes.push("link_encrypted"),
        // What can be said of a VPN key depends on its link; see
        // `vless_notes` and `hysteria2_notes`.
        ProxyKind::Vless | ProxyKind::Hysteria2 => {}
    }
    // True of every proxy: its operator sees which hosts are contacted, and
    // the content of anything that is not HTTPS.
    notes.push("operator_sees_destinations");
    notes
}

/// Static metadata for the manager's editor. It never needs a password
/// or a round trip per field edit to explain transport security.
pub fn editor_options() -> serde_json::Value {
    use serde_json::json;
    let mut options = json!({});
    for kind in ProxyKind::ALL.into_iter().filter(|kind| kind.has_form()) {
        options[kind.as_str()] = json!({
            "port":kind.default_port(),
            "anonymous":security_notes(kind,false),
            "authenticated":security_notes(kind,true),
        });
    }
    options
}

/// The same for a VLESS profile, from what its link says.
pub fn vless_notes(config: &super::vless::VlessConfig) -> Vec<&'static str> {
    use super::vless::Security;
    let mut notes = Vec::new();
    match &config.security {
        // VLESS has no encryption of its own.
        Security::None => notes.push("vless_unencrypted"),
        Security::Tls {
            allow_insecure: true,
            ..
        } => notes.push("vless_certificate_unverified"),
        Security::Tls { .. } | Security::Reality { .. } => notes.push("link_encrypted"),
    }
    if !matches!(config.security, Security::None) {
        // The outer handshake is this browser's TLS library's, not the one
        // a web browser would send: an observer can tell.
        notes.push("vless_tls_fingerprint");
    }
    notes.push("operator_sees_destinations");
    notes
}

/// The same for a Hysteria 2 profile, from what its link says.
pub fn hysteria2_notes(config: &super::hysteria2::Hysteria2Config) -> Vec<&'static str> {
    use super::hysteria2::Verification;
    let mut notes = Vec::new();
    match config.verification {
        Verification::Unverified => notes.push("hysteria2_certificate_unverified"),
        Verification::Roots | Verification::Pinned(_) => notes.push("link_encrypted"),
    }
    // The handshake is the QUIC library's, not the one a browser sends.
    notes.push("hysteria2_tls_fingerprint");
    notes.push("operator_sees_destinations");
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_uses_the_same_ports_and_warnings_as_stored_profiles() {
        let options = editor_options();
        for kind in ProxyKind::ALL {
            if !kind.has_form() {
                assert!(options.get(kind.as_str()).is_none());
                continue;
            }
            let form = &options[kind.as_str()];
            assert_eq!(form["port"], kind.default_port());
            assert_eq!(
                form["authenticated"],
                serde_json::json!(security_notes(kind, true))
            );
            assert_eq!(
                form["anonymous"],
                serde_json::json!(security_notes(kind, false))
            );
        }
    }

    #[test]
    fn check_summary_ignores_failed_and_absent_timings_and_rounds_halves_up() {
        let mut failed = CheckResult::failed(CheckStatus::Timeout, "timeout", 100);
        failed.latency_ms = Some(999);
        let mut empty = failed.clone();
        empty.ok = true;
        empty.latency_ms = None;
        assert!(check_history(&[failed.clone(), empty.clone()])["average"].is_null());
        let mut first = empty.clone();
        first.latency_ms = Some(20);
        let mut last = empty.clone();
        last.latency_ms = Some(21);
        let report = check_history(&[first, failed, empty, last]);
        assert_eq!(report["average"], 21);
        assert_eq!(report["ok"], 3);
        assert_eq!(report["checks"].as_array().unwrap().len(), 4);
        assert!(report["checks"][0].get("source").is_none());
    }

    fn input(host: &str, port: u32) -> ProxyInput {
        ProxyInput {
            host: host.into(),
            port,
            ..ProxyInput::default()
        }
    }

    #[test]
    fn kinds() {
        assert_eq!(ProxyKind::parse("SOCKS5"), Some(ProxyKind::Socks5));
        assert_eq!(ProxyKind::parse("socks5h"), Some(ProxyKind::Socks5));
        assert_eq!(ProxyKind::parse(" https "), Some(ProxyKind::Https));
        assert_eq!(ProxyKind::parse("socks4"), None);
        assert_eq!(ProxyKind::parse("ftp"), None);
        for kind in ProxyKind::ALL {
            assert_eq!(ProxyKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_string(&kind).unwrap(),
                format!("\"{}\"", kind.as_str())
            );
        }
    }

    #[test]
    fn hosts() {
        assert_eq!(
            normalize_host(" Proxy.Example.COM ").unwrap(),
            "proxy.example.com"
        );
        assert_eq!(normalize_host("10.0.0.1").unwrap(), "10.0.0.1");
        assert_eq!(normalize_host("[2001:db8::1]").unwrap(), "2001:db8::1");
        assert_eq!(normalize_host("2001:DB8::1").unwrap(), "2001:db8::1");
        assert_eq!(normalize_host("localhost").unwrap(), "localhost");
        assert_eq!(normalize_host("my_proxy.lan").unwrap(), "my_proxy.lan");
        assert_eq!(
            normalize_host("прокси.рф").unwrap(),
            "xn--h1adldfi.xn--p1ai"
        );
        for bad in [
            "",
            "  ",
            "http://proxy.example.com",
            "proxy.example.com/path",
            "user@proxy.example.com",
            "proxy.example.com:8080",
            "proxy example.com",
            "proxy\r\nHost: evil",
            "-bad.example.com",
            "a..b",
            "1234",
            "1.2.3",
            "999.1.1.1",
            "[10.0.0.1]",
            "[::1",
            "%00",
        ] {
            assert!(normalize_host(bad).is_err(), "{bad:?} must be rejected");
        }
        assert!(normalize_host(&"a".repeat(300)).is_err());
    }

    #[test]
    fn draft_validation() {
        let draft = input("proxy.example.com", 8080).validate().unwrap();
        assert_eq!(draft.name, "proxy.example.com:8080");
        assert_eq!(draft.kind, ProxyKind::Http);
        assert_eq!(draft.password, PasswordChange::Keep);

        assert_eq!(input("h.example", 0).validate(), Err(ModelError::BadPort));
        assert_eq!(
            input("h.example", 70000).validate(),
            Err(ModelError::BadPort)
        );
        assert_eq!(input("", 80).validate(), Err(ModelError::EmptyHost));

        let v6 = input("::1", 1080).validate().unwrap();
        assert_eq!(v6.name, "[::1]:1080");
    }

    #[test]
    fn password_changes() {
        let mut with = input("h.example", 80);
        with.username = "user".into();
        with.password = Some("p:a:s:s".into());
        assert_eq!(
            with.validate().unwrap().password,
            PasswordChange::Set(Secret::new("p:a:s:s"))
        );

        let mut clear = input("h.example", 80);
        clear.password = Some(String::new());
        assert_eq!(clear.validate().unwrap().password, PasswordChange::Clear);

        let mut orphan = input("h.example", 80);
        orphan.password = Some("secret".into());
        assert_eq!(orphan.validate(), Err(ModelError::PasswordWithoutUsername));
    }

    #[test]
    fn credentials_cannot_inject_protocol_data() {
        for bad in ["user\r\nX-Injected: 1", "user\n", "user\0", "tab\tuser"] {
            assert_eq!(
                validate_credentials(ProxyKind::Http, bad, None),
                Err(ModelError::BadUsername),
                "{bad:?}"
            );
            assert_eq!(
                validate_credentials(ProxyKind::Socks5, "user", Some(bad)),
                Err(ModelError::BadPassword),
                "{bad:?}"
            );
        }
        // A colon would shift the boundary between user and password in
        // Basic authentication.
        assert_eq!(
            validate_credentials(ProxyKind::Http, "us:er", Some("p")),
            Err(ModelError::BadUsername)
        );
        assert!(validate_credentials(ProxyKind::Socks5, "us:er", Some("p")).is_ok());
        assert!(validate_credentials(ProxyKind::Http, &"u".repeat(255), Some("p")).is_ok());
        assert!(validate_credentials(ProxyKind::Http, &"u".repeat(256), Some("p")).is_err());
        assert!(validate_credentials(ProxyKind::Http, "u", Some(&"p".repeat(256))).is_err());
    }

    #[test]
    fn text_fields_are_cleaned_and_bounded() {
        let mut named = input("h.example", 80);
        named.name = "  My\tproxy\n ".into();
        named.group = "EU".into();
        let draft = named.validate().unwrap();
        assert_eq!(draft.name, "My proxy");
        assert_eq!(draft.group, "EU");

        let mut long = input("h.example", 80);
        long.name = "x".repeat(81);
        assert_eq!(long.validate(), Err(ModelError::TooLong("name")));
    }

    #[test]
    fn debug_output_never_contains_the_password() {
        let mut secret = input("h.example", 80);
        secret.username = "user".into();
        secret.password = Some("hunter2".into());
        let printed = format!("{secret:?}");
        assert!(!printed.contains("hunter2"));
        let printed = format!("{:?}", secret.validate().unwrap());
        assert!(!printed.contains("hunter2"));
    }

    #[test]
    fn notes_by_kind() {
        assert_eq!(
            security_notes(ProxyKind::Http, true),
            vec![
                "link_unencrypted",
                "credentials_cleartext",
                "operator_sees_destinations"
            ]
        );
        assert_eq!(
            security_notes(ProxyKind::Socks5, false),
            vec!["link_unencrypted", "operator_sees_destinations"]
        );
        assert_eq!(
            security_notes(ProxyKind::Https, true),
            vec!["link_encrypted", "operator_sees_destinations"]
        );
    }

    #[test]
    fn reliability_percent() {
        assert_eq!(Reliability::default().percent(), None);
        assert_eq!(Reliability { ok: 9, total: 10 }.percent(), Some(90));
        assert_eq!(Reliability { ok: 2, total: 3 }.percent(), Some(67));
        assert_eq!(Reliability { ok: 0, total: 4 }.percent(), Some(0));
        assert_eq!(
            Reliability {
                ok: u32::MAX,
                total: u32::MAX
            }
            .percent(),
            Some(100)
        );
    }

    #[test]
    fn clean_text_rejects_oversized_and_replaces_control_chars() {
        assert_eq!(clean_text("  ok  ", 10, "name").unwrap(), "ok");
        assert_eq!(clean_text("a\0b\tc", 10, "name").unwrap(), "a b c");
        assert_eq!(
            clean_text(&"x".repeat(MAX_NAME + 1), MAX_NAME, "name"),
            Err(ModelError::TooLong("name"))
        );
        assert_eq!(
            normalize_host("::ffff:192.0.2.1").unwrap(),
            "::ffff:192.0.2.1"
        );
        assert!(normalize_host("proxy.example.com.").is_err());
    }

    #[test]
    fn format_endpoint_and_kind_parse_handle_ipv6_and_aliases() {
        assert_eq!(format_endpoint("::1", 443), "[::1]:443");
        assert_eq!(format_endpoint("[::1]", 443), "[::1]:443");
        assert_eq!(format_endpoint("2001:db8::1", 8443), "[2001:db8::1]:8443");
        assert_eq!(format_endpoint("example.com", 80), "example.com:80");
        assert_eq!(ProxyKind::parse("  HY2  "), Some(ProxyKind::Hysteria2));
        assert_eq!(ProxyKind::parse("Socks"), Some(ProxyKind::Socks5));
        assert_eq!(ProxyKind::parse("VLESS"), Some(ProxyKind::Vless));
        assert_eq!(ProxyKind::parse("shadowsocks"), None);
    }
}
