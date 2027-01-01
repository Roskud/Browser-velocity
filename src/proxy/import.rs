//! Importing and exporting proxy lists.
//!
//! The format of a list is chosen explicitly by the user. Guessing is unsafe
//! here: `host:port:user:password` and an IPv6 address are both runs of
//! colon-separated fields, and a wrong guess would silently turn part of a
//! password into something else.

use std::borrow::Cow;

use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};

use super::model::{
    format_endpoint, normalize_host, validate_credentials, ModelError, PasswordChange, ProxyDraft,
    ProxyKind,
};
use crate::security::Secret;

/// Line format of a proxy list.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListFormat {
    /// `host:port`
    HostPort,
    /// `host:port:user:password`
    HostPortUserPass,
    /// `user:password@host:port`
    UserPassAtHostPort,
    /// `scheme://[user:password@]host:port`
    Url,
}

impl ListFormat {
    pub const fn example(self) -> &'static str {
        match self {
            ListFormat::HostPort => "host:port",
            ListFormat::HostPortUserPass => "host:port:user:password",
            ListFormat::UserPassAtHostPort => "user:password@host:port",
            ListFormat::Url => "scheme://user:password@host:port",
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct ImportOptions {
    pub format: ListFormat,
    /// Kind of proxy for lines that do not name a scheme.
    #[serde(default)]
    pub kind: ProxyKind,
    /// Group assigned to every imported proxy.
    #[serde(default)]
    pub group: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LineError {
    #[error("expected {0}")]
    WrongShape(&'static str),
    #[error("unknown proxy type '{0}'")]
    UnknownScheme(String),
    #[error("{0}")]
    Invalid(#[from] ModelError),
    #[error("the line is too long")]
    TooLong,
    #[error("a VPN key is added by its link, not as a line of a list")]
    KeyNeedsLink,
}

impl LineError {
    pub fn code(&self) -> &'static str {
        match self {
            LineError::WrongShape(_) => "wrong_shape",
            LineError::UnknownScheme(_) => "unknown_scheme",
            LineError::Invalid(err) => err.code(),
            LineError::TooLong => "too_long",
            LineError::KeyNeedsLink => "key_needs_link",
        }
    }
}

/// A rejected line. The line text itself is not kept: it may contain a
/// password, and error lists end up in the UI and in logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rejected {
    /// 1-based line number in the input.
    pub line: usize,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub accepted: Vec<ProxyDraft>,
    pub rejected: Vec<Rejected>,
    /// Lines that repeat an earlier line of the same input.
    pub duplicates: usize,
    /// Lines dropped because the input exceeded [`MAX_LINES`].
    pub truncated: usize,
}

/// Limits that keep a pasted file from stalling the UI.
pub const MAX_LINES: usize = 5000;
pub const MAX_LINE_BYTES: usize = 2048;

/// Splits `host:port` where host may be a bracketed IPv6 literal. Returns the
/// host, the port text and whatever follows the port (after a colon).
fn split_host_port(text: &str) -> Option<(&str, &str, Option<&str>)> {
    let (host, rest) = if let Some(after) = text.strip_prefix('[') {
        let end = after.find(']')?;
        let rest = after[end + 1..].strip_prefix(':')?;
        (&text[..end + 2], rest)
    } else {
        text.split_once(':')?
    };
    match rest.split_once(':') {
        Some((port, tail)) => Some((host, port, Some(tail))),
        None => Some((host, rest, None)),
    }
}

fn parse_port(text: &str) -> Result<u16, LineError> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LineError::Invalid(ModelError::BadPort));
    }
    text.parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or(LineError::Invalid(ModelError::BadPort))
}

/// Percent-decodes one credential field of a `UserPassAtHostPort`/`Url`
/// line - `export_list`'s `ExportFormat::Url` percent-encodes a user name
/// or password before writing it for exactly this reason: unlike
/// `HostPortUserPass`, a plain, unescaped `:` inside either field cannot
/// otherwise be told apart from the separator. Lossy: a field this browser
/// never wrote itself is not expected to come back invalid UTF-8, and a
/// line that fails for some other reason is already rejected elsewhere.
fn decode(field: &str) -> Cow<'_, str> {
    percent_decode_str(field).decode_utf8_lossy()
}

struct Fields<'a> {
    kind: ProxyKind,
    host: &'a str,
    port: u16,
    username: Cow<'a, str>,
    password: Option<Cow<'a, str>>,
}

/// Parses one non-empty, non-comment line.
fn parse_line(line: &str, options: &ImportOptions) -> Result<ProxyDraft, LineError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(LineError::TooLong);
    }
    // An explicit scheme is accepted in every format and overrides the
    // default kind.
    let (kind, body) = match line.split_once("://") {
        Some((scheme, rest)) => (
            ProxyKind::parse(scheme)
                .ok_or_else(|| LineError::UnknownScheme(scheme.chars().take(16).collect()))?,
            rest.trim_end_matches('/'),
        ),
        None => (options.kind, line),
    };
    // A VPN key is its whole link, which the list does not hold: it is added
    // from its link, and a line of a list cannot stand for it.
    if kind.is_key() {
        return Err(LineError::KeyNeedsLink);
    }
    let shape = LineError::WrongShape(options.format.example());
    let fields = match options.format {
        ListFormat::HostPort => {
            let (host, port, tail) = split_host_port(body).ok_or(shape.clone())?;
            if tail.is_some() {
                return Err(shape);
            }
            Fields {
                kind,
                host,
                port: parse_port(port)?,
                username: Cow::Borrowed(""),
                password: None,
            }
        }
        ListFormat::HostPortUserPass => {
            let (host, port, tail) = split_host_port(body).ok_or(shape.clone())?;
            // Everything after the user name is the password, so passwords
            // containing colons survive. (This format has no escaping of
            // its own, unlike UserPassAtHostPort/Url below - a user name
            // with a colon, legal for SOCKS5, cannot round-trip through it;
            // that is this format's own long-standing convention, shared
            // with every plain `ip:port:user:pass` list in the wild, not a
            // bug to fix here.)
            let (username, password) = tail.and_then(|t| t.split_once(':')).ok_or(shape)?;
            Fields {
                kind,
                host,
                port: parse_port(port)?,
                username: Cow::Borrowed(username),
                password: Some(Cow::Borrowed(password)),
            }
        }
        ListFormat::UserPassAtHostPort | ListFormat::Url => {
            // The last '@' separates credentials from the address, so a
            // password may contain '@'.
            let (credentials, address) = match body.rsplit_once('@') {
                Some((credentials, address)) => (Some(credentials), address),
                None => (None, body),
            };
            if credentials.is_none() && options.format == ListFormat::UserPassAtHostPort {
                return Err(shape);
            }
            if options.format == ListFormat::Url && !line.contains("://") {
                return Err(shape);
            }
            let (host, port, tail) = split_host_port(address).ok_or(shape.clone())?;
            if tail.is_some() {
                return Err(shape);
            }
            // Percent-decoded, as the matching export below percent-encodes:
            // the only one of these formats that looks like a real URL, so
            // the only one where a `:` in the user name (legal for SOCKS5,
            // where RFC 7617's Basic-auth restriction does not apply) can
            // survive without being read as the user/password separator.
            let (username, password) = match credentials {
                Some(credentials) => match credentials.split_once(':') {
                    Some((username, password)) => (decode(username), Some(decode(password))),
                    None => (decode(credentials), None),
                },
                None => (Cow::Borrowed(""), None),
            };
            Fields {
                kind,
                host,
                port: parse_port(port)?,
                username,
                password,
            }
        }
    };
    let host = normalize_host(fields.host)?;
    let username = fields.username.to_string();
    validate_credentials(fields.kind, &username, fields.password.as_deref())?;
    let password = match fields.password {
        Some(password) if !password.is_empty() => PasswordChange::Set(Secret::new(password)),
        _ => PasswordChange::Clear,
    };
    Ok(ProxyDraft {
        name: format_endpoint(&host, fields.port),
        kind: fields.kind,
        host,
        port: fields.port,
        username,
        password,
        group: options.group.trim().chars().take(40).collect(),
        favorite: false,
        notes: String::new(),
    })
}

/// Result of parsing a single pasted proxy line (`host:port`,
/// `user:pass@host:port`, `host:port@user:pass`, `host:port:user:pass`,
/// `user:pass:host:port`, `[IPv6]:port`, optionally prefixed with a scheme).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ParsedSingleLine {
    pub scheme: Option<String>,
    pub kind: Option<ProxyKind>,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

fn surely_host(host: &str) -> bool {
    host.contains('.') || host.contains(':') || host.eq_ignore_ascii_case("localhost")
}

fn parse_single_host_port(text: &str) -> Option<(String, u16)> {
    let (raw_host, raw_port, tail) = split_host_port(text.trim())?;
    if tail.is_some() {
        return None;
    }
    let port = parse_port(raw_port).ok()?;
    let host = super::model::normalize_host(raw_host).ok()?;
    Some((host, port))
}

fn parse_single_auth(text: &str) -> Option<(String, String)> {
    let (raw_user, raw_pass) = match text.split_once(':') {
        Some((u, p)) => (u, p),
        None => (text, ""),
    };
    if raw_user.is_empty() {
        return None;
    }
    Some((decode(raw_user).into_owned(), decode(raw_pass).into_owned()))
}

/// Parses one pasted proxy line using the same canonical host, port, scheme
/// and credential rules as batch import (`model::normalize_host`, `ProxyKind::parse`).
/// Rejects unsupported schemes (`socks4`/`socks4a`), IPv6 zone IDs and all-numeric hosts.
pub fn parse_single_line(text: &str) -> Option<ParsedSingleLine> {
    let mut non_empty = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = non_empty.next()?;
    if non_empty.next().is_some() || line.len() > MAX_LINE_BYTES {
        return None;
    }
    if line.chars().any(char::is_whitespace) {
        return None;
    }
    let (scheme, kind, rest) = match line.split_once("://") {
        Some((raw_scheme, after)) => {
            let lower = raw_scheme.to_ascii_lowercase();
            let parsed_kind = if matches!(lower.as_str(), "socks4" | "socks4a") {
                None
            } else {
                let k = ProxyKind::parse(&lower)?;
                if k.is_key() {
                    return None;
                }
                Some(k)
            };
            (Some(lower), parsed_kind, after.trim_end_matches('/'))
        }
        None => (None, None, line.trim_end_matches('/')),
    };
    if rest.is_empty() {
        return None;
    }
    let build = |(host, port): (String, u16), auth: Option<(String, String)>| {
        let (username, password) = match auth {
            Some((u, p)) => (Some(u), Some(p)),
            None => (None, None),
        };
        ParsedSingleLine {
            scheme: scheme.clone(),
            kind,
            host,
            port,
            username,
            password,
        }
    };

    if let Some((before, after)) = rest.rsplit_once('@') {
        let address = parse_single_host_port(after);
        let first = (!before.contains('@'))
            .then(|| parse_single_host_port(before))
            .flatten();
        if let Some(first_addr) = first {
            if address.is_none()
                || (surely_host(&first_addr.0)
                    && address.as_ref().is_some_and(|a| !surely_host(&a.0)))
            {
                if let Some(auth) = parse_single_auth(after) {
                    return Some(build(first_addr, Some(auth)));
                }
            }
        }
        if let Some(addr) = address {
            if let Some(auth) = parse_single_auth(before) {
                return Some(build(addr, Some(auth)));
            }
        }
    }

    if let Some(plain) = parse_single_host_port(rest) {
        return Some(build(plain, None));
    }

    if rest.starts_with('[') {
        let close = rest.find(']')?;
        let after_bracket = rest.get(close + 2..)?;
        let port_rel = after_bracket.find(':')?;
        let port_end = close + 2 + port_rel;
        let addr = parse_single_host_port(&rest[..port_end])?;
        let auth = parse_single_auth(&rest[port_end + 1..])?;
        return Some(build(addr, Some(auth)));
    }

    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() < 4 {
        return None;
    }
    let addr = parse_single_host_port(&format!("{}:{}", parts[0], parts[1]));
    let swapped = (parts.len() == 4)
        .then(|| parse_single_host_port(&format!("{}:{}", parts[2], parts[3])))
        .flatten();
    if let Some(swapped_addr) = swapped {
        if addr.is_none()
            || (surely_host(&swapped_addr.0) && addr.as_ref().is_some_and(|a| !surely_host(&a.0)))
        {
            if let Some(auth) = parse_single_auth(&format!("{}:{}", parts[0], parts[1])) {
                return Some(build(swapped_addr, Some(auth)));
            }
        }
    }
    let addr = addr?;
    let auth = parse_single_auth(&parts[2..].join(":"))?;
    Some(build(addr, Some(auth)))
}

/// Parses a pasted or loaded list. Blank lines and lines starting with `#`
/// are skipped. Nothing is stored by this function.
pub fn parse_list(text: &str, options: &ImportOptions) -> ImportReport {
    let mut report = ImportReport::default();
    let mut seen = std::collections::HashSet::new();
    let mut considered = 0;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        considered += 1;
        if considered > MAX_LINES {
            report.truncated += 1;
            continue;
        }
        match parse_line(line, options) {
            Ok(draft) => {
                let identity = (
                    draft.kind,
                    draft.host.clone(),
                    draft.port,
                    draft.username.clone(),
                );
                if seen.insert(identity) {
                    report.accepted.push(draft);
                } else {
                    report.duplicates += 1;
                }
            }
            Err(err) => report.rejected.push(Rejected {
                line: index + 1,
                code: err.code(),
                message: err.to_string(),
            }),
        }
    }
    report
}

/// A proxy to export. The password is present only when the user explicitly
/// asked for passwords to be included.
pub struct ExportEntry<'a> {
    pub name: &'a str,
    pub kind: ProxyKind,
    pub host: &'a str,
    pub port: u16,
    pub username: &'a str,
    pub password: Option<&'a Secret>,
    pub group: &'a str,
    pub favorite: bool,
}

/// Export formats: the import line formats plus JSON, which also carries
/// names, groups and favorites.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    HostPort,
    HostPortUserPass,
    Url,
    Json,
}

/// Renders a list. Passwords appear only for entries that carry one; whether
/// they do is decided by the caller from the user's explicit choice.
pub fn export_list(entries: &[ExportEntry<'_>], format: ExportFormat) -> String {
    let mut out = String::new();
    match format {
        ExportFormat::HostPort => {
            for e in entries {
                out.push_str(&format_endpoint(e.host, e.port));
                out.push('\n');
            }
        }
        ExportFormat::HostPortUserPass => {
            for e in entries {
                out.push_str(&format_endpoint(e.host, e.port));
                if !e.username.is_empty() {
                    out.push(':');
                    out.push_str(e.username);
                    out.push(':');
                    out.push_str(e.password.map(Secret::expose).unwrap_or(""));
                }
                out.push('\n');
            }
        }
        ExportFormat::Url => {
            for e in entries {
                out.push_str(e.kind.as_str());
                out.push_str("://");
                if !e.username.is_empty() {
                    // Percent-encoded: this is the one format that looks
                    // like a real URL, and a plain `:` or `@` inside either
                    // field would otherwise be read back as the
                    // user/password separator or the one before the host -
                    // `parse_line`'s matching `UserPassAtHostPort | Url` arm
                    // decodes it back.
                    for chunk in utf8_percent_encode(e.username, NON_ALPHANUMERIC) {
                        out.push_str(chunk);
                    }
                    if let Some(password) = e.password {
                        out.push(':');
                        for chunk in utf8_percent_encode(password.expose(), NON_ALPHANUMERIC) {
                            out.push_str(chunk);
                        }
                    }
                    out.push('@');
                }
                out.push_str(&format_endpoint(e.host, e.port));
                out.push('\n');
            }
        }
        ExportFormat::Json => {
            let list: Vec<serde_json::Value> = entries
                .iter()
                .map(|e| {
                    let mut item = serde_json::json!({
                        "name": e.name,
                        "type": e.kind,
                        "host": e.host,
                        "port": e.port,
                        "group": e.group,
                        "favorite": e.favorite,
                    });
                    if !e.username.is_empty() {
                        item["username"] = e.username.into();
                    }
                    if let Some(password) = e.password {
                        item["password"] = password.expose().into();
                    }
                    item
                })
                .collect();
            out = serde_json::to_string_pretty(&serde_json::json!({
                "format": "velocity-proxies",
                "version": 1,
                "proxies": list,
            }))
            .unwrap_or_default();
            out.push('\n');
        }
    }
    out
}

/// Reads a JSON export back. Entries that fail validation are reported like
/// rejected lines (numbered by position in the array).
pub fn parse_json(text: &str, group: &str) -> Result<ImportReport, String> {
    #[derive(Deserialize)]
    struct File {
        format: String,
        // Each entry is deserialized into `Item` on its own, below - not as
        // part of this one `serde_json::from_str`, or one entry with, say,
        // a `port` that will not fit `u32` would fail the whole file and
        // discard every other, valid entry with it, unlike the line-based
        // formats (`parse_list`), which reject only the one bad line.
        proxies: Vec<serde_json::Value>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(default)]
        name: String,
        #[serde(rename = "type", default)]
        kind: ProxyKind,
        host: String,
        port: u32,
        #[serde(default)]
        username: String,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        group: String,
        #[serde(default)]
        favorite: bool,
    }
    let file: File = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("not a Velocity proxy export: {err}"))?;
    if file.format != "velocity-proxies" {
        return Err("not a Velocity proxy export".into());
    }
    let mut report = ImportReport::default();
    let mut seen = std::collections::HashSet::new();
    for (index, value) in file.proxies.into_iter().enumerate() {
        if index >= MAX_LINES {
            report.truncated += 1;
            continue;
        }
        let item: Item = match serde_json::from_value(value) {
            Ok(item) => item,
            Err(err) => {
                report.rejected.push(Rejected {
                    line: index + 1,
                    code: "wrong_shape",
                    message: err.to_string(),
                });
                continue;
            }
        };
        let input = super::model::ProxyInput {
            name: item.name,
            kind: Some(item.kind),
            host: item.host,
            port: item.port,
            username: item.username,
            // In an import an absent password means "none", not "keep".
            password: Some(item.password.unwrap_or_default()),
            group: if group.trim().is_empty() {
                item.group
            } else {
                group.to_string()
            },
            favorite: item.favorite,
            notes: String::new(),
        };
        match input.validate() {
            Ok(draft) => {
                let identity = (
                    draft.kind,
                    draft.host.clone(),
                    draft.port,
                    draft.username.clone(),
                );
                if seen.insert(identity) {
                    report.accepted.push(draft);
                } else {
                    report.duplicates += 1;
                }
            }
            Err(err) => report.rejected.push(Rejected {
                line: index + 1,
                code: err.code(),
                message: err.to_string(),
            }),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(format: ListFormat) -> ImportOptions {
        ImportOptions {
            format,
            kind: ProxyKind::Http,
            group: String::new(),
        }
    }

    fn password(draft: &ProxyDraft) -> Option<String> {
        match &draft.password {
            PasswordChange::Set(secret) => Some(secret.expose().to_string()),
            _ => None,
        }
    }

    #[test]
    fn host_port_format() {
        let report = parse_list(
            "# my list\n\n1.2.3.4:8080\nproxy.example.com:3128\n[2001:db8::1]:1080\n",
            &options(ListFormat::HostPort),
        );
        assert!(report.rejected.is_empty(), "{:?}", report.rejected);
        let hosts: Vec<_> = report
            .accepted
            .iter()
            .map(|d| (d.host.as_str(), d.port))
            .collect();
        assert_eq!(
            hosts,
            vec![
                ("1.2.3.4", 8080),
                ("proxy.example.com", 3128),
                ("2001:db8::1", 1080)
            ]
        );
        assert!(report.accepted.iter().all(|d| d.username.is_empty()));
        assert_eq!(report.accepted[2].name, "[2001:db8::1]:1080");
    }

    #[test]
    fn host_port_user_pass_format() {
        let report = parse_list(
            "1.2.3.4:8080:alice:s3cret\nproxy.example.com:3128:bob:pa:ss:word\n[::1]:1080:u:p\n",
            &options(ListFormat::HostPortUserPass),
        );
        assert!(report.rejected.is_empty(), "{:?}", report.rejected);
        assert_eq!(report.accepted[0].username, "alice");
        assert_eq!(password(&report.accepted[0]).as_deref(), Some("s3cret"));
        // The password keeps its colons.
        assert_eq!(report.accepted[1].username, "bob");
        assert_eq!(password(&report.accepted[1]).as_deref(), Some("pa:ss:word"));
        assert_eq!(report.accepted[2].host, "::1");
    }

    #[test]
    fn the_chosen_format_is_enforced() {
        // A credentials line is not silently accepted as host:port ...
        let report = parse_list(
            "1.2.3.4:8080:alice:s3cret\n",
            &options(ListFormat::HostPort),
        );
        assert!(report.accepted.is_empty());
        assert_eq!(report.rejected[0].code, "wrong_shape");
        assert_eq!(report.rejected[0].line, 1);
        // ... and a bare address is not accepted where credentials are
        // expected.
        let report = parse_list("1.2.3.4:8080\n", &options(ListFormat::HostPortUserPass));
        assert!(report.accepted.is_empty());
        assert_eq!(report.rejected[0].code, "wrong_shape");
    }

    #[test]
    fn rejected_lines_do_not_echo_their_content() {
        let report = parse_list(
            "bad host:8080:alice:TopSecretPassword\n",
            &options(ListFormat::HostPortUserPass),
        );
        assert_eq!(report.rejected.len(), 1);
        let printed = format!("{:?}", report.rejected);
        assert!(!printed.contains("TopSecretPassword"), "{printed}");
    }

    #[test]
    fn at_and_url_formats() {
        let report = parse_list(
            "alice:p@ss@proxy.example.com:8080\n",
            &options(ListFormat::UserPassAtHostPort),
        );
        assert_eq!(report.accepted[0].username, "alice");
        assert_eq!(password(&report.accepted[0]).as_deref(), Some("p@ss"));
        assert_eq!(report.accepted[0].host, "proxy.example.com");

        let report = parse_list(
            "socks5://bob:pw@10.0.0.1:1080\nhttps://secure.example.com:443/\nhttp://10.0.0.2:3128\n10.0.0.3:80\n",
            &options(ListFormat::Url),
        );
        assert_eq!(report.accepted.len(), 3);
        assert_eq!(report.accepted[0].kind, ProxyKind::Socks5);
        assert_eq!(report.accepted[1].kind, ProxyKind::Https);
        assert_eq!(report.accepted[1].port, 443);
        assert_eq!(report.accepted[2].kind, ProxyKind::Http);
        // A URL list requires the scheme.
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].line, 4);
    }

    #[test]
    fn scheme_prefix_overrides_default_kind_in_plain_formats() {
        let report = parse_list(
            "socks5://1.2.3.4:1080\n1.2.3.5:8080\nftp://1.2.3.6:21\n",
            &options(ListFormat::HostPort),
        );
        assert_eq!(report.accepted[0].kind, ProxyKind::Socks5);
        assert_eq!(report.accepted[1].kind, ProxyKind::Http);
        assert_eq!(report.rejected[0].code, "unknown_scheme");
    }

    #[test]
    fn a_vpn_key_scheme_in_a_list_is_refused_and_says_so() {
        let report = parse_list(
            "vless://198.51.100.1:443\nhysteria2://198.51.100.2:443\nsocks5://1.2.3.4:1080\n",
            &options(ListFormat::HostPort),
        );
        assert_eq!(report.accepted.len(), 1);
        assert_eq!(report.accepted[0].kind, ProxyKind::Socks5);
        assert_eq!(report.rejected.len(), 2);
        assert!(report
            .rejected
            .iter()
            .all(|line| line.code == "key_needs_link"));
    }

    #[test]
    fn invalid_values_are_reported_per_line() {
        let report = parse_list(
            "1.2.3.4:0:u:p\n1.2.3.4:99999:u:p\n:8080:u:p\nhost.example:80:us\u{1}er:pw\nhost.example:80:user:ok\n",
            &options(ListFormat::HostPortUserPass),
        );
        assert_eq!(report.accepted.len(), 1);
        let rejected: Vec<_> = report.rejected.iter().map(|r| (r.line, r.code)).collect();
        assert_eq!(
            rejected,
            vec![
                (1, "bad_port"),
                (2, "bad_port"),
                (3, "empty_host"),
                (4, "bad_username")
            ]
        );
    }

    #[test]
    fn duplicates_and_limits() {
        let report = parse_list(
            "1.2.3.4:80\n1.2.3.4:80\n1.2.3.4:81\n",
            &options(ListFormat::HostPort),
        );
        assert_eq!(report.accepted.len(), 2);
        assert_eq!(report.duplicates, 1);

        let big: String = (0..MAX_LINES + 7)
            .map(|i| format!("10.{}.{}.{}:8080\n", i / 65536, (i / 256) % 256, i % 256))
            .collect();
        let report = parse_list(&big, &options(ListFormat::HostPort));
        assert_eq!(report.accepted.len(), MAX_LINES);
        assert_eq!(report.truncated, 7);

        let long = format!("{}:80\n", "a".repeat(MAX_LINE_BYTES));
        let report = parse_list(&long, &options(ListFormat::HostPort));
        assert_eq!(report.rejected[0].code, "too_long");
    }

    #[test]
    fn group_and_bom() {
        let mut opts = options(ListFormat::HostPort);
        opts.group = " EU ".into();
        let report = parse_list("\u{feff}1.2.3.4:80\r\n5.6.7.8:81\r\n", &opts);
        assert_eq!(report.accepted.len(), 2);
        assert_eq!(report.accepted[0].group, "EU");
    }

    fn entries<'a>(secret: Option<&'a Secret>) -> Vec<ExportEntry<'a>> {
        vec![
            ExportEntry {
                name: "Paris",
                kind: ProxyKind::Socks5,
                host: "10.0.0.1",
                port: 1080,
                username: "alice",
                password: secret,
                group: "EU",
                favorite: true,
            },
            ExportEntry {
                name: "Open",
                kind: ProxyKind::Http,
                host: "2001:db8::1",
                port: 8080,
                username: "",
                password: None,
                group: "",
                favorite: false,
            },
        ]
    }

    #[test]
    fn export_without_passwords_contains_none() {
        for format in [
            ExportFormat::HostPort,
            ExportFormat::HostPortUserPass,
            ExportFormat::Url,
            ExportFormat::Json,
        ] {
            let text = export_list(&entries(None), format);
            assert!(!text.contains("s3cret"), "{format:?}: {text}");
        }
        assert_eq!(
            export_list(&entries(None), ExportFormat::HostPort),
            "10.0.0.1:1080\n[2001:db8::1]:8080\n"
        );
        assert_eq!(
            export_list(&entries(None), ExportFormat::HostPortUserPass),
            "10.0.0.1:1080:alice:\n[2001:db8::1]:8080\n"
        );
        assert_eq!(
            export_list(&entries(None), ExportFormat::Url),
            "socks5://alice@10.0.0.1:1080\nhttp://[2001:db8::1]:8080\n"
        );
    }

    #[test]
    fn export_import_roundtrip_with_passwords() {
        let secret = Secret::new("s3:cret");
        let text = export_list(&entries(Some(&secret)), ExportFormat::Url);
        let report = parse_list(&text, &options(ListFormat::Url));
        assert_eq!(report.accepted.len(), 2);
        assert_eq!(report.accepted[0].kind, ProxyKind::Socks5);
        assert_eq!(password(&report.accepted[0]).as_deref(), Some("s3:cret"));
        assert_eq!(report.accepted[1].host, "2001:db8::1");

        let json = export_list(&entries(Some(&secret)), ExportFormat::Json);
        let report = parse_json(&json, "").unwrap();
        assert_eq!(report.accepted.len(), 2);
        assert_eq!(report.accepted[0].name, "Paris");
        assert_eq!(report.accepted[0].group, "EU");
        assert!(report.accepted[0].favorite);
        assert_eq!(password(&report.accepted[0]).as_deref(), Some("s3:cret"));
        assert_eq!(report.accepted[1].password, PasswordChange::Clear);

        assert!(parse_json("{\"format\":\"other\",\"proxies\":[]}", "").is_err());
        assert!(parse_json("not json", "").is_err());
    }

    #[test]
    fn one_malformed_json_entry_does_not_discard_the_rest() {
        // `port` does not fit a negative number or a string; a single such
        // entry anywhere in the array must reject only itself, the same
        // way one bad line does in the line-based formats - not fail the
        // whole array and discard every entry around it.
        let report = parse_json(
            r#"{"format":"velocity-proxies","proxies":[
                {"host":"good-one.example","port":1080},
                {"host":"bad-port.example","port":-1},
                {"host":"bad-type.example","port":"not a number"},
                {"host":"good-two.example","port":1081}
            ]}"#,
            "",
        )
        .unwrap();
        assert_eq!(
            report.accepted.iter().map(|p| &p.host).collect::<Vec<_>>(),
            vec!["good-one.example", "good-two.example"]
        );
        assert_eq!(report.rejected.len(), 2);
        assert_eq!(report.rejected[0].line, 2);
        assert_eq!(report.rejected[1].line, 3);
    }

    #[test]
    fn a_socks5_user_name_with_a_colon_survives_the_url_format() {
        // RFC 7617's Basic-auth restriction on ':' in a user name is not
        // SOCKS5's own rule (validate_credentials allows it there); the Url
        // format must still tell such a user name apart from the
        // user/password separator, by percent-encoding it on the way out.
        let secret = Secret::new("pw");
        let entry = [ExportEntry {
            name: "x",
            kind: ProxyKind::Socks5,
            host: "10.0.0.1",
            port: 1080,
            username: "us:er",
            password: Some(&secret),
            group: "",
            favorite: false,
        }];
        let text = export_list(&entry, ExportFormat::Url);
        assert!(
            !text.contains("us:er"),
            "a literal ':' would be read back as the separator: {text}"
        );
        let report = parse_list(&text, &options(ListFormat::Url));
        assert_eq!(report.rejected, Vec::new());
        assert_eq!(report.accepted.len(), 1);
        assert_eq!(report.accepted[0].username, "us:er");
        assert_eq!(password(&report.accepted[0]).as_deref(), Some("pw"));
    }

    #[test]
    fn port_with_plus_sign_is_rejected() {
        let report = parse_list(
            "10.0.0.1:+8080\n10.0.0.2:8080\n",
            &options(ListFormat::HostPort),
        );
        assert_eq!(report.accepted.len(), 1);
        assert_eq!(report.accepted[0].host, "10.0.0.2");
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].code, "bad_port");
    }

    #[test]
    fn parse_json_deduplicates_and_truncates_at_max_lines() {
        let mut items = Vec::with_capacity(MAX_LINES + 5);
        items.push(serde_json::json!({"host":"dup.example","port":8080}));
        items.push(serde_json::json!({"host":"dup.example","port":8080}));
        for i in 0..(MAX_LINES + 3) {
            items.push(serde_json::json!({"host":format!("h{i}.example"),"port":8080}));
        }
        let doc = serde_json::json!({"format":"velocity-proxies","proxies":items}).to_string();
        let report = parse_json(&format!("\u{feff}{doc}"), "EU").unwrap();
        assert_eq!(report.duplicates, 1);
        assert_eq!(report.accepted.len(), MAX_LINES - 1);
        assert_eq!(report.truncated, 5);
        assert_eq!(report.accepted[0].group, "EU");
    }

    #[test]
    fn parse_single_line_uses_canonical_model_rules() {
        let p = parse_single_line("socks5://user:p%40ss@198.51.100.4:1080").unwrap();
        assert_eq!(p.kind, Some(ProxyKind::Socks5));
        assert_eq!(p.host, "198.51.100.4");
        assert_eq!(p.port, 1080);
        assert_eq!(p.username.as_deref(), Some("user"));
        assert_eq!(p.password.as_deref(), Some("p@ss"));

        let swapped = parse_single_line("dc03.example.com:3072@alice:s3cr:et").unwrap();
        assert_eq!(swapped.host, "dc03.example.com");
        assert_eq!(swapped.port, 3072);
        assert_eq!(swapped.username.as_deref(), Some("alice"));
        assert_eq!(swapped.password.as_deref(), Some("s3cr:et"));

        let v6 = parse_single_line("[2001:db8::1]:8080:u:p").unwrap();
        assert_eq!(v6.host, "2001:db8::1");
        assert_eq!(v6.port, 8080);
        assert_eq!(v6.username.as_deref(), Some("u"));
        assert_eq!(v6.password.as_deref(), Some("p"));

        let s4 = parse_single_line("socks4://1.2.3.4:1080").unwrap();
        assert_eq!(s4.scheme.as_deref(), Some("socks4"));
        assert_eq!(s4.kind, None);
        assert_eq!(s4.host, "1.2.3.4");
        assert_eq!(s4.port, 1080);
        assert_eq!(parse_single_line("[fe80::1%eth0]:8080"), None);
        assert_eq!(parse_single_line("1234:8080"), None);
        assert_eq!(parse_single_line("a:1\nb:2"), None);
    }
}
