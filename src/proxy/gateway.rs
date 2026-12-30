//! The loopback proxy the browser engine is pointed at.
//!
//! WebView2 can be given one proxy for a whole environment, as a command-line
//! argument, with no way to supply credentials for SOCKS5 and no way to
//! change it while running. So the engine is always pointed at this gateway
//! (`--proxy-server=http://127.0.0.1:<port>`), and the gateway decides per
//! connection where it really goes:
//!
//! * the upstream proxy's credentials are added here, so they never exist
//!   inside the web engine and no site or page script can see them;
//! * per-site rules, rotation and failover take effect immediately, for new
//!   connections, without restarting anything;
//! * when no allowed route exists the connection is refused - the engine has
//!   no other way out, so nothing can silently go direct.
//!
//! It speaks just enough HTTP to be a proxy: `CONNECT` (everything HTTPS and
//! WebSocket) is a blind tunnel; plain `http://` requests are forwarded one
//! per connection.

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::JoinHandle,
};

use super::{
    router::{BlockWhy, Decision, HostProblem, Router, Scope, Tunnel, Via},
    rules::normalize_destination,
    upstream::{
        find_head_end, open_forward, open_tunnel, open_tunnel_with_fault, parse_status_line,
        read_head, BoxIo, ConnectError, ConnectOptions, FailureKind, Stage, Target, TlsSettings,
        Upstream, MAX_HEAD_BYTES,
    },
};

/// Decides whether a connecting client may use the gateway, given the
/// client's address and the gateway's own, as the listener sees the
/// connection. The listener is on the loopback interface, which every local
/// process can reach.
pub type PeerCheck = Arc<dyn Fn(SocketAddr, SocketAddr) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct GatewayOptions {
    pub scope: Scope,
    pub connect: ConnectOptions,
    /// Time allowed for the browser to send a request head.
    pub head_timeout: Duration,
    /// Time allowed for the first answer to a forwarded plain-HTTP request
    /// that can be sent again (the wait during which another proxy could
    /// still take over). Bounded separately from streaming responses so a
    /// hung proxy cannot stall a tab for 10 minutes.
    pub answer_timeout: Duration,
    pub peer_check: Option<PeerCheck>,
}

/// Default cap for waiting on the response head of a forwarded plain-HTTP request.
const DEFAULT_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

impl GatewayOptions {
    pub fn new(scope: Scope) -> GatewayOptions {
        GatewayOptions {
            scope,
            connect: ConnectOptions {
                connect_timeout: Duration::from_secs(10),
                handshake_timeout: Duration::from_secs(30),
            },
            head_timeout: Duration::from_secs(30),
            answer_timeout: DEFAULT_ANSWER_TIMEOUT,
            peer_check: None,
        }
    }
}

/// Maximum concurrent pre-auth / request-head handshakes allowed at once so
/// a burst of loopback connections cannot flood tokio's blocking pool.
const MAX_CONCURRENT_HANDSHAKES: usize = 64;

struct Context {
    router: Arc<Router>,
    tls: TlsSettings,
    options: GatewayOptions,
    handshakes: Arc<tokio::sync::Semaphore>,
}

/// A running gateway. Stops accepting when dropped; connections in progress
/// are closed through the router ([`Router::close_all_tunnels`]).
pub struct Gateway {
    port: u16,
    task: JoinHandle<()>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How long a connection on an outdated route may sit idle before it is
/// closed so the next request reconnects through the current route.
pub const STALE_IDLE: Duration = Duration::from_millis(1500);

/// How long one direction of a tunnel may stay silent after the other
/// direction has finished.
const LINGER: Duration = Duration::from_secs(10);

/// Attempts per client request before giving up (each proxy is tried at most
/// twice, so this bounds how many backups one request can walk through).
const MAX_ATTEMPTS: usize = 6;

impl Gateway {
    /// Binds the loopback listener. Synchronous, so the caller can learn the
    /// port before any runtime is involved. `preferred` is tried first; a
    /// stable port keeps the engine's arguments identical across runs.
    pub fn bind(preferred: Option<u16>) -> io::Result<std::net::TcpListener> {
        let listener = preferred
            .and_then(|port| std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
            .map(Ok)
            .unwrap_or_else(|| std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    }

    /// Starts serving on the current tokio runtime.
    pub fn serve(
        listener: std::net::TcpListener,
        router: Arc<Router>,
        tls: TlsSettings,
        options: GatewayOptions,
    ) -> io::Result<Gateway> {
        let listener = TcpListener::from_std(listener)?;
        let port = listener.local_addr()?.port();
        let context = Arc::new(Context {
            router,
            tls,
            options,
            handshakes: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HANDSHAKES)),
        });
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer)) => {
                        let context = context.clone();
                        tokio::spawn(async move {
                            handle_client(stream, peer, context).await;
                        });
                    }
                    Err(err) => {
                        // Out of descriptors or similar: back off instead of
                        // spinning.
                        tracing::warn!(%err, "gateway accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
        Ok(Gateway { port, task })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

/// Periodically closes idle connections on outdated routes.
pub fn spawn_reaper(router: Arc<Router>, idle: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_quic_sweep = std::time::Instant::now();
        loop {
            tick.tick().await;
            router.reap_idle_stale(idle);
            if last_quic_sweep.elapsed() >= Duration::from_secs(30) {
                super::hysteria2::client::reap_idle();
                last_quic_sweep = std::time::Instant::now();
            }
        }
    })
}

/// A parsed request head. Header lines are kept as raw bytes so they can be
/// forwarded untouched.
struct RequestHead<'a> {
    method: &'a str,
    target: &'a str,
    /// `(borrowed name, whole line without CRLF)`
    headers: Vec<(&'a str, &'a [u8])>,
}

/// Splits a head (without its final blank line) into lines. Every line must
/// end in exactly CRLF: a bare CR or LF anywhere makes the head ambiguous,
/// and ambiguous heads are refused rather than forwarded.
fn split_lines(body: &[u8]) -> Option<Vec<&[u8]>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < body.len() {
        match body[index] {
            b'\r' if body.get(index + 1) == Some(&b'\n') => {
                lines.push(&body[start..index]);
                index += 2;
                start = index;
            }
            b'\r' | b'\n' => return None,
            _ => index += 1,
        }
    }
    lines.push(&body[start..]);
    Some(lines)
}

fn parse_request_head(head: &[u8]) -> Option<RequestHead<'_>> {
    let mut lines = split_lines(head.strip_suffix(b"\r\n\r\n")?)?.into_iter();
    let request_line = std::str::from_utf8(lines.next()?).ok()?;
    let mut parts = request_line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_alphabetic())
        || target.is_empty()
        || !target.bytes().all(|b| b.is_ascii_graphic())
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
    {
        return None;
    }
    let mut headers = Vec::with_capacity(lines.len());
    for line in lines {
        // No folded lines and no nameless lines: anything a server might
        // read differently from us is refused rather than forwarded.
        if matches!(line.first(), None | Some(b' ' | b'\t')) {
            return None;
        }
        let colon = line.iter().position(|b| *b == b':')?;
        let name = &line[..colon];
        if name.is_empty()
            || !name
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b))
        {
            return None;
        }
        headers.push((std::str::from_utf8(name).ok()?, line));
    }
    Some(RequestHead {
        method,
        target,
        headers,
    })
}

fn header_value<'a>(head: &'a RequestHead<'_>, name: &str) -> Option<&'a [u8]> {
    head.headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(key, line)| line[key.len() + 1..].trim_ascii())
}

/// Splits the authority of a `CONNECT` request.
fn parse_authority(authority: &str) -> Option<Target> {
    let (host, port, bracketed) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        (host, tail.strip_prefix(':')?, true)
    } else {
        let (host, port) = authority.rsplit_once(':')?;
        // Unbracketed IPv6 literals are ambiguous in CONNECT authorities
        // (e.g. `2001:db8::1` would misparse `:1` as port 1).
        if host.contains(':') {
            return None;
        }
        (host, port, false)
    };
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    if bracketed {
        let ip = host.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(Target::new(ip.to_string(), port));
    }
    let host = normalize_destination(host);
    let valid = !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b));
    valid.then(|| Target::new(host, port))
}

/// Who gets to read an answer the gateway gives by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Audience {
    /// Nobody but the engine: the answer to a `CONNECT` is never shown to a
    /// page nor handed to its scripts. It can say what went wrong.
    Engine,
    /// A page. The answer to a plain-HTTP request *is* that request's
    /// response: a script of the site can read every byte and header of it.
    /// So it says nothing - not which proxy, not what state it is in, not
    /// even a code. What went wrong is recorded in the router, where the
    /// browser's own error page gets it from.
    Page,
}

/// The document a page gets when the gateway cannot serve its request.
/// One fixed text: static, script-free, the same whatever happened.
const PAGE_ERROR_BODY: &str =
    "<!doctype html><html><head><meta charset=\"utf-8\"><title>Velocity</title></head>\
<body style=\"margin:0;background:#16171d;color:#e7e8ee;font:15px/1.5 system-ui,sans-serif\">\
<div style=\"max-width:560px;margin:14vh auto;padding:0 24px\">\
<h1 style=\"font-size:20px;font-weight:600\">This connection is not available</h1>\
<p>Velocity could not open it over the route that is set for this site.</p>\
</div></body></html>";

/// An error answer from the gateway itself.
fn error_response(status: u16, code: &str, audience: Audience) -> Vec<u8> {
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    };
    match audience {
        Audience::Engine => format!(
            "HTTP/1.1 {status} {reason}\r\nCache-Control: no-store\r\nConnection: close\r\n\
             X-Velocity-Gateway: {code}\r\nContent-Length: 0\r\n\r\n"
        ),
        Audience::Page => format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
             Cache-Control: no-store\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{PAGE_ERROR_BODY}",
            PAGE_ERROR_BODY.len()
        ),
    }
    .into_bytes()
}

async fn respond<W: AsyncWrite + Unpin>(
    client: &mut W,
    status: u16,
    code: &str,
    audience: Audience,
) {
    let _ = client
        .write_all(&error_response(status, code, audience))
        .await;
    let _ = client.shutdown().await;
}

fn status_for(error: &ConnectError) -> u16 {
    match error.kind {
        FailureKind::Timeout => 504,
        FailureKind::Blocked => 403,
        _ => 502,
    }
}

/// What a connection attempt ended with.
enum Opened {
    Stream {
        stream: BoxIo,
        via: Via,
        upstream: Option<Arc<Upstream>>,
    },
    /// The client has to be told; nothing was opened. (Why is recorded in
    /// the router, for the browser's error page.)
    Refused { status: u16, code: String },
}

/// Opens the stream for a request according to the router, walking through
/// failover as proxies fail. `forward` asks for a stream *to the proxy
/// itself* where the route is an HTTP(S) proxy (plain-HTTP forwarding)
/// instead of a tunnel to the target.
async fn open_route(
    context: &Context,
    target: &Target,
    forward: bool,
    retry: bool,
    prior_failures: &[i64],
) -> Opened {
    let router = &context.router;
    let scope = context.options.scope;
    let mut tried: HashMap<i64, u8> = HashMap::new();
    let mut last_error: Option<(Arc<Upstream>, ConnectError)> = None;
    let mut failed = prior_failures.to_vec();
    for attempt in 0..MAX_ATTEMPTS {
        // Only the first decision of a request counts as a connection (for
        // rotation by connection count).
        let decision = if attempt == 0 && !retry {
            router.decide(scope, &target.host)
        } else {
            router.peek_retry(scope, &target.host, &failed)
        };
        match decision {
            Decision::Block { why } => {
                // When a proxy just failed, its error explains the block
                // better than the block itself.
                let (code, message, proxy) = match (&last_error, why) {
                    (Some((upstream, error)), BlockWhy::KillSwitch) => (
                        "kill_switch".to_string(),
                        format!(
                            "The proxy \"{}\" is not working ({}), and direct connections are \
                             not allowed while the kill switch is on.",
                            upstream.name, error.detail
                        ),
                        Some(upstream.name.clone()),
                    ),
                    _ => (why.code().to_string(), why.message().to_string(), None),
                };
                router.note_problem(
                    &target.host,
                    HostProblem {
                        code: code.clone(),
                        message: message.clone(),
                        proxy,
                    },
                );
                let status = if matches!(why, BlockWhy::Rule(_)) {
                    403
                } else {
                    503
                };
                return Opened::Refused { status, code };
            }
            Decision::Direct { .. } => {
                return match open_tunnel(None, target, &context.tls, &context.options.connect).await
                {
                    Ok((stream, _)) => Opened::Stream {
                        stream,
                        via: Via::Direct,
                        upstream: None,
                    },
                    Err(error) => {
                        router.count_failure(Via::Direct);
                        // The engine only learns "the gateway said no"; why
                        // (a name that does not resolve, a host that does
                        // not answer) is kept for the error page.
                        let code = if error.kind == FailureKind::Dns {
                            "dns".to_string()
                        } else {
                            error.code().to_string()
                        };
                        router.note_problem(
                            &target.host,
                            HostProblem {
                                code: code.clone(),
                                message: error.detail.clone(),
                                proxy: None,
                            },
                        );
                        Opened::Refused {
                            status: status_for(&error),
                            code,
                        }
                    }
                };
            }
            Decision::Proxy { upstream, .. } => {
                let attempts = tried.entry(upstream.id).or_insert(0);
                if *attempts >= 2 {
                    break;
                }
                *attempts += 1;
                let opened = if forward && upstream.kind.forwards_http() {
                    open_forward(&upstream, &context.tls, &context.options.connect).await
                } else {
                    let fault_router = router.clone();
                    let fault_upstream = upstream.clone();
                    let on_fault: super::vless::h2link::FaultHook =
                        Arc::new(move |err: ConnectError| {
                            fault_router.report_connection(fault_upstream.as_ref(), Err(&err));
                            fault_router.count_failure(Via::Proxy(fault_upstream.id));
                        });
                    open_tunnel_with_fault(
                        Some(&upstream),
                        target,
                        &context.tls,
                        &context.options.connect,
                        Some(on_fault),
                    )
                    .await
                };
                match opened {
                    Ok((stream, _)) => {
                        // For a forwarded request the proxy has only been
                        // reached, not yet used; its answer is judged later.
                        if !(forward && upstream.kind.forwards_http()) {
                            router.report_connection(upstream.as_ref(), Ok(()));
                        }
                        return Opened::Stream {
                            stream,
                            via: Via::Proxy(upstream.id),
                            upstream: Some(upstream),
                        };
                    }
                    Err(error) => {
                        router.report_connection(upstream.as_ref(), Err(&error));
                        router.count_failure(Via::Proxy(upstream.id));
                        if !error.is_proxy_fault() {
                            router.note_problem(
                                &target.host,
                                HostProblem {
                                    code: error.code().to_string(),
                                    message: error.detail.clone(),
                                    proxy: Some(upstream.name.clone()),
                                },
                            );
                            return Opened::Refused {
                                status: status_for(&error),
                                code: error.code().to_string(),
                            };
                        }
                        failed.push(upstream.id);
                        last_error = Some((upstream, error));
                    }
                }
            }
        }
    }
    let (code, message, proxy) = match last_error {
        Some((upstream, error)) => (
            error.code().to_string(),
            format!(
                "The proxy \"{}\" is not working: {}.",
                upstream.name, error.detail
            ),
            Some(upstream.name.clone()),
        ),
        None => (
            "proxy_error".to_string(),
            "No proxy could be used for this connection.".to_string(),
            None,
        ),
    };
    router.note_problem(
        &target.host,
        HostProblem {
            code: code.clone(),
            message,
            proxy,
        },
    );
    Opened::Refused { status: 502, code }
}

/// Copies one direction of a tunnel, recording traffic. When the opposite
/// direction has finished, this one may stay silent for [`LINGER`] at most.
async fn pump<R, W>(
    reader: R,
    writer: W,
    tunnel: Arc<Tunnel>,
    counter: fn(&Tunnel) -> &AtomicU64,
    peer_done: Arc<Notify>,
    self_done: Arc<Notify>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    pump_with_timeouts(
        reader,
        writer,
        tunnel,
        counter,
        peer_done,
        self_done,
        LINGER,
        Duration::from_secs(120),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn pump_with_timeouts<R, W>(
    mut reader: R,
    mut writer: W,
    tunnel: Arc<Tunnel>,
    counter: fn(&Tunnel) -> &AtomicU64,
    peer_done: Arc<Notify>,
    self_done: Arc<Notify>,
    linger: Duration,
    write_timeout: Duration,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // Idle tunnels retain two buffers. Grow only for sustained transfers.
    let mut buffer = vec![0u8; 8 * 1024];
    let mut lingering = false;
    loop {
        let read = if lingering {
            match tokio::time::timeout(linger, reader.read(&mut buffer)).await {
                Ok(read) => read,
                Err(_) => break,
            }
        } else {
            tokio::select! {
                read = reader.read(&mut buffer) => read,
                _ = peer_done.notified() => {
                    lingering = true;
                    continue;
                }
            }
        };
        let n = match read {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        // Bound backpressure even if the peer stalls mid-write. A partial
        // write must end the stream, never replay the beginning of the chunk.
        let send = async {
            writer.write_all(&buffer[..n]).await?;
            writer.flush().await
        };
        if !matches!(tokio::time::timeout(write_timeout, send).await, Ok(Ok(()))) {
            break;
        }
        if n == buffer.len() && n < 64 * 1024 {
            buffer.resize(n * 2, 0);
        }
        counter(&tunnel).fetch_add(n as u64, Ordering::Relaxed);
        tunnel.touch();
    }
    self_done.notify_one();
    let _ = tokio::time::timeout(linger, writer.shutdown()).await;
}

fn up_counter(tunnel: &Tunnel) -> &AtomicU64 {
    &tunnel.bytes_up
}

fn down_counter(tunnel: &Tunnel) -> &AtomicU64 {
    &tunnel.bytes_down
}

async fn handle_connect(
    mut client: TcpStream,
    target: Target,
    leftover: Vec<u8>,
    context: Arc<Context>,
) {
    let (mut stream, via) = match open_route(&context, &target, false, false, &[]).await {
        Opened::Stream { stream, via, .. } => (stream, via),
        Opened::Refused { status, code, .. } => {
            respond(&mut client, status, &code, Audience::Engine).await;
            return;
        }
    };
    context.router.clear_problem(&target.host);
    // Registered before the client is told: from the moment it can use the
    // tunnel, rotation, failover and shutdown know about it.
    let guard = context
        .router
        .open_tunnel(context.options.scope, &target.host, via);
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    if !leftover.is_empty() && stream.write_all(&leftover).await.is_err() {
        return;
    }
    drop(leftover);
    guard.touch();
    let (client_read, client_write) = client.into_split();
    let (upstream_read, upstream_write) = tokio::io::split(stream);
    let (up_done, down_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let up = pump(
        client_read,
        upstream_write,
        guard.shared(),
        up_counter,
        down_done.clone(),
        up_done.clone(),
    );
    let down = pump(
        upstream_read,
        client_write,
        guard.shared(),
        down_counter,
        up_done,
        down_done,
    );
    tokio::select! {
        _ = async { tokio::join!(up, down) } => {}
        _ = guard.closed() => {}
    }
}

/// Headers a request cannot be understood without. A client that names one
/// of them in `Connection` asks the gateway to remove it - after which the
/// next server would read the request differently from the way the gateway
/// did. Such requests are refused, not repaired.
const STRUCTURAL_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "content-type",
    "content-encoding",
    "expect",
    "te",
    "trailer",
    "upgrade-insecure-requests",
    "authorization",
    "cookie",
];

/// Refuses requests the gateway will not pass on: `Err((status, code))`.
fn check_forwardable(head: &RequestHead<'_>) -> Result<(), (u16, &'static str)> {
    // TRACE makes the next hop send the request back as it received it -
    // with the proxy credentials the gateway added on the way. Nothing in a
    // browser needs it (pages cannot even send it).
    if head.method.eq_ignore_ascii_case("TRACE") || head.method.eq_ignore_ascii_case("TRACK") {
        return Err((405, "method_not_allowed"));
    }
    // A single framing header (of either kind) and at most one Host.
    let mut framed = false;
    let mut host = false;
    for &(key, line) in &head.headers {
        let value = line[key.len() + 1..].trim_ascii();
        if key.eq_ignore_ascii_case("host") {
            if host {
                return Err((400, "bad_request"));
            }
            host = true;
        } else if key.eq_ignore_ascii_case("transfer-encoding") {
            if framed || !value.eq_ignore_ascii_case(b"chunked") {
                return Err((400, "bad_request"));
            }
            framed = true;
        } else if key.eq_ignore_ascii_case("content-length") {
            if framed || value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
                return Err((400, "bad_request"));
            }
            framed = true;
        }
        if !key.eq_ignore_ascii_case("connection") {
            continue;
        }
        for token in value.split(|&b| b == b',') {
            let token = token.trim_ascii();
            if STRUCTURAL_HEADERS
                .iter()
                .any(|h| token.eq_ignore_ascii_case(h.as_bytes()))
            {
                return Err((400, "bad_request"));
            }
        }
    }
    Ok(())
}

/// What waiting for the first answer of a forwarded request ended with.
enum FirstHead {
    Read(io::Result<(Vec<u8>, Vec<u8>)>),
    /// The browser closed its end: nobody is waiting.
    ClientGone,
    TimedOut,
}

/// Waits for the head of the first answer to a request that has been
/// forwarded completely - but not for ever, and not for a browser that has
/// gone away in the meantime. (The connection is not yet in the router's
/// books at this point, so nothing else would end the wait.)
async fn await_first_head<S>(client: &mut TcpStream, upstream: &mut S, limit: Duration) -> FirstHead
where
    S: tokio::io::AsyncRead + Unpin,
{
    let read = read_head(upstream, MAX_HEAD_BYTES);
    tokio::pin!(read);
    let deadline = tokio::time::sleep(limit);
    tokio::pin!(deadline);
    // The request was sent whole, so the browser has nothing more to say:
    // its end becoming readable means it closed (or it sends something out
    // of turn, which is then simply no longer watched).
    let mut watch_client = true;
    loop {
        let mut probe = [0u8; 1];
        tokio::select! {
            result = &mut read => return FirstHead::Read(result),
            _ = &mut deadline => return FirstHead::TimedOut,
            peeked = client.peek(&mut probe), if watch_client => match peeked {
                Ok(0) | Err(_) => return FirstHead::ClientGone,
                Ok(_) => watch_client = false,
            },
        }
    }
}

/// Headers that belong to one hop and are never forwarded.
const HOP_HEADERS: &[&str] = &[
    "proxy-connection",
    "proxy-authorization",
    "proxy-authenticate",
    "connection",
    "keep-alive",
];

/// Builds the head of a forwarded plain-HTTP request.
fn forwarded_request(
    head: &RequestHead<'_>,
    request_target: &str,
    host_header: &str,
    proxy_authorization: Option<&crate::security::Secret>,
) -> Vec<u8> {
    let upgrade = header_value(head, "upgrade").is_some();
    let connections: Vec<_> = head
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("connection"))
        .map(|(key, line)| &line[key.len() + 1..])
        .collect();
    let is_dropped = |name: &str| {
        if upgrade && name.eq_ignore_ascii_case("upgrade") {
            return false;
        }
        if HOP_HEADERS.iter().any(|h| name.eq_ignore_ascii_case(h)) {
            return true;
        }
        connections.iter().any(|value| {
            value.split(|&b| b == b',').any(|token| {
                let token = token.trim_ascii();
                !token.is_empty() && token.eq_ignore_ascii_case(name.as_bytes())
            })
        })
    };
    let mut out = Vec::with_capacity(1024);
    out.extend_from_slice(head.method.as_bytes());
    out.push(b' ');
    out.extend_from_slice(request_target.as_bytes());
    out.extend_from_slice(b" HTTP/1.1\r\n");
    let mut has_host = false;
    for (name, line) in &head.headers {
        if is_dropped(name) {
            continue;
        }
        has_host |= name.eq_ignore_ascii_case("host");
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    if !has_host {
        out.extend_from_slice(b"Host: ");
        out.extend_from_slice(host_header.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if let Some(value) = proxy_authorization {
        out.extend_from_slice(b"Proxy-Authorization: ");
        out.extend_from_slice(value.expose().as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if upgrade {
        out.extend_from_slice(b"Connection: Upgrade\r\n");
    } else {
        // One request per connection: the response then ends with the
        // connection, and the next request is routed afresh.
        out.extend_from_slice(b"Connection: close\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// Rewrites a response head so the browser closes the connection after it.
/// Returns `None` if the head is not an HTTP/1.x response.
fn closing_response_head(head: &[u8]) -> Option<Vec<u8>> {
    parse_status_line(head)?;
    let body = head.strip_suffix(b"\r\n\r\n")?;
    let mut out = Vec::with_capacity(head.len() + 24);
    for (index, line) in body.split(|b| *b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if index > 0 {
            let name = line
                .iter()
                .position(|b| *b == b':')
                .map(|colon| &line[..colon])
                .unwrap_or(&[]);
            if HOP_HEADERS
                .iter()
                .any(|h| name.eq_ignore_ascii_case(h.as_bytes()))
            {
                continue;
            }
        }
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    Some(out)
}

/// How often a forwarded request without a body is sent again when the proxy
/// drops it unanswered.
const FORWARD_ATTEMPTS: usize = 3;

async fn handle_plain(
    mut client: TcpStream,
    head_bytes: Vec<u8>,
    leftover: Vec<u8>,
    context: Arc<Context>,
) {
    let Some(head) = parse_request_head(&head_bytes) else {
        respond(&mut client, 400, "bad_request", Audience::Page).await;
        return;
    };
    if let Err((status, code)) = check_forwardable(&head) {
        respond(&mut client, status, code, Audience::Page).await;
        return;
    }
    let url = match url::Url::parse(head.target) {
        // The gateway only forwards http:// requests and CONNECT tunnels.
        Ok(url) if url.scheme() == "http" && url.host_str().is_some() => url,
        _ => {
            respond(&mut client, 400, "bad_request", Audience::Page).await;
            return;
        }
    };
    let host = normalize_destination(url.host_str().unwrap_or(""));
    let port = url.port_or_known_default().unwrap_or(80);
    let target = Target::new(host, port);
    let host_header = match url.port() {
        Some(port) => crate::proxy::model::format_endpoint(&target.host, port),
        None if target.host.contains(':') => format!("[{}]", target.host),
        None => target.host.clone(),
    };
    let origin_form = &url[url::Position::BeforePath..url::Position::AfterQuery];
    // Absolute form without any credentials that were in the URL.
    let absolute_form = format!("http://{host_header}{origin_form}");
    // A request with nothing after its head can be sent again if a proxy
    // drops it without answering; one with a body cannot (the body has been
    // consumed from the browser by then).
    let replayable = leftover.is_empty()
        && matches!(head.method, "GET" | "HEAD" | "OPTIONS")
        && header_value(&head, "content-length").is_none()
        && header_value(&head, "transfer-encoding").is_none();

    let mut attempt = 0;
    let mut failed_proxies = Vec::new();
    let (stream, guard, via_http_proxy, first_head) = loop {
        let (mut stream, via, upstream) =
            match open_route(&context, &target, true, attempt > 0, &failed_proxies).await {
                Opened::Stream {
                    stream,
                    via,
                    upstream,
                } => (stream, via, upstream),
                Opened::Refused { status, code, .. } => {
                    respond(&mut client, status, &code, Audience::Page).await;
                    return;
                }
            };
        attempt += 1;
        // Register the tunnel before awaiting the first response head so
        // route changes and shutdowns can cancel an in-flight plain-HTTP wait.
        let guard = context
            .router
            .open_tunnel(context.options.scope, &target.host, via);
        // Through an HTTP(S) proxy the request keeps its absolute form and
        // gets the proxy's credentials; everywhere else it is sent in origin
        // form.
        let via_http_proxy = upstream
            .as_ref()
            .filter(|u| u.kind.forwards_http())
            .cloned();
        let authorization = via_http_proxy
            .as_ref()
            .and_then(|u| u.proxy_authorization());
        let mut request = forwarded_request(
            &head,
            if via_http_proxy.is_some() {
                &absolute_form
            } else {
                origin_form
            },
            &host_header,
            authorization.as_ref(),
        );
        let mut sent = stream.write_all(&request).await;
        zeroize::Zeroize::zeroize(&mut request);
        if sent.is_ok() && !leftover.is_empty() {
            sent = stream.write_all(&leftover).await;
        }
        // For a replayable request the first answer head is awaited here, so
        // a proxy that accepted the connection and then dropped it can be
        // replaced before anything has reached the browser.
        let first_head = match (&sent, replayable) {
            (Ok(()), true) => {
                let waited = tokio::select! {
                    res = await_first_head(&mut client, &mut stream, context.options.answer_timeout) => res,
                    _ = guard.closed() => FirstHead::ClientGone,
                };
                match waited {
                    FirstHead::Read(result) => Some(result),
                    // Nobody is waiting for the answer any more.
                    FirstHead::ClientGone => return,
                    FirstHead::TimedOut => {
                        if let Some(upstream) = &via_http_proxy {
                            let error = ConnectError::proxy(
                                FailureKind::Timeout,
                                "the proxy did not answer in time",
                            );
                            context
                                .router
                                .report_connection(upstream.as_ref(), Err(&error));
                            context.router.count_failure(via);
                            context.router.note_problem(
                                &target.host,
                                HostProblem {
                                    code: error.code().to_string(),
                                    message: format!(
                                        "The proxy \"{}\" is not working: {}.",
                                        upstream.name, error.detail
                                    ),
                                    proxy: Some(upstream.name.clone()),
                                },
                            );
                            if replayable && attempt < FORWARD_ATTEMPTS {
                                failed_proxies.push(upstream.id);
                                // Release the dead socket and tunnel entry before
                                // waiting on the next backup proxy.
                                drop(stream);
                                drop(guard);
                                continue;
                            }
                        }
                        respond(&mut client, 504, "timeout", Audience::Page).await;
                        return;
                    }
                }
            }
            _ => None,
        };
        let dropped = sent.is_err() || matches!(first_head, Some(Err(_)));
        if !dropped {
            break (
                stream,
                guard,
                via_http_proxy,
                first_head.and_then(Result::ok),
            );
        }
        if let Some(upstream) = &via_http_proxy {
            let error = ConnectError::new(
                FailureKind::Closed,
                Stage::Proxy,
                "the proxy closed the connection without answering",
            );
            context
                .router
                .report_connection(upstream.as_ref(), Err(&error));
            context.router.count_failure(via);
            if replayable && attempt < FORWARD_ATTEMPTS {
                failed_proxies.push(upstream.id);
                // Release the dead socket and tunnel entry before waiting on
                // the next backup proxy.
                drop(stream);
                drop(guard);
                continue;
            }
            let message = format!(
                "The proxy \"{}\" is not working: {}.",
                upstream.name, error.detail
            );
            context.router.note_problem(
                &target.host,
                HostProblem {
                    code: error.code().to_string(),
                    message: message.clone(),
                    proxy: Some(upstream.name.clone()),
                },
            );
            respond(&mut client, 502, error.code(), Audience::Page).await;
            return;
        }
        // The connection was closed without an answer.
        respond(&mut client, 502, "bad_response", Audience::Page).await;
        return;
    };

    guard.touch();
    let (client_read, mut client_write) = client.into_split();
    let (mut upstream_read, upstream_write) = tokio::io::split(stream);
    let (up_done, down_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let up = pump(
        client_read,
        upstream_write,
        guard.shared(),
        up_counter,
        down_done.clone(),
        up_done.clone(),
    );
    let router = context.router.clone();
    let tunnel = guard.shared();
    let target_host = target.host.clone();
    let answer_timeout = context.options.answer_timeout;
    let down = async move {
        // Interim (1xx) responses pass through; the final head is rewritten.
        let mut ready = first_head;
        let mut pending = Vec::new();
        let mut resolved = false;
        for _ in 0..8 {
            let (head, rest) = if let Some(parts) = ready.take() {
                parts
            } else if let Some(end) = find_head_end(&pending) {
                let rest = pending.split_off(end);
                (std::mem::take(&mut pending), rest)
            } else {
                let mut prefixed = super::upstream::Prefixed::new(
                    std::mem::take(&mut pending),
                    &mut upstream_read,
                );
                // Bounded the same way the very first head is
                // (`await_first_head`): a non-replayable request (a POST,
                // say) never goes through that wait at all, and even a
                // replayable one only has it for its first head, so
                // without this, an upstream that accepts the request and
                // then falls silent - rather than closing the connection -
                // would hang this tab's tunnel forever, with nothing else
                // ever timing it out.
                match tokio::time::timeout(answer_timeout, read_head(&mut prefixed, MAX_HEAD_BYTES))
                    .await
                {
                    Ok(Ok(parts)) => parts,
                    Ok(Err(_)) => {
                        if let Some(upstream) = &via_http_proxy {
                            let error = ConnectError::new(
                                FailureKind::Closed,
                                Stage::Proxy,
                                "the proxy closed the connection without answering",
                            );
                            router.report_connection(upstream.as_ref(), Err(&error));
                            router.count_failure(Via::Proxy(upstream.id));
                        }
                        let _ = client_write
                            .write_all(&error_response(502, "bad_response", Audience::Page))
                            .await;
                        let _ = client_write.shutdown().await;
                        down_done.notify_one();
                        return;
                    }
                    Err(_) => {
                        if let Some(upstream) = &via_http_proxy {
                            let error = ConnectError::proxy(
                                FailureKind::Timeout,
                                "the proxy did not answer in time",
                            );
                            router.report_connection(upstream.as_ref(), Err(&error));
                            router.count_failure(Via::Proxy(upstream.id));
                            router.note_problem(
                                &target_host,
                                HostProblem {
                                    code: error.code().to_string(),
                                    message: format!(
                                        "The proxy \"{}\" is not working: {}.",
                                        upstream.name, error.detail
                                    ),
                                    proxy: Some(upstream.name.clone()),
                                },
                            );
                        }
                        let _ = client_write
                            .write_all(&error_response(504, "timeout", Audience::Page))
                            .await;
                        let _ = client_write.shutdown().await;
                        down_done.notify_one();
                        return;
                    }
                }
            };
            let status = parse_status_line(&head);
            if let (Some(upstream), Some(407)) = (&via_http_proxy, status) {
                // The upstream proxy wants (other) credentials. That is
                // between Velocity and the proxy: passing the challenge on
                // would make the browser ask the user and send the answer
                // to the gateway.
                let kind = if upstream.credentials.is_some() {
                    FailureKind::AuthFailed
                } else {
                    FailureKind::AuthRequired
                };
                let error = ConnectError::new(
                    kind,
                    Stage::Proxy,
                    if kind == FailureKind::AuthFailed {
                        "the proxy rejected the user name or password"
                    } else {
                        "the proxy requires a user name and password"
                    },
                );
                router.report_connection(upstream.as_ref(), Err(&error));
                router.count_failure(Via::Proxy(upstream.id));
                router.note_problem(
                    &target_host,
                    HostProblem {
                        code: error.code().to_string(),
                        message: error.detail.clone(),
                        proxy: Some(upstream.name.clone()),
                    },
                );
                let _ = client_write
                    .write_all(&error_response(502, error.code(), Audience::Page))
                    .await;
                let _ = client_write.shutdown().await;
                down_done.notify_one();
                return;
            }
            if let Some(upstream) = &via_http_proxy {
                router.report_connection(upstream.as_ref(), Ok(()));
            }
            router.clear_problem(&target_host);
            let interim = matches!(status, Some(100..=199)) && status != Some(101);
            let upgraded = status == Some(101);
            if interim || upgraded {
                // 101 genuinely hands the connection to another protocol
                // (WebSocket); its head is forwarded as the upstream sent
                // it, and so is a 1xx's, which carries no Connection
                // semantics of its own.
                let wrote = client_write.write_all(&head).await;
                if wrote.is_err() {
                    down_done.notify_one();
                    return;
                }
                tunnel.touch();
                pending = rest;
                if upgraded {
                    resolved = true;
                    break;
                }
                continue;
            }
            // The one answer this connection is for: force the browser to
            // close rather than trust it to open a fresh one for its next
            // request, which is routed afresh. A head this gateway cannot
            // parse well enough to rewrite is not safe to forward either -
            // trusting whatever Connection value it happens to carry is
            // exactly how a malformed or deliberately strange response
            // could keep this connection looking open for a request that
            // belongs to a different route entirely.
            let Some(rewritten) = closing_response_head(&head) else {
                if let Some(upstream) = &via_http_proxy {
                    let error = ConnectError::new(
                        FailureKind::Closed,
                        Stage::Proxy,
                        "the proxy sent a response that could not be understood",
                    );
                    router.report_connection(upstream.as_ref(), Err(&error));
                    router.count_failure(Via::Proxy(upstream.id));
                }
                let _ = client_write
                    .write_all(&error_response(502, "bad_response", Audience::Page))
                    .await;
                let _ = client_write.shutdown().await;
                down_done.notify_one();
                return;
            };
            let wrote = client_write.write_all(&rewritten).await;
            if wrote.is_err() {
                down_done.notify_one();
                return;
            }
            tunnel.touch();
            // Nothing further the browser sends down this connection is for
            // a request this gateway has already routed - stop relaying its
            // bytes now (within `LINGER`), rather than only once the whole
            // response body has streamed down.
            down_done.notify_one();
            pending = rest;
            resolved = true;
            break;
        }
        if !resolved {
            // 8 interim responses in a row with no final one: an upstream
            // behaving this strangely is not safe to keep trusting either.
            let _ = client_write
                .write_all(&error_response(502, "bad_response", Audience::Page))
                .await;
            let _ = client_write.shutdown().await;
            down_done.notify_one();
            return;
        }
        if !pending.is_empty() && client_write.write_all(&pending).await.is_err() {
            down_done.notify_one();
            return;
        }
        pump(
            upstream_read,
            client_write,
            tunnel,
            down_counter,
            up_done,
            down_done,
        )
        .await;
    };
    tokio::select! {
        _ = async { tokio::join!(up, down) } => {}
        _ = guard.closed() => {}
    }
}

async fn handle_client(mut client: TcpStream, peer: SocketAddr, context: Arc<Context>) {
    let _ = client.set_nodelay(true);
    let handshake_permit = match context.handshakes.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            tracing::warn!(%peer, "gateway handshake limit reached; refusing connection");
            respond(&mut client, 503, "busy", Audience::Engine).await;
            return;
        }
    };
    if let Some(check) = &context.options.peer_check {
        // Without both ends of the connection it cannot be identified. The
        // check reads the system's connection table and may list processes:
        // blocking work, done off the two threads that relay every tab's
        // connections. A check that fails to run admits nobody.
        let admitted = match client.local_addr() {
            Ok(local) => {
                let check = check.clone();
                tokio::task::spawn_blocking(move || check(peer, local))
                    .await
                    .unwrap_or(false)
            }
            Err(_) => false,
        };
        if !admitted {
            // This proxy is private to Velocity Browser.
            tracing::warn!(%peer, "gateway refused a client that is not this browser");
            respond(&mut client, 403, "forbidden_client", Audience::Engine).await;
            return;
        }
    }
    let head = tokio::time::timeout(
        context.options.head_timeout,
        read_head(&mut client, MAX_HEAD_BYTES),
    )
    .await;
    let (head_bytes, leftover) = match head {
        Ok(Ok(parts)) => parts,
        // Connections opened speculatively and never used end here.
        _ => return,
    };
    let (is_connect, authority) = match parse_request_head(&head_bytes) {
        Some(head) => (head.method == "CONNECT", head.target.to_string()),
        None => {
            respond(&mut client, 400, "bad_request", Audience::Page).await;
            return;
        }
    };
    // Release the handshake slot before long-lived tunnel relaying.
    drop(handshake_permit);
    if is_connect {
        match parse_authority(&authority) {
            Some(target) => handle_connect(client, target, leftover, context).await,
            None => respond(&mut client, 400, "bad_request", Audience::Engine).await,
        }
    } else {
        handle_plain(client, head_bytes, leftover, context).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::model::ProxyKind;
    use crate::{
        proxy::{
            config::ProxyMode,
            router::{Config, SwitchReason},
            rules::{compile, RuleAction, SiteRule},
            testkit::{self, HttpOrigin, MockProxy, OriginBehavior, ProxyBehavior},
            upstream::Credentials,
        },
        security::Secret,
    };
    use std::time::Instant;

    fn tls() -> TlsSettings {
        TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap()
    }

    fn upstream(
        id: i64,
        kind: ProxyKind,
        port: u16,
        credentials: Option<(&str, &str)>,
    ) -> Arc<Upstream> {
        Arc::new(Upstream {
            id,
            name: format!("proxy-{id}"),
            kind,
            host: "127.0.0.1".into(),
            port,
            credentials: credentials.map(|(u, p)| Credentials {
                username: u.into(),
                password: Secret::new(p),
            }),
            vless: None,
            hysteria2: None,
        })
    }

    fn config(mode: ProxyMode, proxies: Vec<Arc<Upstream>>) -> Config {
        let mut cfg = Config {
            mode,
            selected: proxies.first().map(|p| p.id),
            kill_switch: true,
            // Tests talk to loopback servers; the bypass would route them
            // around the proxies under test.
            bypass_local: false,
            order: proxies.iter().map(|p| p.id).collect(),
            proxies: proxies.into_iter().map(|p| (p.id, p)).collect(),
            ..Config::default()
        };
        cfg.failover.failure_threshold = 1;
        cfg
    }

    fn start(router: &Arc<Router>, scope: Scope) -> Gateway {
        let mut options = GatewayOptions::new(scope);
        options.connect = ConnectOptions {
            connect_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(5),
        };
        Gateway::serve(Gateway::bind(None).unwrap(), router.clone(), tls(), options).unwrap()
    }

    /// Sends raw bytes to the gateway and reads the answer head.
    async fn request(gateway: &Gateway, raw: &str) -> (TcpStream, String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", gateway.port()))
            .await
            .unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let (head, rest) = read_head(&mut stream, MAX_HEAD_BYTES).await.unwrap();
        (stream, String::from_utf8_lossy(&head).into_owned(), rest)
    }

    async fn connect(gateway: &Gateway, authority: &str) -> (TcpStream, String) {
        let (stream, head, rest) = request(
            gateway,
            &format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n"),
        )
        .await;
        // A successful CONNECT answer has no body; error answers do.
        assert!(rest.is_empty() || !head.starts_with("HTTP/1.1 200 "));
        (stream, head)
    }

    async fn read_all(mut stream: TcpStream, mut body: Vec<u8>) -> Vec<u8> {
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut body)).await;
        body
    }

    async fn echo_ok(stream: &mut TcpStream, message: &[u8]) {
        stream.write_all(message).await.unwrap();
        let mut reply = vec![0u8; message.len()];
        tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
            .await
            .expect("echo within time")
            .unwrap();
        assert_eq!(reply, message);
    }

    #[tokio::test]
    async fn connect_direct() {
        let echo = testkit::echo_server().await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        let (mut stream, head) = connect(&gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"through the gateway").await;
        assert_eq!(router.open_tunnel_count(), 1);
        drop(stream);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(router.open_tunnel_count(), 0);
        let traffic = router.traffic();
        assert_eq!(traffic[&Via::Direct].connections, 1);
        assert_eq!(traffic[&Via::Direct].bytes_up, 19);
        assert_eq!(traffic[&Via::Direct].bytes_down, 19);
    }

    #[tokio::test]
    async fn connect_through_an_http_proxy_adds_the_credentials_itself() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some(("alice".into(), "s3cret".into())),
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(
                1,
                ProxyKind::Http,
                proxy.port(),
                Some(("alice", "s3cret")),
            )],
        ));
        let gateway = start(&router, Scope::Default);
        // The browser side sends no credentials at all, and asks for a name
        // that only the proxy can resolve.
        let (mut stream, head) = connect(&gateway, "secret-site.invalid:443").await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"hello").await;
        let seen = proxy.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].target, "secret-site.invalid:443");
        assert_eq!(seen[0].authorization.as_deref(), Some("alice:s3cret"));
        // Nothing about the proxy's credentials came back to the client.
        assert!(!head.to_ascii_lowercase().contains("proxy-auth"));
    }

    #[tokio::test]
    async fn connect_through_socks5_resolves_names_remotely() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::socks5(ProxyBehavior {
            credentials: Some(("bob".into(), "pw".into())),
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(
                1,
                ProxyKind::Socks5,
                proxy.port(),
                Some(("bob", "pw")),
            )],
        ));
        let gateway = start(&router, Scope::Default);
        let (mut stream, head) = connect(&gateway, "Only-Via-Socks.INVALID:8443").await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"socks").await;
        assert_eq!(proxy.requests()[0].target, "only-via-socks.invalid:8443");
    }

    #[tokio::test]
    async fn large_transfers_arrive_intact() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior::default()).await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(1, ProxyKind::Http, proxy.port(), None)],
        ));
        let gateway = start(&router, Scope::Default);
        let (stream, _) = connect(&gateway, &format!("127.0.0.1:{}", echo.port())).await;
        let payload: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let (mut read, mut write) = stream.into_split();
        let sent = payload.clone();
        let writer = tokio::spawn(async move {
            write.write_all(&sent).await.unwrap();
            write
        });
        let mut received = vec![0u8; payload.len()];
        tokio::time::timeout(Duration::from_secs(20), read.read_exact(&mut received))
            .await
            .expect("transfer within time")
            .unwrap();
        assert!(received == payload, "payload corrupted in transit");
        drop(writer.await.unwrap());
        drop(read);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(router.traffic()[&Via::Proxy(1)].bytes_down, 2_000_000);
    }

    #[tokio::test]
    async fn plain_http_direct_is_forwarded_in_origin_form() {
        let origin = HttpOrigin::start(OriginBehavior::text("hello from origin")).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        let raw = format!(
            "GET http://user:pw@127.0.0.1:{port}/a/b?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Proxy-Connection: keep-alive\r\nProxy-Authorization: Basic c2VjcmV0OnNlY3JldA==\r\n\
             Connection: keep-alive, X-Hop\r\nX-Hop: 1\r\nX-Keep: 2\r\nAccept: */*\r\n\r\n",
            port = origin.port()
        );
        let (stream, head, rest) = request(&gateway, &raw).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert!(head.contains("Connection: close\r\n"), "{head}");
        let body = read_all(stream, rest).await;
        assert_eq!(body, b"hello from origin");

        let seen = origin.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            (seen[0].method.as_str(), seen[0].path.as_str()),
            ("GET", "/a/b?x=1")
        );
        assert_eq!(seen[0].header("connection"), Some("close"));
        assert_eq!(seen[0].header("x-keep"), Some("2"));
        assert_eq!(seen[0].header("accept"), Some("*/*"));
        // Nothing meant for a proxy reaches the site - in particular no
        // credentials - and hop-by-hop headers stop here.
        for name in [
            "proxy-authorization",
            "proxy-connection",
            "x-hop",
            "keep-alive",
        ] {
            assert_eq!(seen[0].header(name), None, "{name} leaked to the site");
        }
    }

    #[tokio::test]
    async fn plain_http_connection_is_closed_even_if_the_server_keeps_it_open() {
        let mut behavior = OriginBehavior::text("kept alive");
        behavior.keep_alive = true;
        let origin = HttpOrigin::start(behavior).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        let raw = format!(
            "GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
            port = origin.port()
        );
        let (mut stream, head, mut body) = request(&gateway, &raw).await;
        // The browser is told to close: it will not send a second request
        // (for another host) down a connection tied to this one.
        assert!(head.contains("Connection: close\r\n"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("keep-alive"));
        let mut chunk = [0u8; 64];
        while body.len() < 10 {
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0);
            body.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(body, b"kept alive");
        // The origin asked for nothing but saw the request mark the
        // connection as closing.
        assert_eq!(origin.requests()[0].header("connection"), Some("close"));
    }

    /// A server that answers one request with exactly `raw`, verbatim, then
    /// keeps the connection open without sending anything else.
    async fn raw_answer_server(raw: &'static [u8]) -> u16 {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer).await;
            let _ = stream.write_all(raw).await;
            // Left open on purpose: closing it would itself end the
            // browser's connection, which is not what either finding this
            // guards against relies on.
            std::future::pending::<()>().await;
        });
        port
    }

    #[tokio::test]
    async fn a_response_with_no_real_status_line_is_not_forwarded() {
        let port =
            raw_answer_server(b"NOT AN HTTP STATUS LINE AT ALL\r\nContent-Length: 0\r\n\r\n").await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        let raw =
            format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let (_s, head, _) = request(&gateway, &raw).await;
        // Never the raw head: a browser that saw it (with no Connection:
        // close of its own making) could keep the connection open for an
        // unrelated later request, which this gateway would then relay
        // straight to this same origin instead of routing it afresh.
        assert!(head.starts_with("HTTP/1.1 502 "), "{head}");
        assert!(!head.contains("NOT AN HTTP STATUS LINE"));
    }

    #[tokio::test]
    async fn eight_interim_responses_with_no_final_one_are_not_trusted() {
        let port = raw_answer_server(b"HTTP/1.1 100 Continue\r\n\r\n".repeat(8).leak()).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        let mut stream = TcpStream::connect(("127.0.0.1", gateway.port()))
            .await
            .unwrap();
        stream
            .write_all(
                format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        // All 9 heads (8 interim, then the error) can arrive in one read,
        // so - exactly like `down` itself - leftover bytes from one head
        // must carry over to the next instead of being read for again.
        let mut pending = Vec::new();
        // The 8 interim responses pass through as the origin sent them...
        for _ in 0..8 {
            let (head, rest) = read_head(
                &mut crate::proxy::upstream::Prefixed::new(
                    std::mem::take(&mut pending),
                    &mut stream,
                ),
                MAX_HEAD_BYTES,
            )
            .await
            .unwrap();
            assert!(
                String::from_utf8_lossy(&head).starts_with("HTTP/1.1 100 "),
                "{}",
                String::from_utf8_lossy(&head)
            );
            pending = rest;
        }
        // ...but an origin this unwilling to ever send a final one is not
        // one whose bytes should start being relayed to the browser as if
        // they were that final response's body, which is what fell out of
        // the loop used to do.
        let (head, _) = read_head(
            &mut crate::proxy::upstream::Prefixed::new(std::mem::take(&mut pending), &mut stream),
            MAX_HEAD_BYTES,
        )
        .await
        .unwrap();
        assert!(
            String::from_utf8_lossy(&head).starts_with("HTTP/1.1 502 "),
            "{}",
            String::from_utf8_lossy(&head)
        );
    }

    #[tokio::test]
    async fn plain_http_through_an_http_proxy_keeps_absolute_form() {
        let origin = HttpOrigin::start(OriginBehavior::text("via proxy")).await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some(("alice".into(), "pw".into())),
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(
                1,
                ProxyKind::Http,
                proxy.port(),
                Some(("alice", "pw")),
            )],
        ));
        let gateway = start(&router, Scope::Default);
        let (stream, head, rest) = request(
            &gateway,
            "GET http://plain.invalid/page HTTP/1.1\r\nHost: plain.invalid\r\n\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert_eq!(read_all(stream, rest).await, b"via proxy");
        let seen = proxy.requests();
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].target, "plain.invalid:80");
        assert_eq!(seen[0].authorization.as_deref(), Some("alice:pw"));
        // The site got the request without the proxy's credentials.
        assert_eq!(origin.requests()[0].header("proxy-authorization"), None);
        assert_eq!(origin.requests()[0].path, "/page");
    }

    #[tokio::test]
    async fn plain_http_through_socks5() {
        let origin = HttpOrigin::start(OriginBehavior::text("via socks")).await;
        let proxy = MockProxy::socks5(ProxyBehavior {
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(1, ProxyKind::Socks5, proxy.port(), None)],
        ));
        let gateway = start(&router, Scope::Default);
        let (stream, head, rest) = request(
            &gateway,
            "POST http://plain.invalid:8080/submit HTTP/1.1\r\nHost: plain.invalid:8080\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert_eq!(read_all(stream, rest).await, b"via socks");
        assert_eq!(proxy.requests()[0].target, "plain.invalid:8080");
        let seen = origin.requests();
        assert_eq!(
            (seen[0].method.as_str(), seen[0].path.as_str()),
            ("POST", "/submit")
        );
        assert_eq!(seen[0].header("host"), Some("plain.invalid:8080"));
    }

    #[tokio::test]
    async fn an_upstream_auth_challenge_is_not_passed_to_the_browser() {
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some(("alice".into(), "right".into())),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(
                1,
                ProxyKind::Http,
                proxy.port(),
                Some(("alice", "wrong")),
            )],
        ));
        let gateway = start(&router, Scope::Default);
        let (_stream, head, _) = request(
            &gateway,
            "GET http://plain.invalid/ HTTP/1.1\r\nHost: plain.invalid\r\n\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 502 "), "{head}");
        // The answer goes to a page: it names neither the reason nor the
        // proxy. The reason is in the router (asserted below).
        assert!(!head.contains("X-Velocity-Gateway"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("proxy-authenticate"));
        // The proxy is known to be unusable now.
        assert_eq!(router.status().down, vec![1]);
        assert_eq!(
            router.problem_for("plain.invalid").map(|p| p.code),
            Some("auth_failed".to_string())
        );
    }

    #[tokio::test]
    async fn kill_switch_refuses_instead_of_connecting_directly() {
        let origin = HttpOrigin::start(OriginBehavior::text("must not be reached")).await;
        let echo = testkit::echo_server().await;
        let (_reservation, dead) = testkit::closed_port();
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Fixed,
            vec![upstream(1, ProxyKind::Http, dead, None)],
        );
        cfg.failover.failure_threshold = 2;
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);

        let (_s, head, _) = request(
            &gateway,
            &format!(
                "GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                port = origin.port()
            ),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 503 "), "{head}");
        assert!(!head.contains("X-Velocity-Gateway"), "{head}");
        assert_eq!(
            router.problem_for("127.0.0.1").map(|problem| problem.code),
            Some("kill_switch".to_string())
        );
        let (_s, head) = connect(&gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 503 "), "{head}");
        // A tunnel request is answered to the engine alone and may say why.
        assert!(head.contains("X-Velocity-Gateway: kill_switch"), "{head}");

        // The site never saw a connection.
        assert!(origin.requests().is_empty());
        assert!(router.status().blocked);
        let problem = router.problem_for("127.0.0.1").unwrap();
        assert_eq!(problem.code, "kill_switch");
    }

    #[tokio::test]
    async fn without_kill_switch_the_gateway_falls_back_to_direct() {
        let origin = HttpOrigin::start(OriginBehavior::text("direct fallback")).await;
        let (_reservation, dead) = testkit::closed_port();
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Fixed,
            vec![upstream(1, ProxyKind::Http, dead, None)],
        );
        cfg.kill_switch = false;
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);
        let (stream, head, rest) = request(
            &gateway,
            &format!(
                "GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                port = origin.port()
            ),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert_eq!(read_all(stream, rest).await, b"direct fallback");
        assert!(router.status().direct_fallback);
    }

    #[tokio::test]
    async fn stale_gateway_auth_failure_cannot_disable_a_renewed_proxy() {
        for forward in [false, true] {
            let old = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let new = MockProxy::http(ProxyBehavior::default()).await;
            let router = Router::new();
            let install = |port| {
                router.configure(config(
                    ProxyMode::Fixed,
                    vec![upstream(1, ProxyKind::Http, port, None)],
                ))
            };
            install(old.local_addr().unwrap().port());
            let gateway = start(&router, Scope::Default);
            let renew = async {
                let (mut client, _) = old.accept().await.unwrap();
                read_head(&mut client, MAX_HEAD_BYTES).await.unwrap();
                // Keep the profile ID (as a subscription update does) but
                // replace the connection before its old request completes.
                install(new.port());
                client
                    .write_all(
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
                    )
                    .await
                    .unwrap();
            };
            let echo = testkit::echo_server().await;
            let target = format!("127.0.0.1:{}", echo.port());
            let raw = if forward {
                "GET http://example.invalid/ HTTP/1.1\r\nHost: example.invalid\r\n\r\n".to_string()
            } else {
                format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n")
            };
            let (_, (_, head, _)) = tokio::join!(renew, request(&gateway, &raw));
            let status = router.status();
            assert!(
                status.down.is_empty(),
                "old response blocked new endpoint, forward={forward}"
            );
            assert_eq!(status.current, Some(1));
            assert!(!status.direct_fallback);
            assert_eq!(head.starts_with("HTTP/1.1 200 "), !forward, "{head}");
            let (mut conn, head) = connect(&gateway, &target).await;
            assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
            echo_ok(&mut conn, b"renewed").await;
            assert_eq!(new.requests().len(), if forward { 1 } else { 2 });
        }
    }

    #[tokio::test]
    async fn failover_happens_within_the_same_request() {
        let echo = testkit::echo_server().await;
        let (_reservation, dead) = testkit::closed_port();
        let backup = MockProxy::http(ProxyBehavior::default()).await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Fixed,
            vec![
                upstream(1, ProxyKind::Http, dead, None),
                upstream(2, ProxyKind::Http, backup.port(), None),
            ],
        );
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 2;
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);

        let (mut stream, head) = connect(&gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"survived").await;
        let status = router.status();
        assert_eq!(status.current, Some(2));
        assert!(status.failed_over);
        assert_eq!(status.down, vec![1]);
        assert_eq!(backup.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_dead_destination_does_not_trigger_failover() {
        let (_reservation, dead_site) = testkit::closed_port();
        let proxy = MockProxy::http(ProxyBehavior::default()).await;
        let backup = MockProxy::http(ProxyBehavior::default()).await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Fixed,
            vec![
                upstream(1, ProxyKind::Http, proxy.port(), None),
                upstream(2, ProxyKind::Http, backup.port(), None),
            ],
        );
        cfg.failover.backups = vec![2];
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);
        for _ in 0..3 {
            let (_s, head) = connect(&gateway, &format!("127.0.0.1:{dead_site}")).await;
            assert!(head.starts_with("HTTP/1.1 502 "), "{head}");
            assert!(
                head.contains("X-Velocity-Gateway: target_unreachable"),
                "{head}"
            );
        }
        assert_eq!(router.status().current, Some(1));
        assert!(router.status().down.is_empty());
        assert!(backup.requests().is_empty());
    }

    #[tokio::test]
    async fn gemini_page_and_rpc_use_the_same_connect_proxy_in_direct_mode() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Direct,
            vec![upstream(1, ProxyKind::Http, proxy.port(), None)],
        );
        cfg.rules = compile(&[SiteRule {
            id: 1,
            position: 1,
            pattern: "gemini.google.com".into(),
            action: RuleAction::Proxy,
            proxy_id: Some(1),
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        }]);
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);
        for (i, host) in [
            "gemini.google.com",
            "geminiweb-pa.clients6.google.com",
            "gemini.gstatic.com",
        ]
        .iter()
        .enumerate()
        {
            // Keep this test local even if a future regression would route directly.
            assert_eq!(
                router.decide(Scope::Default, host).via(),
                Some(Via::Proxy(1))
            );
            let target = format!("{host}:443");
            let (mut stream, head) = connect(&gateway, &target).await;
            assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
            echo_ok(&mut stream, b"local echo").await;
            assert_eq!(proxy.requests()[i].target, target);
        }
    }

    #[tokio::test]
    async fn rules_route_block_and_bypass() {
        let echo = testkit::echo_server().await;
        let proxy = MockProxy::http(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Direct,
            vec![upstream(1, ProxyKind::Http, proxy.port(), None)],
        );
        let rule = |id, pattern: &str, action, proxy_id| SiteRule {
            id,
            position: id,
            pattern: pattern.into(),
            action,
            proxy_id,
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        };
        cfg.rules = compile(&[
            rule(1, "proxied.invalid", RuleAction::Proxy, Some(1)),
            rule(2, "*.blocked.invalid", RuleAction::Block, None),
        ]);
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);

        // Subdomains of a proxied site go through the proxy ...
        let (mut stream, head) = connect(&gateway, "ws.api.proxied.invalid:443").await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"ruled").await;
        assert_eq!(proxy.requests()[0].target, "ws.api.proxied.invalid:443");
        // ... blocked hosts are refused ...
        let (_s, head) = connect(&gateway, "ads.blocked.invalid:443").await;
        assert!(head.starts_with("HTTP/1.1 403 "), "{head}");
        assert!(
            head.contains("X-Velocity-Gateway: blocked_by_rule"),
            "{head}"
        );
        // ... and everything else follows the mode (direct here).
        let (mut stream, head) = connect(&gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"direct").await;
        assert_eq!(proxy.requests().len(), 1);
    }

    #[tokio::test]
    async fn pool_rule_tries_the_next_member_before_the_health_threshold() {
        let echo = testkit::echo_server().await;
        let (_reservation, dead) = testkit::closed_port();
        let backup = MockProxy::http(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let separate = MockProxy::http(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Direct,
            vec![
                upstream(1, ProxyKind::Http, dead, None),
                upstream(2, ProxyKind::Http, backup.port(), None),
                upstream(3, ProxyKind::Http, separate.port(), None),
            ],
        );
        cfg.failover.failure_threshold = 3;
        cfg.rules = compile(&[SiteRule {
            id: 1,
            position: 1,
            pattern: "127.0.0.1".into(),
            action: RuleAction::Proxy,
            proxy_id: None,
            proxy_pool: Some(crate::proxy::rules::RulePool {
                subscription_id: 1,
                code: "pool:ai".into(),
            }),
            enabled: true,
            note: String::new(),
        }]);
        cfg.rule_pools.insert(1, Arc::from([1, 2]));
        router.configure(cfg.clone());
        let gateway = start(&router, Scope::Default);

        // A direct connection really would work, so we can detect a leak.
        let destination = format!("127.0.0.1:{}", echo.port());
        let (mut stream, head) = connect(&gateway, &destination).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"backup member").await;
        assert_eq!(backup.requests().len(), 1);
        assert!(router.status().down.is_empty());
        assert!(separate.requests().is_empty());

        // The group loses the backup. No direct or other-group fallback.
        cfg.rule_pools.insert(1, Arc::from([1]));
        router.configure(cfg);
        let (_s, head) = connect(&gateway, &destination).await;
        assert!(head.starts_with("HTTP/1.1 503 "), "{head}");
        assert!(head.contains("X-Velocity-Gateway: rule_proxy_unavailable"));
        assert_eq!(backup.requests().len(), 1);
        assert!(separate.requests().is_empty());
    }

    #[tokio::test]
    async fn a_pinned_gateway_uses_only_its_proxy() {
        let echo = testkit::echo_server().await;
        let default_proxy = MockProxy::http(ProxyBehavior::default()).await;
        let tab_proxy = MockProxy::socks5(ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![
                upstream(1, ProxyKind::Http, default_proxy.port(), None),
                upstream(2, ProxyKind::Socks5, tab_proxy.port(), None),
            ],
        ));
        let default_gateway = start(&router, Scope::Default);
        let tab_gateway = start(&router, Scope::Pinned(2));

        let (mut stream, head) = connect(&tab_gateway, "tab.invalid:443").await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"tab").await;
        let (mut stream, head) =
            connect(&default_gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut stream, b"default").await;

        // Each gateway used its own proxy and only that one.
        assert_eq!(tab_proxy.requests().len(), 1);
        assert_eq!(tab_proxy.requests()[0].target, "tab.invalid:443");
        assert_eq!(default_proxy.requests().len(), 1);

        // The tab's proxy dies: its gateway refuses, it never goes direct
        // and never borrows the default proxy.
        tab_proxy.stop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (_s, head) = connect(&tab_gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 502 "), "{head}");
        assert_eq!(default_proxy.requests().len(), 1);
    }

    #[tokio::test]
    async fn rotation_moves_new_connections_and_retires_idle_ones() {
        let echo = testkit::echo_server().await;
        let behavior = || ProxyBehavior {
            map_all_to: Some(echo.port()),
            ..ProxyBehavior::default()
        };
        let first = MockProxy::http(behavior()).await;
        let second = MockProxy::http(behavior()).await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Rotation,
            vec![
                upstream(1, ProxyKind::Http, first.port(), None),
                upstream(2, ProxyKind::Http, second.port(), None),
            ],
        );
        cfg.selected = None;
        router.configure(cfg);
        let gateway = start(&router, Scope::Default);
        let _reaper = spawn_reaper(router.clone(), Duration::from_millis(300));

        let (mut idle, _) = connect(&gateway, "idle.invalid:443").await;
        let (mut busy, _) = connect(&gateway, "busy.invalid:443").await;
        echo_ok(&mut idle, b"a").await;
        echo_ok(&mut busy, b"b").await;
        assert_eq!(first.requests().len(), 2);

        assert_eq!(router.rotate(SwitchReason::Manual), Some(2));
        // The transfer in progress is not interrupted by the rotation ...
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(1200) {
            echo_ok(&mut busy, b"still going").await;
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        // ... while the idle connection has been closed in the meantime.
        let mut probe = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(2), idle.read(&mut probe))
            .await
            .expect("the idle connection is closed");
        assert!(matches!(closed, Ok(0) | Err(_)));
        // New connections use the new proxy.
        let (mut fresh, head) = connect(&gateway, "fresh.invalid:443").await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        echo_ok(&mut fresh, b"c").await;
        assert_eq!(second.requests().len(), 1);
        assert_eq!(second.requests()[0].target, "fresh.invalid:443");
        // Once the busy connection falls idle it is retired too.
        let closed = tokio::time::timeout(Duration::from_secs(3), busy.read(&mut probe))
            .await
            .expect("retired once idle");
        assert!(matches!(closed, Ok(0) | Err(_)));
    }

    #[tokio::test]
    async fn malformed_and_non_proxy_requests_are_rejected() {
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        for raw in [
            // Not a proxy request (what a web page could make another
            // browser send to this port).
            "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            "GET /secret HTTP/1.1\r\nHost: evil.example\r\n\r\n",
            "GET https://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
            "GET ftp://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
            "CONNECT example.com HTTP/1.1\r\n\r\n",
            "CONNECT example.com:0 HTTP/1.1\r\n\r\n",
            "CONNECT exa mple.com:443 HTTP/1.1\r\n\r\n",
            "CONNECT example.com:443 HTTP/2\r\n\r\n",
            "GET http://example.com/ HTTP/1.1\r\nBroken header\r\n\r\n",
            "GET http://example.com/ HTTP/1.1\r\nX: 1\r\n folded\r\n\r\n",
            "GET http://example.com/ HTTP/1.1\r\nX: a\rb\r\n\r\n",
            "G\u{e9}T http://example.com/ HTTP/1.1\r\n\r\n",
        ] {
            let (_s, head, _) = request(&gateway, raw).await;
            assert!(head.starts_with("HTTP/1.1 400 "), "{raw:?} -> {head}");
        }
        assert_eq!(router.open_tunnel_count(), 0);
    }

    #[tokio::test]
    async fn the_peer_check_can_refuse_clients() {
        let echo = testkit::echo_server().await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let mut options = GatewayOptions::new(Scope::Default);
        options.peer_check = Some(Arc::new(|_peer, _local| false));
        let gateway =
            Gateway::serve(Gateway::bind(None).unwrap(), router.clone(), tls(), options).unwrap();
        let (_s, head) = connect(&gateway, &format!("127.0.0.1:{}", echo.port())).await;
        assert!(head.starts_with("HTTP/1.1 403 "), "{head}");
        assert!(head.contains("X-Velocity-Gateway: forbidden_client"));
    }

    #[tokio::test]
    async fn trace_never_reaches_the_proxy() {
        // The next hop would send the request back as it received it - with
        // the credentials the gateway adds on the way.
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some(("alice".into(), "secret".into())),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        router.configure(config(
            ProxyMode::Fixed,
            vec![upstream(
                1,
                ProxyKind::Http,
                proxy.port(),
                Some(("alice", "secret")),
            )],
        ));
        let gateway = start(&router, Scope::Default);
        let (_stream, head, body) = request(
            &gateway,
            "TRACE http://plain.invalid/ HTTP/1.1\r\nHost: plain.invalid\r\nMax-Forwards: 0\r\n\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 405 "), "{head}");
        let body = String::from_utf8_lossy(&read_all(_stream, body).await).into_owned();
        assert!(!body.contains("Basic") && !head.contains("Basic"));
        assert!(proxy.requests().is_empty(), "{:?}", proxy.requests());
    }

    #[tokio::test]
    async fn a_request_that_disowns_its_own_framing_is_not_forwarded() {
        let origin = HttpOrigin::start(OriginBehavior::text("must not be reached")).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let gateway = start(&router, Scope::Default);
        for extra in [
            "Content-Length: 5\r\nConnection: content-length\r\n",
            "Transfer-Encoding: chunked\r\nConnection: Transfer-Encoding\r\n",
            "Content-Length: 5\r\nConnection: keep-alive, Host\r\n",
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
            "Content-Length: 5\r\nContent-Length: 50\r\n",
        ] {
            let raw = format!(
                "POST http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\nhello",
                port = origin.port()
            );
            let (_s, head, _) = request(&gateway, &raw).await;
            assert!(head.starts_with("HTTP/1.1 400 "), "{extra:?} -> {head}");
        }
        assert!(origin.requests().is_empty());
    }

    /// A server that accepts a request and never answers. Reports whether
    /// the other side hung up within `patience`.
    async fn silent_server(patience: Duration) -> (u16, tokio::sync::oneshot::Receiver<bool>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = [0u8; 2048];
            // The request itself...
            let _ = stream.read(&mut buffer).await;
            // ...and then silence, until the gateway gives up on us.
            let hung_up = matches!(
                tokio::time::timeout(patience, stream.read(&mut buffer)).await,
                Ok(Ok(0)) | Ok(Err(_))
            );
            let _ = tx.send(hung_up);
        });
        (port, rx)
    }

    #[tokio::test]
    async fn an_unanswered_request_ends_with_its_time() {
        let (port, hung_up) = silent_server(Duration::from_secs(5)).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let mut options = GatewayOptions::new(Scope::Default);
        options.answer_timeout = Duration::from_millis(300);
        let gateway =
            Gateway::serve(Gateway::bind(None).unwrap(), router.clone(), tls(), options).unwrap();
        let started = std::time::Instant::now();
        let (_s, head, _) = request(
            &gateway,
            &format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 504 "), "{head}");
        assert!(started.elapsed() < Duration::from_secs(4));
        // The connection to the server is not kept either.
        assert!(hung_up.await.unwrap(), "the gateway kept the connection");
    }

    #[tokio::test]
    async fn a_plain_http_proxy_timeout_reports_fault_and_fails_over() {
        let (silent_port, _silent) = silent_server(Duration::from_secs(5)).await;
        let origin = HttpOrigin::start(OriginBehavior::text("from backup")).await;
        let backup = MockProxy::http(ProxyBehavior {
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        let router = Router::new();
        let mut cfg = config(
            ProxyMode::Fixed,
            vec![
                upstream(1, ProxyKind::Http, silent_port, None),
                upstream(2, ProxyKind::Http, backup.port(), None),
            ],
        );
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        let mut options = GatewayOptions::new(Scope::Default);
        options.answer_timeout = Duration::from_millis(200);
        let gateway =
            Gateway::serve(Gateway::bind(None).unwrap(), router.clone(), tls(), options).unwrap();
        let (stream, head, rest) = request(
            &gateway,
            "GET http://site.invalid/ HTTP/1.1\r\nHost: site.invalid\r\n\r\n",
        )
        .await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert_eq!(read_all(stream, rest).await, b"from backup");
        assert!(router.status().down.contains(&1));
    }

    /// A `POST` - or anything else with a body - is not replayable, so it
    /// never goes through `await_first_head`'s wait at all: its head is
    /// read by the loop further down instead, which needs its own bound.
    /// Unlike the GET case above, the tunnel is already open by this
    /// point (a non-replayable request commits to it right away), so the
    /// upstream connection itself is not dropped on the spot - the pump
    /// the other way keeps it a while longer for whatever the browser
    /// sends next (`LINGER`), same as it would once a real answer came
    /// back. Only the promptness of the answer to the browser is this
    /// bound's job, and only that is asserted here.
    #[tokio::test]
    async fn an_unanswered_post_is_bounded_the_same_way_as_a_get() {
        let (port, _silent) = silent_server(Duration::from_secs(5)).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let mut options = GatewayOptions::new(Scope::Default);
        options.answer_timeout = Duration::from_millis(300);
        let gateway =
            Gateway::serve(Gateway::bind(None).unwrap(), router.clone(), tls(), options).unwrap();
        let started = std::time::Instant::now();
        let raw = format!(
            "POST http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 4\r\n\r\ntest"
        );
        // Guarded by an outer timeout of its own: were this bound ever
        // lost again, the test must fail quickly, not hang the suite.
        let (_s, head, _) = tokio::time::timeout(Duration::from_secs(2), request(&gateway, &raw))
            .await
            .expect("the gateway never answered the POST in time");
        assert!(head.starts_with("HTTP/1.1 504 "), "{head}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn an_unanswered_request_ends_with_its_client() {
        let (port, hung_up) = silent_server(Duration::from_secs(5)).await;
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        // Plenty of time: it is the browser going away that ends this.
        let gateway = start(&router, Scope::Default);
        let mut stream = TcpStream::connect(("127.0.0.1", gateway.port()))
            .await
            .unwrap();
        stream
            .write_all(
                format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(stream);
        assert!(
            hung_up.await.unwrap(),
            "the gateway went on waiting for an answer nobody wants"
        );
    }

    #[tokio::test]
    async fn slow_clients_are_dropped() {
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let mut options = GatewayOptions::new(Scope::Default);
        options.head_timeout = Duration::from_millis(200);
        let gateway =
            Gateway::serve(Gateway::bind(None).unwrap(), router.clone(), tls(), options).unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", gateway.port()))
            .await
            .unwrap();
        stream
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\n")
            .await
            .unwrap();
        let mut buffer = [0u8; 16];
        let read = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buffer))
            .await
            .expect("closed after the head timeout");
        assert!(matches!(read, Ok(0) | Err(_)));
    }

    #[test]
    fn bind_prefers_the_requested_port() {
        let any = Gateway::bind(None).unwrap();
        let taken = any.local_addr().unwrap().port();
        assert!(any.local_addr().unwrap().ip().is_loopback());
        // The port is in use: another one is chosen instead of failing.
        let other = Gateway::bind(Some(taken)).unwrap();
        assert_ne!(other.local_addr().unwrap().port(), taken);
        drop(any);
        let again = Gateway::bind(Some(taken)).unwrap();
        assert_eq!(again.local_addr().unwrap().port(), taken);
    }

    #[test]
    fn head_parsing() {
        let head = parse_request_head(
            b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\nX-Test:  padded \r\n\r\n",
        )
        .unwrap();
        assert_eq!((head.method, head.target), ("CONNECT", "example.com:443"));
        assert_eq!(header_value(&head, "x-test"), Some(&b"padded"[..]));
        assert_eq!(header_value(&head, "missing"), None);

        assert_eq!(
            parse_authority("example.com:443"),
            Some(Target::new("example.com", 443))
        );
        assert_eq!(
            parse_authority("[2001:db8::1]:8443"),
            Some(Target::new("2001:db8::1", 8443))
        );
        assert_eq!(
            parse_authority("EXAMPLE.com.:80"),
            Some(Target::new("example.com", 80))
        );
        for bad in [
            "example.com",
            ":443",
            "example.com:x",
            "a b:1",
            "[::1:443",
            "ex/ample:443",
        ] {
            assert_eq!(parse_authority(bad), None, "{bad}");
        }
    }

    #[test]
    fn answers_to_pages_say_nothing_and_answers_to_the_engine_carry_no_document() {
        // A page (and any script of its site) reads the whole answer to a
        // plain-HTTP request. It is the same text whatever went wrong.
        let texts: Vec<String> = [
            (502, "auth_failed"),
            (503, "kill_switch"),
            (403, "blocked_by_rule"),
            (504, "timeout"),
            (502, "<script>alert(1)</script>"),
        ]
        .iter()
        .map(|(status, code)| {
            String::from_utf8(error_response(*status, code, Audience::Page)).unwrap()
        })
        .collect();
        for text in &texts {
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            assert_eq!(body, PAGE_ERROR_BODY);
            assert!(!head.contains("X-Velocity-Gateway"), "{head}");
            assert!(!text.contains("auth_failed") && !text.contains("kill_switch"));
            assert!(!text.contains("<script>"));
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(length, body.len());
        }
        // Apart from the status line the answers are identical.
        let tails: std::collections::HashSet<&str> = texts
            .iter()
            .map(|text| text.split_once("\r\n").unwrap().1)
            .collect();
        assert_eq!(tails.len(), 1);
        assert!(!PAGE_ERROR_BODY.contains("<script"));

        // The answer to a CONNECT never reaches a page: it carries the code
        // for diagnostics, and no document at all.
        let engine =
            String::from_utf8(error_response(503, "kill_switch", Audience::Engine)).unwrap();
        assert!(engine.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(engine.contains("X-Velocity-Gateway: kill_switch\r\n"));
        assert!(engine.ends_with("Content-Length: 0\r\n\r\n"));
    }

    #[test]
    fn requests_that_cannot_be_forwarded_safely_are_named() {
        let check = |raw: &str| {
            let head = parse_request_head(raw.as_bytes()).expect("well-formed");
            check_forwardable(&head)
        };
        assert_eq!(
            check("GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nConnection: keep-alive, X-Hop\r\nX-Hop: 1\r\n\r\n"),
            Ok(())
        );
        assert_eq!(
            check("POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4\r\n\r\n"),
            Ok(())
        );
        assert_eq!(
            check("POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n"),
            Ok(())
        );
        // TRACE makes the next hop echo the request - credentials included.
        for method in ["TRACE", "trace", "TRACK"] {
            assert_eq!(
                check(&format!("{method} http://example.com/ HTTP/1.1\r\nHost: example.com\r\nMax-Forwards: 0\r\n\r\n")),
                Err((405, "method_not_allowed")),
                "{method}"
            );
        }
        // A request that asks the gateway to drop a header the next server
        // needs in order to read it the same way.
        for named in [
            "Content-Length",
            "transfer-encoding",
            "Host",
            "close, content-length",
            "Cookie",
            "Authorization",
        ] {
            assert_eq!(
                check(&format!(
                    "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4\r\nConnection: {named}\r\n\r\n"
                )),
                Err((400, "bad_request")),
                "{named}"
            );
        }
        // More than one way to tell where the request ends, or whom it is for.
        for raw in [
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4\r\nContent-Length: 40\r\n\r\n",
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: identity\r\n\r\n",
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4, 4\r\n\r\n",
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: +4\r\n\r\n",
            "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length:\r\n\r\n",
            "GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nHost: other.example\r\n\r\n",
        ] {
            assert_eq!(check(raw), Err((400, "bad_request")), "{raw:?}");
        }
    }

    #[test]
    fn response_heads_are_made_closing() {
        let rewritten = closing_response_head(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nCONNECTION: keep-alive\r\nkeep-alive: timeout=5\r\nProxy-Authenticate: Basic\r\nProxy-Connection: keep-alive\r\n\r\n",
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(rewritten).unwrap(),
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n"
        );
        assert!(closing_response_head(b"garbage\r\n\r\n").is_none());
    }

    #[test]
    fn parse_authority_rejects_unbracketed_ipv6_and_signed_ports() {
        assert_eq!(parse_authority("[::1]:443"), Some(Target::new("::1", 443)));
        assert_eq!(
            parse_authority("example.com:8443"),
            Some(Target::new("example.com", 8443))
        );
        assert_eq!(parse_authority("2001:db8::1"), None);
        assert_eq!(parse_authority("2001:db8::1:443"), None);
        assert_eq!(parse_authority("example.com:+443"), None);
        assert_eq!(parse_authority("example.com:0"), None);
        assert_eq!(parse_authority("[not::an::ip]:443"), None);
        assert_eq!(parse_authority("[example.com]:443"), None);
        assert_eq!(parse_authority("[2001:DB8::1.]:443"), None);
    }

    #[test]
    fn forwarded_request_strips_hop_and_connection_named_headers_preserving_upgrade() {
        let raw = b"GET http://example.com/ws HTTP/1.1\r\n\
            Upgrade: websocket\r\n\
            Connection: keep-alive, Upgrade, X-Secret-Hop\r\n\
            X-Secret-Hop: drop-me\r\n\
            Keep-Alive: timeout=5\r\n\
            Proxy-Authorization: Basic old\r\n\
            X-Keep: yes\r\n\r\n";
        let head = parse_request_head(raw).unwrap();
        let auth = crate::security::Secret::new("Basic new");
        let built =
            String::from_utf8(forwarded_request(&head, "/ws", "example.com", Some(&auth))).unwrap();
        assert!(built.starts_with("GET /ws HTTP/1.1\r\n"));
        assert!(built.contains("Upgrade: websocket\r\n"));
        assert!(built.contains("X-Keep: yes\r\n"));
        assert!(built.contains("Host: example.com\r\n"));
        assert!(built.contains("Proxy-Authorization: Basic new\r\n"));
        assert!(built.contains("Connection: Upgrade\r\n"));
        assert!(!built.contains("X-Secret-Hop"));
        assert!(!built.contains("Keep-Alive"));
        assert!(!built.contains("Basic old"));
    }

    struct FullReader {
        remaining: usize,
    }

    impl AsyncRead for FullReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            let take = self.remaining.min(buf.remaining());
            if take == 0 {
                return std::task::Poll::Ready(Ok(()));
            }
            buf.put_slice(&vec![0x5a; take]);
            self.remaining -= take;
            std::task::Poll::Ready(Ok(()))
        }
    }

    struct RecordingWriter {
        sizes: Arc<std::sync::Mutex<Vec<usize>>>,
        stalled: bool,
        fail_after_partial: bool,
        wrote_once: bool,
    }

    impl AsyncWrite for RecordingWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            if self.stalled {
                return std::task::Poll::Pending;
            }
            if self.fail_after_partial {
                if !self.wrote_once {
                    self.wrote_once = true;
                    let half = (buf.len() / 2).max(1);
                    self.sizes.lock().unwrap().push(half);
                    return std::task::Poll::Ready(Ok(half));
                }
                return std::task::Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe)));
            }
            self.sizes.lock().unwrap().push(buf.len());
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    struct PendingReader;

    impl AsyncRead for PendingReader {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Pending
        }
    }

    #[tokio::test]
    async fn pump_grows_buffer_to_64k_and_caps_it() {
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let guard = router.open_tunnel(Scope::Default, "bulk.example", Via::Direct);
        let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let reader = FullReader {
            remaining: (8 + 16 + 32 + 64 + 64) * 1024,
        };
        let writer = RecordingWriter {
            sizes: sizes.clone(),
            stalled: false,
            fail_after_partial: false,
            wrote_once: false,
        };
        let (peer_done, self_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        pump_with_timeouts(
            reader,
            writer,
            guard.shared(),
            down_counter,
            peer_done,
            self_done.clone(),
            Duration::from_millis(100),
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(
            *sizes.lock().unwrap(),
            vec![8192, 16384, 32768, 65536, 65536]
        );
        assert_eq!(
            guard.shared().bytes_down.load(Ordering::Relaxed),
            ((8 + 16 + 32 + 64 + 64) * 1024) as u64
        );
    }

    #[tokio::test]
    async fn pump_bounds_stalled_writes_partial_writes_and_linger() {
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));

        // Stalled writer times out within write_timeout and notifies self_done.
        let guard = router.open_tunnel(Scope::Default, "stall.example", Via::Direct);
        let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (peer_done, self_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let started = Instant::now();
        pump_with_timeouts(
            FullReader { remaining: 1024 },
            RecordingWriter {
                sizes: sizes.clone(),
                stalled: true,
                fail_after_partial: false,
                wrote_once: false,
            },
            guard.shared(),
            up_counter,
            peer_done,
            self_done,
            Duration::from_millis(50),
            Duration::from_millis(60),
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(guard.shared().bytes_up.load(Ordering::Relaxed), 0);

        // Partial write followed by error stops without replaying the chunk.
        let guard = router.open_tunnel(Scope::Default, "partial.example", Via::Direct);
        let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (peer_done, self_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        pump_with_timeouts(
            FullReader { remaining: 1024 },
            RecordingWriter {
                sizes: sizes.clone(),
                stalled: false,
                fail_after_partial: true,
                wrote_once: false,
            },
            guard.shared(),
            up_counter,
            peer_done,
            self_done,
            Duration::from_millis(50),
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(*sizes.lock().unwrap(), vec![512]);
        assert_eq!(guard.shared().bytes_up.load(Ordering::Relaxed), 0);

        // Linger timeout ends an idle half-closed direction promptly.
        let guard = router.open_tunnel(Scope::Default, "linger.example", Via::Direct);
        let (peer_done, self_done) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        peer_done.notify_one();
        let started = Instant::now();
        pump_with_timeouts(
            PendingReader,
            RecordingWriter {
                sizes: Arc::new(std::sync::Mutex::new(Vec::new())),
                stalled: false,
                fail_after_partial: false,
                wrote_once: false,
            },
            guard.shared(),
            down_counter,
            peer_done,
            self_done,
            Duration::from_millis(60),
            Duration::from_secs(1),
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn gateway_returns_503_busy_when_handshake_limit_is_full() {
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, vec![]));
        let context = Arc::new(Context {
            router,
            tls: tls(),
            options: GatewayOptions::new(Scope::Default),
            handshakes: Arc::new(tokio::sync::Semaphore::new(0)),
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            handle_client(stream, peer, context).await;
        });
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await
            .unwrap();
        let (head, _) = read_head(&mut client, MAX_HEAD_BYTES).await.unwrap();
        let text = String::from_utf8_lossy(&head);
        assert!(text.starts_with("HTTP/1.1 503 "), "{text}");
        assert!(text.contains("X-Velocity-Gateway: busy"), "{text}");
        server.await.unwrap();
    }

    #[test]
    fn split_lines_and_request_head_reject_ambiguous_syntax() {
        assert_eq!(split_lines(b"a\nb"), None);
        assert_eq!(split_lines(b"a\rb"), None);
        assert_eq!(split_lines(b"a\r\nb"), Some(vec![&b"a"[..], &b"b"[..]]));
        assert!(parse_request_head(b"GET http://example.com/ HTTP/1.0\r\n\r\n").is_some());
        assert!(parse_request_head(b"GET http://example.com/  HTTP/1.1\r\n\r\n").is_none());
        assert!(
            parse_request_head(b"GET http://example.com/ HTTP/1.1\r\nBad Name: 1\r\n\r\n")
                .is_none()
        );
        assert!(parse_request_head(b"GET http://example.com/ HTTP/1.1\r\n: val\r\n\r\n").is_none());
        assert!(closing_response_head(b"HTTP/1.0 200 OK\r\nX-NoColon\r\n\r\n").is_some());
        for hdr in [
            "expect",
            "te",
            "trailer",
            "upgrade-insecure-requests",
            "content-type",
            "content-encoding",
        ] {
            let raw = format!(
                "GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nConnection: {hdr}\r\n\r\n"
            );
            let head = parse_request_head(raw.as_bytes()).unwrap();
            assert_eq!(check_forwardable(&head), Err((400, "bad_request")), "{hdr}");
        }
    }
}
