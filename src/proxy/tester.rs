//! Proxy checks.
//!
//! A check opens a real connection through the proxy to a check service and
//! reads its answer. Everything reported is measured or quoted:
//!
//! * the three durations are wall-clock measurements of this check;
//! * the external address is what the check service says it saw;
//! * the country is shown only if the check service states one, attributed
//!   to that service. Velocity contains no IP geolocation data and never
//!   derives a location from an address.

use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{
    model::{CheckResult, CheckStatus},
    upstream::{
        find_head_end, open_forward, open_tunnel, parse_status_line, BoxIo, ConnectError,
        ConnectOptions, Target, TlsSettings, Upstream,
    },
};
use crate::storage::now_ms;

/// Largest answer read from a check service.
const MAX_ANSWER: usize = 64 * 1024;

/// What a check service reported.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct IpReport {
    pub ip: Option<String>,
    pub country: Option<String>,
}

fn clean_ip(text: &str) -> Option<String> {
    // Some services list forwarded addresses ("a, b"); the first is the
    // client as they saw it.
    let first = text.split(',').next()?.trim();
    let bare = first
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(first);
    bare.parse::<IpAddr>().ok().map(|ip| ip.to_string())
}

/// Accepts a country only in a form a service would plausibly state: a
/// two-letter code or a short name. Anything else is dropped, not guessed.
fn clean_country(text: &str) -> Option<String> {
    let text = text.trim();
    if text.len() == 2 && text.chars().all(|c| c.is_ascii_alphabetic()) {
        return Some(text.to_ascii_uppercase());
    }
    let plausible_name = (3..=40).contains(&text.chars().count())
        && text
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '\'' | '.'));
    plausible_name.then(|| text.to_string())
}

/// Extracts the address (and country, if stated) from a check service's
/// answer. Understands `key=value` lines (Cloudflare's trace format), a JSON
/// object, and a bare address.
pub fn parse_ip_report(body: &str) -> IpReport {
    let body = body.trim().trim_start_matches('\u{feff}');
    if body.starts_with('{') {
        let Ok(serde_json::Value::Object(object)) = serde_json::from_str(body) else {
            return IpReport::default();
        };
        let text = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| object.get(*key).and_then(|v| v.as_str()))
        };
        return IpReport {
            ip: text(&["ip", "query", "origin", "address", "ip_addr"]).and_then(clean_ip),
            country: text(&[
                "country_code",
                "countryCode",
                "country_iso",
                "cc",
                "country",
            ])
            .and_then(clean_country),
        };
    }
    if let Some(ip) = clean_ip(body) {
        return IpReport {
            ip: Some(ip),
            country: None,
        };
    }
    let mut report = IpReport::default();
    for line in body.lines().take(64) {
        match line.split_once('=') {
            Some(("ip", value)) => report.ip = clean_ip(value),
            Some(("loc", value)) => report.country = clean_country(value),
            _ => {}
        }
    }
    report
}

/// Decodes a chunked body. Returns `None` while it is incomplete - and for
/// anything that will never be complete: a chunk larger than an answer may
/// be, a size that is not a number. (The sizes are whatever the server
/// wrote, up to the largest number there is; nothing is computed with them
/// before they are known to be small.)
#[cfg(test)]
fn decode_chunked(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    ChunkedDecoder::default().feed(data, limit)
}

/// Decodes a chunked body as it arrives: each call goes on from the chunks
/// already taken, so a large answer read in many pieces is decoded once,
/// not again from its start after every piece.
#[derive(Default)]
struct ChunkedDecoder {
    /// How far into the body the chunks taken so far reach.
    pos: usize,
    scanned: usize,
    payload: Option<(usize, usize)>,
    out: zeroize::Zeroizing<Vec<u8>>,
}

impl ChunkedDecoder {
    /// The whole decoded body once its last chunk is in `body` (everything
    /// received after the head, so far); `None` until then, and for a body
    /// that is malformed or over `limit`.
    fn feed(&mut self, body: &[u8], limit: usize) -> Option<Vec<u8>> {
        loop {
            // Resume at the last possible CRLF boundary. Once a size line
            // has arrived, partial TCP reads need only a length check.
            let (start, end) = if let Some(bounds) = self.payload {
                bounds
            } else {
                let scan = self.scanned.max(self.pos);
                let Some(at) = body.get(scan..)?.windows(2).position(|w| w == b"\r\n") else {
                    self.scanned = body.len().saturating_sub(1);
                    return None;
                };
                let line_end = scan + at;
                let size_text = std::str::from_utf8(body.get(self.pos..line_end)?).ok()?;
                let size_part = size_text.split(';').next()?.trim();
                if size_part.is_empty() || !size_part.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                let size = usize::from_str_radix(size_part, 16).ok()?;
                if size == 0 {
                    return Some(std::mem::take(&mut *self.out));
                }
                if size > limit.saturating_sub(self.out.len()) {
                    return None;
                }
                let start = line_end + 2;
                let end = start.checked_add(size)?;
                self.payload = Some((start, end));
                (start, end)
            };
            let next = end.checked_add(2)?;
            if body.get(end..next)? != b"\r\n" {
                return None;
            }
            self.out.extend_from_slice(&body[start..end]);
            self.payload = None;
            self.pos = next;
        }
    }
}

/// Follows an answer as it arrives, to say when the whole of it is in: its
/// head is read once, and a chunked body decoded as it comes.
#[derive(Default)]
struct AnswerReader {
    /// Where the body starts, the status, and the declared length (`None`:
    /// chunked or not declared).
    head: Option<(usize, u16, Option<usize>, bool)>,
    scanned: usize,
    chunked: ChunkedDecoder,
}

fn parse_content_length(head: &str) -> Option<usize> {
    let mut parsed: Option<usize> = None;
    for raw in header_values(head, "content-length") {
        let text = raw.trim();
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let len = text.parse::<usize>().ok()?;
        if parsed.is_some_and(|prev| prev != len) {
            return None;
        }
        parsed = Some(len);
    }
    parsed
}

impl AnswerReader {
    fn poll(&mut self, data: &[u8], limit: usize) -> Option<(u16, Vec<u8>)> {
        if self.head.is_none() {
            let start = self.scanned;
            self.scanned = data.len().saturating_sub(3);
            let head_end = start + find_head_end(data.get(start..)?)?;
            if head_end > super::upstream::MAX_HEAD_BYTES {
                return None;
            }
            let head = String::from_utf8_lossy(&data[..head_end]);
            let status = parse_status_line(data)?;
            let te = header_values(&head, "transfer-encoding");
            let chunked = te.len() == 1
                && te[0].eq_ignore_ascii_case("chunked")
                && header(&head, "content-length").is_none();
            let length = if te.is_empty() {
                parse_content_length(&head)
            } else {
                None
            };
            self.head = Some((head_end, status, length, chunked));
        }
        let (head_end, status, length, chunked) = self.head?;
        let body = &data[head_end..];
        if chunked {
            return self
                .chunked
                .feed(body, limit)
                .map(|decoded| (status, decoded));
        }
        match length {
            Some(length) if length <= limit && body.len() >= length => {
                Some((status, body[..length].to_vec()))
            }
            _ => None,
        }
    }
}

pub(super) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// Every value of the header `name`, in the order they came, trimmed.
pub(super) fn header_values<'a>(head: &'a str, name: &str) -> Vec<&'a str> {
    head.lines()
        .skip(1)
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
        .collect()
}

/// The body of a response, if `data` (head included) holds all of it.
#[cfg(test)]
fn complete_body(data: &[u8], limit: usize) -> Option<(u16, Vec<u8>)> {
    AnswerReader::default().poll(data, limit)
}

/// What is left when the server closed without a declared length.
fn body_at_eof(data: &[u8], limit: usize) -> Option<(u16, Vec<u8>)> {
    let head_end = find_head_end(data).filter(|&n| n <= super::upstream::MAX_HEAD_BYTES)?;
    let head = String::from_utf8_lossy(&data[..head_end]);
    // Framed replies complete in AnswerReader. EOF here means a broken or
    // invalid response, never a shorter, successful subscription.
    if header(&head, "content-length").is_some()
        || header(&head, "transfer-encoding").is_some()
        || data.len() - head_end > limit
    {
        return None;
    }
    Some((parse_status_line(data)?, data[head_end..].to_vec()))
}

pub(super) struct Fetched {
    pub(super) status: u16,
    pub(super) body: Vec<u8>,
    /// The value of the `Location` header, if the answer has one.
    pub(super) location: Option<String>,
    /// The answer's head: the status line and the headers, as text.
    pub(super) head: String,
    /// Whether this was a plain HTTP request forwarded by `upstream`
    /// itself, as opposed to a tunnel to the real destination - so a
    /// status line in the answer can be attributed to the proxy only when
    /// this is true.
    pub(super) forward: bool,
    connect: Duration,
    ready: Duration,
    latency: Duration,
}

pub(super) enum FetchError {
    Connect(ConnectError),
    Tls(String),
    /// The exchange broke after the route was established.
    Exchange(String),
    BadUrl(String),
}

/// What a request says about itself and how much of an answer it takes.
pub(super) struct Client<'a> {
    /// The `User-Agent` header: a product name, to which the browser's
    /// version is added, or - when it already holds a `/` - a complete
    /// value sent as it is (the agents of VPN clients that subscription
    /// panels recognise, such as `Happ/3.10.2`).
    pub(super) agent: &'a str,
    /// Largest answer read.
    pub(super) limit: usize,
    /// Further request headers, as name and value. A name may not hold a
    /// colon; neither a name nor a value may hold a control character.
    pub(super) extra: &'a [(&'a str, &'a str)],
    /// What the request carries, which makes it a `POST`.
    pub(super) body: Option<Body<'a>>,
}

/// The body of a `POST`: its type and its bytes.
pub(super) struct Body<'a> {
    pub(super) content_type: &'a str,
    pub(super) bytes: &'a [u8],
}

/// The `User-Agent` value for `agent` (see [`Client::agent`]).
fn user_agent(agent: &str) -> String {
    if agent.contains('/') {
        agent.to_string()
    } else {
        format!("{agent}/{}", crate::VERSION)
    }
}

const CHECK: Client<'static> = Client {
    agent: "Velocity-ProxyCheck",
    limit: MAX_ANSWER,
    extra: &[],
    body: None,
};

/// One `GET` - or a `POST`, when the client carries a body - over a route:
/// through `upstream`, or directly.
pub(super) async fn fetch(
    upstream: Option<&Upstream>,
    url: &url::Url,
    tls: &TlsSettings,
    options: &ConnectOptions,
    client: &Client<'_>,
) -> Result<Fetched, FetchError> {
    fetch_tracked(upstream, url, tls, options, client, None).await
}

async fn fetch_tracked(
    upstream: Option<&Upstream>,
    url: &url::Url,
    tls: &TlsSettings,
    options: &ConnectOptions,
    client: &Client<'_>,
    reached_target: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Fetched, FetchError> {
    let host = url
        .host_str()
        .ok_or_else(|| FetchError::BadUrl("the check address has no host".into()))?;
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
        .to_string();
    let secure = match url.scheme() {
        "https" => true,
        "http" => false,
        other => {
            return Err(FetchError::BadUrl(format!(
                "the check address must be http or https, not {other}"
            )))
        }
    };
    let port = url
        .port_or_known_default()
        .unwrap_or(if secure { 443 } else { 80 });
    let target = Target::new(host.clone(), port);
    let origin_form = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let host_header = &url[url::Position::BeforeHost..url::Position::AfterPort];

    // Plain HTTP through an HTTP(S) proxy is a forwarded request, not a
    // tunnel: many proxies only allow CONNECT to port 443.
    let forward = !secure && upstream.is_some_and(|u| u.kind.forwards_http());
    let (stream, timings) = if forward {
        open_forward(upstream.expect("checked above"), tls, options).await
    } else {
        open_tunnel(upstream, &target, tls, options).await
    }
    .map_err(FetchError::Connect)?;
    // From here on, the proxy tunnel itself is established; any subsequent
    // timeout belongs to the check service or target TLS handshake.
    if let Some(flag) = reached_target {
        flag.store(true, std::sync::atomic::Ordering::Release);
    }
    let mut stream: BoxIo = if secure {
        let handshake =
            tokio::time::timeout(options.handshake_timeout, tls.handshake(stream, &host))
                .await
                .map_err(|_| {
                    FetchError::Tls("the check service did not complete TLS in time".into())
                })?;
        Box::new(handshake.map_err(FetchError::Tls)?)
    } else {
        stream
    };
    let ready = timings.ready;

    let mut request = zeroize::Zeroizing::new(
        format!(
            "{} {} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: {}\r\n\
             Accept: */*\r\nConnection: close\r\n",
            if client.body.is_some() { "POST" } else { "GET" },
            if forward { url.as_str() } else { origin_form },
            user_agent(client.agent),
        )
        .into_bytes(),
    );
    if let Some(body) = &client.body {
        if body.content_type.chars().any(char::is_control) {
            return Err(FetchError::Exchange(
                "the type of the request body has a control character".into(),
            ));
        }
        request.extend_from_slice(
            format!(
                "Content-Type: {}\r\nContent-Length: {}\r\n",
                body.content_type,
                body.bytes.len()
            )
            .as_bytes(),
        );
    }
    for (name, value) in client.extra {
        // A control character would end the head early (CR, LF) or be read
        // as something else (TAB, NUL, DEL); a colon would end the name.
        if name.contains(':')
            || name.chars().any(char::is_control)
            || value.chars().any(char::is_control)
        {
            return Err(FetchError::Exchange(
                "a request header has a control character, or a colon in its name".into(),
            ));
        }
        request.extend_from_slice(name.as_bytes());
        request.extend_from_slice(b": ");
        request.extend_from_slice(value.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    if forward {
        if let Some(value) = upstream.and_then(|u| u.proxy_authorization()) {
            request.extend_from_slice(b"Proxy-Authorization: ");
            request.extend_from_slice(value.expose().as_bytes());
            request.extend_from_slice(b"\r\n");
        }
    }
    request.extend_from_slice(b"\r\n");
    if let Some(body) = &client.body {
        request.extend_from_slice(body.bytes);
    }
    let exchange =
        |err: std::io::Error| FetchError::Exchange(format!("the connection broke: {err}"));
    let sent_at = Instant::now();
    let written = stream.write_all(&request).await;
    drop(request);
    written.map_err(exchange)?;
    stream.flush().await.map_err(exchange)?;

    let mut data = zeroize::Zeroizing::new(Vec::with_capacity(2048));
    let mut chunk = zeroize::Zeroizing::new(vec![0u8; 16 * 1024]);
    let mut latency = None;
    let mut reader = AnswerReader::default();
    let (status, body) = loop {
        let n = stream.read(&mut chunk).await.map_err(exchange)?;
        if latency.is_none() {
            latency = Some(sent_at.elapsed());
        }
        if n == 0 {
            break body_at_eof(&data, client.limit).ok_or_else(|| {
                FetchError::Exchange("the connection closed without a complete answer".into())
            })?;
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(done) = reader.poll(&data, client.limit) {
            break done;
        }
        if reader.head.is_none() && data.len() >= super::upstream::MAX_HEAD_BYTES {
            return Err(FetchError::Exchange(
                "invalid or oversized response headers".into(),
            ));
        }
        if data.len() > client.limit.saturating_add(super::upstream::MAX_HEAD_BYTES) {
            return Err(FetchError::Exchange("the answer is too large".into()));
        }
    };
    let head = find_head_end(&data)
        .map(|end| String::from_utf8_lossy(&data[..end]).into_owned())
        .unwrap_or_default();
    let location = header(&head, "location").map(str::to_string);
    Ok(Fetched {
        status,
        body,
        location,
        head,
        forward,
        connect: timings.connect,
        ready,
        latency: latency.unwrap_or_default(),
    })
}

fn millis(duration: Duration) -> u32 {
    duration.as_millis().min(u128::from(u32::MAX)) as u32
}

/// Checks a proxy (or the direct route when `upstream` is `None`) against
/// `check_url`.
pub async fn check(
    upstream: Option<&Upstream>,
    check_url: &str,
    tls: &TlsSettings,
    timeout: Duration,
) -> CheckResult {
    probe(upstream, check_url, tls, timeout).await.0
}

/// A failed measurement need not mean a failed route. Only count an
/// upstream fault against the proxy. The deadline covers the entire request,
/// including a potentially slow origin, so expiry alone is inconclusive.
pub(super) async fn probe(
    upstream: Option<&Upstream>,
    check_url: &str,
    tls: &TlsSettings,
    timeout: Duration,
) -> (CheckResult, Option<bool>) {
    let started = Instant::now();
    let url = match url::Url::parse(check_url) {
        Ok(url) => url,
        Err(_) => {
            return (
                CheckResult::failed(
                    CheckStatus::BadResponse,
                    "the check address is not a valid URL",
                    0,
                ),
                None,
            )
        }
    };
    let source = url.host_str().map(str::to_string);
    let options = ConnectOptions {
        connect_timeout: timeout.min(Duration::from_secs(10)),
        handshake_timeout: timeout,
    };
    let reached_target = std::sync::atomic::AtomicBool::new(false);
    let outcome = tokio::time::timeout(
        timeout,
        fetch_tracked(upstream, &url, tls, &options, &CHECK, Some(&reached_target)),
    )
    .await;
    let total_ms = millis(started.elapsed());
    let failed =
        |status, error: String, health| (CheckResult::failed(status, error, total_ms), health);
    let fetched = match outcome {
        Err(_) => {
            // A timeout before the proxy established the tunnel is a proxy fault;
            // once the tunnel is open, a slow check service is inconclusive.
            let pre_tunnel =
                upstream.is_some() && !reached_target.load(std::sync::atomic::Ordering::Acquire);
            return failed(
                CheckStatus::Timeout,
                format!("no answer within {} s", timeout.as_secs().max(1)),
                pre_tunnel.then_some(false),
            );
        }
        Ok(Err(FetchError::Connect(error))) => {
            let health = error.is_proxy_fault().then_some(false);
            return failed(error.check_status(), error.detail, health);
        }
        Ok(Err(FetchError::Tls(detail))) => {
            return failed(
                CheckStatus::TlsError,
                format!("secure connection to the check service failed: {detail}"),
                None,
            )
        }
        Ok(Err(FetchError::Exchange(detail))) => {
            return failed(
                if upstream.is_some() {
                    CheckStatus::ProtocolError
                } else {
                    CheckStatus::TargetUnreachable
                },
                detail,
                None,
            )
        }
        Ok(Err(FetchError::BadUrl(detail))) => {
            return failed(CheckStatus::BadResponse, detail, None)
        }
        Ok(Ok(fetched)) => fetched,
    };
    let mut result = CheckResult {
        checked_at: now_ms(),
        ok: false,
        status: CheckStatus::Ok,
        connect_ms: Some(millis(fetched.connect)),
        tunnel_ms: Some(millis(fetched.ready)),
        latency_ms: Some(millis(fetched.latency)),
        total_ms,
        external_ip: None,
        country: None,
        source,
        error: None,
    };
    match fetched.status {
        200..=299 => {
            let report = parse_ip_report(&String::from_utf8_lossy(&fetched.body));
            result.ok = true;
            result.external_ip = report.ip;
            // A country is only meaningful next to the address it was
            // reported for.
            result.country = result.external_ip.as_ref().and(report.country);
            if result.external_ip.is_none() {
                result.error =
                    Some("the proxy works, but the check service did not report an address".into());
            }
        }
        // Only a real reason to blame the proxy for it: a direct check, or
        // a tunnelled one where the far end itself answers 407 for its own
        // reasons, is not a proxy auth challenge at all.
        407 if fetched.forward => {
            let has_credentials = upstream.is_some_and(|u| u.credentials.is_some());
            result.status = if has_credentials {
                CheckStatus::AuthFailed
            } else {
                CheckStatus::AuthRequired
            };
            result.error = Some(
                if has_credentials {
                    "the proxy rejected the user name or password"
                } else {
                    "the proxy requires a user name and password"
                }
                .into(),
            );
        }
        status => {
            result.status = CheckStatus::BadResponse;
            result.error = Some(format!("the check service answered HTTP {status}"));
        }
    }
    // A verified HTTPS response even to a rate-limited request proves
    // the tunnel worked, but does not supply a successful IP measurement.
    let health = match result.status {
        CheckStatus::Ok => Some(true),
        CheckStatus::AuthRequired | CheckStatus::AuthFailed => Some(false),
        CheckStatus::BadResponse if url.scheme() == "https" => Some(true),
        _ => None,
    };
    (result, health)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::model::ProxyKind;
    use crate::{
        proxy::{
            testkit::{self, HttpOrigin, MockProxy, OriginBehavior, ProxyBehavior},
            upstream::Credentials,
        },
        security::Secret,
    };

    const TRACE: &str = "fl=123f45\nh=check.example\nip=203.0.113.9\nts=1700000000.123\nvisit_scheme=https\nuag=Velocity\ncolo=AMS\nloc=NL\ntls=TLSv1.3\n";

    fn tls() -> TlsSettings {
        TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap()
    }

    fn upstream(kind: ProxyKind, port: u16, credentials: Option<(&str, &str)>) -> Upstream {
        Upstream {
            id: 1,
            name: "test".into(),
            kind,
            host: "127.0.0.1".into(),
            port,
            credentials: credentials.map(|(u, p)| Credentials {
                username: u.into(),
                password: Secret::new(p),
            }),
            vless: None,
            hysteria2: None,
        }
    }

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn report_formats() {
        assert_eq!(
            parse_ip_report(TRACE),
            IpReport {
                ip: Some("203.0.113.9".into()),
                country: Some("NL".into())
            }
        );
        assert_eq!(
            parse_ip_report("{\"ip\":\"2001:db8::7\"}"),
            IpReport {
                ip: Some("2001:db8::7".into()),
                country: None
            }
        );
        assert_eq!(
            parse_ip_report(
                "{\"ip\":\"198.51.100.4\",\"country\":\"DE\",\"loc\":\"52.52,13.40\",\"org\":\"x\"}"
            ),
            IpReport {
                ip: Some("198.51.100.4".into()),
                country: Some("DE".into())
            }
        );
        assert_eq!(
            parse_ip_report(
                "{\"query\":\"198.51.100.4\",\"countryCode\":\"fr\",\"country\":\"France\"}"
            )
            .country
            .as_deref(),
            Some("FR")
        );
        assert_eq!(
            parse_ip_report("{\"origin\":\"198.51.100.4, 10.0.0.1\"}")
                .ip
                .as_deref(),
            Some("198.51.100.4")
        );
        assert_eq!(
            parse_ip_report(" 198.51.100.4\n").ip.as_deref(),
            Some("198.51.100.4")
        );
        assert_eq!(
            parse_ip_report("{\"ip\":\"198.51.100.4\",\"country\":\"United Kingdom\"}")
                .country
                .as_deref(),
            Some("United Kingdom")
        );
    }

    #[test]
    fn nothing_is_made_up_from_unusable_answers() {
        for body in [
            "",
            "<html>Access denied</html>",
            "ip=not-an-address\nloc=NL\n",
            "{\"ip\":\"999.1.1.1\"}",
            "{\"error\":\"rate limited\"}",
            "[1,2,3]",
            "{broken",
        ] {
            assert_eq!(parse_ip_report(body).ip, None, "{body:?}");
        }
        // Countries that are not stated plainly are dropped.
        for body in [
            "ip=203.0.113.9\nloc=52.37,4.89\n",
            "ip=203.0.113.9\nloc=T1\n",
            "ip=203.0.113.9\nloc=<b>NL</b>\n",
            "{\"ip\":\"203.0.113.9\",\"country\":12}",
            "{\"ip\":\"203.0.113.9\",\"country\":\"x\"}",
        ] {
            let report = parse_ip_report(body);
            assert_eq!(report.ip.as_deref(), Some("203.0.113.9"), "{body:?}");
            assert_eq!(report.country, None, "{body:?}");
        }
    }

    #[test]
    fn a_chunked_answer_arriving_in_pieces_is_decoded_as_it_comes() {
        let mut body = Vec::new();
        let mut want = Vec::new();
        for i in 0..200u32 {
            let chunk = format!("piece {i};");
            body.extend_from_slice(format!("{:x}\r\n{chunk}\r\n", chunk.len()).as_bytes());
            want.extend_from_slice(chunk.as_bytes());
        }
        body.extend_from_slice(b"0\r\n\r\n");
        let mut answer = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        answer.extend_from_slice(&body);
        // Fed in uneven pieces, as a network gives them.
        let mut reader = AnswerReader::default();
        let mut done = None;
        for end in (1..=answer.len()).step_by(7).chain([answer.len()]) {
            if let Some(result) = reader.poll(&answer[..end], MAX_ANSWER) {
                done = Some((end, result));
                break;
            }
        }
        let (end, (status, decoded)) = done.expect("the answer completes");
        // Complete at the last chunk's size line; trailers are not waited for.
        assert!(end >= answer.len() - 2);
        assert_eq!(status, 200);
        assert_eq!(decoded, want);
        // Over the limit, it never completes.
        let mut small = AnswerReader::default();
        assert_eq!(small.poll(&answer, 100), None);
    }

    #[test]
    fn every_byte_split_preserves_framing_and_conflicting_headers_fail_closed() {
        let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;tag=a\r\ntest\r\n0\r\n";
        let mut reader = AnswerReader::default();
        for end in 1..wire.len() {
            assert!(reader.poll(&wire[..end], 4).is_none());
        }
        assert_eq!(reader.poll(wire, 4), Some((200, b"test".to_vec())));
        let ambiguous = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n0\r\n\r\n";
        assert!(complete_body(ambiguous, 10).is_none());
        assert!(body_at_eof(ambiguous, 10).is_none());
    }

    #[test]
    fn chunked_bodies() {
        assert_eq!(
            decode_chunked(
                b"4\r\nip=1\r\n5;ext=1\r\n.2.3.\r\n1\r\n4\r\n0\r\n\r\n",
                MAX_ANSWER
            )
            .unwrap(),
            b"ip=1.2.3.4"
        );
        assert_eq!(decode_chunked(b"4\r\nip=", MAX_ANSWER), None);
        assert_eq!(decode_chunked(b"zz\r\n", MAX_ANSWER), None);
        // Sizes are the server's to choose - up to the largest number there
        // is. None of these may do more than fail to decode.
        for hostile in [
            &b"2\r\nab\r\nffffffffffffffff\r\n"[..],
            b"ffffffffffffffff\r\n",
            b"fffffffffffffffe\r\nab",
            b"7fffffffffffffff\r\nab\r\n",
            b"fffffffffffffffffffffffff\r\n",
            b"10001\r\n",
            b"2\r\na",
            b"2\r\nab",
            b"2\r\nab\r",
            b"-1\r\n",
            b"+2\r\nab\r\n0\r\n\r\n",
            b"\r\n",
            b"",
        ] {
            let _ = decode_chunked(hostile, MAX_ANSWER);
        }
        assert_eq!(
            decode_chunked(b"2\r\nab\r\nffffffffffffffff\r\n", MAX_ANSWER),
            None
        );
        assert_eq!(decode_chunked(b"ffffffffffffffff\r\nab", MAX_ANSWER), None);
        // A whole answer that is too large is not decoded either.
        let mut big = Vec::new();
        for _ in 0..(MAX_ANSWER / 1024 + 1) {
            big.extend_from_slice(b"400\r\n");
            big.extend_from_slice(&[b'x'; 1024]);
            big.extend_from_slice(b"\r\n");
        }
        big.extend_from_slice(b"0\r\n\r\n");
        assert_eq!(decode_chunked(&big, MAX_ANSWER), None);
        let response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(
            complete_body(response, MAX_ANSWER),
            Some((200, b"hello".to_vec()))
        );
        assert_eq!(
            complete_body(&response[..response.len() - 5], MAX_ANSWER),
            None
        );
        let sized = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhelloEXTRA";
        assert_eq!(
            complete_body(sized, MAX_ANSWER),
            Some((200, b"hello".to_vec()))
        );
        assert_eq!(
            complete_body(b"HTTP/1.1 200 OK\r\n\r\nstream", MAX_ANSWER),
            None
        );
        assert_eq!(
            body_at_eof(b"HTTP/1.1 200 OK\r\n\r\nstream", MAX_ANSWER),
            Some((200, b"stream".to_vec()))
        );
    }

    #[tokio::test]
    async fn direct_check_reports_what_the_service_says() {
        let origin = HttpOrigin::start(OriginBehavior::text(TRACE)).await;
        let url = format!("http://127.0.0.1:{}/cdn-cgi/trace", origin.port());
        let result = check(None, &url, &tls(), TIMEOUT).await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.status, CheckStatus::Ok);
        assert_eq!(result.external_ip.as_deref(), Some("203.0.113.9"));
        assert_eq!(result.country.as_deref(), Some("NL"));
        assert_eq!(result.source.as_deref(), Some("127.0.0.1"));
        assert!(result.connect_ms.is_some() && result.tunnel_ms.is_some());
        assert!(result.latency_ms.is_some());
        assert!(result.checked_at > 0);
        let seen = origin.requests();
        assert_eq!(seen[0].path, "/cdn-cgi/trace");
        assert!(seen[0]
            .header("user-agent")
            .unwrap()
            .starts_with("Velocity-ProxyCheck/"));
    }

    #[tokio::test]
    async fn check_through_each_kind_of_proxy() {
        let origin = HttpOrigin::start(OriginBehavior::text(TRACE)).await;
        let behavior = || ProxyBehavior {
            credentials: Some(("alice".into(), "pw".into())),
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        };
        let http = MockProxy::http(behavior()).await;
        let socks = MockProxy::socks5(behavior()).await;
        for (kind, proxy) in [(ProxyKind::Http, &http), (ProxyKind::Socks5, &socks)] {
            let up = upstream(kind, proxy.port(), Some(("alice", "pw")));
            let result = check(Some(&up), "http://check.invalid/trace", &tls(), TIMEOUT).await;
            assert!(result.ok, "{kind:?}: {result:?}");
            assert_eq!(result.external_ip.as_deref(), Some("203.0.113.9"));
            assert_eq!(result.source.as_deref(), Some("check.invalid"));
            let seen = proxy.requests();
            assert_eq!(seen.last().unwrap().target, "check.invalid:80", "{kind:?}");
            assert_eq!(
                seen.last().unwrap().authorization.as_deref(),
                Some("alice:pw")
            );
        }
        // The plain-HTTP check went through the HTTP proxy as a forwarded
        // request, not a CONNECT.
        assert_eq!(http.requests()[0].method, "GET");
        // The service never saw the proxy credentials.
        for request in origin.requests() {
            assert_eq!(request.header("proxy-authorization"), None);
        }
    }

    #[tokio::test]
    async fn https_check_verifies_the_service_certificate() {
        let (origin, roots) = HttpOrigin::start_tls(OriginBehavior::text(TRACE), "localhost").await;
        let proxy = MockProxy::http(ProxyBehavior {
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let up = upstream(ProxyKind::Http, proxy.port(), None);
        let url = "https://localhost/cdn-cgi/trace";

        let trusted = TlsSettings::with_roots(roots).unwrap();
        let result = check(Some(&up), url, &trusted, TIMEOUT).await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.external_ip.as_deref(), Some("203.0.113.9"));
        assert_eq!(proxy.requests()[0].method, "CONNECT");
        assert_eq!(proxy.requests()[0].target, "localhost:443");

        origin.set_behavior(OriginBehavior {
            status: 429,
            ..OriginBehavior::text("rate limited")
        });
        let (limited, health) = probe(Some(&up), url, &trusted, TIMEOUT).await;
        assert_eq!(limited.status, CheckStatus::BadResponse);
        assert!(!limited.ok);
        assert_eq!(health, Some(true));

        // An untrusted certificate is a failed check, not a warning.
        let (result, health) = probe(Some(&up), url, &tls(), TIMEOUT).await;
        assert!(!result.ok);
        assert_eq!(health, None);
        assert_eq!(result.status, CheckStatus::TlsError);
        assert_eq!(result.external_ip, None);
    }

    #[tokio::test]
    async fn a_407_from_the_target_itself_is_not_blamed_on_a_proxy() {
        let origin = HttpOrigin::start(OriginBehavior {
            status: 407,
            ..OriginBehavior::text("not actually a proxy challenge")
        })
        .await;

        // No proxy at all: there is nothing to blame.
        let direct_url = format!("http://127.0.0.1:{}/", origin.port());
        let direct = check(None, &direct_url, &tls(), TIMEOUT).await;
        assert!(!direct.ok);
        assert_eq!(direct.status, CheckStatus::BadResponse);

        // Tunnelled through a SOCKS5 proxy: the 407 still comes from the
        // target at the far end of the tunnel, not from the proxy itself.
        let socks = MockProxy::socks5(ProxyBehavior {
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let up = upstream(ProxyKind::Socks5, socks.port(), None);
        let tunnelled = check(Some(&up), "http://check.invalid/", &tls(), TIMEOUT).await;
        assert!(!tunnelled.ok);
        assert_eq!(tunnelled.status, CheckStatus::BadResponse);
    }

    #[tokio::test]
    async fn failures_are_classified() {
        let origin = HttpOrigin::start(OriginBehavior::text(TRACE)).await;
        let url = "http://check.invalid/";

        let (_reservation, port) = testkit::closed_port();
        let dead = upstream(ProxyKind::Http, port, None);
        let result = check(Some(&dead), url, &tls(), TIMEOUT).await;
        assert_eq!((result.ok, result.status), (false, CheckStatus::Refused));
        assert!(result.connect_ms.is_none() && result.external_ip.is_none());
        assert!(result.error.is_some());

        let locked = MockProxy::http(ProxyBehavior {
            credentials: Some(("alice".into(), "right".into())),
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let wrong = upstream(ProxyKind::Http, locked.port(), Some(("alice", "wrong")));
        let result = check(Some(&wrong), url, &tls(), TIMEOUT).await;
        assert_eq!(result.status, CheckStatus::AuthFailed);
        assert!(!result.error.clone().unwrap().contains("wrong"));
        let anonymous = upstream(ProxyKind::Http, locked.port(), None);
        let result = check(Some(&anonymous), url, &tls(), TIMEOUT).await;
        assert_eq!(result.status, CheckStatus::AuthRequired);

        let socks_locked = MockProxy::socks5(ProxyBehavior {
            credentials: Some(("bob".into(), "right".into())),
            ..ProxyBehavior::default()
        })
        .await;
        let wrong = upstream(
            ProxyKind::Socks5,
            socks_locked.port(),
            Some(("bob", "wrong")),
        );
        let result = check(Some(&wrong), url, &tls(), TIMEOUT).await;
        assert_eq!(result.status, CheckStatus::AuthFailed);

        let silent = testkit::silent_server().await;
        let hanging = upstream(ProxyKind::Socks5, silent.port(), None);
        let started = Instant::now();
        let result = check(Some(&hanging), url, &tls(), Duration::from_millis(400)).await;
        assert_eq!(result.status, CheckStatus::Timeout);
        assert!(started.elapsed() < Duration::from_secs(3));

        // Probe timeout before tunnel establishment counts as a proxy fault.
        let (probed, health) = probe(Some(&hanging), url, &tls(), Duration::from_millis(250)).await;
        assert_eq!(probed.status, CheckStatus::Timeout);
        assert_eq!(health, Some(false));

        let not_a_proxy = testkit::garbage_server(b"220 smtp.example ESMTP\r\n").await;
        let wrong_kind = upstream(ProxyKind::Socks5, not_a_proxy.port(), None);
        let result = check(Some(&wrong_kind), url, &tls(), TIMEOUT).await;
        assert_eq!(result.status, CheckStatus::ProtocolError);

        // The proxy works but cannot reach the service.
        let (_reservation, dead_site) = testkit::closed_port();
        let working = MockProxy::socks5(ProxyBehavior {
            map_all_to: Some(dead_site),
            ..ProxyBehavior::default()
        })
        .await;
        let up = upstream(ProxyKind::Socks5, working.port(), None);
        let result = check(Some(&up), url, &tls(), TIMEOUT).await;
        assert_eq!(result.status, CheckStatus::TargetUnreachable);
    }

    #[tokio::test]
    async fn unusable_answers_do_not_produce_an_address() {
        let mut behavior = OriginBehavior::text("Service unavailable");
        behavior.status = 503;
        let origin = HttpOrigin::start(behavior).await;
        let url = format!("http://127.0.0.1:{}/", origin.port());
        let result = check(None, &url, &tls(), TIMEOUT).await;
        assert_eq!(
            (result.ok, result.status),
            (false, CheckStatus::BadResponse)
        );
        assert_eq!(result.external_ip, None);

        // A page that is not an address report: the route works, and that is
        // all that is claimed.
        origin.set_behavior(OriginBehavior::text("<html>hello</html>"));
        let result = check(None, &url, &tls(), TIMEOUT).await;
        assert!(result.ok);
        assert_eq!((result.external_ip, result.country), (None, None));
        assert!(result.error.is_some());

        for bad in ["not a url", "ftp://example.com/", "http:///nohost"] {
            let result = check(None, bad, &tls(), TIMEOUT).await;
            assert!(!result.ok, "{bad}");
        }
    }

    #[tokio::test]
    async fn slow_services_time_out() {
        let mut behavior = OriginBehavior::text(TRACE);
        behavior.delay = Duration::from_secs(3);
        let origin = HttpOrigin::start(behavior).await;
        let url = format!("http://127.0.0.1:{}/", origin.port());
        let started = Instant::now();
        let result = check(None, &url, &tls(), Duration::from_millis(300)).await;
        assert_eq!(result.status, CheckStatus::Timeout);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(result.total_ms >= 300);
    }

    #[test]
    fn every_value_of_a_header_is_read_in_order() {
        let head = "HTTP/1.1 200 OK\r\nX-Flag: false\r\nx-flag:  true \r\nX-Other: 1\r\n";
        assert_eq!(header_values(head, "X-FLAG"), vec!["false", "true"]);
        assert_eq!(header_values(head, "x-missing"), Vec::<&str>::new());
        assert_eq!(header(head, "x-flag"), Some("false"));
    }

    #[tokio::test]
    async fn a_request_header_with_a_control_character_is_never_sent() {
        let origin = HttpOrigin::start(OriginBehavior::text("ok")).await;
        let url = url::Url::parse(&format!("http://127.0.0.1:{}/", origin.port())).unwrap();
        let options = ConnectOptions {
            connect_timeout: TIMEOUT,
            handshake_timeout: TIMEOUT,
        };
        for (name, value) in [
            ("x-test", "a\0b"),
            ("x-test", "a\tb"),
            ("x-test", "a\u{7f}b"),
            ("x-test", "a\r\nb"),
            ("x:test", "ok"),
            ("x\u{1}test", "ok"),
        ] {
            let extra = [(name, value)];
            let client = Client {
                agent: "Velocity-Test",
                limit: MAX_ANSWER,
                extra: &extra,
                body: None,
            };
            let refused = fetch(None, &url, &tls(), &options, &client).await;
            assert!(matches!(refused, Err(FetchError::Exchange(_))), "{name:?}");
        }
        assert!(origin.requests().is_empty(), "nothing was sent");
    }

    #[tokio::test]
    async fn fetch_rejects_cut_off_or_oversized_answers() {
        for (frame, body) in [
            ("Content-Length: 42", "ip=1.2.3.4"),
            ("Content-Length: bad", "ip=1.2.3.4"),
            ("Transfer-Encoding: chunked", "a\r\nip=1.2.3.4\r\n"),
            ("Transfer-Encoding: chunked", "a\r\nip=1.2.3.4xx0\r\n\r\n"),
            ("Content-Length: 11", "ip=1.2.3.45"),
            ("Connection: close", "ip=1.2.3.45"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url =
                url::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                while find_head_end(&buf).is_none() {
                    assert!(socket.read_buf(&mut buf).await.unwrap() > 0);
                }
                let answer = format!("HTTP/1.1 200 OK\r\n{frame}\r\n\r\n{body}");
                socket.write_all(answer.as_bytes()).await.unwrap();
            });
            let options = ConnectOptions {
                connect_timeout: TIMEOUT,
                handshake_timeout: TIMEOUT,
            };
            let client = Client { limit: 10, ..CHECK };
            let outcome = fetch(None, &url, &tls(), &options, &client).await;
            server.await.unwrap();
            assert!(matches!(outcome, Err(FetchError::Exchange(_))), "{frame}");
        }
    }

    #[test]
    fn parse_content_length_rejects_signs_and_conflicts() {
        assert_eq!(
            parse_content_length("HTTP/1.1 200 OK\r\nContent-Length: 42\r\n"),
            Some(42)
        );
        assert_eq!(
            parse_content_length("HTTP/1.1 200 OK\r\nContent-Length: 42\r\nContent-Length: 42\r\n"),
            Some(42)
        );
        assert_eq!(
            parse_content_length("HTTP/1.1 200 OK\r\nContent-Length: 10\r\nContent-Length: 20\r\n"),
            None
        );
        assert_eq!(
            parse_content_length("HTTP/1.1 200 OK\r\nContent-Length: +5\r\n"),
            None
        );
        assert_eq!(
            parse_content_length("HTTP/1.1 200 OK\r\nContent-Length: abc\r\n"),
            None
        );
        assert_eq!(decode_chunked(b"+5\r\nhello\r\n0\r\n\r\n", 1024), None);
        assert_eq!(
            decode_chunked(b"5;ext=1\r\nhello\r\n0\r\n\r\n", 1024),
            Some(b"hello".to_vec())
        );
    }

    #[test]
    fn answer_reader_rejects_ambiguous_transfer_encoding() {
        let gzip_chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(complete_body(gzip_chunked, 1024), None);
        assert_eq!(body_at_eof(gzip_chunked, 1024), None);

        let with_length = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(complete_body(with_length, 1024), None);
        assert_eq!(body_at_eof(with_length, 1024), None);

        let duplicate = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(complete_body(duplicate, 1024), None);
        assert_eq!(body_at_eof(duplicate, 1024), None);
    }

    #[test]
    fn clean_ip_handles_bracketed_ipv6_and_forwarded_lists() {
        assert_eq!(clean_ip("[2001:DB8::1]").as_deref(), Some("2001:db8::1"));
        assert_eq!(
            clean_ip("203.0.113.5, 10.0.0.1").as_deref(),
            Some("203.0.113.5")
        );
        assert_eq!(clean_ip("[2001:db8::1"), None);
    }
}
