//! Fetching VPN keys from a subscription address.
//!
//! A subscription is an `https://` address a VPN server (or its panel)
//! hands out instead of a key: fetching it returns the keys, usually as a
//! base64 text ([`crate::proxy::keys`] reads it).
//!
//! The address is itself a secret - whoever has it gets the keys - so it is
//! not logged and not kept: this module fetches once, when asked.
//!
//! **Certificates.** Such addresses are often a bare IP address with a
//! certificate nobody vouches for. The first attempt verifies the
//! certificate the way everything else in the browser does. If that fails
//! because of the certificate, the fetch stops and reports the SHA-256 of
//! the certificate the server presented; only if the user then says so is
//! the address fetched again, accepting exactly that certificate.
//! Without verification, anyone on the path could hand over keys of their
//! own - and with them, a server of their own for all the user's traffic.

use std::time::Duration;

use base64::Engine;

use crate::proxy::device::DeviceHeaders;
use crate::proxy::keys::MAX_TEXT_BYTES;
use crate::proxy::{
    tester::{self, Client},
    upstream::{ConnectError, ConnectOptions, TlsSettings, Upstream},
};

/// Redirects followed.
const MAX_HOPS: usize = 4;
/// The whole fetch.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Per-agent cap when probing fallback VPN client User-Agents so one slow
/// response cannot exhaust the entire [`TIMEOUT`] budget before later formats.
const FALLBACK_AGENT_TIMEOUT: Duration = Duration::from_secs(7);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("the address is not an http(s) address")]
    BadAddress,
    #[error("{0}")]
    Connect(ConnectError),
    /// The certificate of the server is not one the system trusts.
    #[error("the server's certificate is not trusted: {detail}")]
    Untrusted {
        /// SHA-256 of the certificate the server presented.
        fingerprint: [u8; 32],
        detail: String,
    },
    #[error("the secure connection failed: {0}")]
    Tls(String),
    #[error("{0}")]
    Exchange(String),
    #[error("the server answered with status {0}")]
    Status(u16),
    #[error("the address redirects too many times")]
    TooManyRedirects,
    #[error("no answer in time")]
    Timeout,
    /// The panel does not take this installation as a device. Its own
    /// notice is the text; such an answer holds no keys.
    #[error("{0}")]
    DeviceNotAccepted(String),
    /// All devices of the subscription are in use. The panel's notice is the text.
    #[error("{0}")]
    DeviceLimit(String),
}

impl FetchError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            FetchError::BadAddress => "bad_address",
            FetchError::Connect(_) => "unreachable",
            FetchError::Untrusted { .. } => "certificate_untrusted",
            FetchError::Tls(_) => "tls_error",
            FetchError::Exchange(_) => "bad_response",
            FetchError::Status(_) => "bad_status",
            FetchError::TooManyRedirects => "too_many_redirects",
            FetchError::Timeout => "timeout",
            FetchError::DeviceNotAccepted(_) => "device_not_accepted",
            FetchError::DeviceLimit(_) => "device_limit",
        }
    }
}

/// A fingerprint as it is shown: `AB:CD:...`.
pub fn format_fingerprint(fingerprint: &[u8; 32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(95);
    for byte in fingerprint {
        if !out.is_empty() {
            out.push(':');
        }
        let _ = write!(out, "{byte:02X}");
    }
    out
}

/// Reads a fingerprint as [`format_fingerprint`] writes it (32 colon-separated
/// byte pairs) or as 64 contiguous hex digits.
pub fn parse_fingerprint(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    let mut fingerprint = [0u8; 32];
    if text.len() == 64 {
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        for (index, byte) in fingerprint.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
        }
        return Some(fingerprint);
    }
    let mut parts = text.split(':');
    for byte in &mut fingerprint {
        let part = parts.next()?;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    parts.next().is_none().then_some(fingerprint)
}

/// `User-Agent`s of VPN clients, tried in turn when the panel did not give
/// the browser's own request a list of servers (an HTML page for browsers,
/// an empty answer, a notice, an error status). Panels (Remnawave, Marzban,
/// 3x-ui, Marzneshin) choose the format of the answer by the client they
/// recognise in this header; each value is matched by its prefix there.
/// Happ first: it is the client panels most often require, and the one the
/// device headers belong to. Then the clients that get plain or base64
/// links, then those that get Clash YAML and sing-box JSON, which this
/// browser reads too.
const FALLBACK_AGENTS: &[&str] = &[
    "Happ/3.10.2",
    "INCY/1.0/Windows",
    "v2rayNG/1.10.16",
    "v2rayN/7.14.4",
    "Streisand/1.6.5",
    "clash-verge/v2.3.1",
    "sing-box/1.12.0",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubscriptionMeta {
    pub title: Option<String>,
    pub upload: Option<u64>,
    pub download: Option<u64>,
    pub total: Option<u64>,
    pub expire: Option<u64>,
    /// How often the panel asks clients to fetch the list again, in hours
    /// (`profile-update-interval`).
    pub update_hours: Option<u32>,
}

impl SubscriptionMeta {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.upload.is_none()
            && self.download.is_none()
            && self.total.is_none()
            && self.expire.is_none()
            && self.update_hours.is_none()
    }
}

/// Reads `profile-update-interval`: whole hours, from 1 to a month. Anything
/// else is not taken (a panel's 0 would mean "every moment").
fn parse_update_hours(raw: &str) -> Option<u32> {
    let value = raw.trim();
    let hours = value.parse::<u32>().ok().or_else(|| {
        value
            .parse::<f64>()
            .ok()
            .filter(|h| h.is_finite() && *h >= 0.0)
            .map(|h| h.round() as u32)
    })?;
    (1..=24 * 31).contains(&hours).then_some(hours)
}

#[derive(Clone, PartialEq, Eq)]
pub struct FetchedSubscription {
    pub text: String,
    pub meta: SubscriptionMeta,
    pub(crate) pools: Option<Vec<crate::proxy::subformat::ObservedXrayPool>>,
}

impl std::fmt::Debug for FetchedSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchedSubscription")
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

fn decode_profile_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let decoded = if let Some(b64) = trimmed
        .strip_prefix("base64:")
        .or_else(|| trimmed.strip_prefix("BASE64:"))
    {
        if b64.len() > 4096 {
            return None;
        }
        let compact: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        let compact = compact.trim_end_matches('=');
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(compact)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(compact))
            .ok()?;
        String::from_utf8(bytes).ok()?
    } else {
        trimmed.to_string()
    };
    let clean: String = decoded
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string();
    (!clean.is_empty()).then_some(clean)
}

fn parse_meta(head: &str) -> SubscriptionMeta {
    let mut meta = tester::header(head, "subscription-userinfo")
        .map(parse_userinfo)
        .unwrap_or_default();
    if let Some(title) = tester::header(head, "profile-title") {
        meta.title = decode_profile_title(title);
    }
    meta.update_hours =
        tester::header(head, "profile-update-interval").and_then(parse_update_hours);
    meta
}

/// Reads `upload=..; download=..; total=..; expire=..` (the
/// `subscription-userinfo` header, or the same line in the body).
fn parse_userinfo(info: &str) -> SubscriptionMeta {
    let mut meta = SubscriptionMeta::default();
    for part in info.split(';') {
        let Some((k, v)) = part.trim().split_once('=') else {
            continue;
        };
        // Some panels send fractions ("total=0.0"); whole bytes are meant.
        let Some(num) = v.trim().parse::<u64>().ok().or_else(|| {
            v.trim()
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f as u64)
        }) else {
            continue;
        };
        let key = k.trim();
        if key.eq_ignore_ascii_case("upload") {
            meta.upload = Some(num);
        } else if key.eq_ignore_ascii_case("download") {
            meta.download = Some(num);
        } else if key.eq_ignore_ascii_case("total") {
            meta.total = Some(num);
        } else if key.eq_ignore_ascii_case("expire") {
            meta.expire = Some(num);
        }
    }
    meta
}

/// Fetches the text behind `address`, through `route` (directly if `None`).
///
/// `trusted` is a certificate the user chose to accept for the host of
/// `address`; it is not applied to a host a redirect leads to. `device` is
/// what this installation tells the server about itself; it is sent only
/// when the user let the fetch do that, and only over https to the host of
/// `address`.
pub async fn fetch(
    address: &url::Url,
    route: Option<&Upstream>,
    tls: &TlsSettings,
    trusted: Option<[u8; 32]>,
    device: Option<&DeviceHeaders>,
) -> Result<String, FetchError> {
    fetch_with_meta(address, route, tls, trusted, device)
        .await
        .map(|res| res.text)
}

/// Like [`fetch`], and also returns parsed subscription metadata headers
/// (`profile-title`, `subscription-userinfo`) when present.
pub async fn fetch_with_meta(
    address: &url::Url,
    route: Option<&Upstream>,
    tls: &TlsSettings,
    trusted: Option<[u8; 32]>,
    device: Option<&DeviceHeaders>,
) -> Result<FetchedSubscription, FetchError> {
    tokio::time::timeout(
        TIMEOUT,
        fetch_within(
            address,
            route,
            tls,
            trusted,
            device,
            extended_list(address, device.is_some()),
        ),
    )
    .await
    .unwrap_or(Err(FetchError::Timeout))
}

/// OpenGate returns a short list for generic clients and separate Xray
/// pools for Happ. Both requests must use the same consent and identity.
fn extended_list(address: &url::Url, device: bool) -> bool {
    device
        && address.scheme() == "https"
        && address.host_str() == Some("import.opengate.org")
        && address.path().starts_with("/sub/")
}

/// Keep the original links first (including aliases bound to site rules).
/// Overlapping Xray pools can repeat a route under many different tags.
/// Compare normalized connections, but keep the original lines for import
/// so certificate consent and unsupported settings are still checked.
fn extend_routes(base: &mut FetchedSubscription, extra: &str) {
    use crate::proxy::{keys, subformat};
    use zeroize::{Zeroize, Zeroizing};
    // Keep fragment-sensitive identity here. Pool fingerprints intentionally
    // discard aliases, which would change the previous merge semantics.
    let identity = |key: &keys::ServerKey| {
        let link = Zeroizing::new(key.link());
        let hash = ring::digest::digest(&ring::digest::SHA256, link.as_bytes());
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(hash.as_ref());
        bytes
    };
    let Some(mut links) = subformat::links(&base.text).map(Zeroizing::new) else {
        return;
    };
    let Some(pool) = subformat::links(extra).map(Zeroizing::new) else {
        return;
    };
    if links.len() > MAX_TEXT_BYTES || pool.len() > MAX_TEXT_BYTES {
        return;
    }
    if let Some(groups) = subformat::observed_xray_pools(extra) {
        base.pools = Some(groups);
    }
    let primary = keys::read_limited(&links, false);
    if primary.truncated || primary.keys.len() >= keys::MAX_KEYS {
        return;
    }
    let mut seen: std::collections::HashSet<_> = primary
        .keys
        .iter()
        .filter_map(|row| row.outcome.as_ref().ok().map(&identity))
        .collect();
    drop(primary);
    let mut changed = false;
    let mut lines = pool.trim().lines().enumerate();
    for row in keys::read(&pool, false) {
        let Some((_, line)) = lines.find(|(index, _)| *index + 1 == row.line) else {
            break;
        };
        if let Ok(key) = row.outcome {
            if !seen.insert(identity(&key)) {
                continue;
            }
        }
        if links.len().saturating_add(1).saturating_add(line.len()) > MAX_TEXT_BYTES {
            break;
        }
        links.push('\n');
        links.push_str(line);
        changed = true;
    }
    if changed {
        base.text.zeroize();
        base.text = std::mem::take(&mut *links);
    }
}

async fn fetch_within(
    address: &url::Url,
    route: Option<&Upstream>,
    tls: &TlsSettings,
    trusted: Option<[u8; 32]>,
    device: Option<&DeviceHeaders>,
    extended: bool,
) -> Result<FetchedSubscription, FetchError> {
    let started = tokio::time::Instant::now();
    let mut first = tokio::time::timeout(
        FALLBACK_AGENT_TIMEOUT,
        fetch_with_agent(address, route, tls, trusted, device, "Velocity-Browser"),
    )
    .await
    .unwrap_or(Err(FetchError::Timeout));
    if !worth_another_agent(&first, device.is_some()) {
        if let Ok(base) = &mut first {
            // Some panels return ordinary links to generic clients and
            // Xray pools to subscription clients. Only negotiate a second
            // representation for identified HTTPS panels with consent.
            let panel = !extended
                && device.is_some()
                && address.scheme() == "https"
                && !base.meta.is_empty()
                && !base.text.trim_start().starts_with(['{', '['])
                && crate::proxy::subformat::links(&base.text).is_some_and(|links| {
                    zeroize::Zeroizing::new(links)
                        .lines()
                        .any(|line| super::link::looks_like_link(line.trim()))
                });
            if extended || panel {
                // Leave time for parsing and for returning the primary list
                // even when the optional, larger response stalls.
                let budget = TIMEOUT
                    .saturating_sub(started.elapsed() + Duration::from_secs(2))
                    .min(Duration::from_secs(8));
                let request =
                    fetch_with_agent(address, route, tls, trusted, device, FALLBACK_AGENTS[0]);
                match tokio::time::timeout(budget, request).await {
                    Ok(Ok(extra)) => {
                        let text = zeroize::Zeroizing::new(extra.text);
                        if extended || text.trim_start().starts_with(['{', '[']) {
                            extend_routes(base, &text);
                        }
                    }
                    Ok(Err(
                        err @ (FetchError::DeviceLimit(_) | FetchError::DeviceNotAccepted(_)),
                    )) => return Err(err),
                    _ => {}
                }
            }
        }
        return first.map(with_body_meta);
    }
    let mut last_error = None;
    for agent in FALLBACK_AGENTS {
        let remaining = TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        let budget = remaining.min(FALLBACK_AGENT_TIMEOUT);
        let outcome = tokio::time::timeout(
            budget,
            fetch_with_agent(address, route, tls, trusted, device, agent),
        )
        .await
        .unwrap_or(Err(FetchError::Timeout));
        match outcome {
            Ok(res) if crate::proxy::keys::looks_like_subscription_payload(&res.text) => {
                tracing::debug!(agent, "subscription answered a client agent");
                return Ok(with_body_meta(res));
            }
            Ok(_) => {}
            // The panel said why it gives no keys (the device limit) or the
            // address/credentials are invalid: that answer is final.
            Err(err @ (FetchError::DeviceLimit(_) | FetchError::Status(401 | 404 | 429))) => {
                return Err(err)
            }
            Err(err) => last_error = Some(err),
        }
    }
    // Nothing better: what the browser's own request got, unless that was
    // a page and a client's request a reason.
    match (first, last_error) {
        (Ok(res), Some(err)) if res.text.trim().is_empty() => Err(err),
        (first, _) => first.map(with_body_meta),
    }
}

/// Is an answer to the browser's own request no list of servers, so that
/// the request is worth making again as a VPN client?
fn worth_another_agent(first: &Result<FetchedSubscription, FetchError>, device: bool) -> bool {
    match first {
        Ok(res) => !crate::proxy::keys::looks_like_subscription_payload(&res.text),
        Err(FetchError::Status(401 | 404 | 429)) => false,
        Err(FetchError::Exchange(_) | FetchError::Status(400..=599)) => true,
        // Some panels accept the device only from the clients they know.
        Err(FetchError::DeviceNotAccepted(_)) => device,
        Err(_) => false,
    }
}

/// Adds what the body says about the subscription (Happ's `#profile-title:`
/// lines) where the headers did not say it.
fn with_body_meta(mut res: FetchedSubscription) -> FetchedSubscription {
    if res.pools.is_none() {
        res.pools = crate::proxy::subformat::observed_xray_pools(&res.text);
    }
    let body = crate::proxy::keys::body_metadata(&res.text);
    let meta = &mut res.meta;
    if meta.title.is_none() {
        meta.title = body.title.as_deref().and_then(decode_profile_title);
    }
    if meta.update_hours.is_none() {
        meta.update_hours = body.update_interval.as_deref().and_then(parse_update_hours);
    }
    if meta.total.is_none() && meta.expire.is_none() && meta.upload.is_none() {
        if let Some(info) = body.userinfo.as_deref() {
            let parsed = parse_userinfo(info);
            meta.upload = parsed.upload;
            meta.download = parsed.download;
            meta.total = parsed.total;
            meta.expire = parsed.expire;
        }
    }
    res
}

async fn fetch_with_agent(
    address: &url::Url,
    route: Option<&Upstream>,
    tls: &TlsSettings,
    trusted: Option<[u8; 32]>,
    device: Option<&DeviceHeaders>,
    agent: &'static str,
) -> Result<FetchedSubscription, FetchError> {
    let options = ConnectOptions {
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(15),
    };
    let pairs = device.map(DeviceHeaders::pairs);
    let extra: &[(&str, &str)] = match &pairs {
        Some(pairs) => &pairs[..],
        None => &[],
    };
    let first_host = address.host_str().map(str::to_string);
    let mut url = address.clone();
    for _ in 0..MAX_HOPS {
        if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() {
            return Err(FetchError::BadAddress);
        }
        let same_host = url.host_str().map(str::to_string) == first_host;
        let pinned = trusted.filter(|_| same_host).map(TlsSettings::pinned);
        let settings = pinned.as_ref().unwrap_or(tls);
        // The device is named to the host the user typed, and to no other,
        // and only over https: a redirect to another host, or a request in
        // plain http, gets the request without it.
        let send_device = same_host && url.scheme() == "https";
        let client = Client {
            agent,
            limit: MAX_TEXT_BYTES,
            extra: if send_device { extra } else { &[] },
            body: None,
        };
        let fetched = match tester::fetch(route, &url, settings, &options, &client).await {
            Ok(fetched) => fetched,
            Err(tester::FetchError::Connect(err)) => return Err(FetchError::Connect(err)),
            Err(tester::FetchError::Exchange(detail)) => return Err(FetchError::Exchange(detail)),
            Err(tester::FetchError::BadUrl(_)) => return Err(FetchError::BadAddress),
            Err(tester::FetchError::Tls(detail)) => {
                // Only prompt to trust the certificate of the host the user
                // configured; a pinned fingerprint is never applied across a
                // redirect to another host.
                if detail.contains("certificate") && same_host {
                    if let Some(fingerprint) = presented(route, &url, &options).await {
                        return Err(FetchError::Untrusted {
                            fingerprint,
                            detail,
                        });
                    }
                } else if detail.contains("certificate") && !same_host {
                    return Err(FetchError::Tls(
                        "the redirect target's certificate is not trusted".into(),
                    ));
                }
                return Err(FetchError::Tls(detail));
            }
        };
        // The panel's refusal comes with any status: it is never keys.
        if let Some(refusal) = device_refusal(&fetched.head) {
            return Err(refusal);
        }
        match fetched.status {
            200 => {
                return Ok(FetchedSubscription {
                    text: String::from_utf8(fetched.body).unwrap_or_else(|err| {
                        let bytes = zeroize::Zeroizing::new(err.into_bytes());
                        String::from_utf8_lossy(&bytes).into_owned()
                    }),
                    meta: parse_meta(&fetched.head),
                    pools: None,
                })
            }
            301 | 302 | 303 | 307 | 308 => {
                let next = fetched
                    .location
                    .as_deref()
                    .filter(|location| !location.chars().any(char::is_control))
                    .and_then(|location| url.join(location).ok())
                    .ok_or(FetchError::Status(fetched.status))?;
                // Never from a protected address to an unprotected one.
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(FetchError::Status(fetched.status));
                }
                url = next;
            }
            status => return Err(FetchError::Status(status)),
        }
    }
    Err(FetchError::TooManyRedirects)
}

/// Connects once more only to see which certificate the server presents.
/// Nothing is requested: the handshake is refused as soon as the
/// certificate is in hand.
async fn presented(
    route: Option<&Upstream>,
    url: &url::Url,
    options: &ConnectOptions,
) -> Option<[u8; 32]> {
    let (settings, seen) = TlsSettings::presenting();
    let client = Client {
        agent: "Velocity-Browser",
        limit: MAX_TEXT_BYTES,
        extra: &[],
        body: None,
    };
    let _ = tester::fetch(route, url, &settings, options, &client).await;
    let fingerprint = *seen.lock().ok()?;
    fingerprint
}

/// Whether the flag `name` is set in the answer's head. Every occurrence of
/// the header counts: the flag is set when one of its values is neither empty
/// nor a false-like word (`false`, `0`, `no`, `off`), in any letter case.
fn flag_set(head: &str, name: &str) -> bool {
    tester::header_values(head, name).into_iter().any(|value| {
        !value.is_empty()
            && !value.eq_ignore_ascii_case("false")
            && value != "0"
            && !value.eq_ignore_ascii_case("no")
            && !value.eq_ignore_ascii_case("off")
    })
}

/// What the panel answers instead of keys when it does not take this
/// device, or when all devices of the subscription are in use. The notice
/// is the panel's own text, which the user needs to read.
///
/// `x-hwid-active` (this device is counted) and `subscription-always-hwid-enable`
/// (the panel asks for the identifier) are informational: neither refuses
/// anything, so neither is acted on here.
fn device_refusal(head: &str) -> Option<FetchError> {
    // Some panels set the legacy limit flag on every HWID refusal.
    // Only the explicit maximum takes priority over a missing identifier.
    if flag_set(head, "x-hwid-max-devices-reached") {
        return Some(FetchError::DeviceLimit(panel_notice(head)));
    }
    if flag_set(head, "x-hwid-not-supported") {
        return Some(FetchError::DeviceNotAccepted(panel_notice(head)));
    }
    if flag_set(head, "x-hwid-limit") {
        return Some(FetchError::DeviceLimit(panel_notice(head)));
    }
    None
}

/// The panel's notice: its `announce` header, which is base64 of UTF-8 text
/// when it starts with `base64:`. Shown as one line.
fn panel_notice(head: &str) -> String {
    let raw = tester::header(head, "announce").unwrap_or_default();
    let text = if let Some(encoded) = raw
        .strip_prefix("base64:")
        .or_else(|| raw.strip_prefix("BASE64:"))
    {
        if encoded.len() > 4096 {
            return String::new();
        }
        let compact: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
        let compact = compact.trim_end_matches('=');
        base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(compact)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(compact))
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default()
    } else {
        raw.to_string()
    };
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the test servers answer: a list of one key.
    const KEYS: &str = "hy2://secret@vpn.example:443#One";
    use crate::proxy::testkit::{HttpOrigin, OriginBehavior};

    fn no_roots() -> TlsSettings {
        TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap()
    }

    #[tokio::test]
    async fn a_subscription_over_plain_http() {
        let origin = HttpOrigin::start(OriginBehavior::text("dmxlc3M6Ly9h")).await;
        let address =
            url::Url::parse(&format!("http://127.0.0.1:{}/sub/abc?x=1", origin.port())).unwrap();
        let text = fetch(&address, None, &no_roots(), None, None)
            .await
            .unwrap();
        assert_eq!(text, "dmxlc3M6Ly9h");
        let request = &origin.requests()[0];
        assert_eq!(request.path, "/sub/abc?x=1");
        assert!(request
            .header("user-agent")
            .unwrap()
            .starts_with("Velocity-Browser/"));
    }

    #[tokio::test]
    async fn an_untrusted_certificate_is_named_and_then_accepted_only_as_named() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text(KEYS), "sub.example").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();

        // The system (here: nobody) does not vouch for the certificate.
        let failure = fetch(&address, None, &no_roots(), None, None)
            .await
            .unwrap_err();
        let FetchError::Untrusted { fingerprint, .. } = failure else {
            panic!("{failure:?}");
        };
        assert_eq!(failure_code(&fingerprint), "certificate_untrusted");
        assert!(origin.requests().is_empty(), "nothing was requested yet");

        // The fingerprint is that of the certificate the server has.
        let certificate = roots.roots.first().map(|_| ()).is_some();
        assert!(certificate);
        let shown = format_fingerprint(&fingerprint);
        assert_eq!(shown.len(), 32 * 3 - 1);
        assert_eq!(parse_fingerprint(&shown), Some(fingerprint));

        // Accepted by the user: fetched.
        let text = fetch(&address, None, &no_roots(), Some(fingerprint), None)
            .await
            .unwrap();
        assert_eq!(text, KEYS);
        assert_eq!(origin.requests().len(), 1);

        // Another certificate than the accepted one is still refused.
        let mut other = fingerprint;
        other[0] ^= 1;
        let failure = fetch(&address, None, &no_roots(), Some(other), None)
            .await
            .unwrap_err();
        assert!(
            matches!(failure, FetchError::Untrusted { .. }),
            "{failure:?}"
        );
        assert_eq!(origin.requests().len(), 1);
    }

    fn failure_code(fingerprint: &[u8; 32]) -> &'static str {
        FetchError::Untrusted {
            fingerprint: *fingerprint,
            detail: String::new(),
        }
        .code()
    }

    #[tokio::test]
    async fn a_trusted_certificate_needs_no_question() {
        let (origin, roots) = HttpOrigin::start_tls(OriginBehavior::text(KEYS), "localhost").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();
        assert_eq!(
            fetch(&address, None, &trusted, None, None).await.unwrap(),
            KEYS
        );
    }

    #[tokio::test]
    async fn errors_of_the_server_and_of_the_address() {
        let origin = HttpOrigin::start(OriginBehavior {
            status: 404,
            ..OriginBehavior::text("not found")
        })
        .await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        assert_eq!(
            fetch(&address, None, &no_roots(), None, None).await,
            Err(FetchError::Status(404))
        );
        let (_reservation, closed) = crate::proxy::testkit::closed_port();
        let address = url::Url::parse(&format!("http://127.0.0.1:{closed}/sub")).unwrap();
        let failure = fetch(&address, None, &no_roots(), None, None)
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "unreachable");
        let address = url::Url::parse("ftp://127.0.0.1/sub").unwrap();
        assert_eq!(
            fetch(&address, None, &no_roots(), None, None).await,
            Err(FetchError::BadAddress)
        );
    }

    fn device() -> DeviceHeaders {
        DeviceHeaders {
            hwid: "0123456789abcdef0123456789abcdef".into(),
            os: "Windows",
        }
    }

    #[tokio::test]
    async fn the_device_headers_are_sent_only_when_asked() {
        let (origin, roots) = HttpOrigin::start_tls(OriginBehavior::text(KEYS), "localhost").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();

        fetch(&address, None, &trusted, None, Some(&device()))
            .await
            .unwrap();
        let request = &origin.requests()[0];
        assert_eq!(
            request.header("x-hwid"),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(request.header("x-device-os"), Some("Windows"));
        assert_eq!(request.header("x-device-model"), Some("Velocity"));

        fetch(&address, None, &trusted, None, None).await.unwrap();
        let request = &origin.requests()[1];
        assert_eq!(request.header("x-hwid"), None);
        assert_eq!(request.header("x-device-model"), None);
    }

    #[tokio::test]
    async fn a_redirect_to_another_host_does_not_get_the_device() {
        let (target, target_roots) =
            HttpOrigin::start_tls(OriginBehavior::text("dmxlc3M6Ly9h"), "127.0.0.1").await;
        let (first, first_roots) = HttpOrigin::start_tls(
            OriginBehavior {
                status: 302,
                headers: vec![(
                    "location".into(),
                    format!("https://127.0.0.1:{}/sub", target.port()),
                )],
                ..OriginBehavior::text("")
            },
            "localhost",
        )
        .await;
        let mut roots = first_roots;
        roots.roots.extend(target_roots.roots);
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let address = url::Url::parse(&format!("https://localhost:{}/sub", first.port())).unwrap();
        assert_eq!(
            fetch(&address, None, &trusted, None, Some(&device()))
                .await
                .unwrap(),
            "dmxlc3M6Ly9h"
        );
        // The host the user typed gets the identifier; the host the redirect
        // names does not.
        assert_eq!(
            first.requests()[0].header("x-hwid"),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(target.requests()[0].header("x-hwid"), None);
        assert_eq!(target.requests()[0].header("x-device-model"), None);
    }

    #[tokio::test]
    async fn a_redirect_within_the_same_host_keeps_the_device() {
        let (target, target_roots) =
            HttpOrigin::start_tls(OriginBehavior::text("dmxlc3M6Ly9h"), "localhost").await;
        let (first, first_roots) = HttpOrigin::start_tls(
            OriginBehavior {
                status: 301,
                headers: vec![(
                    "location".into(),
                    format!("https://localhost:{}/moved", target.port()),
                )],
                ..OriginBehavior::text("")
            },
            "localhost",
        )
        .await;
        let mut roots = first_roots;
        roots.roots.extend(target_roots.roots);
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let address = url::Url::parse(&format!("https://localhost:{}/sub", first.port())).unwrap();
        fetch(&address, None, &trusted, None, Some(&device()))
            .await
            .unwrap();
        assert_eq!(
            target.requests()[0].header("x-hwid"),
            Some("0123456789abcdef0123456789abcdef")
        );
    }

    #[tokio::test]
    async fn a_device_header_with_a_line_break_is_never_sent() {
        let (origin, roots) = HttpOrigin::start_tls(OriginBehavior::text(KEYS), "localhost").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let broken = DeviceHeaders {
            hwid: "a\r\nX-Injected: 1".into(),
            os: "Windows",
        };
        let failure = fetch(&address, None, &trusted, None, Some(&broken))
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "bad_response", "{failure:?}");
        assert!(origin.requests().is_empty());
    }

    #[tokio::test]
    async fn a_panel_that_does_not_take_the_device_gives_its_notice_and_no_keys() {
        let notice =
            "⚠️ Это приложение не поддерживает контроль устройств.\n\nВключите отправку HWID";
        let origin = HttpOrigin::start(OriginBehavior {
            headers: vec![
                ("x-hwid-not-supported".into(), "true".into()),
                (
                    "announce".into(),
                    format!(
                        "base64:{}",
                        base64::engine::general_purpose::STANDARD.encode(notice)
                    ),
                ),
            ],
            ..OriginBehavior::text("dmxlc3M6Ly9h")
        })
        .await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        let failure = fetch(&address, None, &no_roots(), None, None)
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "device_not_accepted", "{failure:?}");
        // The notice is shown in one line, as the panel wrote it.
        assert_eq!(
            failure.to_string(),
            "⚠️ Это приложение не поддерживает контроль устройств. Включите отправку HWID"
        );
    }

    #[test]
    fn missing_hwid_is_more_specific_than_the_legacy_limit_flag() {
        let head = "HTTP/1.1 200 OK\r\nx-hwid-not-supported: true\r\nx-hwid-limit: true\r\n";
        let refusal = device_refusal(head).unwrap();
        assert_eq!(refusal.code(), "device_not_accepted");
        let reply = Err(refusal);
        assert!(!worth_another_agent(&reply, false));
        assert!(worth_another_agent(&reply, true));
        let full = format!("{head}x-hwid-max-devices-reached: true\r\n");
        let refusal = device_refusal(&full).unwrap();
        assert_eq!(refusal.code(), "device_limit");
        assert!(!worth_another_agent(&Err(refusal), true));
    }

    #[tokio::test]
    async fn a_used_up_device_limit_is_reported_whatever_the_status() {
        let notice = "Все устройства этой подписки уже подключены";
        let origin = HttpOrigin::start(OriginBehavior {
            status: 404,
            headers: vec![
                ("x-hwid-max-devices-reached".into(), "true".into()),
                (
                    "announce".into(),
                    format!(
                        "base64:{}",
                        base64::engine::general_purpose::STANDARD.encode(notice)
                    ),
                ),
            ],
            ..OriginBehavior::text("no")
        })
        .await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        let failure = fetch(&address, None, &no_roots(), None, Some(&device()))
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "device_limit", "{failure:?}");
        assert_eq!(failure, FetchError::DeviceLimit(notice.into()));
    }

    /// A body of the kind a subscription holds: one key per line.
    const KEY_LINES: &str = "vless://0a0b@203.0.113.7:443?encryption=none#key\n";

    #[tokio::test]
    async fn the_legacy_limit_flag_is_a_used_up_device_limit_whatever_the_body() {
        let notice = "Лимит устройств исчерпан, удалите одно из устройств";
        let origin = HttpOrigin::start(OriginBehavior {
            headers: vec![
                ("x-hwid-limit".into(), "true".into()),
                (
                    "announce".into(),
                    format!(
                        "base64:{}",
                        base64::engine::general_purpose::STANDARD.encode(notice)
                    ),
                ),
            ],
            ..OriginBehavior::text(KEY_LINES)
        })
        .await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        let failure = fetch(&address, None, &no_roots(), None, Some(&device()))
            .await
            .unwrap_err();
        assert_eq!(failure, FetchError::DeviceLimit(notice.into()));
    }

    #[tokio::test]
    async fn a_device_flag_is_set_by_any_occurrence_that_is_not_false_like() {
        for flags in [
            vec![
                ("x-hwid-not-supported", "false"),
                ("x-hwid-not-supported", "true"),
            ],
            vec![("x-hwid-not-supported", "yes")],
        ] {
            let origin = HttpOrigin::start(OriginBehavior {
                headers: flags
                    .into_iter()
                    .map(|(name, value)| (name.into(), value.into()))
                    .collect(),
                ..OriginBehavior::text(KEY_LINES)
            })
            .await;
            let address =
                url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
            let failure = fetch(&address, None, &no_roots(), None, Some(&device()))
                .await
                .unwrap_err();
            assert_eq!(failure.code(), "device_not_accepted", "{failure:?}");
        }
    }

    #[tokio::test]
    async fn the_informational_device_flags_refuse_nothing() {
        for flags in [
            vec![
                ("x-hwid-active", "true"),
                ("subscription-always-hwid-enable", "true"),
            ],
            vec![("x-hwid-limit", "false")],
        ] {
            let origin = HttpOrigin::start(OriginBehavior {
                headers: flags
                    .into_iter()
                    .map(|(name, value)| (name.into(), value.into()))
                    .collect(),
                ..OriginBehavior::text(KEY_LINES)
            })
            .await;
            let address =
                url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
            assert_eq!(
                fetch(&address, None, &no_roots(), None, Some(&device()))
                    .await
                    .unwrap(),
                KEY_LINES
            );
        }
    }

    #[tokio::test]
    async fn the_device_is_never_sent_over_plain_http() {
        let origin = HttpOrigin::start(OriginBehavior::text("dmxlc3M6Ly9h")).await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        assert_eq!(
            fetch(&address, None, &no_roots(), None, Some(&device()))
                .await
                .unwrap(),
            "dmxlc3M6Ly9h"
        );
        let request = &origin.requests()[0];
        assert_eq!(request.header("x-hwid"), None);
        assert_eq!(request.header("x-device-os"), None);
        assert_eq!(request.header("x-device-model"), None);
    }

    #[test]
    fn fingerprints() {
        assert_eq!(parse_fingerprint("AB:CD"), None);
        assert_eq!(parse_fingerprint(&"zz".repeat(32)), None);
        let fingerprint: [u8; 32] = std::array::from_fn(|index| index as u8);
        assert!(format_fingerprint(&fingerprint).starts_with("00:01:02:"));
        assert_eq!(
            parse_fingerprint(&format_fingerprint(&fingerprint).to_lowercase()),
            Some(fingerprint)
        );
    }

    #[test]
    fn parses_profile_title_and_userinfo_headers() {
        let head = concat!(
            "HTTP/1.1 200 OK\r\n",
            "profile-title: base64:M0FMVVBBIFZQTg==\r\n",
            "subscription-userinfo: upload=10; download=271795136; total=0; expire=1796473286\r\n",
            "profile-update-interval: 1\r\n",
        );
        let meta = parse_meta(head);
        assert_eq!(meta.title.as_deref(), Some("3ALUPA VPN"));
        assert_eq!(meta.upload, Some(10));
        assert_eq!(meta.download, Some(271795136));
        assert_eq!(meta.total, Some(0));
        assert_eq!(meta.expire, Some(1796473286));
        assert_eq!(meta.update_hours, Some(1));
        assert_eq!(parse_update_hours("12"), Some(12));
        assert_eq!(parse_update_hours(" 2.0 "), Some(2));
        assert_eq!(parse_update_hours("0"), None);
        assert_eq!(parse_update_hours("never"), None);
        assert_eq!(parse_update_hours("100000"), None);
    }

    #[tokio::test]
    async fn a_page_for_browsers_is_asked_again_as_a_vpn_client() {
        // A panel that shows browsers its web page and gives the list only
        // to the clients it knows, and its title only to those.
        let (origin, roots) = HttpOrigin::start_tls(
            OriginBehavior::text("<!doctype html><html><body>Subscription page</body></html>"),
            "localhost",
        )
        .await;
        origin.answer_agent("Happ/", KEYS);
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let fetched = fetch_with_meta(&address, None, &trusted, None, None)
            .await
            .unwrap();
        assert_eq!(fetched.text, KEYS);
        let agents: Vec<String> = origin
            .requests()
            .iter()
            .map(|r| r.header("user-agent").unwrap_or("").to_string())
            .collect();
        assert_eq!(agents.len(), 2, "{agents:?}");
        assert!(agents[0].starts_with("Velocity-Browser/"));
        // A client's agent is sent as it is, without the browser's version.
        assert_eq!(agents[1], FALLBACK_AGENTS[0]);
    }

    #[tokio::test]
    async fn a_notice_for_unknown_clients_is_asked_again_and_titles_come_from_the_body() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("Unsupported client"), "localhost").await;
        let list = format!("#profile-title: base64:M0FMVVBBIFZQTg==\n{KEYS}");
        origin.answer_agent("clash-verge/", &list);
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let fetched = fetch_with_meta(&address, None, &trusted, None, None)
            .await
            .unwrap();
        assert_eq!(fetched.text, list);
        assert_eq!(fetched.meta.title.as_deref(), Some("3ALUPA VPN"));
    }

    #[test]
    fn extended_lists_are_scoped_to_the_provider_and_consent() {
        let url = |s| url::Url::parse(s).unwrap();
        let server = url("https://import.opengate.org/sub/test");
        assert!(extended_list(&server, true));
        assert!(!extended_list(&server, false));
        for other in [
            "http://import.opengate.org/sub/test",
            "https://import.opengate.org.example/sub/test",
            "https://import.opengate.org/home",
            "https://another.example/sub/test",
        ] {
            assert!(!extended_list(&url(other), true));
        }
    }

    #[tokio::test]
    async fn a_short_list_and_xray_pools_keep_aliases_and_add_unique_routes() {
        let base = "vless://00000000-0000-4000-8000-000000000001@one.example:443?encryption=none#A\nvless://00000000-0000-4000-8000-000000000001@one.example:443?encryption=none#B";
        let (origin, roots) = HttpOrigin::start_tls(OriginBehavior::text(base), "localhost").await;
        let pool = |label: &str| {
            serde_json::json!({
                "remarks": label,
                "outbounds": [
                    {"tag":"one","protocol":"vless","settings":{"address":"one.example","port":443,"id":"00000000-0000-4000-8000-000000000001"}},
                    {"tag":"two","protocol":"vless","settings":{"address":"two.example","port":443,"id":"00000000-0000-4000-8000-000000000001"}}
                ]
            })
        };
        origin.answer_agent(
            "Happ/",
            &serde_json::json!([pool("First"), pool("Second")]).to_string(),
        );
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let tls = TlsSettings::with_roots(roots).unwrap();
        let reply = fetch_within(&address, None, &tls, None, Some(&device()), true)
            .await
            .unwrap();
        let keys = crate::proxy::keys::read(&reply.text, false);
        let names: Vec<_> = keys
            .iter()
            .map(|k| k.outcome.as_ref().unwrap().name())
            .collect();
        assert_eq!(names, ["A", "B", "First two"]);
        assert_eq!(origin.requests().len(), 2);
        for request in origin.requests() {
            assert_eq!(request.header("x-hwid"), Some(device().hwid.as_str()));
        }
    }

    #[tokio::test]
    async fn another_panel_can_advertise_an_extended_list_without_a_host_exception() {
        let behavior = OriginBehavior {
            headers: vec![("profile-title".into(), "Example".into())],
            ..OriginBehavior::text(
                "vless://00000000-0000-4000-8000-000000000001@one.example:443#First",
            )
        };
        let (origin, roots) = HttpOrigin::start_tls(behavior, "localhost").await;
        origin.answer_agent("Happ/",r#"[{"remarks":"🇫🇷 France","outbounds":[{"protocol":"vless","settings":{"id":"00000000-0000-4000-8000-000000000001","address":"two.example","port":443}}]}]"#);
        let url = url::Url::parse(&format!("https://localhost:{}/feed", origin.port())).unwrap();
        let tls = TlsSettings::with_roots(roots).unwrap();
        let base = fetch(&url, None, &tls, None, None).await.unwrap();
        assert_eq!(crate::proxy::keys::read(&base, false).len(), 1);
        assert_eq!(origin.requests().len(), 1);
        let full = fetch(&url, None, &tls, None, Some(&device()))
            .await
            .unwrap();
        assert_eq!(crate::proxy::keys::read(&full, false).len(), 2);
        assert_eq!(origin.requests().len(), 3);
        assert!(!worth_another_agent(&Err(FetchError::Status(429)), true));
        assert!(!worth_another_agent(&Err(FetchError::Status(401)), true));
        assert!(!worth_another_agent(&Err(FetchError::Status(404)), true));
    }

    #[tokio::test]
    async fn a_panel_that_returns_a_list_only_in_incy_format() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("<html></html>"), "localhost").await;
        origin.answer_agent("INCY/", KEYS);
        let url = url::Url::parse(&format!("https://localhost:{}/feed", origin.port())).unwrap();
        let tls = TlsSettings::with_roots(roots).unwrap();
        assert_eq!(fetch(&url, None, &tls, None, None).await.unwrap(), KEYS);
        assert_eq!(origin.requests().len(), 3);
        assert!(origin
            .requests()
            .iter()
            .all(|r| r.header("x-hwid").is_none()));
    }

    #[test]
    fn panel_notice_decodes_base64_variants_like_profile_title() {
        let msg = "Limit reached!";
        let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(msg);
        let head = format!("HTTP/1.1 200 OK\r\nannounce: BASE64:{url_safe}\r\n");
        assert_eq!(panel_notice(&head), msg);
        let std_padded = base64::engine::general_purpose::STANDARD.encode(msg);
        let head = format!("HTTP/1.1 200 OK\r\nannounce: base64:{std_padded}\r\n");
        assert_eq!(panel_notice(&head), msg);
    }

    #[tokio::test]
    async fn untrusted_redirect_target_does_not_prompt_unpinnable_fingerprint() {
        let (target, _target_roots) =
            HttpOrigin::start_tls(OriginBehavior::text(KEYS), "untrusted.example").await;
        let (first, first_roots) = HttpOrigin::start_tls(
            OriginBehavior {
                status: 302,
                headers: vec![(
                    "location".into(),
                    format!("https://127.0.0.1:{}/sub", target.port()),
                )],
                ..OriginBehavior::text("")
            },
            "localhost",
        )
        .await;
        let trusted = TlsSettings::with_roots(first_roots).unwrap();
        let address = url::Url::parse(&format!("https://localhost:{}/sub", first.port())).unwrap();
        let err = fetch(&address, None, &trusted, None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, FetchError::Tls(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_list_on_the_first_request_is_taken_at_once() {
        let (origin, roots) = HttpOrigin::start_tls(OriginBehavior::text(KEYS), "localhost").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();
        fetch(&address, None, &trusted, None, None).await.unwrap();
        assert_eq!(origin.requests().len(), 1);
    }

    #[test]
    fn parse_userinfo_ignores_non_finite_floats() {
        let meta = parse_userinfo("upload=12.0; download=inf; total=NaN; expire=100");
        assert_eq!(meta.upload, Some(12));
        assert_eq!(meta.download, None);
        assert_eq!(meta.total, None);
        assert_eq!(meta.expire, Some(100));
    }

    #[test]
    fn parse_fingerprint_rejects_malformed_colons_and_signs() {
        let hex64 = "aa".repeat(32);
        assert_eq!(parse_fingerprint(&hex64), Some([0xaa; 32]));
        assert_eq!(parse_fingerprint(&format!(":::::{hex64}")), None);
        assert_eq!(parse_fingerprint(&format!("{hex64}:")), None);
        assert_eq!(
            parse_fingerprint(&format!("+a:{}", vec!["aa"; 31].join(":"))),
            None
        );
        assert_eq!(
            parse_fingerprint(&format!("aaa:{}", vec!["aa"; 31].join(":"))),
            None
        );
    }

    #[test]
    fn oversized_base64_headers_and_invalid_update_hours_are_ignored() {
        let huge = format!("base64:{}", "A".repeat(4100));
        assert_eq!(decode_profile_title(&huge), None);
        let head = format!("HTTP/1.1 200 OK\r\nannounce: {huge}\r\n");
        assert_eq!(panel_notice(&head), "");
        assert_eq!(parse_update_hours("0"), None);
        assert_eq!(parse_update_hours("-12"), None);
        assert_eq!(parse_update_hours("12.4"), Some(12));
        assert_eq!(parse_update_hours("745"), None);
    }

    #[test]
    fn metadata_and_fingerprint_edge_cases() {
        assert!(SubscriptionMeta::default().is_empty());
        assert!(!SubscriptionMeta {
            title: Some("x".into()),
            ..SubscriptionMeta::default()
        }
        .is_empty());

        // Fingerprint boundary rejections.
        assert_eq!(parse_fingerprint(""), None);
        assert_eq!(parse_fingerprint(&"a".repeat(63)), None);
        assert_eq!(parse_fingerprint(&"a".repeat(65)), None);
        assert_eq!(parse_fingerprint(&vec!["aa"; 31].join(":")), None);
        assert_eq!(parse_fingerprint(&vec!["aa"; 33].join(":")), None);
        assert_eq!(
            parse_fingerprint(&format!("  {}  ", "Ab".repeat(32))),
            Some([0xab; 32])
        );

        // Title decoding strips control chars, truncates UTF-8 safely, rejects bad UTF-8.
        assert_eq!(decode_profile_title("  \r\n\t\x07 "), None);
        assert_eq!(
            decode_profile_title("  My\x07\tVPN\n "),
            Some("MyVPN".into())
        );
        let long_utf8 = "ж".repeat(150);
        assert_eq!(
            decode_profile_title(&long_utf8).map(|s| s.chars().count()),
            Some(120)
        );
        let bad_utf8 = format!(
            "base64:{}",
            base64::engine::general_purpose::STANDARD.encode([0xff, 0xfe])
        );
        assert_eq!(decode_profile_title(&bad_utf8), None);

        // Userinfo case-insensitive keys, negatives, malformed entries, update-hours bounds.
        let meta = parse_userinfo("noequals; UPLOAD=10; Download=-5; TOTAL=99.9; expire=inf; ;");
        assert_eq!(meta.upload, Some(10));
        assert_eq!(meta.download, None);
        assert_eq!(meta.total, Some(99));
        assert_eq!(meta.expire, None);
        assert_eq!(parse_update_hours("0.4"), None);
        assert_eq!(parse_update_hours("0.5"), Some(1));
        assert_eq!(parse_update_hours("744"), Some(744));
        assert_eq!(parse_update_hours("NaN"), None);
        assert_eq!(parse_update_hours("inf"), None);

        // flag_set / panel_notice / FetchError codes.
        for falsy in ["", "false", "FALSE", "0", "no", "NO", "off", "Off"] {
            let head = format!("HTTP/1.1 200 OK\r\nx-hwid-limit: {falsy}\r\n");
            assert!(!flag_set(&head, "x-hwid-limit"), "{falsy:?}");
        }
        assert!(flag_set(
            "HTTP/1.1 200 OK\r\nx-hwid-limit: on\r\n",
            "x-hwid-limit"
        ));
        assert_eq!(panel_notice("HTTP/1.1 200 OK\r\n"), "");
        let long_notice = "я".repeat(350);
        let head = format!("HTTP/1.1 200 OK\r\nannounce: {long_notice}\r\n");
        assert_eq!(panel_notice(&head).chars().count(), 300);

        let codes = [
            (FetchError::BadAddress, "bad_address"),
            (
                FetchError::Connect(ConnectError::proxy(
                    crate::proxy::upstream::FailureKind::Refused,
                    "refused",
                )),
                "unreachable",
            ),
            (
                FetchError::Untrusted {
                    fingerprint: [0; 32],
                    detail: String::new(),
                },
                "certificate_untrusted",
            ),
            (FetchError::Tls("x".into()), "tls_error"),
            (FetchError::Exchange("x".into()), "bad_response"),
            (FetchError::Status(500), "bad_status"),
            (FetchError::TooManyRedirects, "too_many_redirects"),
            (FetchError::Timeout, "timeout"),
            (
                FetchError::DeviceNotAccepted("x".into()),
                "device_not_accepted",
            ),
            (FetchError::DeviceLimit("x".into()), "device_limit"),
        ];
        for (err, expected) in codes {
            assert_eq!(err.code(), expected);
        }
    }

    #[test]
    fn extend_routes_dedups_and_ignores_non_link_payloads() {
        let mut non_link = FetchedSubscription {
            text: "<html>not links</html>".into(),
            meta: SubscriptionMeta::default(),
            pools: None,
        };
        extend_routes(&mut non_link, KEYS);
        assert_eq!(non_link.text, "<html>not links</html>");

        let mut base = FetchedSubscription {
            text:
                "vless://00000000-0000-4000-8000-000000000001@one.example:443?encryption=none#One"
                    .into(),
            meta: SubscriptionMeta::default(),
            pools: None,
        };
        let extra = concat!(
            "vless://00000000-0000-4000-8000-000000000001@one.example:443?encryption=none#Dup\n",
            "vless://00000000-0000-4000-8000-000000000002@two.example:443?encryption=none#Two"
        );
        extend_routes(&mut base, extra);
        let parsed = crate::proxy::keys::read(&base.text, false);
        let names: Vec<_> = parsed
            .iter()
            .map(|row| row.outcome.as_ref().unwrap().name())
            .collect();
        assert_eq!(names, ["One", "Two"]);
    }

    #[tokio::test]
    async fn redirects_reject_downgrade_control_chars_and_loops() {
        // HTTPS -> HTTP downgrade is refused.
        let (first, roots) = HttpOrigin::start_tls(
            OriginBehavior {
                status: 302,
                headers: vec![("location".into(), "http://127.0.0.1:80/sub".into())],
                ..OriginBehavior::text("")
            },
            "localhost",
        )
        .await;
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let url = url::Url::parse(&format!("https://localhost:{}/sub", first.port())).unwrap();
        assert_eq!(
            fetch(&url, None, &trusted, None, None).await,
            Err(FetchError::Status(302))
        );

        // Control character in Location header is refused.
        let origin = HttpOrigin::start(OriginBehavior {
            status: 302,
            headers: vec![("location".into(), "/next\x07x".into())],
            ..OriginBehavior::text("")
        })
        .await;
        let url = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        assert_eq!(
            fetch(&url, None, &no_roots(), None, None).await,
            Err(FetchError::Status(302))
        );

        // Self-redirect loop stops at MAX_HOPS with TooManyRedirects.
        let origin = HttpOrigin::start(OriginBehavior {
            status: 302,
            headers: vec![("location".into(), "/loop".into())],
            ..OriginBehavior::text("")
        })
        .await;
        let url = url::Url::parse(&format!("http://127.0.0.1:{}/loop", origin.port())).unwrap();
        assert_eq!(
            fetch(&url, None, &no_roots(), None, None).await,
            Err(FetchError::TooManyRedirects)
        );
    }
}
