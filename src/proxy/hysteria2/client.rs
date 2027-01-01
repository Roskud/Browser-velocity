//! The connection to a Hysteria 2 server.
//!
//! One QUIC connection to the server carries every TCP connection made
//! through it: each is a bidirectional stream. The connection is made, and
//! the password proved, once; it is then kept for as long as it lives, and a
//! new one is made only after it has closed (the server closed it, or the
//! network dropped it).

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, Instant},
};

use bytes::Bytes;
use http::{header::HeaderValue, Method, Request};
use quinn::crypto::rustls::QuicClientConfig;
use tokio::sync::watch;

use super::{
    frame::{self, Answer},
    link::{Hysteria2Config, Verification},
};
use crate::proxy::{
    certs,
    model::unbracket_host,
    upstream::{BoxIo, ConnectError, ConnectOptions, FailureKind, Target, Timings, TlsSettings},
};

/// The status the server answers the password with when it is accepted.
const AUTH_OK: u16 = 233;
/// The padding of the authentication request, in bytes.
const AUTH_PADDING: (usize, usize) = (256, 2048);
/// Pings keep an active connection (and the NAT on the way to it) open.
const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// A connection that hears nothing for this long is closed.
const IDLE: Duration = Duration::from_secs(60);
/// Cached sessions not used for this long are closed and evicted so unused
/// profiles do not leak QUIC connections and UDP sockets forever despite
/// `KEEP_ALIVE` pings.
const SESSION_IDLE_EVICT: Duration = Duration::from_secs(120);
/// Delay before racing the next resolved server address (Happy Eyeballs).
const ATTEMPT_STAGGER: Duration = Duration::from_millis(250);

/// A connection that has proved the password, and what keeps it authenticated.
struct Session {
    /// Kept so that the UDP socket lives as long as the connection.
    _endpoint: quinn::Endpoint,
    // Dropping a cancelled dial or evicted session aborts its HTTP/3 driver.
    _driver: tokio::task::JoinSet<()>,
    connection: quinn::Connection,
    /// The HTTP/3 side of the connection. Kept so that the HTTP/3 layer does
    /// not close the connection once the authentication request is answered.
    _requests: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    activity: Arc<StdMutex<Instant>>,
    answer_timeouts: Arc<std::sync::atomic::AtomicU32>,
    network: watch::Receiver<()>,
}

fn network_changes() -> &'static watch::Sender<()> {
    static CHANGES: OnceLock<watch::Sender<()>> = OnceLock::new();
    CHANGES.get_or_init(|| watch::channel(()).0)
}

impl Session {
    fn reusable(&self, now: Instant) -> bool {
        self.connection.close_reason().is_none()
            && !self.network.has_changed().unwrap_or(true)
            && (Arc::strong_count(&self.activity) > 1
                || now.saturating_duration_since(
                    *self.activity.lock().unwrap_or_else(|e| e.into_inner()),
                ) < SESSION_IDLE_EVICT)
    }

    fn lease(&self) -> StreamLease {
        StreamLease {
            connection: self.connection.clone(),
            activity: self.activity.clone(),
            answer_timeouts: self.answer_timeouts.clone(),
        }
    }

    fn close(&self, reason: &[u8]) {
        self.connection.close(0u32.into(), reason);
        self._endpoint.close(0u32.into(), reason);
    }
}

// Quic streams outlive the dial future. Keep a lease until the joined
// reader/writer is dropped, including cancellation during the handshake.
#[derive(Clone)]
struct StreamLease {
    connection: quinn::Connection,
    activity: Arc<StdMutex<Instant>>,
    answer_timeouts: Arc<std::sync::atomic::AtomicU32>,
}

impl Drop for StreamLease {
    fn drop(&mut self) {
        *self.activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }
}

struct LeasedReader {
    recv: quinn::RecvStream,
    _lease: StreamLease,
}

impl tokio::io::AsyncRead for LeasedReader {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        tokio::io::AsyncRead::poll_read(std::pin::Pin::new(&mut self.get_mut().recv), cx, buf)
    }
}

type DialOutcome = Result<StreamLease, ConnectError>;

struct Dialing {
    id: u64,
    rx: watch::Receiver<Option<DialOutcome>>,
}

#[derive(Default)]
struct SlotState {
    session: Option<Session>,
    dialing: Option<Dialing>,
    next_dial_id: u64,
}

type Slot = Arc<StdMutex<SlotState>>;

struct DialGuard {
    slot: Slot,
    id: u64,
    armed: bool,
}

impl Drop for DialGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.dialing.as_ref().is_some_and(|d| d.id == self.id) {
            state.dialing = None;
        }
    }
}

/// Removes server slots that have no active caller, no dial in flight, and
/// either no session, an already-closed QUIC connection, or a session idle
/// longer than [`SESSION_IDLE_EVICT`].
fn prune_idle_slots(slots: &mut HashMap<Hysteria2Config, Slot>) {
    let now = Instant::now();
    slots.retain(|_, slot| {
        if Arc::strong_count(slot) > 1 {
            return true;
        }
        let Ok(mut state) = slot.try_lock() else {
            return true;
        };
        if state.dialing.is_some() {
            return true;
        }
        let keep = state
            .session
            .as_ref()
            .is_some_and(|session| session.reusable(now));
        if !keep {
            if let Some(session) = state.session.take() {
                session.close(b"idle");
            }
        }
        keep
    });
}

fn slot_key(config: &Hysteria2Config) -> Hysteria2Config {
    // The name is for listing only: it does not change the connection.
    let mut key = config.clone();
    key.name.clear();
    key
}

fn slots_table() -> &'static StdMutex<HashMap<Hysteria2Config, Slot>> {
    static SLOTS: OnceLock<StdMutex<HashMap<Hysteria2Config, Slot>>> = OnceLock::new();
    SLOTS.get_or_init(Default::default)
}

pub(crate) fn reap_idle() {
    if let Ok(mut slots) = slots_table().try_lock() {
        prune_idle_slots(&mut slots);
    }
}

pub(crate) fn has_slots() -> bool {
    !slots_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty()
}

/// Closes and removes cached QUIC sessions whose configs are no longer active
/// (deleted, disabled, or replaced by subscription update), plus any stale
/// idle sessions.
pub fn evict_unused(active: &[Arc<Hysteria2Config>]) {
    if !has_slots() {
        return;
    }
    let active: std::collections::HashSet<Hysteria2Config> =
        active.iter().map(|config| slot_key(config)).collect();
    let mut slots = slots_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    evict_unused_from(&mut slots, &active);
}

fn evict_unused_from(
    slots: &mut HashMap<Hysteria2Config, Slot>,
    active: &std::collections::HashSet<Hysteria2Config>,
) {
    slots.retain(|key, slot| {
        if active.contains(key) {
            return true;
        }
        if Arc::strong_count(slot) > 1 {
            return true;
        }
        let Ok(mut state) = slot.try_lock() else {
            return true;
        };
        if state.dialing.is_some() {
            return true;
        }
        if let Some(session) = state.session.take() {
            session.close(b"removed");
        }
        false
    });
    // Also prune any remaining active-but-closed/expired slots.
    prune_idle_slots(slots);
}

/// Closes all cached QUIC sessions (e.g., after sleep/wake or a network
/// change) and removes slots with no active caller or dial in flight.
/// Returns the number of cached sessions closed.
pub fn reset_all() -> usize {
    let mut slots = slots_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let closed = reset_all_from(&mut slots);
    network_changes().send_replace(());
    closed
}

fn reset_all_from(slots: &mut HashMap<Hysteria2Config, Slot>) -> usize {
    let mut closed = 0;
    slots.retain(|_, slot| {
        if let Ok(mut state) = slot.try_lock() {
            if let Some(session) = state.session.take() {
                session.close(b"network changed");
                closed += 1;
            }
            // Detach the old dial. Calls on the new network can immediately
            // coalesce again without accepting an answer from the old route.
            let had_dial = state.dialing.take().is_some();
            return Arc::strong_count(slot) > 1 || had_dial;
        }
        true
    });
    closed
}

/// The session slot of a server. Each server has its own: the connection to
/// one server does not wait for the connection to another.
fn slot(config: &Hysteria2Config) -> Slot {
    let key = slot_key(config);
    let mut slots = slots_table()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if slots.len() > 16 {
        prune_idle_slots(&mut slots);
    }
    slots.entry(key).or_default().clone()
}

/// Opens a TCP connection to `target` through the server.
///
/// The server's answer is read: a refusal in it is an error. Servers differ
/// in when they answer. One that connects to the destination first answers
/// after that, and reports a failure in its answer. The reference server
/// (Xray) answers at once and closes the stream if the destination cannot be
/// reached: that shows as the end of the stream, with no data in it.
pub async fn connect(
    config: &Hysteria2Config,
    target: &Target,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<(BoxIo, Timings), ConnectError> {
    let started = Instant::now();
    let request = frame::tcp_request(&address(target)).map_err(|err| {
        ConnectError::target(
            FailureKind::Protocol,
            format!("the destination cannot be asked for: {err}"),
        )
    })?;

    // A cached connection that died since it was last used (sleep/wake, Wi-Fi
    // switch, NAT timeout) is replaced once. QUIC can buffer `open_bi` +
    // `write_all` locally before noticing the peer is gone, so a transport
    // drop observed during `read_answer` on a reused session also retries once.
    let mut attempt = 0;
    let (connect, send, recv) = loop {
        let (lease, connect) = live_connection(config, tls, options).await?;
        let connection = &lease.connection;
        let reused = connect.is_zero();
        // One cached owner plus this stream. A target timeout must not
        // close a multiplexed connection still carrying other streams.
        let shared = || Arc::strong_count(&lease.activity) > 2;
        let opened =
            tokio::time::timeout(options.handshake_timeout, open_stream(connection, &request))
                .await
                .map_err(|_| {
                    ConnectError::proxy(
                        FailureKind::Timeout,
                        "opening a stream through the server took too long",
                    )
                })
                .and_then(|res| res);
        let (send, mut recv) = match opened {
            Ok(pair) => pair,
            Err(_)
                if attempt == 0 && reused && (!shared() || connection.close_reason().is_some()) =>
            {
                connection.close(0u32.into(), b"the stream could not be opened");
                attempt += 1;
                continue;
            }
            Err(err) => {
                if connection.close_reason().is_none()
                    && err.kind == FailureKind::Timeout
                    && !shared()
                {
                    connection.close(0u32.into(), b"stream open timed out");
                }
                return Err(err);
            }
        };

        let answer = tokio::time::timeout(options.handshake_timeout, frame::read_answer(&mut recv))
            .await
            .map_err(|_| {
                ConnectError::target(FailureKind::Timeout, "no answer through the server in time")
            })
            .and_then(|res| {
                res.map_err(|err| {
                    ConnectError::target(
                        FailureKind::Closed,
                        format!("the server's answer could not be read: {err}"),
                    )
                })
            });
        match answer {
            Ok(Answer::Connected) => {
                lease
                    .answer_timeouts
                    .store(0, std::sync::atomic::Ordering::Release);
                break (
                    connect,
                    send,
                    LeasedReader {
                        recv,
                        _lease: lease,
                    },
                );
            }
            Ok(Answer::Refused(message)) => {
                lease
                    .answer_timeouts
                    .store(0, std::sync::atomic::Ordering::Release);
                let message: String = message.chars().take(200).collect();
                return Err(ConnectError::target(
                    FailureKind::Unreachable,
                    format!("the server could not reach the destination: {message}"),
                ));
            }
            Err(err)
                if attempt == 0
                    && reused
                    && (connection.close_reason().is_some()
                        || (err.kind == FailureKind::Timeout
                            && (!shared()
                                || lease
                                    .answer_timeouts
                                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                                    + 1
                                    >= 2))) =>
            {
                if connection.close_reason().is_none() {
                    connection.close(0u32.into(), b"answer timed out");
                }
                attempt += 1;
                continue;
            }
            Err(err) => {
                if err.kind == FailureKind::Timeout && connection.close_reason().is_none() {
                    let count = lease
                        .answer_timeouts
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                        + 1;
                    if !shared() || count >= 2 {
                        connection.close(0u32.into(), b"answer timed out");
                        return Err(ConnectError::proxy(FailureKind::Timeout, err.detail));
                    }
                }
                return Err(err);
            }
        }
    };
    Ok((
        Box::new(tokio::io::join(recv, send)),
        Timings {
            connect,
            ready: started.elapsed(),
        },
    ))
}

/// `host:port` for the request, with the brackets an IPv6 address needs.
fn address(target: &Target) -> String {
    let host = target.host.trim_start_matches('[').trim_end_matches(']');
    if host.contains(':') {
        format!("[{host}]:{}", target.port)
    } else {
        format!("{host}:{}", target.port)
    }
}

/// The connection to `config`'s server: the one kept, or a new one. Also
/// how long it took to make a new one (zero when it was kept).
///
/// Concurrent callers share one dial attempt so an unreachable server fails
/// all of them in a single timeout instead of queueing them one after another.
async fn live_connection(
    config: &Hysteria2Config,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<(StreamLease, Duration), ConnectError> {
    let slot = slot(config);
    loop {
        let action = {
            let mut state = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(live) = state
                .session
                .as_ref()
                .filter(|live| live.reusable(Instant::now()))
            {
                return Ok((live.lease(), Duration::ZERO));
            }
            // Whatever was there has closed or expired: close and replace it.
            if let Some(old) = state.session.take() {
                old.close(b"expired");
            }
            if let Some(dialing) = &state.dialing {
                Ok(dialing.rx.clone())
            } else {
                state.next_dial_id = state.next_dial_id.wrapping_add(1);
                let id = state.next_dial_id;
                let (tx, rx) = watch::channel(None);
                state.dialing = Some(Dialing { id, rx });
                Err((id, tx))
            }
        };
        match action {
            Ok(mut rx) => loop {
                if let Some(outcome) = rx.borrow().as_ref() {
                    return match outcome {
                        Ok(connection) => Ok((connection.clone(), Duration::ZERO)),
                        Err(err) => Err(err.clone()),
                    };
                }
                if rx.changed().await.is_err() {
                    break;
                }
            },
            Err((id, tx)) => {
                let mut guard = DialGuard {
                    slot: slot.clone(),
                    id,
                    armed: true,
                };
                let started = Instant::now();
                let mut network = network_changes().subscribe();
                let outcome = tokio::select! {
                    biased;
                    _ = network.changed() => continue,
                    result = dial(config, tls, options) => result,
                };
                let mut state = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.armed = false;
                if state.dialing.as_ref().is_none_or(|d| d.id != id) {
                    drop(state);
                    if let Ok(fresh) = outcome {
                        fresh.close(b"network changed");
                    }
                    // Dropping tx wakes all waiters to join the replacement.
                    continue;
                }
                state.dialing = None;
                return match outcome {
                    Ok(fresh) => {
                        let connection = fresh.lease();
                        state.session = Some(fresh);
                        let _ = tx.send(Some(Ok(connection.clone())));
                        Ok((connection, started.elapsed()))
                    }
                    Err(err) => {
                        let _ = tx.send(Some(Err(err.clone())));
                        Err(err)
                    }
                };
            }
        }
    }
}

/// One bidirectional stream, with the request already sent on it.
async fn open_stream(
    connection: &quinn::Connection,
    request: &[u8],
) -> Result<(quinn::SendStream, quinn::RecvStream), ConnectError> {
    let (mut send, recv) = connection.open_bi().await.map_err(|err| {
        ConnectError::proxy(
            FailureKind::Closed,
            format!("the connection to the server was closed: {err}"),
        )
    })?;
    send.write_all(request).await.map_err(|err| {
        ConnectError::proxy(
            FailureKind::Closed,
            format!("the request could not be sent: {err}"),
        )
    })?;
    Ok((send, recv))
}

/// Closes an endpoint cleanly if a racing QUIC attempt is cancelled or fails.
struct EndpointGuard(Option<quinn::Endpoint>);

impl EndpointGuard {
    fn take(mut self) -> quinn::Endpoint {
        self.0.take().expect("endpoint guard taken once")
    }
}

impl Drop for EndpointGuard {
    fn drop(&mut self) {
        if let Some(endpoint) = self.0.take() {
            endpoint.close(0u32.into(), b"");
        }
    }
}

/// Races QUIC connections across resolved addresses with a short stagger
/// (Happy Eyeballs), closing any losing UDP endpoints immediately.
async fn connect_quic_first(
    addrs: Vec<SocketAddr>,
    client: quinn::ClientConfig,
    server_name: &str,
    timeout: Duration,
) -> Result<(quinn::Endpoint, quinn::Connection), ConnectError> {
    let server_name = server_name.to_string();
    let race = async move {
        let mut pending = addrs.into_iter();
        let mut attempts: tokio::task::JoinSet<
            Result<(quinn::Endpoint, quinn::Connection), ConnectError>,
        > = tokio::task::JoinSet::new();
        let mut last_error =
            ConnectError::proxy(FailureKind::Dns, "the server's address has no IP address");
        loop {
            if let Some(remote) = pending.next() {
                let client = client.clone();
                let name = server_name.clone();
                attempts.spawn(async move {
                    let bind = match remote {
                        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
                        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
                    };
                    let endpoint = quinn::Endpoint::client(bind).map_err(|err| {
                        ConnectError::proxy(
                            FailureKind::Io,
                            format!("the UDP socket could not be opened: {err}"),
                        )
                    })?;
                    let guard = EndpointGuard(Some(endpoint));
                    let connecting = guard
                        .0
                        .as_ref()
                        .expect("endpoint present")
                        .connect_with(client, remote, &name)
                        .map_err(|err| {
                            ConnectError::proxy(
                                FailureKind::Tls,
                                format!("the connection could not start: {err}"),
                            )
                        })?;
                    let connection = connecting.await.map_err(handshake_error)?;
                    Ok((guard.take(), connection))
                });
            } else if attempts.is_empty() {
                return Err(last_error);
            }
            let more = pending.len() > 0;
            tokio::select! {
                joined = attempts.join_next() => match joined {
                    Some(Ok(Ok(pair))) => {
                        attempts.abort_all();
                        return Ok(pair);
                    }
                    Some(Ok(Err(err))) => last_error = err,
                    Some(Err(_)) | None => {}
                },
                _ = tokio::time::sleep(ATTEMPT_STAGGER), if more => {}
            }
        }
    };
    tokio::time::timeout(timeout, race).await.map_err(|_| {
        ConnectError::proxy(FailureKind::Timeout, "the server did not answer in time")
    })?
}

/// Closes an endpoint and QUIC connection immediately if `dial()` is
/// cancelled while negotiating HTTP/3 authentication.
struct DialConnGuard(Option<(quinn::Endpoint, quinn::Connection)>);

impl DialConnGuard {
    fn take(mut self) -> (quinn::Endpoint, quinn::Connection) {
        self.0.take().expect("dial connection guard taken once")
    }
}

impl Drop for DialConnGuard {
    fn drop(&mut self) {
        if let Some((endpoint, connection)) = self.0.take() {
            connection.close(0u32.into(), b"cancelled");
            endpoint.close(0u32.into(), b"");
        }
    }
}

/// Makes a QUIC connection to the server and proves the password on it.
async fn dial(
    config: &Hysteria2Config,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<Session, ConnectError> {
    let remotes = tokio::time::timeout(options.connect_timeout, resolve(&config.host, config.port))
        .await
        .map_err(|_| {
            ConnectError::proxy(
                FailureKind::Timeout,
                "the server's address took too long to look up",
            )
        })??;
    let client = client_config(config, tls)?;
    let (endpoint, connection) = connect_quic_first(
        remotes,
        client,
        &config.server_name,
        options.connect_timeout,
    )
    .await?;
    let h3_connection = connection.clone();
    let guard = DialConnGuard(Some((endpoint, connection)));

    let mut tasks = tokio::task::JoinSet::new();
    let negotiate = async {
        let (mut driver, mut requests) = h3::client::new(h3_quinn::Connection::new(h3_connection))
            .await
            .map_err(|err| {
                ConnectError::proxy(
                    FailureKind::Protocol,
                    format!("HTTP/3 could not start: {err}"),
                )
            })?;
        // The HTTP/3 layer runs for as long as the connection does.
        tasks.spawn(async move {
            let _ = driver.wait_idle().await;
        });
        authenticate(&mut requests, &config.auth)
            .await
            .map(|()| requests)
    };

    match tokio::time::timeout(options.handshake_timeout, negotiate).await {
        Ok(Ok(requests)) => {
            let (endpoint, connection) = guard.take();
            Ok(Session {
                _endpoint: endpoint,
                _driver: tasks,
                connection,
                _requests: requests,
                activity: Arc::new(StdMutex::new(Instant::now())),
                answer_timeouts: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                network: network_changes().subscribe(),
            })
        }
        Ok(Err(err)) => {
            let (endpoint, connection) = guard.take();
            connection.close(0u32.into(), b"the password was not accepted");
            endpoint.close(0u32.into(), b"");
            Err(err)
        }
        Err(_) => {
            let (endpoint, connection) = guard.take();
            connection.close(0u32.into(), b"no answer to the password");
            endpoint.close(0u32.into(), b"");
            Err(ConnectError::proxy(
                FailureKind::Timeout,
                "the server did not answer the password in time",
            ))
        }
    }
}

/// The authentication request: `POST https://hysteria/auth` with the password
/// in a header, answered with the status [`AUTH_OK`].
async fn authenticate(
    requests: &mut h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    auth: &str,
) -> Result<(), ConnectError> {
    let mut password = HeaderValue::from_bytes(auth.as_bytes()).map_err(|_| {
        ConnectError::proxy(
            FailureKind::AuthFailed,
            "the password is not a valid header",
        )
    })?;
    password.set_sensitive(true);
    let request = Request::builder()
        .method(Method::POST)
        .uri("https://hysteria/auth")
        .header("Hysteria-Auth", password)
        // No bandwidth is declared: the server picks the congestion control.
        .header("Hysteria-CC-RX", "0")
        .header("Hysteria-Padding", padding_header()?)
        .body(())
        .map_err(|err| {
            ConnectError::proxy(
                FailureKind::Protocol,
                format!("the authentication request could not be made: {err}"),
            )
        })?;
    let mut stream = requests.send_request(request).await.map_err(|err| {
        ConnectError::proxy(
            FailureKind::Protocol,
            format!("the authentication request could not be sent: {err}"),
        )
    })?;
    stream.finish().await.map_err(|err| {
        ConnectError::proxy(
            FailureKind::Protocol,
            format!("the authentication request could not be finished: {err}"),
        )
    })?;
    let response = stream.recv_response().await.map_err(|err| {
        ConnectError::proxy(
            FailureKind::Protocol,
            format!("the authentication answer could not be read: {err}"),
        )
    })?;
    let status = response.status().as_u16();
    if status == AUTH_OK {
        Ok(())
    } else {
        // Any other answer is the server's own page, which is how it treats a
        // password it does not know.
        Err(ConnectError::proxy(
            FailureKind::AuthFailed,
            format!("the server did not accept the password (it answered {status})"),
        ))
    }
}

/// Random padding for the authentication request, as a header value.
fn padding_header() -> Result<HeaderValue, ConnectError> {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = frame::padding(AUTH_PADDING)
        .map_err(|_| ConnectError::proxy(FailureKind::Io, "random bytes could not be made"))?;
    for byte in &mut bytes {
        *byte = LETTERS[usize::from(*byte) % LETTERS.len()];
    }
    HeaderValue::from_bytes(&bytes).map_err(|_| {
        ConnectError::proxy(FailureKind::Protocol, "the padding is not a valid header")
    })
}

/// Maximum unique resolved addresses retained per lookup so a pathological
/// DNS reply cannot spawn unbounded QUIC endpoints.
const MAX_CONNECT_ADDRS: usize = 64;

/// Interleaves IPv4 and IPv6 addresses (preferring IPv4 first) while
/// removing duplicates so one unreachable family never blocks the other.
fn interleave_addresses(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut unique = Vec::with_capacity(addrs.len().min(MAX_CONNECT_ADDRS));
    for addr in addrs {
        if !unique.contains(&addr) {
            unique.push(addr);
            if unique.len() == MAX_CONNECT_ADDRS {
                break;
            }
        }
    }
    let (v4, v6): (Vec<_>, Vec<_>) = unique.into_iter().partition(|a| a.is_ipv4());
    let mut ordered = Vec::with_capacity(v4.len() + v6.len());
    let (mut v4, mut v6) = (v4.into_iter(), v6.into_iter());
    loop {
        let (a, b) = (v4.next(), v6.next());
        if a.is_none() && b.is_none() {
            break;
        }
        ordered.extend(a);
        ordered.extend(b);
    }
    ordered
}

/// The resolved addresses of the server, interleaved IPv4/IPv6 for failover.
async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, ConnectError> {
    let bare = unbracket_host(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|err| {
            ConnectError::proxy(
                FailureKind::Dns,
                format!("the server's address could not be looked up: {err}"),
            )
        })?
        .collect();
    let ordered = interleave_addresses(addresses);
    if ordered.is_empty() {
        Err(ConnectError::proxy(
            FailureKind::Dns,
            "the server's address has no IP address",
        ))
    } else {
        Ok(ordered)
    }
}

/// The QUIC settings for the server: TLS 1.3 over `h3`, and the certificate
/// check the link asks for.
fn client_config(
    config: &Hysteria2Config,
    tls: &TlsSettings,
) -> Result<quinn::ClientConfig, ConnectError> {
    let mut settings = match config.verification {
        Verification::Roots => (*tls.config()).clone(),
        Verification::Pinned(pin) => certs::pinned(pin),
        Verification::Unverified => certs::unverified(),
    };
    settings.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = QuicClientConfig::try_from(settings).map_err(|err| {
        ConnectError::proxy(FailureKind::Tls, format!("TLS could not be started: {err}"))
    })?;
    let mut client = quinn::ClientConfig::new(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(KEEP_ALIVE));
    transport.max_idle_timeout(Some(quinn::IdleTimeout::try_from(IDLE).map_err(|err| {
        ConnectError::proxy(
            FailureKind::Io,
            format!("the idle timeout is not valid: {err}"),
        )
    })?));
    client.transport_config(Arc::new(transport));
    Ok(client)
}

/// What a failed QUIC handshake says, as the browser's failure kinds.
fn handshake_error(err: quinn::ConnectionError) -> ConnectError {
    match err {
        quinn::ConnectionError::TimedOut => {
            ConnectError::proxy(FailureKind::Timeout, "the server did not answer in time")
        }
        // A transport error during the handshake is the TLS layer or a QUIC
        // rule the server broke: either way, the server is not reached.
        quinn::ConnectionError::TransportError(error) => ConnectError::proxy(
            FailureKind::Tls,
            format!("the connection to the server failed: {error}"),
        ),
        other => ConnectError::proxy(
            FailureKind::Unreachable,
            format!("the server did not accept the connection: {other}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_of_a_target_brackets_an_ipv6_host() {
        assert_eq!(address(&Target::new("example.com", 443)), "example.com:443");
        assert_eq!(address(&Target::new("2001:db8::1", 80)), "[2001:db8::1]:80");
    }

    #[test]
    fn the_padding_header_is_letters_and_digits_of_the_right_length() {
        for _ in 0..16 {
            let header = padding_header().unwrap();
            let text = header.to_str().unwrap();
            assert!((AUTH_PADDING.0..=AUTH_PADDING.1).contains(&text.len()));
            assert!(text.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        }
    }

    #[test]
    fn a_server_that_is_not_there_is_an_unreachable_one_not_a_protocol_error() {
        let error = handshake_error(quinn::ConnectionError::TimedOut);
        assert_eq!(error.kind, FailureKind::Timeout);
        assert_eq!(error.stage, crate::proxy::upstream::Stage::Proxy);
    }

    #[tokio::test]
    async fn concurrent_calls_to_an_unreachable_server_share_one_timeout() {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let config = Hysteria2Config {
            host: "127.0.0.1".into(),
            port,
            auth: "pw".into(),
            server_name: "localhost".into(),
            verification: Verification::Unverified,
            name: String::new(),
        };
        let tls = TlsSettings::pinned([0u8; 32]);
        let options = ConnectOptions {
            connect_timeout: Duration::from_millis(250),
            handshake_timeout: Duration::from_millis(250),
        };
        let target = Target::new("example.com", 443);

        let started = Instant::now();
        let (r1, r2, r3, r4) = tokio::join!(
            connect(&config, &target, &tls, &options),
            connect(&config, &target, &tls, &options),
            connect(&config, &target, &tls, &options),
            connect(&config, &target, &tls, &options),
        );
        let elapsed = started.elapsed();
        assert!(r1.is_err() && r2.is_err() && r3.is_err() && r4.is_err());
        assert!(
            elapsed < Duration::from_millis(750),
            "expected shared timeout rather than 4x serialized delays, got {elapsed:?}"
        );
    }

    #[test]
    fn address_brackets_ipv6_once_and_prune_drops_idle_slots() {
        assert_eq!(address(&Target::new("::1", 443)), "[::1]:443");
        assert_eq!(address(&Target::new("[::1]", 443)), "[::1]:443");
        assert_eq!(
            address(&Target::new("example.com", 8443)),
            "example.com:8443"
        );

        let mut map: HashMap<Hysteria2Config, Slot> = HashMap::new();
        let make_cfg = |port: u16| Hysteria2Config {
            host: "127.0.0.1".into(),
            port,
            auth: "pw".into(),
            server_name: "localhost".into(),
            verification: Verification::Unverified,
            name: String::new(),
        };
        let idle = Arc::new(StdMutex::new(SlotState::default()));
        let in_use = Arc::new(StdMutex::new(SlotState::default()));
        let held = in_use.clone();
        map.insert(make_cfg(1001), idle);
        map.insert(make_cfg(1002), in_use);
        prune_idle_slots(&mut map);
        assert_eq!(map.len(), 1);
        assert!(map.contains_key(&make_cfg(1002)));
        drop(held);
        prune_idle_slots(&mut map);
        assert!(map.is_empty());

        // `evict_unused_from` drops configs not in the active set and retains active ones.
        let kept = Arc::new(StdMutex::new(SlotState::default()));
        let removed = Arc::new(StdMutex::new(SlotState::default()));
        map.insert(make_cfg(2001), kept);
        map.insert(make_cfg(2002), removed);
        let active: std::collections::HashSet<_> = [make_cfg(2001)].into_iter().collect();
        evict_unused_from(&mut map, &active);
        assert!(map.is_empty()); // No live session in either slot, so both pruned.
    }

    #[test]
    fn reset_all_from_evicts_idle_and_keeps_active_or_dialing_slots() {
        let make_cfg = |port: u16| Hysteria2Config {
            host: "127.0.0.1".into(),
            port,
            auth: "pw".into(),
            server_name: "localhost".into(),
            verification: Verification::Unverified,
            name: String::new(),
        };
        let mut map: HashMap<Hysteria2Config, Slot> = HashMap::new();
        let idle = Arc::new(StdMutex::new(SlotState::default()));
        let active = Arc::new(StdMutex::new(SlotState::default()));
        let active_holder = active.clone();
        let (_tx, rx) = watch::channel(None);
        let dialing = Arc::new(StdMutex::new(SlotState {
            session: None,
            dialing: Some(Dialing { id: 1, rx }),
            next_dial_id: 1,
        }));
        let locked = Arc::new(StdMutex::new(SlotState::default()));
        let locked_guard = locked.lock().unwrap();

        map.insert(make_cfg(3001), idle);
        map.insert(make_cfg(3002), active);
        map.insert(make_cfg(3003), dialing.clone());
        map.insert(make_cfg(3004), locked.clone());

        assert_eq!(reset_all_from(&mut map), 0);
        assert!(!map.contains_key(&make_cfg(3001)), "idle slot evicted");
        assert!(map.contains_key(&make_cfg(3002)), "active slot kept");
        assert!(map.contains_key(&make_cfg(3003)), "dialing slot kept");
        assert!(map.contains_key(&make_cfg(3004)), "locked slot kept");

        drop(locked_guard);
        drop(active_holder);
        dialing.lock().unwrap().dialing = None;
        drop(dialing);
        drop(locked);
        assert_eq!(reset_all_from(&mut map), 0);
        assert!(map.is_empty(), "all slots evicted once idle");

        // Public entry point works cleanly on the process-wide table.
        let _ = reset_all();
    }

    #[tokio::test]
    async fn resolve_accepts_bracketed_ipv6_and_ip_literals() {
        let v6 = resolve("[::1]", 8443).await.unwrap();
        assert_eq!(
            v6,
            vec![SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8443)]
        );
        let v6_bare = resolve("::1", 443).await.unwrap();
        assert_eq!(
            v6_bare,
            vec![SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443)]
        );
        let v4 = resolve("127.0.0.1", 443).await.unwrap();
        assert_eq!(
            v4,
            vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443)]
        );

        let a4: SocketAddr = "198.51.100.1:443".parse().unwrap();
        let b4: SocketAddr = "198.51.100.2:443".parse().unwrap();
        let a6: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let b6: SocketAddr = "[2001:db8::2]:443".parse().unwrap();
        assert_eq!(
            interleave_addresses(vec![a6, b6, a4, a6, b4, a4]),
            vec![a4, a6, b4, b6]
        );
    }

    #[test]
    fn interleave_addresses_caps_at_64_and_address_handles_edge_cases() {
        let mut many = Vec::new();
        for i in 0..90u8 {
            let addr = SocketAddr::from(([198, 51, 100, i], 443));
            many.push(addr);
            many.push(addr);
        }
        let capped = interleave_addresses(many);
        assert_eq!(capped.len(), MAX_CONNECT_ADDRS);
        assert_eq!(capped[0], SocketAddr::from(([198, 51, 100, 0], 443)));
        assert_eq!(capped[63], SocketAddr::from(([198, 51, 100, 63], 443)));

        assert_eq!(address(&Target::new("::1", 0)), "[::1]:0");
        assert_eq!(
            address(&Target::new("[2001:db8::1]", u16::MAX)),
            "[2001:db8::1]:65535"
        );
        assert_eq!(address(&Target::new("example.com", 443)), "example.com:443");
    }

    #[test]
    fn has_slots_detects_live_slot_without_racing_other_tests() {
        let cfg = Hysteria2Config {
            host: "has-slots-test.invalid".into(),
            port: 65001,
            auth: "pw".into(),
            server_name: "has-slots-test.invalid".into(),
            verification: Verification::Unverified,
            name: "test".into(),
        };
        let key = slot_key(&cfg);
        struct RemoveKey(Hysteria2Config);
        impl Drop for RemoveKey {
            fn drop(&mut self) {
                slots_table()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&self.0);
            }
        }
        let _cleanup = RemoveKey(key.clone());
        let _held = slot(&cfg);
        assert!(has_slots());
        assert!(slots_table()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key));
    }
}
