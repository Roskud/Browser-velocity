//! Opening connections through upstream proxies.
//!
//! Three protocols are spoken here: HTTP `CONNECT`, the same over TLS, and
//! SOCKS5 (RFC 1928) with user/password authentication (RFC 1929). Names are
//! always sent to the proxy for resolution - the local resolver is only used
//! for the address of the proxy itself and for direct connections.
//!
//! Every failure is classified ([`FailureKind`]) and attributed to a stage
//! ([`Stage`]): the health tracking and the proxy tester both need to know
//! whether the *proxy* failed or the proxy worked and the *destination* did
//! not.

use std::{
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use base64::Engine;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
    task::JoinSet,
};

use super::{
    hysteria2::Hysteria2Config,
    model::{format_endpoint, unbracket_host, CheckStatus, ProxyKind},
    vless::VlessConfig,
};
use crate::security::Secret;

/// A bidirectional byte stream.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type BoxIo = Box<dyn Io>;

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: Secret,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Neither field is printed: user names of commercial proxies often
        // embed session parameters and are as sensitive as the password.
        f.write_str("Credentials(***)")
    }
}

/// An upstream proxy with everything needed to connect through it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub id: i64,
    pub name: String,
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub credentials: Option<Credentials>,
    /// What the link of a VLESS profile says ([`ProxyKind::Vless`]); `None`
    /// for the other kinds.
    pub vless: Option<Arc<VlessConfig>>,
    /// What the link of a Hysteria 2 profile says
    /// ([`ProxyKind::Hysteria2`]); `None` for the other kinds.
    pub hysteria2: Option<Arc<Hysteria2Config>>,
}

impl Upstream {
    pub(super) fn same_connection(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.host == other.host
            && self.port == other.port
            && self.credentials == other.credentials
            && self.vless == other.vless
            && self.hysteria2 == other.hysteria2
    }

    pub fn endpoint(&self) -> String {
        format_endpoint(&self.host, self.port)
    }

    /// Value of the `Proxy-Authorization` header, if the proxy has
    /// credentials.
    pub fn proxy_authorization(&self) -> Option<Secret> {
        self.credentials.as_ref().map(|c| {
            let raw = zeroize::Zeroizing::new(format!("{}:{}", c.username, c.password.expose()));
            let encoded = zeroize::Zeroizing::new(
                base64::engine::general_purpose::STANDARD.encode(raw.as_bytes()),
            );
            drop(raw);
            let mut header = String::with_capacity(6 + encoded.len());
            header.push_str("Basic ");
            header.push_str(&encoded);
            drop(encoded);
            Secret::new(header)
        })
    }
}

/// Destination of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

impl Target {
    pub fn new(host: impl Into<String>, port: u16) -> Target {
        Target {
            host: host.into(),
            port,
        }
    }

    pub fn authority(&self) -> String {
        format_endpoint(&self.host, self.port)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ConnectOptions {
    /// TCP connection to the first hop.
    pub connect_timeout: Duration,
    /// Proxy negotiation, including the proxy connecting to the target.
    pub handshake_timeout: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        ConnectOptions {
            connect_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(20),
        }
    }
}

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FailureKind {
    Dns,
    Refused,
    Unreachable,
    Timeout,
    AuthRequired,
    AuthFailed,
    /// The peer does not speak the expected protocol.
    Protocol,
    Tls,
    /// The proxy refuses to connect to this destination.
    Blocked,
    /// The connection ended before the exchange was complete.
    Closed,
    Io,
}

/// Who is responsible for a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Reaching or negotiating with the proxy itself.
    Proxy,
    /// The proxy answered; the destination could not be reached.
    Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectError {
    pub kind: FailureKind,
    pub stage: Stage,
    /// Human-readable detail. Never contains credentials.
    pub detail: String,
}

impl ConnectError {
    pub fn new(kind: FailureKind, stage: Stage, detail: impl Into<String>) -> ConnectError {
        ConnectError {
            kind,
            stage,
            detail: detail.into(),
        }
    }

    pub(crate) fn proxy(kind: FailureKind, detail: impl Into<String>) -> ConnectError {
        ConnectError::new(kind, Stage::Proxy, detail)
    }

    pub(crate) fn target(kind: FailureKind, detail: impl Into<String>) -> ConnectError {
        ConnectError::new(kind, Stage::Target, detail)
    }

    /// Does this failure say the proxy itself is unusable (as opposed to one
    /// destination being unreachable through a working proxy)?
    pub fn is_proxy_fault(&self) -> bool {
        self.stage == Stage::Proxy
    }

    /// Stable code for the UI and the error page.
    pub fn code(&self) -> &'static str {
        self.check_status().as_str()
    }

    /// The matching proxy-check status.
    pub fn check_status(&self) -> CheckStatus {
        match (self.stage, self.kind) {
            (_, FailureKind::AuthRequired) => CheckStatus::AuthRequired,
            (_, FailureKind::AuthFailed) => CheckStatus::AuthFailed,
            (_, FailureKind::Tls) => CheckStatus::TlsError,
            (Stage::Proxy, FailureKind::Dns) => CheckStatus::DnsFailure,
            (Stage::Proxy, FailureKind::Refused) => CheckStatus::Refused,
            (Stage::Proxy, FailureKind::Unreachable) => CheckStatus::Unreachable,
            (_, FailureKind::Timeout) => CheckStatus::Timeout,
            (Stage::Proxy, FailureKind::Protocol | FailureKind::Closed | FailureKind::Io) => {
                CheckStatus::ProtocolError
            }
            (_, FailureKind::Blocked) => CheckStatus::TargetBlocked,
            (Stage::Target, _) => CheckStatus::TargetUnreachable,
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ConnectError {}

/// Measured phases of opening a connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timings {
    /// TCP connection to the first hop (the proxy, or the target when
    /// direct).
    pub connect: Duration,
    /// Until the stream to the target was usable (includes `connect`).
    pub ready: Duration,
}

/// TLS client configuration: certificates are verified by the operating
/// system's verifier, exactly as the browser engine verifies them.
#[derive(Clone)]
pub struct TlsSettings {
    config: Arc<rustls::ClientConfig>,
}

impl TlsSettings {
    /// Verification by the platform (Windows certificate store and policy).
    pub fn platform() -> Result<TlsSettings, String> {
        use rustls_platform_verifier::BuilderVerifierExt;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| err.to_string())?
            .with_platform_verifier()
            .map_err(|err| err.to_string())?
            .with_no_client_auth();
        Ok(TlsSettings {
            config: Arc::new(config),
        })
    }

    /// Verification against an explicit set of roots (tests, self-test).
    pub fn with_roots(roots: rustls::RootCertStore) -> Result<TlsSettings, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| err.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(TlsSettings {
            config: Arc::new(config),
        })
    }

    /// Accepts one certificate and no other: the one whose SHA-256 is
    /// `fingerprint`. For a server whose certificate the system does not
    /// vouch for and the user chose to trust after seeing this fingerprint.
    pub fn pinned(fingerprint: [u8; 32]) -> TlsSettings {
        TlsSettings::with_verifier(Arc::new(OneCertificate {
            fingerprint: Some(fingerprint),
            seen: Arc::default(),
            algorithms: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }))
    }

    /// Accepts nothing, and tells which certificate the server presented:
    /// its SHA-256 is left in the returned slot. For showing the user what
    /// they would be trusting.
    pub fn presenting() -> (TlsSettings, Arc<std::sync::Mutex<Option<[u8; 32]>>>) {
        let seen = Arc::new(std::sync::Mutex::new(None));
        let settings = TlsSettings::with_verifier(Arc::new(OneCertificate {
            fingerprint: None,
            seen: seen.clone(),
            algorithms: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }));
        (settings, seen)
    }

    fn with_verifier(verifier: Arc<dyn rustls::client::danger::ServerCertVerifier>) -> TlsSettings {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("the provider supports the default protocol versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        TlsSettings {
            config: Arc::new(config),
        }
    }

    /// The client configuration, for connections that drive TLS themselves.
    pub(super) fn config(&self) -> Arc<rustls::ClientConfig> {
        self.config.clone()
    }

    /// TLS handshake over an established stream, verifying `host`.
    pub async fn handshake<S>(
        &self,
        stream: S,
        host: &str,
    ) -> Result<tokio_rustls::client::TlsStream<S>, String>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let bare = unbracket_host(host);
        let name = rustls::pki_types::ServerName::try_from(bare.to_string())
            .map_err(|_| format!("'{host}' is not a valid TLS server name"))?;
        tokio_rustls::TlsConnector::from(self.config.clone())
            .connect(name, stream)
            .await
            .map_err(|err| describe_tls_error(&err))
    }
}

/// SHA-256 of a certificate as it is presented.
pub fn certificate_fingerprint(certificate: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, certificate);
    let mut fingerprint = [0u8; 32];
    fingerprint.copy_from_slice(digest.as_ref());
    fingerprint
}

/// A verifier that knows one certificate by its fingerprint (and with no
/// fingerprint, none), and notes which certificate it was shown.
#[derive(Debug)]
struct OneCertificate {
    fingerprint: Option<[u8; 32]>,
    seen: Arc<std::sync::Mutex<Option<[u8; 32]>>>,
    algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl rustls::client::danger::ServerCertVerifier for OneCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let presented = certificate_fingerprint(end_entity);
        if let Ok(mut seen) = self.seen.lock() {
            *seen = Some(presented);
        }
        match self.fingerprint {
            Some(expected) if expected == presented => {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }
            _ => Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            )),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn describe_tls_error(err: &io::Error) -> String {
    match err
        .get_ref()
        .and_then(|e| e.downcast_ref::<rustls::Error>())
    {
        Some(rustls::Error::InvalidCertificate(reason)) => {
            format!("the certificate was not accepted ({reason:?})")
        }
        Some(other) => format!("TLS failed: {other}"),
        None => format!("TLS failed: {err}"),
    }
}

fn classify_io(err: &io::Error) -> FailureKind {
    match err.kind() {
        io::ErrorKind::ConnectionRefused => FailureKind::Refused,
        io::ErrorKind::TimedOut => FailureKind::Timeout,
        io::ErrorKind::HostUnreachable
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::AddrNotAvailable
        | io::ErrorKind::NetworkDown => FailureKind::Unreachable,
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::BrokenPipe => FailureKind::Closed,
        _ => FailureKind::Io,
    }
}

/// Delay before the next address is tried in parallel (RFC 8305 suggests
/// 250 ms).
const ATTEMPT_STAGGER: Duration = Duration::from_millis(250);

/// Maximum unique resolved socket addresses retained per lookup.
const MAX_CONNECT_ADDRS: usize = 64;

/// Deduplicates resolved addresses in order and caps the list at
/// [`MAX_CONNECT_ADDRS`].
fn collect_unique_addrs(found: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut addrs = Vec::new();
    for addr in found {
        if !addrs.contains(&addr) {
            addrs.push(addr);
            if addrs.len() == MAX_CONNECT_ADDRS {
                break;
            }
        }
    }
    addrs
}

/// Connects to the first address that answers, starting attempts one after
/// another with a short stagger and alternating address families.
async fn connect_first(addrs: Vec<SocketAddr>) -> io::Result<TcpStream> {
    if let [addr] = addrs.as_slice() {
        return TcpStream::connect(*addr).await;
    }
    // Interleave families so one broken family cannot delay the other.
    let (v6, v4): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv6());
    let mut ordered = Vec::with_capacity(v6.len() + v4.len());
    let (mut v6, mut v4) = (v6.into_iter(), v4.into_iter());
    loop {
        let (a, b) = (v6.next(), v4.next());
        if a.is_none() && b.is_none() {
            break;
        }
        ordered.extend(a);
        ordered.extend(b);
    }
    let mut pending = ordered.into_iter();
    let mut attempts: JoinSet<io::Result<TcpStream>> = JoinSet::new();
    let mut last_error = io::Error::new(io::ErrorKind::AddrNotAvailable, "no address to connect");
    loop {
        if let Some(addr) = pending.next() {
            attempts.spawn(TcpStream::connect(addr));
        } else if attempts.is_empty() {
            return Err(last_error);
        }
        let more = pending.len() > 0;
        tokio::select! {
            joined = attempts.join_next() => match joined {
                Some(Ok(Ok(stream))) => {
                    attempts.abort_all();
                    return Ok(stream);
                }
                Some(Ok(Err(err))) => last_error = err,
                Some(Err(_)) | None => {}
            },
            _ = tokio::time::sleep(ATTEMPT_STAGGER), if more => {}
        }
    }
}

/// TCP connection to `host:port`, resolving the name locally.
pub(super) async fn connect_tcp(
    host: &str,
    port: u16,
    timeout: Duration,
    stage: Stage,
) -> Result<TcpStream, ConnectError> {
    let what = match stage {
        Stage::Proxy => "the proxy",
        Stage::Target => "the site",
    };
    let bare = unbracket_host(host);
    // RFC 6761 section 6.4 reserves this entire suffix as nonexistent.
    // Avoid waiting on a system resolver that retries these names.
    if bare
        .trim_end_matches('.')
        .rsplit('.')
        .next()
        .is_some_and(|label| label.eq_ignore_ascii_case("invalid"))
    {
        return Err(ConnectError::new(
            FailureKind::Dns,
            stage,
            format!("the address of {what} ({host}) is reserved as nonexistent"),
        ));
    }
    let work = async {
        let result = if let Ok(ip) = bare.parse::<IpAddr>() {
            TcpStream::connect(SocketAddr::new(ip, port)).await
        } else {
            if bare.is_empty() || host.contains(['[', ']']) || bare.contains(':') {
                return Err(ConnectError::new(
                    FailureKind::Dns,
                    stage,
                    "invalid address",
                ));
            }
            let addrs = match tokio::net::lookup_host((bare, port)).await {
                Ok(found) => collect_unique_addrs(found),
                Err(_) => Vec::new(),
            };
            if addrs.is_empty() {
                return Err(ConnectError::new(
                    FailureKind::Dns,
                    stage,
                    format!("the address of {what} ({host}) could not be resolved"),
                ));
            }
            connect_first(addrs).await
        };
        result.map_err(|err| {
            let kind = classify_io(&err);
            let text = match kind {
                FailureKind::Refused => format!("{what} refused the connection"),
                FailureKind::Unreachable => format!("{what} is unreachable from this network"),
                FailureKind::Timeout => format!("{what} did not answer"),
                _ => format!("could not connect to {what}: {err}"),
            };
            ConnectError::new(kind, stage, text)
        })
    };
    let stream = tokio::time::timeout(timeout, work).await.map_err(|_| {
        ConnectError::new(
            FailureKind::Timeout,
            stage,
            format!(
                "{what} did not answer within {} s",
                timeout.as_secs().max(1)
            ),
        )
    })??;
    // Interactive traffic: do not let Nagle hold small writes back.
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// A stream that first yields bytes that were read ahead of it.
pub struct Prefixed<S> {
    prefix: Vec<u8>,
    position: usize,
    inner: S,
}

impl<S> Prefixed<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Prefixed<S> {
        Prefixed {
            prefix,
            position: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.position < self.prefix.len() {
            let rest = &self.prefix[self.position..];
            let n = rest.len().min(buf.remaining());
            buf.put_slice(&rest[..n]);
            self.position += n;
            if self.position == self.prefix.len() {
                self.prefix = Vec::new();
                self.position = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Largest response head accepted from a proxy.
pub const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Position just past the blank line ending an HTTP head.
pub fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

/// Reads an HTTP head. Returns the head (including the blank line) and any
/// bytes read past it.
pub async fn read_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    limit: usize,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // Only the tail can complete a terminator that started earlier.
        let scan_from = buffer.len().saturating_sub(3);
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(end) = find_head_end(&buffer[scan_from..]) {
            let end = scan_from + end;
            if end > limit {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "head too large"));
            }
            let rest = buffer.split_off(end);
            return Ok((buffer, rest));
        }
        if buffer.len() >= limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "head too large"));
        }
    }
}

/// Status code of an HTTP/1.x status line.
pub fn parse_status_line(head: &[u8]) -> Option<u16> {
    let line = head.split(|b| *b == b'\n').next()?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.splitn(3, ' ');
    let version = parts.next()?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return None;
    }
    let code = parts.next()?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    code.parse().ok()
}

/// `CONNECT` through an HTTP proxy over `stream`.
async fn http_connect<S>(
    mut stream: S,
    upstream: &Upstream,
    target: &Target,
) -> Result<Prefixed<S>, ConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = target.authority();
    let mut request = zeroize::Zeroizing::new(Vec::with_capacity(128 + authority.len() * 2));
    request.extend_from_slice(b"CONNECT ");
    request.extend_from_slice(authority.as_bytes());
    request.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    request.extend_from_slice(authority.as_bytes());
    request.extend_from_slice(b"\r\nProxy-Connection: keep-alive\r\n");
    let authorization = upstream.proxy_authorization();
    if let Some(value) = &authorization {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(value.expose().as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    let io_error = |err: io::Error| {
        ConnectError::proxy(
            classify_io(&err),
            match classify_io(&err) {
                FailureKind::Closed => "the proxy closed the connection".to_string(),
                _ => format!("the proxy connection failed: {err}"),
            },
        )
    };
    let written = stream.write_all(&request).await;
    drop(request);
    written.map_err(io_error)?;
    let (head, rest) = read_head(&mut stream, MAX_HEAD_BYTES)
        .await
        .map_err(|err| {
            if err.kind() == io::ErrorKind::InvalidData {
                ConnectError::proxy(FailureKind::Protocol, "the proxy sent an oversized reply")
            } else {
                io_error(err)
            }
        })?;
    let status = parse_status_line(&head).ok_or_else(|| {
        ConnectError::proxy(
            FailureKind::Protocol,
            "the server did not answer like an HTTP proxy",
        )
    })?;
    match status {
        200..=299 => Ok(Prefixed::new(rest, stream)),
        407 if authorization.is_some() => Err(ConnectError::proxy(
            FailureKind::AuthFailed,
            "the proxy rejected the user name or password",
        )),
        407 => Err(ConnectError::proxy(
            FailureKind::AuthRequired,
            "the proxy requires a user name and password",
        )),
        403 | 405 | 451 => Err(ConnectError::target(
            FailureKind::Blocked,
            format!("the proxy refuses to connect to this site (HTTP {status})"),
        )),
        502..=504 => Err(ConnectError::target(
            if status == 504 {
                FailureKind::Timeout
            } else {
                FailureKind::Unreachable
            },
            format!("the proxy could not reach the site (HTTP {status})"),
        )),
        other => Err(ConnectError::proxy(
            FailureKind::Protocol,
            format!("the proxy answered CONNECT with HTTP {other}"),
        )),
    }
}

const SOCKS_VERSION: u8 = 5;
const SOCKS_AUTH_NONE: u8 = 0x00;
const SOCKS_AUTH_PASSWORD: u8 = 0x02;
const SOCKS_AUTH_UNACCEPTABLE: u8 = 0xFF;

/// SOCKS5 negotiation and `CONNECT` request over `stream`.
async fn socks5_connect<S>(
    stream: &mut S,
    upstream: &Upstream,
    target: &Target,
    stage: &std::sync::atomic::AtomicBool,
) -> Result<(), ConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let io_error = |err: io::Error| {
        let kind = classify_io(&err);
        ConnectError::proxy(
            kind,
            match kind {
                FailureKind::Closed => "the proxy closed the connection".to_string(),
                _ => format!("the proxy connection failed: {err}"),
            },
        )
    };
    let not_socks = || {
        ConnectError::proxy(
            FailureKind::Protocol,
            "the server did not answer like a SOCKS5 proxy",
        )
    };

    // Method negotiation.
    let greeting: &[u8] = if upstream.credentials.is_some() {
        &[SOCKS_VERSION, 2, SOCKS_AUTH_NONE, SOCKS_AUTH_PASSWORD]
    } else {
        &[SOCKS_VERSION, 1, SOCKS_AUTH_NONE]
    };
    stream.write_all(greeting).await.map_err(io_error)?;
    let mut choice = [0u8; 2];
    stream.read_exact(&mut choice).await.map_err(io_error)?;
    if choice[0] != SOCKS_VERSION {
        return Err(not_socks());
    }
    match choice[1] {
        SOCKS_AUTH_NONE => {}
        SOCKS_AUTH_PASSWORD => {
            let credentials = upstream.credentials.as_ref().ok_or_else(not_socks)?;
            let (user, pass) = (
                credentials.username.as_bytes(),
                credentials.password.expose().as_bytes(),
            );
            if user.is_empty() || user.len() > 255 || pass.len() > 255 {
                return Err(ConnectError::proxy(
                    FailureKind::AuthFailed,
                    "the user name or password is too long for SOCKS5",
                ));
            }
            let mut message =
                zeroize::Zeroizing::new(Vec::with_capacity(3 + user.len() + pass.len()));
            message.push(0x01);
            message.push(user.len() as u8);
            message.extend_from_slice(user);
            message.push(pass.len() as u8);
            message.extend_from_slice(pass);
            let written = stream.write_all(&message).await;
            drop(message);
            written.map_err(io_error)?;
            let mut status = [0u8; 2];
            stream.read_exact(&mut status).await.map_err(io_error)?;
            if status[0] != 0x01 || status[1] != 0 {
                return Err(ConnectError::proxy(
                    FailureKind::AuthFailed,
                    "the proxy rejected the user name or password",
                ));
            }
        }
        SOCKS_AUTH_UNACCEPTABLE if upstream.credentials.is_none() => {
            return Err(ConnectError::proxy(
                FailureKind::AuthRequired,
                "the proxy requires a user name and password",
            ));
        }
        SOCKS_AUTH_UNACCEPTABLE => {
            return Err(ConnectError::proxy(
                FailureKind::AuthFailed,
                "the proxy accepts none of the offered sign-in methods",
            ));
        }
        _ => return Err(not_socks()),
    }

    // Connect request. Names go to the proxy unresolved.
    let bare = unbracket_host(&target.host);
    let mut request = Vec::with_capacity(22);
    request.extend_from_slice(&[SOCKS_VERSION, 0x01, 0x00]);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            request.push(0x01);
            request.extend_from_slice(&v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            request.push(0x04);
            request.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            let name = bare.as_bytes();
            if name.is_empty() || name.len() > 255 {
                return Err(ConnectError::target(
                    FailureKind::Dns,
                    "the site name is too long for SOCKS5",
                ));
            }
            request.push(0x03);
            request.push(name.len() as u8);
            request.extend_from_slice(name);
        }
    }
    request.extend_from_slice(&target.port.to_be_bytes());
    stream.write_all(&request).await.map_err(io_error)?;
    // From here on, the proxy is connecting to the target on our behalf.
    stage.store(true, std::sync::atomic::Ordering::Release);

    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).await.map_err(io_error)?;
    if reply[0] != SOCKS_VERSION {
        return Err(not_socks());
    }
    // The bound address must be consumed whatever the outcome.
    let address_len = match reply[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.map_err(io_error)?;
            len[0] as usize
        }
        _ if reply[1] != 0 => 0,
        _ => return Err(not_socks()),
    };
    if address_len > 0 || reply[1] == 0 {
        let mut bound = [0u8; 257];
        stream
            .read_exact(&mut bound[..address_len + 2])
            .await
            .map_err(io_error)?;
    }
    match reply[1] {
        0x00 => Ok(()),
        0x02 => Err(ConnectError::target(
            FailureKind::Blocked,
            "the proxy's rules do not allow connecting to this site",
        )),
        0x03 => Err(ConnectError::target(
            FailureKind::Unreachable,
            "the proxy reports the network of the site as unreachable",
        )),
        0x04 => Err(ConnectError::target(
            FailureKind::Dns,
            "the proxy could not find the site",
        )),
        0x05 => Err(ConnectError::target(
            FailureKind::Refused,
            "the site refused the proxy's connection",
        )),
        0x06 => Err(ConnectError::target(
            FailureKind::Timeout,
            "the proxy's connection to the site timed out",
        )),
        0x07 | 0x08 => Err(ConnectError::proxy(
            FailureKind::Protocol,
            "the proxy does not support this kind of connection",
        )),
        code => Err(ConnectError::target(
            FailureKind::Unreachable,
            format!("the proxy failed to connect (SOCKS reply {code})"),
        )),
    }
}

/// Connects to the proxy itself (TCP, plus TLS for HTTPS proxies).
async fn reach_proxy(
    upstream: &Upstream,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<(BoxIo, Duration), ConnectError> {
    let started = Instant::now();
    let tcp = connect_tcp(
        &upstream.host,
        upstream.port,
        options.connect_timeout,
        Stage::Proxy,
    )
    .await?;
    let connect = started.elapsed();
    if upstream.kind != ProxyKind::Https {
        return Ok((Box::new(tcp), connect));
    }
    let handshake = tokio::time::timeout(
        options.handshake_timeout,
        tls.handshake(tcp, &upstream.host),
    )
    .await
    .map_err(|_| {
        ConnectError::proxy(
            FailureKind::Timeout,
            "the proxy did not complete the TLS handshake in time",
        )
    })?;
    match handshake {
        Ok(stream) => Ok((Box::new(stream), connect)),
        Err(detail) => Err(ConnectError::proxy(
            FailureKind::Tls,
            format!("secure connection to the proxy failed: {detail}"),
        )),
    }
}

/// Opens a byte stream to `target`, directly or through `upstream`.
pub async fn open_tunnel(
    upstream: Option<&Upstream>,
    target: &Target,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<(BoxIo, Timings), ConnectError> {
    open_tunnel_with_fault(upstream, target, tls, options, None).await
}

/// Like [`open_tunnel`], forwarding asynchronous pre-response transport
/// faults (e.g. gRPC/XHTTP non-200 status or header timeout) via `on_fault`.
pub async fn open_tunnel_with_fault(
    upstream: Option<&Upstream>,
    target: &Target,
    tls: &TlsSettings,
    options: &ConnectOptions,
    on_fault: Option<super::vless::h2link::FaultHook>,
) -> Result<(BoxIo, Timings), ConnectError> {
    let started = Instant::now();
    let Some(upstream) = upstream else {
        let tcp = connect_tcp(
            &target.host,
            target.port,
            options.connect_timeout,
            Stage::Target,
        )
        .await?;
        let elapsed = started.elapsed();
        return Ok((
            Box::new(tcp),
            Timings {
                connect: elapsed,
                ready: elapsed,
            },
        ));
    };
    if upstream.kind == ProxyKind::Vless {
        let Some(config) = &upstream.vless else {
            return Err(ConnectError::proxy(
                FailureKind::Protocol,
                "the VPN key of this profile is not available",
            ));
        };
        return super::vless::conn::connect_with_fault(config, target, tls, options, on_fault)
            .await;
    }
    if upstream.kind == ProxyKind::Hysteria2 {
        let Some(config) = &upstream.hysteria2 else {
            return Err(ConnectError::proxy(
                FailureKind::Protocol,
                "the VPN key of this profile is not available",
            ));
        };
        return super::hysteria2::connect(config, target, tls, options).await;
    }
    let (mut stream, connect) = reach_proxy(upstream, tls, options).await?;
    // `false` while waiting on the proxy itself (HTTP CONNECT header or
    // SOCKS5 greeting/auth); `true` only once SOCKS5 has sent the target.
    let target_phase = std::sync::atomic::AtomicBool::new(false);
    let negotiate = async {
        match upstream.kind {
            ProxyKind::Http | ProxyKind::Https => {
                let tunneled = http_connect(stream, upstream, target).await?;
                Ok::<BoxIo, ConnectError>(Box::new(tunneled))
            }
            ProxyKind::Socks5 => {
                socks5_connect(&mut stream, upstream, target, &target_phase).await?;
                Ok(stream)
            }
            // The two VPN keys are connected to above, before any proxy is
            // reached: nothing here is ever theirs.
            ProxyKind::Vless | ProxyKind::Hysteria2 => Err(ConnectError::proxy(
                FailureKind::Protocol,
                "a VPN key is not reached as a proxy",
            )),
        }
    };
    let stream = tokio::time::timeout(options.handshake_timeout, negotiate)
        .await
        .map_err(|_| {
            if target_phase.load(std::sync::atomic::Ordering::Acquire) {
                ConnectError::target(FailureKind::Timeout, "no answer through the proxy in time")
            } else {
                ConnectError::proxy(
                    FailureKind::Timeout,
                    "the proxy did not answer the handshake in time",
                )
            }
        })??;
    Ok((
        stream,
        Timings {
            connect,
            ready: started.elapsed(),
        },
    ))
}

/// Opens a stream to an HTTP(S) proxy for forwarding a plain-HTTP request in
/// absolute form (no tunnel). The caller adds `Proxy-Authorization`.
pub async fn open_forward(
    upstream: &Upstream,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<(BoxIo, Timings), ConnectError> {
    debug_assert!(upstream.kind.forwards_http());
    let started = Instant::now();
    let (stream, connect) = reach_proxy(upstream, tls, options).await?;
    Ok((
        stream,
        Timings {
            connect,
            ready: started.elapsed(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::testkit::{self, MockProxy, ProxyBehavior};

    fn refused_socket() -> tokio::net::TcpSocket {
        // Reserve the endpoint without listening. Closing an ephemeral
        // listener lets a parallel test claim its supposedly dead port.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        socket
    }

    fn options() -> ConnectOptions {
        ConnectOptions {
            connect_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(5),
        }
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

    fn tls() -> TlsSettings {
        TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap()
    }

    async fn roundtrip(stream: &mut BoxIo, message: &[u8]) -> Vec<u8> {
        stream.write_all(message).await.unwrap();
        let mut reply = vec![0u8; message.len()];
        stream.read_exact(&mut reply).await.unwrap();
        reply
    }

    #[tokio::test]
    async fn direct_connection() {
        let echo = testkit::echo_server().await;
        let (mut stream, timings) = open_tunnel(
            None,
            &Target::new("127.0.0.1", echo.port()),
            &tls(),
            &options(),
        )
        .await
        .unwrap();
        assert_eq!(roundtrip(&mut stream, b"ping").await, b"ping");
        assert_eq!(timings.connect, timings.ready);
    }

    #[tokio::test]
    async fn direct_failures_are_attributed_to_the_target() {
        let (_reservation, port) = testkit::closed_port();
        let err = open_tunnel(None, &Target::new("127.0.0.1", port), &tls(), &options())
            .await
            .err()
            .unwrap();
        assert_eq!((err.kind, err.stage), (FailureKind::Refused, Stage::Target));
        assert!(!err.is_proxy_fault());

        let err = open_tunnel(
            None,
            &Target::new("no-such-host.invalid", 80),
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!((err.kind, err.stage), (FailureKind::Dns, Stage::Target));
    }

    #[tokio::test]
    async fn invalid_names_fail_without_waiting_for_the_system_resolver() {
        for host in [
            "invalid",
            "INVALID.",
            "no-such-host.invalid",
            "nested.INVALID.",
        ] {
            for stage in [Stage::Proxy, Stage::Target] {
                let err = connect_tcp(host, 80, Duration::ZERO, stage)
                    .await
                    .err()
                    .unwrap();
                assert_eq!((err.kind, err.stage), (FailureKind::Dns, stage));
            }
        }
    }

    #[tokio::test]
    async fn connect_first_moves_on_from_a_dead_address_to_a_live_one() {
        let dead = refused_socket();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap().port();
        let accepted = tokio::spawn(async move { listener.accept().await });

        let stream = connect_first(vec![
            dead.local_addr().unwrap(),
            SocketAddr::from(([127, 0, 0, 1], live)),
        ])
        .await
        .unwrap();
        assert_eq!(stream.peer_addr().unwrap().port(), live);
        accepted.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn connect_first_tries_every_address_before_giving_up() {
        let dead = [refused_socket(), refused_socket(), refused_socket()];
        let err = connect_first(
            dead.iter()
                .map(|socket| socket.local_addr().unwrap())
                .collect(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    }

    #[tokio::test]
    async fn connect_first_wins_with_whichever_address_answers_first() {
        // The live address is the last one tried: a regression that
        // returns as soon as the first attempt is merely spawned, rather
        // than racing every attempt in flight, would miss it.
        let dead = [refused_socket(), refused_socket()];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap().port();
        let accepted = tokio::spawn(async move { listener.accept().await });

        let mut addrs: Vec<SocketAddr> = dead
            .iter()
            .map(|socket| socket.local_addr().unwrap())
            .collect();
        addrs.push(SocketAddr::from(([127, 0, 0, 1], live)));
        let stream = tokio::time::timeout(Duration::from_secs(5), connect_first(addrs))
            .await
            .expect("should not need the full stagger budget to find the live address")
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap().port(), live);
        accepted.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn http_connect_tunnel() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior::default()).await;
        let (mut stream, timings) = open_tunnel(
            Some(&upstream(ProxyKind::Http, proxy.port(), None)),
            &Target::new("127.0.0.1", echo.port()),
            &tls(),
            &options(),
        )
        .await
        .unwrap();
        assert_eq!(roundtrip(&mut stream, b"hello").await, b"hello");
        assert!(timings.ready >= timings.connect);
        let seen = proxy.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].target, format!("127.0.0.1:{}", echo.port()));
        assert_eq!(seen[0].authorization, None);
    }

    #[tokio::test]
    async fn http_connect_sends_names_unresolved() {
        // The name does not exist in DNS; only the proxy can map it.
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let (mut stream, _) = open_tunnel(
            Some(&upstream(ProxyKind::Http, proxy.port(), None)),
            &Target::new("only-the-proxy-knows.invalid", 443),
            &tls(),
            &options(),
        )
        .await
        .unwrap();
        assert_eq!(roundtrip(&mut stream, b"x").await, b"x");
        assert_eq!(
            proxy.requests()[0].target,
            "only-the-proxy-knows.invalid:443"
        );
    }

    #[tokio::test]
    async fn http_proxy_authentication() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some(("alice".into(), "s3cret".into())),
            ..ProxyBehavior::default()
        })
        .await;
        let target = Target::new("127.0.0.1", echo.port());

        let err = open_tunnel(
            Some(&upstream(ProxyKind::Http, proxy.port(), None)),
            &target,
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(err.kind, FailureKind::AuthRequired);
        assert!(err.is_proxy_fault());

        let err = open_tunnel(
            Some(&upstream(
                ProxyKind::Http,
                proxy.port(),
                Some(("alice", "wrong")),
            )),
            &target,
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(err.kind, FailureKind::AuthFailed);
        assert!(!err.detail.contains("wrong"));

        let (mut stream, _) = open_tunnel(
            Some(&upstream(
                ProxyKind::Http,
                proxy.port(),
                Some(("alice", "s3cret")),
            )),
            &target,
            &tls(),
            &options(),
        )
        .await
        .unwrap();
        assert_eq!(roundtrip(&mut stream, b"ok").await, b"ok");
    }

    #[tokio::test]
    async fn http_proxy_status_mapping() {
        for (status, kind, stage) in [
            (403, FailureKind::Blocked, Stage::Target),
            (502, FailureKind::Unreachable, Stage::Target),
            (504, FailureKind::Timeout, Stage::Target),
            (500, FailureKind::Protocol, Stage::Proxy),
        ] {
            let proxy = MockProxy::http(ProxyBehavior {
                force_status: Some(status),
                ..ProxyBehavior::default()
            })
            .await;
            let err = open_tunnel(
                Some(&upstream(ProxyKind::Http, proxy.port(), None)),
                &Target::new("example.com", 443),
                &tls(),
                &options(),
            )
            .await
            .err()
            .unwrap();
            assert_eq!((err.kind, err.stage), (kind, stage), "HTTP {status}");
        }
    }

    #[tokio::test]
    async fn bytes_sent_right_after_the_connect_reply_are_kept() {
        // Some servers speak first; their greeting can arrive in the same
        // packet as the proxy's "200".
        let proxy = MockProxy::http(ProxyBehavior {
            greeting_after_connect: Some(b"220 hello\r\n".to_vec()),
            ..ProxyBehavior::default()
        })
        .await;
        let echo = testkit::echo_server().await;
        let (mut stream, _) = open_tunnel(
            Some(&upstream(ProxyKind::Http, proxy.port(), None)),
            &Target::new("127.0.0.1", echo.port()),
            &tls(),
            &options(),
        )
        .await
        .unwrap();
        let mut greeting = [0u8; 11];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"220 hello\r\n");
        assert_eq!(roundtrip(&mut stream, b"after").await, b"after");
    }

    #[tokio::test]
    async fn dead_and_silent_proxies() {
        let (_reservation, port) = testkit::closed_port();
        let err = open_tunnel(
            Some(&upstream(ProxyKind::Http, port, None)),
            &Target::new("example.com", 443),
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!((err.kind, err.stage), (FailureKind::Refused, Stage::Proxy));
        assert!(err.is_proxy_fault());

        // Accepts the connection, never answers.
        let silent = testkit::silent_server().await;
        let quick = ConnectOptions {
            connect_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_millis(300),
        };
        for kind in [ProxyKind::Http, ProxyKind::Socks5] {
            let started = Instant::now();
            let err = open_tunnel(
                Some(&upstream(kind, silent.port(), None)),
                &Target::new("example.com", 443),
                &tls(),
                &quick,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(err.kind, FailureKind::Timeout, "{kind:?}");
            assert_eq!(err.stage, Stage::Proxy, "{kind:?}");
            assert!(err.is_proxy_fault(), "{kind:?}");
            assert!(started.elapsed() < Duration::from_secs(3));
        }
    }

    #[tokio::test]
    async fn a_web_server_is_not_a_proxy() {
        // Answers every request with garbage.
        let garbage = testkit::garbage_server(b"SSH-2.0-OpenSSH_9.6\r\n\r\n").await;
        let err = open_tunnel(
            Some(&upstream(ProxyKind::Http, garbage.port(), None)),
            &Target::new("example.com", 443),
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!((err.kind, err.stage), (FailureKind::Protocol, Stage::Proxy));

        let err = open_tunnel(
            Some(&upstream(ProxyKind::Socks5, garbage.port(), None)),
            &Target::new("example.com", 443),
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!((err.kind, err.stage), (FailureKind::Protocol, Stage::Proxy));
    }

    #[tokio::test]
    async fn socks5_tunnel_by_name_and_address() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::socks5(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        for host in ["name-for-the-proxy.invalid", "127.0.0.1", "::1"] {
            let (mut stream, _) = open_tunnel(
                Some(&upstream(ProxyKind::Socks5, proxy.port(), None)),
                &Target::new(host, 443),
                &tls(),
                &options(),
            )
            .await
            .unwrap_or_else(|err| panic!("{host}: {err}"));
            assert_eq!(roundtrip(&mut stream, b"socks").await, b"socks");
        }
        let targets: Vec<String> = proxy.requests().into_iter().map(|r| r.target).collect();
        assert_eq!(
            targets,
            vec![
                "name-for-the-proxy.invalid:443",
                "127.0.0.1:443",
                "[::1]:443"
            ]
        );
    }

    #[tokio::test]
    async fn socks5_authentication() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::socks5(ProxyBehavior {
            credentials: Some(("bob".into(), "pa:ss".into())),
            ..ProxyBehavior::default()
        })
        .await;
        let target = Target::new("127.0.0.1", echo.port());

        let err = open_tunnel(
            Some(&upstream(ProxyKind::Socks5, proxy.port(), None)),
            &target,
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(err.kind, FailureKind::AuthRequired);

        let err = open_tunnel(
            Some(&upstream(
                ProxyKind::Socks5,
                proxy.port(),
                Some(("bob", "nope")),
            )),
            &target,
            &tls(),
            &options(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(err.kind, FailureKind::AuthFailed);
        assert!(err.is_proxy_fault());

        let (mut stream, _) = open_tunnel(
            Some(&upstream(
                ProxyKind::Socks5,
                proxy.port(),
                Some(("bob", "pa:ss")),
            )),
            &target,
            &tls(),
            &options(),
        )
        .await
        .unwrap();
        assert_eq!(roundtrip(&mut stream, b"in").await, b"in");
    }

    #[tokio::test]
    async fn socks5_reply_codes() {
        for (code, kind, stage) in [
            (0x02, FailureKind::Blocked, Stage::Target),
            (0x03, FailureKind::Unreachable, Stage::Target),
            (0x04, FailureKind::Dns, Stage::Target),
            (0x05, FailureKind::Refused, Stage::Target),
            (0x06, FailureKind::Timeout, Stage::Target),
            (0x07, FailureKind::Protocol, Stage::Proxy),
            (0x01, FailureKind::Unreachable, Stage::Target),
        ] {
            let proxy = MockProxy::socks5(ProxyBehavior {
                force_status: Some(code),
                ..ProxyBehavior::default()
            })
            .await;
            let err = open_tunnel(
                Some(&upstream(ProxyKind::Socks5, proxy.port(), None)),
                &Target::new("example.com", 443),
                &tls(),
                &options(),
            )
            .await
            .err()
            .unwrap();
            assert_eq!((err.kind, err.stage), (kind, stage), "SOCKS reply {code}");
        }
    }

    #[tokio::test]
    async fn https_proxy_is_verified() {
        let echo = testkit::echo_server().await;
        let (proxy, roots) = MockProxy::https(ProxyBehavior::default(), "localhost").await;
        let mut secure = upstream(ProxyKind::Https, proxy.port(), None);
        secure.host = "localhost".into();
        let target = Target::new("127.0.0.1", echo.port());

        // Trusted root: works.
        let trusted = TlsSettings::with_roots(roots).unwrap();
        let (mut stream, _) = open_tunnel(Some(&secure), &target, &trusted, &options())
            .await
            .unwrap();
        assert_eq!(roundtrip(&mut stream, b"tls").await, b"tls");

        // Unknown issuer: refused, and reported as a TLS problem of the
        // proxy.
        let err = open_tunnel(Some(&secure), &target, &tls(), &options())
            .await
            .err()
            .unwrap();
        assert_eq!((err.kind, err.stage), (FailureKind::Tls, Stage::Proxy));

        // Right issuer, wrong name: refused as well.
        let mut wrong_name = secure.clone();
        wrong_name.host = "127.0.0.1".into();
        let err = open_tunnel(Some(&wrong_name), &target, &trusted, &options())
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, FailureKind::Tls);
    }

    #[tokio::test]
    async fn check_status_mapping() {
        let status = |kind, stage| ConnectError::new(kind, stage, "").check_status();
        assert_eq!(
            status(FailureKind::Refused, Stage::Proxy),
            CheckStatus::Refused
        );
        assert_eq!(
            status(FailureKind::Dns, Stage::Proxy),
            CheckStatus::DnsFailure
        );
        assert_eq!(
            status(FailureKind::Timeout, Stage::Proxy),
            CheckStatus::Timeout
        );
        assert_eq!(
            status(FailureKind::AuthFailed, Stage::Proxy),
            CheckStatus::AuthFailed
        );
        assert_eq!(
            status(FailureKind::Tls, Stage::Proxy),
            CheckStatus::TlsError
        );
        assert_eq!(
            status(FailureKind::Protocol, Stage::Proxy),
            CheckStatus::ProtocolError
        );
        assert_eq!(
            status(FailureKind::Refused, Stage::Target),
            CheckStatus::TargetUnreachable
        );
        assert_eq!(
            status(FailureKind::Blocked, Stage::Target),
            CheckStatus::TargetBlocked
        );
    }

    #[test]
    fn head_helpers() {
        assert_eq!(find_head_end(b"HTTP/1.1 200 OK\r\n\r\nbody"), Some(19));
        assert_eq!(find_head_end(b"HTTP/1.1 200 OK\r\n"), None);
        assert_eq!(
            parse_status_line(b"HTTP/1.1 200 Connection established\r\n"),
            Some(200)
        );
        assert_eq!(
            parse_status_line(b"HTTP/1.0 407 Proxy Authentication Required\r\n"),
            Some(407)
        );
        assert_eq!(parse_status_line(b"HTTP/1.1 200\r\n"), Some(200));
        assert_eq!(parse_status_line(b"HTTP/2 200\r\n"), None);
        assert_eq!(parse_status_line(b"SSH-2.0-OpenSSH\r\n"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 20 OK\r\n"), None);
    }

    #[test]
    fn credentials_are_never_printed() {
        let up = upstream(ProxyKind::Http, 1, Some(("alice", "hunter2")));
        let printed = format!("{up:?}");
        assert!(
            !printed.contains("hunter2") && !printed.contains("alice"),
            "{printed}"
        );
        let header = up.proxy_authorization().unwrap();
        assert_eq!(header.expose(), "Basic YWxpY2U6aHVudGVyMg==");
        assert!(!format!("{header:?}").contains("YWxp"));
    }

    #[tokio::test]
    async fn bracketed_ipv6_hosts_are_not_double_bracketed_or_sent_as_domains() {
        assert_eq!(format_endpoint("::1", 443), "[::1]:443");
        assert_eq!(format_endpoint("[::1]", 443), "[::1]:443");
        assert_eq!(
            Target::new("[2001:db8::1]", 8443).authority(),
            "[2001:db8::1]:8443"
        );

        // Verify socks5_connect encodes `[2001:db8::1]` as ATYP=0x04 (IPv6),
        // never ATYP=0x03 (domain name).
        let (mut client, mut server) = tokio::io::duplex(256);
        let up = upstream(ProxyKind::Socks5, 1080, None);
        let target = Target::new("[2001:db8::1]", 443);
        let peer = tokio::spawn(async move {
            let mut greeting = [0u8; 3];
            server.read_exact(&mut greeting).await.unwrap();
            server.write_all(&[0x05, 0x00]).await.unwrap();
            let mut req = [0u8; 22];
            server.read_exact(&mut req).await.unwrap();
            assert_eq!(req[0..4], [0x05, 0x01, 0x00, 0x04]);
            let expected: std::net::Ipv6Addr = "2001:db8::1".parse().unwrap();
            assert_eq!(&req[4..20], &expected.octets());
            assert_eq!(&req[20..22], &443u16.to_be_bytes());
            // Reply with success + IPv4 bound address 0.0.0.0:0.
            server
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });
        let target_phase = std::sync::atomic::AtomicBool::new(false);
        socks5_connect(&mut client, &up, &target, &target_phase)
            .await
            .unwrap();
        assert!(target_phase.load(std::sync::atomic::Ordering::Acquire));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn complete_head_cannot_cross_the_limit_in_the_last_chunk() {
        let mut bytes = &b"HTTP/1.1 200 OK\r\n\r\ntail"[..];
        let error = read_head(&mut bytes, 18).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn status_line_read_head_and_bracketed_invalid_are_strict() {
        assert_eq!(parse_status_line(b"HTTP/1.1 200 OK\n"), Some(200));
        assert_eq!(parse_status_line(b"HTTP/1.9 200 OK\r\n"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 +20 OK\r\n"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 -20 OK\r\n"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 2a0 OK\r\n"), None);

        let err = connect_tcp("[bad.invalid]", 443, Duration::ZERO, Stage::Target)
            .await
            .unwrap_err();
        assert_eq!((err.kind, err.stage), (FailureKind::Dns, Stage::Target));

        let (mut client, mut server) = tokio::io::duplex(256);
        server
            .write_all(b"HTTP/1.1 200 OK\r\n\r\ntail")
            .await
            .unwrap();
        let (head, rest) = read_head(&mut client, 19).await.unwrap();
        assert_eq!(head, b"HTTP/1.1 200 OK\r\n\r\n");
        assert_eq!(rest, b"tail");

        let (mut client, mut server) = tokio::io::duplex(256);
        server
            .write_all(b"HTTP/1.1 200 OK\r\nX-Pad: ")
            .await
            .unwrap();
        let err = read_head(&mut client, 20).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn socks5_rejects_oversized_credentials_and_bad_server_version() {
        let (mut client, mut server) = tokio::io::duplex(512);
        let peer = tokio::spawn(async move {
            let mut greeting = [0u8; 4];
            server.read_exact(&mut greeting).await.unwrap();
            server.write_all(&[0x05, 0x02]).await.unwrap();
        });
        let up = upstream(ProxyKind::Socks5, 1080, Some((&"u".repeat(256), "pw")));
        let phase = std::sync::atomic::AtomicBool::new(false);
        let err = socks5_connect(&mut client, &up, &Target::new("a.example", 80), &phase)
            .await
            .unwrap_err();
        assert_eq!(
            (err.kind, err.stage),
            (FailureKind::AuthFailed, Stage::Proxy)
        );
        assert!(!phase.load(std::sync::atomic::Ordering::Acquire));
        peer.await.unwrap();

        let (mut client, mut server) = tokio::io::duplex(256);
        let peer = tokio::spawn(async move {
            let mut greeting = [0u8; 3];
            server.read_exact(&mut greeting).await.unwrap();
            server.write_all(&[0x04, 0x00]).await.unwrap();
        });
        let up = upstream(ProxyKind::Socks5, 1080, None);
        let err = socks5_connect(&mut client, &up, &Target::new("a.example", 80), &phase)
            .await
            .unwrap_err();
        assert_eq!((err.kind, err.stage), (FailureKind::Protocol, Stage::Proxy));
        peer.await.unwrap();
    }

    #[test]
    fn collect_unique_addrs_dedups_in_order_and_caps_at_64() {
        assert!(collect_unique_addrs(std::iter::empty()).is_empty());

        let v4_a = SocketAddr::from(([198, 51, 100, 1], 443));
        let v6_a: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v4_b = SocketAddr::from(([198, 51, 100, 2], 443));
        assert_eq!(
            collect_unique_addrs([v4_a, v6_a, v4_a, v4_b, v6_a]),
            vec![v4_a, v6_a, v4_b]
        );

        let mut many = Vec::new();
        for i in 0..90u8 {
            let addr = SocketAddr::from(([198, 51, 100, i], 443));
            many.push(addr);
            many.push(addr);
        }
        let capped = collect_unique_addrs(many);
        assert_eq!(capped.len(), MAX_CONNECT_ADDRS);
        assert_eq!(capped[0], SocketAddr::from(([198, 51, 100, 0], 443)));
        assert_eq!(capped[63], SocketAddr::from(([198, 51, 100, 63], 443)));
    }

    #[tokio::test]
    async fn malformed_http_and_socks5_headers_fail_as_proxy_protocol_error() {
        for bad in [
            &b""[..],
            &b"HTTP/1.1 200 OK\r\n"[..],
            &b"HTTP/2 200 OK\r\n\r\n"[..],
            &b"HTTP/1.1 abc OK\r\n\r\n"[..],
            &b"GET / HTTP/1.1\r\n\r\n"[..],
        ] {
            let (client, mut server) = tokio::io::duplex(128);
            server.write_all(bad).await.unwrap();
            drop(server);
            let up = upstream(ProxyKind::Http, 8080, None);
            let err = http_connect(client, &up, &Target::new("example.com", 443))
                .await
                .err()
                .unwrap();
            assert_eq!(err.stage, Stage::Proxy, "{bad:?}");
            assert!(
                matches!(err.kind, FailureKind::Protocol | FailureKind::Closed),
                "{bad:?} -> {err:?}"
            );
        }

        // SOCKS5 server returns an unknown ATYP on a success reply.
        let (mut client, mut server) = tokio::io::duplex(128);
        let peer = tokio::spawn(async move {
            let mut greeting = [0u8; 3];
            server.read_exact(&mut greeting).await.unwrap();
            server.write_all(&[0x05, 0x00]).await.unwrap();
            let mut req = [0u8; 10];
            server.read_exact(&mut req).await.unwrap();
            server.write_all(&[0x05, 0x00, 0x00, 0x09]).await.unwrap();
        });
        let up = upstream(ProxyKind::Socks5, 1080, None);
        let phase = std::sync::atomic::AtomicBool::new(false);
        let err = socks5_connect(&mut client, &up, &Target::new("1.2.3.4", 80), &phase)
            .await
            .unwrap_err();
        assert_eq!((err.kind, err.stage), (FailureKind::Protocol, Stage::Proxy));
        peer.await.unwrap();
    }
}
