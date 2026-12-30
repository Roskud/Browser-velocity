//! Error reports: what the browser sends its developers after a crash, or
//! when the user asks from the settings - always after the user has seen it.
//!
//! A report holds the version, the system and the engine, the panic the last
//! run ended with (if it ended with one) and the warnings and errors of the
//! log, with what could tell who or where the user is taken out: addresses
//! of sites and servers, IP addresses, e-mail addresses, the user's name in
//! paths. The user may add a few words and sees the whole text before it
//! goes.
//!
//! It goes to the relay the build names (`VELOCITY_REPORT_URL`), which files
//! it as an issue of the project's repository with a token that only the
//! relay holds - no secret is in the browser. A build without a relay opens
//! GitHub's form for a new issue, filled in, for the user to send from their
//! own account.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[cfg(shell)]
pub mod commands;

/// The project's repository, where reports become issues.
pub const REPO: &str = "Roskud/Browser-velocity";

/// How many lines of the log a report carries, at most.
pub const LOG_LINES: usize = 60;
/// How long one line of the log may be in a report.
const LINE_CHARS: usize = 400;
/// How long the user's own words may be.
pub const COMMENT_CHARS: usize = 2000;
/// The longest address of GitHub's form a browser is sure to open.
const ISSUE_URL_LIMIT: usize = 7500;

/// The relay the build was given, if any: an `https` address.
pub fn relay() -> Option<url::Url> {
    relay_from(option_env!("VELOCITY_REPORT_URL"))
}

fn relay_from(value: Option<&str>) -> Option<url::Url> {
    let value = value?.trim();
    url::Url::parse(value)
        .ok()
        .filter(|url| url.scheme() == "https" && url.host_str().is_some())
}

/// The section of the settings that shows the report of the last run's
/// crash at once (`REPORT_SECTION` in `settings.js`); the page then names
/// its "About" section in the address.
pub const SETTINGS_SECTION: &str = "report";

/// Where the question after a crash leads: the settings, with the report.
pub fn crash_report_url() -> String {
    format!(
        "{}/{SETTINGS_SECTION}",
        crate::navigation::InternalPage::Settings.display_url()
    )
}

/// Why a report is made.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The last run did not end as it should: offered at the next start.
    Crash,
    /// Asked for from the settings.
    #[default]
    Manual,
}

/// A report as it is shown and sent.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub kind: Kind,
    pub version: String,
    pub os: String,
    pub engine: String,
    /// The panic the run ended with, when it ended with one.
    pub crash: Option<String>,
    /// Warnings, errors and the starts and ends of runs, oldest first.
    pub log: Vec<String>,
    /// What the user wrote, as they wrote it.
    pub comment: String,
}

/// What a report is made from.
pub struct Sources<'a> {
    pub kind: Kind,
    pub version: &'a str,
    pub os: &'a str,
    pub engine: Option<&'a str>,
    /// The log as it is on disk: the rotated part first, then the current.
    pub log: &'a str,
    /// The user's home folder, to be left out of paths.
    pub home: Option<&'a str>,
}

impl Report {
    pub fn new(sources: &Sources<'_>) -> Report {
        let (crash, log) = excerpt(sources.log, sources.kind, sources.home);
        Report {
            kind: sources.kind,
            version: sources.version.to_string(),
            os: sources.os.to_string(),
            engine: sources.engine.unwrap_or("").to_string(),
            crash,
            log,
            comment: String::new(),
        }
    }

    /// With the user's words, cut to a reasonable length.
    pub fn with_comment(mut self, comment: &str) -> Report {
        self.comment = comment.trim().chars().take(COMMENT_CHARS).collect();
        self
    }

    /// The title of the issue.
    pub fn title(&self) -> String {
        match (&self.crash, self.kind) {
            (Some(crash), _) => {
                let what: String = panic_message(crash).chars().take(90).collect();
                format!("Сбой Velocity {}: {}", self.version, defuse(&what))
            }
            (None, Kind::Crash) => format!(
                "Сбой Velocity {}: браузер завершился неожиданно",
                self.version
            ),
            (None, Kind::Manual) => format!("Отчёт Velocity {}", self.version),
        }
    }

    /// The text of the issue, in Markdown: what the user is shown, and
    /// what the relay files (it renders the same from [`Report::json`]).
    pub fn markdown(&self) -> String {
        let mut text = String::from("Отчёт об ошибке из Velocity Browser.\n\n");
        text.push_str("| | |\n| --- | --- |\n");
        for (label, value) in [
            ("Версия", self.version.as_str()),
            ("Система", self.os.as_str()),
            ("Движок", self.engine.as_str()),
            (
                "Что случилось",
                match self.kind {
                    Kind::Crash => "браузер в прошлый раз завершился неожиданно",
                    Kind::Manual => "отчёт отправлен из настроек",
                },
            ),
        ] {
            let value = if value.is_empty() { "—" } else { value };
            text.push_str(&format!("| {label} | {} |\n", table_cell(value)));
        }
        if let Some(crash) = &self.crash {
            text.push_str("\n**Сбой**\n\n");
            text.push_str(&fenced(crash));
        }
        if !self.comment.is_empty() {
            text.push_str("\n**Что делал пользователь**\n\n");
            text.push_str(&fenced(&self.comment));
        }
        text.push_str("\n**Журнал: предупреждения и ошибки**\n\n");
        if self.log.is_empty() {
            text.push_str("Ничего.\n");
        } else {
            text.push_str(&fenced(&self.log.join("\n")));
        }
        text
    }

    /// What the relay is sent: the parts, for it to check and render.
    pub fn json(&self) -> Value {
        json!({
            "kind": self.kind,
            "version": self.version,
            "os": self.os,
            "engine": self.engine,
            "crash": self.crash,
            "log": self.log,
            "comment": self.comment,
        })
    }

    /// GitHub's form for a new issue, filled in with this report - for a
    /// build without a relay. The oldest lines of the log are left out
    /// until the address is short enough to open.
    pub fn issue_url(&self) -> String {
        let mut report = self.clone();
        loop {
            let url = format!(
                "https://github.com/{REPO}/issues/new?title={}&body={}",
                encode(&report.title()),
                encode(&report.markdown())
            );
            if url.len() <= ISSUE_URL_LIMIT {
                return url;
            }
            if !report.log.is_empty() {
                report.log.remove(0);
            } else if !report.comment.is_empty() {
                let keep = report.comment.chars().count() * 2 / 3;
                report.comment = report.comment.chars().take(keep).collect();
            } else if let Some(crash) = report.crash.take() {
                report.crash = Some(crash.chars().take(300).collect());
                if report
                    .crash
                    .as_ref()
                    .is_some_and(|c| c.len() == crash.len())
                {
                    return url;
                }
            } else {
                return url;
            }
        }
    }
}

fn encode(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// A block of text that Markdown shows as it is: fenced with more
/// backticks than any run inside it.
fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}text\n{text}\n{fence}\n")
}

/// A value for a cell of a Markdown table: no line breaks, no pipes.
fn table_cell(value: &str) -> String {
    defuse(&value.replace(['\n', '\r'], " ").replace('|', "/"))
}

/// Text that notifies nobody and links nowhere when GitHub shows it: an
/// `@` before a name and `#` before a number are kept apart from them.
pub fn defuse(text: &str) -> String {
    text.replace('@', "@\u{200B}").replace('#', "#\u{200B}")
}

/// What a panic line says, without its prefix.
fn panic_message(line: &str) -> &str {
    let message = line.split_once(": ").map_or(line, |(_, message)| message);
    message
        .strip_suffix(" (the browser stops here)")
        .unwrap_or(message)
        .trim()
}

/// Does a line of the log start a run?
fn starts_run(line: &str) -> bool {
    line.contains(" INFO ")
        && line.contains("velocity_browser::app::shell:")
        && line.contains(" starting")
}

/// Is a line of the log worth a report: a warning, an error, a panic, or
/// the start or end of a run?
fn worth(line: &str) -> bool {
    line.starts_with("PANIC ")
        || line.contains(" WARN ")
        || line.contains(" ERROR ")
        || starts_run(line)
        || (line.contains(" INFO ")
            && line.contains("velocity_browser::app::shell:")
            && line.ends_with(" exiting"))
}

/// The panic and the lines of the log a report carries. For a crash, the
/// run that crashed: the one before the run that is making the report.
fn excerpt(log: &str, kind: Kind, home: Option<&str>) -> (Option<String>, Vec<String>) {
    // Scan backwards so a busy log never materializes every line or
    // sanitizes warnings that cannot fit into the report.
    let mut lines = log.lines().rev();
    let crash_run = matches!(kind, Kind::Crash);
    if crash_run {
        // No startup marker: preserve the entire orphaned log.
        if !lines.any(starts_run) {
            lines = log.lines().rev();
        }
    }
    let mut crash = None;
    let mut kept = Vec::new();
    for line in lines {
        let panic = crash.is_none() && line.starts_with("PANIC ");
        let keep = kept.len() < LOG_LINES && worth(line);
        if panic || keep {
            let text = clip(&sanitize(line, home));
            if panic {
                crash = Some(text.clone());
            }
            if keep {
                kept.push(text);
            }
        }
        if (crash_run && starts_run(line)) || (crash.is_some() && kept.len() == LOG_LINES) {
            break;
        }
    }
    kept.reverse();
    (crash, kept)
}

fn clip(line: &str) -> String {
    match line.char_indices().nth(LINE_CHARS) {
        Some((cut, _)) => {
            let mut out = String::with_capacity(cut + '…'.len_utf8());
            out.push_str(&line[..cut]);
            out.push('…');
            out
        }
        None => line.to_string(),
    }
}

/// A line of the log without what could tell who or where the user is.
pub fn sanitize(line: &str, home: Option<&str>) -> String {
    let line = without_home(line, home);
    let line = without_urls(&line);
    let line = without_secrets(&line);
    without_names(&line)
}

/// The user's home folder becomes `%USERPROFILE%`; any other folder of a
/// user, `<user>`.
fn without_home(line: &str, home: Option<&str>) -> String {
    let mut text = line.to_string();
    if let Some(home) = home.map(str::trim).filter(|home| home.len() > 3) {
        for form in [home.to_string(), home.replace('\\', "/")] {
            text = replace_ignoring_case(&text, &form, "%USERPROFILE%");
        }
    }
    for marker in ["\\Users\\", "/Users/", "/home/"] {
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some((_, matched_end)) = find_range_ignoring_case(rest, marker) {
            out.push_str(&rest[..matched_end]);
            rest = &rest[matched_end..];
            let name_end = username_end(rest);
            if name_end > 0 && !rest[..name_end].eq_ignore_ascii_case("public") {
                out.push_str("<user>");
            } else {
                out.push_str(&rest[..name_end]);
            }
            rest = &rest[name_end..];
        }
        out.push_str(rest);
        text = out;
    }
    text
}

/// Byte offset where the username segment after `\Users\` / `/Users/` / `/home/`
/// ends. Allows multi-word Windows usernames (e.g. `John Doe\AppData`) when the
/// segment ends at a path separator and contains no prose delimiters.
fn username_end(rest: &str) -> usize {
    let first = rest
        .find(|c: char| matches!(c, '\\' | '/' | '"' | '\'' | ' ') || c.is_control())
        .unwrap_or(rest.len());
    if rest.as_bytes().get(first) != Some(&b' ') {
        return first;
    }
    // Look ahead to see whether spaces are inside a directory name ending at `/` or `\`.
    if let Some(sep) = rest.find(|c: char| matches!(c, '\\' | '/' | '"' | '\'') || c.is_control()) {
        if matches!(rest.as_bytes().get(sep), Some(b'\\' | b'/')) {
            let candidate = &rest[..sep];
            let spaces = candidate.bytes().filter(|&b| b == b' ').count();
            let has_delimiter = candidate
                .chars()
                .any(|c| matches!(c, '=' | ':' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}'));
            if spaces <= 3 && !has_delimiter {
                return sep;
            }
        }
    }
    first
}

/// Finds the byte range `(start, end)` in `haystack` matching `needle`
/// ignoring Unicode case, without assuming lowercasing preserves byte length.
fn find_range_ignoring_case(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let start = haystack
            .as_bytes()
            .windows(needle.len())
            .position(|part| part.eq_ignore_ascii_case(needle.as_bytes()))?;
        return Some((start, start + needle.len()));
    }
    let needle_folded: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_folded.is_empty() {
        return None;
    }
    for (start, _) in haystack.char_indices() {
        let mut expected = needle_folded.iter();
        for (offset, ch) in haystack[start..].char_indices() {
            if !ch
                .to_lowercase()
                .all(|folded| expected.next() == Some(&folded))
            {
                break;
            }
            if expected.as_slice().is_empty() {
                return Some((start, start + offset + ch.len_utf8()));
            }
        }
    }
    None
}

fn replace_ignoring_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some((at, end)) = find_range_ignoring_case(rest, needle) {
        out.push_str(&rest[..at]);
        out.push_str(with);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Redacts bearer tokens and common secret key-value fields that do not carry
/// a URL scheme (e.g. `Bearer <token>`, `api_key=...`, `password=...`).
fn without_secrets(line: &str) -> String {
    let text = redact_bearer_tokens(line);
    redact_secret_fields(&text)
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn redact_bearer_tokens(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some((at, end)) = find_range_ignoring_case(rest, "bearer") {
        let before_ok = at == 0 || !is_word_byte(rest.as_bytes()[at - 1]);
        let after = &rest[end..];
        let ws_len = after
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(after.len());
        let token_start = &after[ws_len..];
        let token_len = token_start
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '+' | '/' | '-' | '='))
            })
            .unwrap_or(token_start.len());
        if before_ok && ws_len > 0 && token_len >= 8 {
            out.push_str(&rest[..end + ws_len]);
            out.push_str("<redacted>");
            rest = &token_start[token_len..];
        } else {
            out.push_str(&rest[..end]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

const SECRET_KEYS: &[&str] = &[
    "proxy-authorization",
    "proxy_password",
    "proxy-password",
    "proxypassword",
    "x-hwid",
    "hwid",
    "device_id",
    "device-id",
    "deviceid",
    "subscription_url",
    "subscriptionurl",
    "subscription-url",
    "x-access-token",
    "x-csrf-token",
    "csrf_token",
    "x-refresh-token",
    "presharedkey",
    "pre_shared_key",
    "private-key",
    "client-secret",
    "access_token",
    "access-token",
    "accesstoken",
    "refreshtoken",
    "refresh-token",
    "clientsecret",
    "api-key",
    "x-auth-token",
    "privatekey",
    "idtoken",
    "authenticator",
    "credentials",
    "refresh_token",
    "client_secret",
    "bearer_token",
    "private_key",
    "authorization",
    "set-cookie",
    "auth_token",
    "passphrase",
    "secret_key",
    "session_id",
    "sessionid",
    "x-api-key",
    "id_token",
    "password",
    "api_key",
    "apikey",
    "passwd",
    "secret",
    "cookie",
    "token",
    "uuid",
    "pwd",
];

fn redact_secret_fields(line: &str) -> String {
    if !line.contains(['=', ':']) {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while !rest.is_empty() {
        // Scan delimiters once instead of lowercasing and searching the
        // whole suffix once per key. Accept JSON keys and spaced assignments.
        let matched = rest.match_indices(['=', ':']).find_map(|(end, _)| {
            let before = rest[..end].trim_end();
            let before = before.strip_suffix(['"', '\'']).unwrap_or(before);
            let len = before
                .bytes()
                .rev()
                .take_while(|&b| is_word_byte(b))
                .count();
            let key = &before[before.len() - len..];
            SECRET_KEYS
                .iter()
                .any(|name| name.eq_ignore_ascii_case(key))
                .then_some((key, end))
        });
        let Some((key, end)) = matched else {
            out.push_str(rest);
            break;
        };
        let is_auth_header = key.eq_ignore_ascii_case("authorization")
            || key.eq_ignore_ascii_case("proxy-authorization");
        let cookie = key.eq_ignore_ascii_case("cookie") || key.eq_ignore_ascii_case("set-cookie");
        out.push_str(&rest[..end]);
        let after = &rest[end..];
        let after_delim = &after[1..];
        let ws_len = after_delim
            .find(|c: char| !matches!(c, ' ' | '\t'))
            .unwrap_or(after_delim.len());
        let val_src = &after_delim[ws_len..];
        out.push_str(&after[..1 + ws_len]);
        // Keep auth scheme prefixes intact while redacting credentials that follow
        // (e.g. `Authorization: Bearer/Basic/Token/Digest <redacted>`).
        let (scheme_prefix, val_src, is_digest) = match split_auth_scheme(val_src, is_auth_header) {
            Some((prefix, rest_after)) => (Some(prefix), rest_after, prefix == "Digest "),
            None => (None, val_src, false),
        };
        if let Some(prefix) = scheme_prefix {
            out.push_str(prefix);
        }
        let (val, remainder) =
            if cookie && after.starts_with(':') && !val_src.starts_with(['"', '\'']) {
                let stop = val_src.find(['\r', '\n']).unwrap_or(val_src.len());
                val_src.split_at(stop)
            } else if is_digest {
                take_digest_value(val_src)
            } else {
                take_secret_value(val_src)
            };
        let benign = val.is_empty()
            || [
                "<redacted>",
                "***",
                "true",
                "false",
                "null",
                "none",
                "0",
                "1",
            ]
            .iter()
            .any(|marker| marker.eq_ignore_ascii_case(val));
        if benign {
            out.push_str(val);
        } else {
            out.push_str("<redacted>");
        }
        rest = remainder;
    }
    out
}

fn split_auth_scheme(src: &str, allow_non_bearer: bool) -> Option<(&'static str, &str)> {
    const SCHEMES: &[(&str, &str, bool)] = &[
        ("bearer", "Bearer ", true),
        ("basic", "Basic ", false),
        ("token", "Token ", false),
        ("digest", "Digest ", false),
    ];
    for &(name, canonical, always) in SCHEMES {
        if !always && !allow_non_bearer {
            continue;
        }
        let len = name.len();
        if src.len() > len
            && src.is_char_boundary(len)
            && src[..len].eq_ignore_ascii_case(name)
            && src[len..].starts_with(|c: char| c.is_whitespace())
        {
            let ws = src[len..]
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(src[len..].len());
            return Some((canonical, &src[len + ws..]));
        }
    }
    None
}

fn take_digest_value(src: &str) -> (&str, &str) {
    let end = src.find([';', ')', ']', '}']).unwrap_or(src.len());
    (&src[..end], &src[end..])
}

fn take_secret_value(src: &str) -> (&str, &str) {
    if let Some(quote) = src.chars().next().filter(|&c| c == '"' || c == '\'') {
        let inner = &src[quote.len_utf8()..];
        let mut escaped = false;
        for (index, ch) in inner.char_indices() {
            if !escaped && ch == quote {
                return src.split_at(index + 2 * quote.len_utf8());
            }
            escaped = !escaped && ch == '\\';
        }
        return (src, "");
    }
    let end = src
        .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '}'))
        .unwrap_or(src.len());
    (&src[..end], &src[end..])
}

/// Addresses keep only their scheme: `https://…`. The browser's own pages
/// keep their path, which names a page of the browser and nothing else.
fn without_urls(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find("://") {
        let scheme_start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map_or(0, |i| i + rest[i..].chars().next().unwrap().len_utf8());
        let scheme = &rest[scheme_start..at];
        let end = rest[at + 3..]
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '`'
                    )
            })
            .map_or(rest.len(), |i| at + 3 + i);
        out.push_str(&rest[..scheme_start]);
        if scheme.is_empty() {
            out.push_str("://");
            rest = &rest[at + 3..];
            continue;
        }
        if scheme.eq_ignore_ascii_case("velocity") {
            let address = &rest[scheme_start..end];
            out.push_str(address.split(['?', '#']).next().unwrap_or(address));
        } else {
            out.push_str(scheme);
            out.push_str("://…");
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// E-mail addresses, IP addresses (not this computer's own) and names of
/// hosts on the Internet become `<email>`, `<ip>` and `<host>`. A name
/// that ends a path, or a source file of the browser (`mod.rs:12`), stays.
fn without_names(line: &str) -> String {
    let is_part =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':' | '%' | '+');
    let mut out = String::new();
    let mut chars = line.char_indices().peekable();
    let mut token_start: Option<usize> = None;
    let flush = |out: &mut String, start: usize, end: usize, line: &str| {
        let before = line[..start].chars().next_back();
        out.push_str(&classify(&line[start..end], before));
    };
    while let Some((at, c)) = chars.next() {
        if is_part(c) {
            if token_start.is_none() {
                token_start = Some(at);
            }
            if chars.peek().is_none() {
                flush(&mut out, token_start.take().unwrap_or(at), line.len(), line);
            }
        } else {
            if let Some(start) = token_start.take() {
                flush(&mut out, start, at, line);
            }
            out.push(c);
        }
    }
    out
}

fn classify(token: &str, before: Option<char>) -> String {
    // Punctuation that ends a sentence is not part of a name.
    let trimmed = token.trim_end_matches(['.', ':', '-']);
    let tail = &token[trimmed.len()..];
    if trimmed.is_empty() {
        return token.to_string();
    }
    if let Some((user, domain)) = trimmed.split_once('@') {
        if !user.is_empty() && domain.contains('.') && !domain.contains('@') {
            return format!("<email>{tail}");
        }
    }
    // An IPv4 address, perhaps with a port.
    let (address, port) = match trimmed.rsplit_once(':') {
        Some((address, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (address, Some(port))
        }
        _ => (trimmed, None),
    };
    if let Ok(ip) = address.parse::<std::net::Ipv4Addr>() {
        if ip.is_loopback() || ip.is_unspecified() {
            return token.to_string();
        }
        return format!(
            "<ip>{}{tail}",
            port.map(|p| format!(":{p}")).unwrap_or_default()
        );
    }
    // An IPv6 address (optionally bracketed with a port): three colons at
    // least or `::`, so a time of day is not treated as one.
    if trimmed.matches(':').count() >= 3 || trimmed.contains("::") {
        let (v6_str, v6_port) = match trimmed.strip_prefix('[').and_then(|s| s.split_once("]:")) {
            Some((addr, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                (addr, Some(p))
            }
            _ => (trimmed.trim_start_matches('[').trim_end_matches(']'), None),
        };
        if let Ok(ip) = v6_str.parse::<std::net::Ipv6Addr>() {
            if ip.is_loopback() || ip.is_unspecified() {
                return token.to_string();
            }
            return format!(
                "<ip>{}{tail}",
                v6_port.map(|p| format!(":{p}")).unwrap_or_default()
            );
        }
    }
    // A name of a host on the Internet, perhaps with a port; not the last
    // part of a path, not a source file with its line.
    if matches!(before, Some('/') | Some('\\')) {
        return token.to_string();
    }
    let host = address;
    let mut label_count = 0usize;
    let mut top = "";
    let mut labels_ok = true;
    for label in host.split('.') {
        label_count += 1;
        top = label;
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            labels_ok = false;
            break;
        }
    }
    let looks_like_host = label_count >= 2 && labels_ok;
    let source_file = top.eq_ignore_ascii_case("rs") && port.is_some();
    if looks_like_host
        && !source_file
        && top.bytes().any(|b| b.is_ascii_alphabetic())
        && crate::navigation::is_known_tld(top)
    {
        return format!(
            "<host>{}{tail}",
            port.map(|p| format!(":{p}")).unwrap_or_default()
        );
    }
    token.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
2026-12-01T10:00:00.000000Z  INFO velocity_browser::app::shell: starting version=\"0.1.51\"
2026-12-01T10:00:01.000000Z  WARN velocity_browser::proxy::service: an old warning
2026-12-01T10:30:00.000000Z  INFO velocity_browser::app::shell: exiting
2026-12-02T09:00:00.000000Z  INFO velocity_browser::app::shell: starting version=\"0.1.52\"
2026-12-02T09:00:02.000000Z  INFO velocity_browser::browser::window: tab focused focus_ms=21.5
2026-12-02T09:05:00.000000Z  WARN velocity_browser::proxy::service: proxy check failed host=vpn.example.com:443 via 203.0.113.7:8443
2026-12-02T09:06:00.000000Z ERROR velocity_browser::downloads: cannot write C:\\Users\\Alice\\Downloads\\file.zip
PANIC unix_ms=1764666000000 thread=main at src/browser/window.rs:1234:5: index out of bounds (the browser stops here)
2026-12-03T08:00:00.000000Z  INFO velocity_browser::app::shell: starting version=\"0.1.52\"
2026-12-03T08:00:01.000000Z  WARN velocity_browser::update: this run's own warning
";

    fn sources(kind: Kind) -> Sources<'static> {
        Sources {
            kind,
            version: "0.1.52",
            os: "Windows 11 (build 26100)",
            engine: Some("157.0.4341.60"),
            log: LOG,
            home: Some("C:\\Users\\Alice"),
        }
    }

    #[test]
    fn a_crash_report_carries_the_run_that_crashed() {
        let report = Report::new(&sources(Kind::Crash));
        assert_eq!(
            report.crash.as_deref(),
            Some("PANIC unix_ms=1764666000000 thread=main at src/browser/window.rs:1234:5: index out of bounds (the browser stops here)")
        );
        // The crashed run only: not the run before it, not this one; and
        // of its lines only warnings, errors, the panic and its start.
        assert_eq!(report.log.len(), 4, "{:#?}", report.log);
        assert!(report.log[0].contains("starting version=\"0.1.52\""));
        assert!(report.log[1].contains("proxy check failed host=<host>:443 via <ip>:8443"));
        assert!(report.log[2].ends_with("cannot write %USERPROFILE%\\Downloads\\file.zip"));
        assert!(report.log[3].starts_with("PANIC "));
        assert!(!report
            .log
            .iter()
            .any(|line| line.contains("an old warning") || line.contains("own warning")));
        assert_eq!(report.title(), "Сбой Velocity 0.1.52: index out of bounds");
    }

    #[test]
    fn a_report_from_the_settings_carries_the_latest_lines() {
        let report = Report::new(&sources(Kind::Manual));
        assert!(report
            .log
            .last()
            .unwrap()
            .contains("this run's own warning"));
        assert!(report
            .log
            .iter()
            .any(|line| line.contains("an old warning")));
        assert_eq!(report.title(), "Сбой Velocity 0.1.52: index out of bounds");
        let quiet = Report::new(&Sources {
            log: "",
            ..sources(Kind::Manual)
        });
        assert_eq!(quiet.title(), "Отчёт Velocity 0.1.52");
        assert!(quiet.markdown().contains("Ничего."));
        let unexplained = Report::new(&Sources {
            log: "",
            ..sources(Kind::Crash)
        });
        assert_eq!(
            unexplained.title(),
            "Сбой Velocity 0.1.52: браузер завершился неожиданно"
        );
    }

    #[test]
    fn nothing_tells_who_or_where_the_user_is() {
        let cases = [
            (
                "opened https://mail.example.com/inbox?token=secret now",
                "opened https://… now",
            ),
            (
                "page velocity://settings/about?x=1 shown",
                "page velocity://settings/about shown",
            ),
            ("from alice@example.org.", "from <email>."),
            (
                "server 198.51.100.4 and [2001:db8::1] down",
                "server <ip> and [<ip>] down",
            ),
            (
                "loopback 127.0.0.1:61234 and ::1 stay",
                "loopback 127.0.0.1:61234 and ::1 stay",
            ),
            (
                "host=\"shop.example.co.uk\" refused",
                "host=\"<host>\" refused",
            ),
            (
                "C:\\Users\\Bob\\AppData\\Local\\Velocity",
                "C:\\Users\\<user>\\AppData\\Local\\Velocity",
            ),
            (
                "C:\\Users\\John Doe\\AppData\\Local\\Velocity",
                "C:\\Users\\<user>\\AppData\\Local\\Velocity",
            ),
            (
                "C:\\Users\\Олег Иванов\\Downloads\\file.zip",
                "C:\\Users\\<user>\\Downloads\\file.zip",
            ),
            (
                "cannot open C:\\Users\\Alice failed",
                "cannot open %USERPROFILE% failed",
            ),
            (
                "c:\\users\\alice\\velocity.log",
                "%USERPROFILE%\\velocity.log",
            ),
            (
                "C:/Users/Alice/x and /home/carol/y",
                "%USERPROFILE%/x and /home/<user>/y",
            ),
            ("C:\\Users\\Public\\Desktop", "C:\\Users\\Public\\Desktop"),
            (
                "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abcdef",
                "Authorization: Bearer <redacted>",
            ),
            (
                "header Bearer eyJhbGciOiJIUzI1NiJ9.abcdef rejected",
                "header Bearer <redacted> rejected",
            ),
            (
                "my_password=kept password=secret_value",
                "my_password=kept password=<redacted>",
            ),
            (
                "request failed api_key=sk_live_123456 password=\"my secret pass\" uuid=550e8400-e29b-41d4-a716-446655440000",
                "request failed api_key=<redacted> password=<redacted> uuid=<redacted>",
            ),
        ];
        for (line, expected) in cases {
            assert_eq!(sanitize(line, Some("C:\\Users\\Alice")), expected, "{line}");
        }
        // What the browser's own log needs to stay readable stays.
        for line in [
            "PANIC thread=main at src/app/shell/mod.rs:1940:9: boom",
            "2026-12-03T19:58:47.368255Z  WARN velocity_browser::app::shell::watchdog: busy ms=2143",
            "WebView2 Runtime 157.0.4341.60 found; version 0.1.52",
            "file netlog-proxy-1.json, velocity.exe, msedgewebview2.exe",
            "context=\"proxy:1\" stage=\"many_tabs_memory\"",
            "velocity-ui.localhost and velocity-selftest.invalid",
        ] {
            assert_eq!(sanitize(line, None), line, "{line}");
        }
    }

    #[test]
    fn markdown_shows_the_report_as_it_is_and_pings_nobody() {
        let report =
            Report::new(&sources(Kind::Crash)).with_comment("Нажал @alice и #12 ```взорвалось```");
        let text = report.markdown();
        assert!(text.contains("| Версия | 0.1.52 |"));
        assert!(text.contains("| Движок | 157.0.4341.60 |"));
        assert!(text.contains("**Сбой**"));
        // The user's words are fenced with more backticks than they hold.
        assert!(text.contains("````text\nНажал @alice и #12 ```взорвалось```\n````"));
        let titled = Report {
            crash: Some(
                "PANIC x at a.rs:1:1: ping @owner about #1 (the browser stops here)".into(),
            ),
            ..report.clone()
        };
        assert_eq!(
            titled.title(),
            "Сбой Velocity 0.1.52: ping @\u{200B}owner about #\u{200B}1"
        );
        let comment = "x".repeat(COMMENT_CHARS + 50);
        assert_eq!(
            report.with_comment(&comment).comment.chars().count(),
            COMMENT_CHARS
        );
    }

    #[test]
    fn the_form_on_github_opens_however_long_the_log() {
        let mut report = Report::new(&sources(Kind::Manual));
        report.log = (0..LOG_LINES)
            .map(|n| format!("2026-12-03T08:00:00Z  WARN line {n} {}", "ж".repeat(200)))
            .collect();
        let url = report.issue_url();
        assert!(url.len() <= ISSUE_URL_LIMIT, "{}", url.len());
        assert!(url.starts_with("https://github.com/Roskud/Browser-velocity/issues/new?title="));
        // The newest lines are the ones kept.
        assert!(url.contains(&encode(&format!("line {}", LOG_LINES - 1))));
        assert!(!url.contains(&encode("line 0 ")));
    }

    #[test]
    fn only_an_https_relay_is_used() {
        assert_eq!(relay_from(None), None);
        assert_eq!(relay_from(Some("")), None);
        assert_eq!(relay_from(Some("http://reports.example/")), None);
        assert_eq!(
            relay_from(Some(" https://reports.example/report ")).map(|url| url.to_string()),
            Some("https://reports.example/report".to_string())
        );
    }

    #[test]
    fn the_relay_gets_the_parts() {
        let report = Report::new(&sources(Kind::Crash)).with_comment("ok");
        let value = report.json();
        assert_eq!(value["kind"], "crash");
        assert_eq!(value["version"], "0.1.52");
        assert_eq!(value["comment"], "ok");
        assert_eq!(value["log"].as_array().unwrap().len(), report.log.len());
    }

    /// The question after a crash leads to a section the settings know as
    /// the report's: a name the page does not know would show the first
    /// section and no report.
    #[test]
    fn the_question_after_a_crash_opens_the_report_in_the_settings() {
        let url = crash_report_url();
        assert_eq!(
            crate::navigation::internal::parse_display(&url),
            Some((
                crate::navigation::InternalPage::Settings,
                SETTINGS_SECTION.to_string()
            ))
        );
        let page = include_str!("../../ui/js/pages/settings.js");
        assert!(
            page.contains(&format!("const REPORT_SECTION = \"{SETTINGS_SECTION}\";")),
            "settings.js names the report's section otherwise"
        );
    }

    /// What the settings page asks for comes as it sends it.
    #[test]
    fn the_kind_comes_as_the_page_names_it() {
        assert_eq!(
            serde_json::from_value::<Kind>(json!("crash")).ok(),
            Some(Kind::Crash)
        );
        assert_eq!(
            serde_json::from_value::<Kind>(json!("manual")).ok(),
            Some(Kind::Manual)
        );
        assert!(serde_json::from_value::<Kind>(json!("other")).is_err());
        assert_eq!(Kind::default(), Kind::Manual);
    }

    #[test]
    fn non_ascii_case_folding_handles_length_changes() {
        // Uppercase dotted I (`İ`) is 2 bytes in UTF-8 and lowercases to two chars (`i\u{307}`).
        let line = "ERROR path İ:\\USERS\\ALICE\\velocity.log failed";
        assert_eq!(find_range_ignoring_case(line, "\\users\\"), Some((14, 21)));
        assert_eq!(
            sanitize(line, None),
            "ERROR path İ:\\USERS\\<user>\\velocity.log failed"
        );
        // Turkish dotted I in `home` itself.
        let home_line = "failed at C:\\Users\\İvan\\app.log";
        assert_eq!(
            sanitize(home_line, Some("c:\\users\\i\u{307}van")),
            "failed at %USERPROFILE%\\app.log"
        );
    }

    #[test]
    fn redacts_proxy_auth_session_and_api_key_headers() {
        assert_eq!(
            sanitize("Proxy-Authorization: Bearer secret_token_12345", None),
            "Proxy-Authorization: Bearer <redacted>"
        );
        assert_eq!(
            sanitize("X-Api-Key: sk_live_1234567890 session_id=abc123def", None),
            "X-Api-Key: <redacted> session_id=<redacted>"
        );
        assert_eq!(
            sanitize("auth_token=tok987654", None),
            "auth_token=<redacted>"
        );
        // Non-leading "bearer" inside a value does not confuse prefix handling.
        assert_eq!(
            sanitize("token=mysecret bearer later", None),
            "token=<redacted> bearer later"
        );
        // Fast path leaves lines without '=' or ':' unchanged.
        assert_eq!(
            sanitize("plain warning without delimiters", None),
            "plain warning without delimiters"
        );
    }

    #[test]
    fn defuse_fenced_table_cell_and_relay_from_behave_safely() {
        assert_eq!(
            defuse("hi @alice see #12"),
            "hi @\u{200B}alice see #\u{200B}12"
        );
        let block = fenced("a ``` b");
        assert!(block.starts_with("````text\n"));
        assert!(block.ends_with("\n````\n"));
        assert_eq!(table_cell("a|b\nc\r\nd"), "a/b c  d");
        assert!(relay_from(None).is_none());
        assert!(relay_from(Some("http://relay.example/report")).is_none());
        assert!(relay_from(Some("https://")).is_none());
        assert_eq!(
            relay_from(Some("  https://relay.example/report  "))
                .unwrap()
                .as_str(),
            "https://relay.example/report"
        );
    }

    #[test]
    fn issue_url_respects_limit_with_multibyte_comment() {
        let mut r = Report::new(&sources(Kind::Manual));
        r = r.with_comment(&"Д".repeat(COMMENT_CHARS));
        let url = r.issue_url();
        assert!(url.starts_with(&format!("https://github.com/{REPO}/issues/new?title=")));
        assert!(url.len() <= ISSUE_URL_LIMIT);
    }

    #[test]
    fn redacts_bracketed_ipv6_with_port_while_keeping_loopback() {
        assert_eq!(
            sanitize("connect failed addr=[2001:db8::1]:8443", None),
            "connect failed addr=[<ip>]:8443"
        );
        assert_eq!(
            sanitize("connect failed addr=[fe80::1]:443.", None),
            "connect failed addr=[<ip>]:443."
        );
        assert_eq!(
            sanitize("local addr=[::1]:8080", None),
            "local addr=[::1]:8080"
        );
    }

    #[test]
    fn json_escapes_spaced_keys_and_cookie_chains_stay_private() {
        let line = r#"{"accessToken" : "ab\"cd", "refresh-token":"private"}"#;
        assert_eq!(
            sanitize(line, None),
            r#"{"accessToken" : <redacted>, "refresh-token":<redacted>}"#
        );
        assert_eq!(
            sanitize("Cookie: first=one; second=two", None),
            "Cookie: <redacted>"
        );
        assert_eq!(
            sanitize("ключ＝https://example.com", None),
            "ключ＝https://…"
        );
    }

    #[test]
    fn redacts_passphrase_secret_key_and_bearer_token() {
        assert_eq!(
            sanitize(
                "passphrase=correcthorse secret_key=abc123 bearer_token=xyz789",
                None
            ),
            "passphrase=<redacted> secret_key=<redacted> bearer_token=<redacted>"
        );
    }

    #[test]
    fn redacts_basic_token_digest_and_short_bearer_auth_headers() {
        assert_eq!(
            sanitize("Proxy-Authorization: Basic dXNlcjpwYXNz", None),
            "Proxy-Authorization: Basic <redacted>"
        );
        assert_eq!(
            sanitize("Authorization: basic dXNlcjpwYXNz", None),
            "Authorization: Basic <redacted>"
        );
        assert_eq!(
            sanitize("Authorization: Token ghp_secret123", None),
            "Authorization: Token <redacted>"
        );
        assert_eq!(
            sanitize("Authorization: Bearer abcde", None),
            "Authorization: Bearer <redacted>"
        );
        assert_eq!(
            sanitize(
                "Authorization: Digest username=\"alice\", realm=\"proxy\", response=\"deadbeef\"; retry=0",
                None
            ),
            "Authorization: Digest <redacted>; retry=0"
        );
        // Multi-byte UTF-8 immediately after header colon never panics.
        assert_eq!(
            sanitize("Authorization: ятокен", None),
            "Authorization: <redacted>"
        );
    }

    #[test]
    fn json_cookie_preserves_sibling_fields_while_header_cookie_redacts_line() {
        let json = r#"{"cookie": "sid=abc; csrf=\"xyz\"", "status": 500}"#;
        assert_eq!(
            sanitize(json, None),
            r#"{"cookie": <redacted>, "status": 500}"#
        );
        let set_cookie = r#"{"Set-Cookie":"a=1; HttpOnly", "ok":true}"#;
        assert_eq!(
            sanitize(set_cookie, None),
            r#"{"Set-Cookie":<redacted>, "ok":true}"#
        );
        assert_eq!(
            sanitize("Set-Cookie: a=1; Path=/; HttpOnly\nstatus=ok", None),
            "Set-Cookie: <redacted>\nstatus=ok"
        );
    }

    #[test]
    fn excerpt_backwards_scan_and_extended_secret_keys() {
        // Orphaned crash log with no startup marker preserves panic and warnings.
        let orphan = "\
2026-12-30T10:00:00Z WARN old\n\
PANIC boom: bad state\n\
2026-12-30T10:00:01Z ERROR after\n";
        let (crash, kept) = excerpt(orphan, Kind::Crash, None);
        assert_eq!(crash.as_deref(), Some("PANIC boom: bad state"));
        assert_eq!(kept.len(), 3);

        // Two-run crash log keeps only the crashed run before the latest startup.
        let two_runs = "\
2026-12-30T10:00:00Z INFO velocity_browser::app::shell: starting v0.5.2\n\
2026-12-30T10:00:01Z WARN from-run-1\n\
PANIC run-1-crash\n\
2026-12-30T10:05:00Z INFO velocity_browser::app::shell: starting v0.5.2\n\
2026-12-30T10:05:01Z WARN from-run-2\n\
PANIC run-2-should-not-appear\n";
        let (crash, kept) = excerpt(two_runs, Kind::Crash, None);
        assert_eq!(crash.as_deref(), Some("PANIC run-1-crash"));
        assert!(kept.iter().any(|l| l.contains("from-run-1")));
        assert!(!kept.iter().any(|l| l.contains("from-run-2")));

        // Manual report still finds a panic older than LOG_LINES warnings.
        let mut long_log = String::from("PANIC early-panic\n");
        for i in 0..(LOG_LINES + 10) {
            long_log.push_str(&format!("2026-12-30T10:00:00Z WARN line-{i}\n"));
        }
        let (crash, kept) = excerpt(&long_log, Kind::Manual, None);
        assert_eq!(crash.as_deref(), Some("PANIC early-panic"));
        assert_eq!(kept.len(), LOG_LINES);

        // Newly added secret keys from d6a93a2 are redacted.
        assert_eq!(
            sanitize(
                "proxy_password=pw1 x-hwid: hw2 subscription_url=https://sub.example/tok csrf_token=cf3 presharedkey=pk4",
                None
            ),
            "proxy_password=<redacted> x-hwid: <redacted> subscription_url=<redacted> csrf_token=<redacted> presharedkey=<redacted>"
        );
    }
}
