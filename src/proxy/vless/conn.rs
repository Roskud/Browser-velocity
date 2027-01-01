//! One TCP stream through a VLESS server.
//!
//! [`connect`] reaches the server, completes the outer handshake (TLS or
//! REALITY, if the link has one) and returns a byte stream to the
//! destination. Behind that stream a task carries the two directions:
//!
//! * what the browser sends is framed - the request header in front of the
//!   first bytes, padding while the Vision flow asks for it - and written
//!   through the outer TLS layer, or, once Vision has switched this
//!   direction, straight onto the socket;
//! * what the server sends is read from the socket, decrypted, stripped of
//!   the response header and the padding - or, once the server has switched
//!   its direction, passed on as it comes.
//!
//! The TLS layer is driven by hand, one record at a time. That is what makes
//! the switch possible: at the moment the server says "from here on, as it
//! is", everything already read from the socket beyond the current record
//! must still be untouched bytes, not something the TLS layer has tried to
//! decrypt.
//!
//! A VLESS server does not say whether it reached the destination: its
//! answer comes with the destination's first bytes, and those come only
//! after the browser has spoken. So the stream is handed over as soon as the
//! outer handshake is done, and a destination that cannot be reached shows
//! as a stream that ends without a byte.

use std::{
    io::{self, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use rustls::{
    pki_types::ServerName, CertificateError, ClientConnection, Connection, ProtocolVersion,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpStream,
    },
};

use super::{
    codec, grpc,
    link::{Flow, Security, Transport, VlessConfig},
    outer::OuterIo,
    reality,
    vision::{Padder, Traffic, Unpadder, Via},
    ws, xhttp,
};
use crate::proxy::upstream::{
    connect_tcp, BoxIo, ConnectError, ConnectOptions, FailureKind, Stage, Target, Timings,
    TlsSettings,
};

/// How many directions of connections have left their outer connection
/// since the browser started: the browser's and the servers'.
static SENDING_LEFT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RECEIVING_LEFT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How often the Vision flow has passed inner TLS outside the outer
/// connection so far: `(directions of the browser, directions of servers)`.
/// A diagnostic figure; the interoperability test reads it.
pub fn direct_switches() -> (u64, u64) {
    (
        SENDING_LEFT.load(Ordering::Relaxed),
        RECEIVING_LEFT.load(Ordering::Relaxed),
    )
}

/// How long the request waits for the browser's first bytes, so that the
/// two travel together.
const FIRST_BYTES_WAIT: Duration = Duration::from_millis(500);
/// Bytes buffered between the browser's side of the stream and the task.
const PIPE: usize = 64 * 1024;
/// Bytes read at a time, from either side.
const CHUNK: usize = 16 * 1024;
/// The longest TLS record: header, payload and the room encryption takes.
const MAX_RECORD: usize = 5 + 16384 + 256;

/// Resolves the HTTP `Host`/`:authority` value for inner VLESS transports,
/// bracketing bare IPv6 fallback literals so `https://[::1]/...` stays valid
/// while leaving `host:port` authorities intact.
fn authority_or_host(explicit: Option<&str>, config: &VlessConfig) -> String {
    let raw = explicit
        .or_else(|| config.server_name())
        .unwrap_or(&config.host);
    if raw.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{raw}]")
    } else {
        raw.to_string()
    }
}

/// Opens a stream to `target` through the server of `config`.
pub async fn connect(
    config: &VlessConfig,
    target: &Target,
    tls: &TlsSettings,
    options: &ConnectOptions,
) -> Result<(BoxIo, Timings), ConnectError> {
    connect_with_fault(config, target, tls, options, None).await
}

/// Like [`connect`], forwarding pre-response HTTP/2 transport faults
/// (gRPC/XHTTP non-200 status or header timeout) through `on_fault`.
pub async fn connect_with_fault(
    config: &VlessConfig,
    target: &Target,
    tls: &TlsSettings,
    options: &ConnectOptions,
    on_fault: Option<super::h2link::FaultHook>,
) -> Result<(BoxIo, Timings), ConnectError> {
    let started = Instant::now();
    // Keep the VLESS request header (contains the user UUID) zeroized on any
    // early connection, TLS, or transport failure before handing it off.
    let mut request = zeroize::Zeroizing::new(
        codec::request(&config.id, config.flow, &target.host, target.port).map_err(|err| {
            ConnectError::new(FailureKind::Protocol, Stage::Target, err.to_string())
        })?,
    );
    let mut socket = connect_tcp(
        &config.host,
        config.port,
        options.connect_timeout,
        Stage::Proxy,
    )
    .await?;
    let connect = started.elapsed();

    let mut inbound = Vec::new();
    let outer = match prepare_outer(config, tls)? {
        None => None,
        Some((layer, hello)) => {
            let mut layer = Connection::Client(layer);
            let handshake = handshake(&mut socket, &mut layer, &hello, &mut inbound);
            match tokio::time::timeout(options.handshake_timeout, handshake).await {
                Ok(Ok(())) => {}
                Ok(Err(failure)) => return Err(failure.into_error(&config.security)),
                Err(_) => {
                    return Err(ConnectError::new(
                        FailureKind::Timeout,
                        Stage::Proxy,
                        "the server did not complete the secure handshake in time",
                    ))
                }
            }
            if config.flow == Flow::Vision
                && layer.protocol_version() != Some(ProtocolVersion::TLSv1_3)
            {
                return Err(ConnectError::new(
                    FailureKind::Tls,
                    Stage::Proxy,
                    "the server negotiated a TLS version older than 1.3, which the Vision flow of this link cannot be used with",
                ));
            }
            Some(layer)
        }
    };

    // A transport that runs HTTP/2 inside the outer connection takes the
    // connection as an ordinary byte stream; the VLESS stream travels in it.
    if let Transport::Grpc {
        service_name,
        authority,
    } = &config.transport
    {
        let authority = authority_or_host(authority.as_deref(), config);
        let req = std::mem::take(&mut *request);
        let stream = match outer {
            Some(layer) => {
                let secured = OuterIo::new(socket, layer, inbound);
                finish_transport(
                    options.handshake_timeout,
                    grpc::connect_with_fault(
                        secured,
                        "https",
                        &authority,
                        service_name,
                        req,
                        on_fault,
                    ),
                    "gRPC",
                )
                .await?
            }
            None => {
                finish_transport(
                    options.handshake_timeout,
                    grpc::connect_with_fault(
                        socket,
                        "http",
                        &authority,
                        service_name,
                        req,
                        on_fault,
                    ),
                    "gRPC",
                )
                .await?
            }
        };
        return Ok((
            stream,
            Timings {
                connect,
                ready: started.elapsed(),
            },
        ));
    }

    if let Transport::Xhttp {
        path,
        host,
        no_grpc_header,
    } = &config.transport
    {
        let authority = authority_or_host(host.as_deref(), config);
        let Some(layer) = outer else {
            return Err(ConnectError::new(
                FailureKind::Protocol,
                Stage::Proxy,
                "XHTTP needs TLS or REALITY, which this link does not have",
            ));
        };
        let req = std::mem::take(&mut *request);
        let secured = OuterIo::new(socket, layer, inbound);
        let stream = finish_transport(
            options.handshake_timeout,
            xhttp::connect_with_fault(secured, &authority, path, *no_grpc_header, req, on_fault),
            "XHTTP",
        )
        .await?;
        return Ok((
            stream,
            Timings {
                connect,
                ready: started.elapsed(),
            },
        ));
    }

    if let Transport::Ws { path, host } | Transport::HttpUpgrade { path, host } = &config.transport
    {
        let mode = if matches!(config.transport, Transport::Ws { .. }) {
            ws::Mode::Framed
        } else {
            ws::Mode::Raw
        };
        let host = authority_or_host(host.as_deref(), config);
        let req = std::mem::take(&mut *request);
        let stream = match outer {
            Some(layer) => {
                let secured = OuterIo::new(socket, layer, inbound);
                finish_transport(
                    options.handshake_timeout,
                    ws::connect(secured, &host, path, mode, req),
                    "WebSocket",
                )
                .await?
            }
            None => {
                finish_transport(
                    options.handshake_timeout,
                    ws::connect(socket, &host, path, mode, req),
                    "WebSocket",
                )
                .await?
            }
        };
        return Ok((
            stream,
            Timings {
                connect,
                ready: started.elapsed(),
            },
        ));
    }

    let (ours, theirs) = tokio::io::duplex(PIPE);
    let (read, write) = socket.into_split();
    let link = Arc::new(Link::new(outer, write, config.id));
    let vision = (config.flow == Flow::Vision).then_some(config.id);
    let req = std::mem::take(&mut *request);
    tokio::spawn(carry(link, ours, read, inbound, req, vision));
    Ok((
        Box::new(theirs),
        Timings {
            connect,
            ready: started.elapsed(),
        },
    ))
}

/// Bounds an inner transport handshake (`gRPC`, `XHTTP`, `WebSocket`) so a
/// silent or stalling proxy/CDN cannot hang a VLESS connection indefinitely.
async fn finish_transport<F>(
    limit: Duration,
    connect: F,
    transport: &str,
) -> Result<BoxIo, ConnectError>
where
    F: std::future::Future<Output = Result<BoxIo, ConnectError>>,
{
    match tokio::time::timeout(limit, connect).await {
        Ok(result) => result,
        Err(_) => Err(ConnectError::new(
            FailureKind::Timeout,
            Stage::Proxy,
            format!("the server did not complete the {transport} handshake in time"),
        )),
    }
}

/// The TLS layer of the outer connection, with the bytes to send first if
/// they were taken out of it already (REALITY). `None` for a link without
/// outer security.
fn prepare_outer(
    config: &VlessConfig,
    tls: &TlsSettings,
) -> Result<Option<(ClientConnection, Vec<u8>)>, ConnectError> {
    let invalid = |detail: String| ConnectError::new(FailureKind::Tls, Stage::Proxy, detail);
    match &config.security {
        Security::None => Ok(None),
        Security::Tls {
            server_name,
            alpn,
            allow_insecure,
        } => {
            let name = ServerName::try_from(server_name.clone())
                .map_err(|_| invalid(format!("'{server_name}' is not a valid TLS server name")))?;
            let mut settings = if *allow_insecure {
                crate::proxy::certs::unverified()
            } else {
                (*tls.config()).clone()
            };
            let upgrade = matches!(
                config.transport,
                Transport::Ws { .. } | Transport::HttpUpgrade { .. }
            );
            let h2_only = matches!(
                config.transport,
                Transport::Grpc { .. } | Transport::Xhttp { .. }
            );
            settings.alpn_protocols = if upgrade {
                // The upgrade request is HTTP/1.1, whatever else the link
                // lists (as Xray does).
                vec![b"http/1.1".to_vec()]
            } else if h2_only {
                // gRPC and XHTTP speak HTTP/2 exclusively: never let a link
                // listing `h2,http/1.1` negotiate HTTP/1.1.
                vec![b"h2".to_vec()]
            } else {
                alpn.iter().map(|name| name.as_bytes().to_vec()).collect()
            };
            let layer = ClientConnection::new(Arc::new(settings), name)
                .map_err(|err| invalid(format!("TLS could not be started: {err}")))?;
            Ok(Some((layer, Vec::new())))
        }
        Security::Reality {
            server_name,
            public_key,
            short_id,
        } => reality::start(&reality::Params {
            server_name: server_name.clone(),
            public_key: *public_key,
            short_id: *short_id,
        })
        .map(Some)
        .map_err(|err| invalid(err.to_string())),
    }
}

/// Why the outer handshake did not complete.
#[derive(Debug)]
pub(super) enum Failure {
    Io(io::Error),
    Tls(rustls::Error),
    /// The server spoke something that is not TLS.
    NotTls,
}

impl Failure {
    fn into_error(self, security: &Security) -> ConnectError {
        let reality = matches!(security, Security::Reality { .. });
        match self {
            Failure::Tls(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )) if reality => ConnectError::new(
                FailureKind::Tls,
                Stage::Proxy,
                "the server did not prove that it holds the key of this link: the public key or the short id is not the server's, or the address is not that of a REALITY server",
            ),
            Failure::Tls(rustls::Error::InvalidCertificate(reason)) => ConnectError::new(
                FailureKind::Tls,
                Stage::Proxy,
                format!("the server's certificate was not accepted ({reason:?})"),
            ),
            Failure::Tls(err) => ConnectError::new(
                FailureKind::Tls,
                Stage::Proxy,
                format!("the secure handshake with the server failed: {err}"),
            ),
            Failure::NotTls => ConnectError::new(
                FailureKind::Protocol,
                Stage::Proxy,
                "the server did not answer with TLS",
            ),
            Failure::Io(err) => {
                let closed = matches!(
                    err.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                );
                if closed {
                    ConnectError::new(
                        FailureKind::Closed,
                        Stage::Proxy,
                        "the server closed the connection during the secure handshake",
                    )
                } else {
                    ConnectError::new(
                        FailureKind::Io,
                        Stage::Proxy,
                        format!("the connection to the server failed: {err}"),
                    )
                }
            }
        }
    }
}

/// The length of the TLS record at the start of `inbound`, once all of it
/// has arrived.
pub(super) fn record_length(inbound: &[u8]) -> io::Result<Option<usize>> {
    if inbound.len() < 5 {
        return Ok(None);
    }
    let length = 5 + (usize::from(inbound[3]) << 8 | usize::from(inbound[4]));
    if !(0x14..=0x17).contains(&inbound[0]) || length > MAX_RECORD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a TLS record",
        ));
    }
    Ok((inbound.len() >= length).then_some(length))
}

/// Gives the TLS layer one record.
fn feed(layer: &mut Connection, mut record: &[u8]) -> Result<rustls::IoState, rustls::Error> {
    while !record.is_empty() {
        match layer.read_tls(&mut record) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    layer.process_new_packets()
}

/// Takes out of the TLS layer what it wants to send.
fn pending(layer: &mut Connection) -> Vec<u8> {
    let mut records = Vec::new();
    while layer.wants_write() {
        if layer.write_tls(&mut records).is_err() {
            break;
        }
    }
    records
}

/// Runs the outer handshake. What was read beyond it stays in `inbound`.
pub(super) async fn handshake(
    socket: &mut TcpStream,
    layer: &mut Connection,
    hello: &[u8],
    inbound: &mut Vec<u8>,
) -> Result<(), Failure> {
    socket.write_all(hello).await.map_err(Failure::Io)?;
    let mut chunk = vec![0u8; CHUNK];
    loop {
        let records = pending(layer);
        if !records.is_empty() {
            socket.write_all(&records).await.map_err(Failure::Io)?;
        }
        if !layer.is_handshaking() {
            return Ok(());
        }
        let mut fed = false;
        while layer.is_handshaking() {
            let Some(length) = record_length(inbound).map_err(|_| Failure::NotTls)? else {
                break;
            };
            let outcome = feed(layer, &inbound[..length]);
            inbound.drain(..length);
            fed = true;
            if let Err(err) = outcome {
                // The layer may want to say why before the connection goes.
                let alert = pending(layer);
                if !alert.is_empty() {
                    let _ = socket.write_all(&alert).await;
                }
                return Err(Failure::Tls(err));
            }
        }
        if fed {
            continue;
        }
        let read = socket.read(&mut chunk).await.map_err(Failure::Io)?;
        if read == 0 {
            return Err(Failure::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        inbound.extend_from_slice(&chunk[..read]);
    }
}

/// What the two directions of a connection share.
pub(super) struct Link {
    /// The TLS layer of the outer connection, if the link has one.
    tls: Option<Mutex<Connection>>,
    /// The socket's sending half. Whoever holds it also decides the order
    /// of what the TLS layer produces: records are taken out of the layer
    /// only while this is held.
    socket: tokio::sync::Mutex<OwnedWriteHalf>,
    /// What the first packets tell about the inner connection (Vision).
    traffic: Mutex<Traffic>,
    /// The sending direction has left the outer connection: nothing of
    /// the TLS layer's own may be put onto the socket any more.
    pub(super) sending_direct: AtomicBool,
    /// The receiving direction has: the peer's bytes come as they are.
    pub(super) receiving_direct: AtomicBool,
}

impl Link {
    pub(super) fn new(tls: Option<Connection>, socket: OwnedWriteHalf, id: [u8; 16]) -> Link {
        Link {
            tls: tls.map(Mutex::new),
            socket: tokio::sync::Mutex::new(socket),
            traffic: Mutex::new(Traffic::new(id)),
            sending_direct: AtomicBool::new(false),
            receiving_direct: AtomicBool::new(false),
        }
    }

    /// Sends bytes of the browser's direction.
    async fn send(&self, bytes: &[u8], via: Via) -> io::Result<()> {
        let mut socket = self.socket.lock().await;
        match (&self.tls, via) {
            (Some(tls), Via::Outer) => {
                let records = {
                    let mut layer = tls.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    layer.writer().write_all(bytes)?;
                    pending(&mut layer)
                };
                socket.write_all(&records).await
            }
            (_, Via::Socket) => {
                if !self.sending_direct.swap(true, Ordering::Relaxed) {
                    SENDING_LEFT.fetch_add(1, Ordering::Relaxed);
                    tracing::debug!("the sending direction left the outer connection");
                }
                socket.write_all(bytes).await
            }
            (None, Via::Outer) => socket.write_all(bytes).await,
        }
    }

    /// The peer said that its bytes now come outside the outer connection.
    fn note_receiving_direct(&self) {
        if !self.receiving_direct.swap(true, Ordering::Relaxed) {
            RECEIVING_LEFT.fetch_add(1, Ordering::Relaxed);
            tracing::debug!("the receiving direction left the outer connection");
        }
    }

    /// Sends what the TLS layer wants to say by itself (an answer to a key
    /// update, for one).
    async fn flush_layer(&self) -> io::Result<()> {
        let Some(tls) = &self.tls else {
            return Ok(());
        };
        let mut socket = self.socket.lock().await;
        let records = pending(&mut tls.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        if records.is_empty() || self.sending_direct.load(Ordering::Relaxed) {
            return Ok(());
        }
        socket.write_all(&records).await
    }

    /// The browser has nothing more to send.
    async fn finish_uplink(&self) -> io::Result<()> {
        let mut socket = self.socket.lock().await;
        if let Some(tls) = &self.tls {
            if !self.sending_direct.load(Ordering::Relaxed) {
                let records = {
                    let mut layer = tls.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    layer.send_close_notify();
                    pending(&mut layer)
                };
                let _ = socket.write_all(&records).await;
            }
        }
        socket.shutdown().await
    }

    /// Gives the TLS layer one record and takes the plaintext out of it.
    /// Returns whether the server closed the TLS layer, and whether the
    /// layer now wants to send something.
    pub(super) fn open(&self, record: &[u8], plain: &mut Vec<u8>) -> io::Result<(bool, bool)> {
        let Some(tls) = &self.tls else {
            return Ok((false, false));
        };
        let mut layer = tls.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = feed(&mut layer, record)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let length = state.plaintext_bytes_to_read();
        let start = plain.len();
        plain.resize(start + length, 0);
        layer.reader().read_exact(&mut plain[start..])?;
        Ok((state.peer_has_closed(), layer.wants_write()))
    }
}

/// A number below `n`, for the lengths of padding.
fn random_below(n: u32) -> u32 {
    let mut bytes = [0u8; 4];
    if let Err(err) = getrandom::fill(&mut bytes) {
        // Falls back to deterministic, always-minimum padding - weakening
        // Vision's traffic-shape obfuscation - rather than failing the
        // connection, but that is worth knowing about.
        tracing::warn!(%err, "no randomness for Vision's padding length");
    }
    u32::from_le_bytes(bytes) % n.max(1)
}

/// Carries both directions until both are done, or one fails.
async fn carry(
    link: Arc<Link>,
    app: DuplexStream,
    socket: OwnedReadHalf,
    inbound: Vec<u8>,
    request: Vec<u8>,
    vision: Option<[u8; 16]>,
) {
    let (from_app, to_app) = tokio::io::split(app);
    let up = uplink(&link, from_app, request, vision, Some(FIRST_BYTES_WAIT));
    let down = downlink(
        &link,
        to_app,
        socket,
        inbound,
        vision.is_some(),
        Some(Vec::new()),
        Vec::new(),
    );
    tokio::pin!(up, down);
    let (mut up_done, mut down_done) = (false, false);
    while !(up_done && down_done) {
        let outcome = tokio::select! {
            outcome = &mut up, if !up_done => {
                up_done = true;
                outcome
            }
            outcome = &mut down, if !down_done => {
                down_done = true;
                outcome
            }
        };
        if let Err(err) = outcome {
            tracing::debug!(%err, "a VLESS connection ended with an error");
            break;
        }
    }
}

/// The sending direction: for a client, the browser's.
///
/// `request` goes in front of the first bytes. With `wait`, it goes without
/// them if they do not come within that time; without, it waits for them.
pub(super) async fn uplink(
    link: &Link,
    mut app: impl AsyncRead + Unpin,
    request: Vec<u8>,
    vision: Option<[u8; 16]>,
    wait: Option<Duration>,
) -> io::Result<()> {
    let mut padder = vision.map(Padder::new);
    let has_padder = padder.is_some();
    let mut frame = |data: Option<&[u8]>, out: &mut Vec<u8>| match &mut padder {
        Some(padder) => {
            let mut traffic = link
                .traffic
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            padder.write(&mut traffic, data, &mut random_below, out)
        }
        None => {
            out.extend_from_slice(data.unwrap_or_default());
            Via::Outer
        }
    };
    let mut chunk = vec![0u8; CHUNK];
    // The request does not travel alone if it can be helped: alone, its
    // size tells what it is. Wrap in `Zeroizing` so the VLESS UUID is wiped
    // even if reading the first bytes fails or the task is cancelled.
    let mut initial = zeroize::Zeroizing::new(request);
    let mut open = true;
    let first = match wait {
        Some(wait) => tokio::time::timeout(wait, app.read(&mut chunk)).await,
        None => Ok(app.read(&mut chunk).await),
    };
    match first {
        Ok(Ok(0)) => open = false,
        Ok(Ok(read)) => {
            frame(Some(&chunk[..read]), &mut initial);
        }
        Ok(Err(err)) => return Err(err),
        Err(_) => {
            frame(None, &mut initial);
        }
    }
    let sent = link.send(&initial, Via::Outer).await;
    drop(initial);
    sent?;
    if open {
        let mut out = Vec::new();
        loop {
            let read = app.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            if !has_padder {
                link.send(&chunk[..read], Via::Outer).await?;
                continue;
            }
            out.clear();
            let via = frame(Some(&chunk[..read]), &mut out);
            link.send(&out, via).await?;
        }
    }
    link.finish_uplink().await
}

/// The receiving direction: for a client, the server's.
///
/// `header` is `Some` while a response header is still to come. `first` is
/// what was received and decrypted before this began.
pub(super) async fn downlink(
    link: &Link,
    mut app: impl AsyncWrite + Unpin,
    mut socket: OwnedReadHalf,
    mut inbound: Vec<u8>,
    vision: bool,
    mut header: Option<Vec<u8>>,
    first: Vec<u8>,
) -> io::Result<()> {
    let mut unpadder = vision.then(Unpadder::new);
    // The server's bytes come as they are: there is no TLS layer, or the
    // server has left it.
    let mut direct = link.tls.is_none();
    let mut chunk = vec![0u8; CHUNK];
    let (mut plain, mut out) = (Vec::new(), Vec::new());
    if !first.is_empty() && absorb(link, &mut header, &mut unpadder, &first, &mut out)? {
        out.append(&mut inbound);
        direct = true;
        link.note_receiving_direct();
    }
    if !out.is_empty() {
        app.write_all(&out).await?;
    }
    loop {
        out.clear();
        let mut ended = false;
        let mut answer = false;
        if direct {
            absorb(link, &mut header, &mut unpadder, &inbound, &mut out)?;
            inbound.clear();
        } else {
            let mut offset = 0;
            while let Some(length) = record_length(&inbound[offset..])? {
                plain.clear();
                let (closed, wants_write) =
                    link.open(&inbound[offset..offset + length], &mut plain)?;
                offset += length;
                answer |= wants_write;
                if absorb(link, &mut header, &mut unpadder, &plain, &mut out)? {
                    // The server has left the outer connection. Whatever
                    // else was read is content already.
                    out.extend_from_slice(&inbound[offset..]);
                    inbound.clear();
                    offset = 0;
                    direct = true;
                    link.note_receiving_direct();
                    break;
                }
                if closed {
                    ended = true;
                    break;
                }
            }
            if offset > 0 {
                if offset == inbound.len() {
                    inbound.clear();
                } else {
                    inbound.drain(..offset);
                }
            }
        }
        if answer {
            link.flush_layer().await?;
        }
        if !out.is_empty() {
            app.write_all(&out).await?;
        }
        if ended {
            break;
        }
        let read = socket.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        // In steady-state direct/plain mode with no remaining response header
        // or Vision unpadder, write directly without copying via inbound/out.
        if direct && header.is_none() && unpadder.is_none() {
            app.write_all(&chunk[..read]).await?;
        } else {
            inbound.extend_from_slice(&chunk[..read]);
        }
    }
    app.shutdown().await
}

/// Takes what the server sent (decrypted, if there is a TLS layer): past
/// the response header, without the padding. Returns whether the server
/// has said that its bytes now come outside the outer connection.
fn absorb(
    link: &Link,
    header: &mut Option<Vec<u8>>,
    unpadder: &mut Option<Unpadder>,
    data: &[u8],
    out: &mut Vec<u8>,
) -> io::Result<bool> {
    let after_header;
    let mut data = data;
    if let Some(collected) = header {
        collected.extend_from_slice(data);
        match codec::response_len(collected) {
            Ok(Some(length)) => {
                after_header = collected.split_off(length);
                *header = None;
                data = &after_header;
            }
            Ok(None) => return Ok(false),
            Err(err) => return Err(io::Error::new(io::ErrorKind::InvalidData, err)),
        }
    }
    if data.is_empty() {
        return Ok(unpadder.as_ref().is_some_and(Unpadder::is_direct));
    }
    match unpadder {
        Some(unpadder) => {
            let mut traffic = link
                .traffic
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(unpadder.read(&mut traffic, data, out))
        }
        None => {
            out.extend_from_slice(data);
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::{
        testkit::{self, HttpOrigin, OriginBehavior},
        vless::testkit::{Outer, Setup, VlessServer},
    };
    use rustls::ClientConfig;
    use tokio::io::{AsyncRead, AsyncWrite};

    const ID: [u8; 16] = *b"velocity-test-id";
    const SHORT_ID: [u8; 8] = [0x6b, 0xa8, 0x51, 0x79, 0xe3, 0x0d, 0x4f, 0xc2];

    fn options() -> ConnectOptions {
        ConnectOptions {
            connect_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(5),
        }
    }

    fn reality_keys() -> ([u8; 32], [u8; 32]) {
        let private = [0x42u8; 32];
        let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(private));
        (private, public.to_bytes())
    }

    fn config(server: &VlessServer, flow: Flow, security: Security) -> VlessConfig {
        VlessConfig {
            id: ID,
            host: "127.0.0.1".into(),
            port: server.port(),
            flow,
            security,
            transport: Transport::Tcp,
            name: String::new(),
        }
    }

    fn reality(name: &str) -> Security {
        Security::Reality {
            server_name: name.into(),
            public_key: reality_keys().1,
            short_id: SHORT_ID,
        }
    }

    fn tls(name: &str) -> Security {
        Security::Tls {
            server_name: name.into(),
            alpn: Vec::new(),
            allow_insecure: false,
        }
    }

    fn no_roots() -> TlsSettings {
        TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap()
    }

    async fn get(mut stream: impl AsyncRead + AsyncWrite + Unpin, host: &str) -> String {
        let request = format!("GET /hello HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    }

    /// TLS to `name` over `stream`, trusting `roots`: what a browser does
    /// inside the tunnel.
    async fn inner_tls(
        stream: BoxIo,
        name: &str,
        roots: rustls::RootCertStore,
    ) -> tokio_rustls::client::TlsStream<BoxIo> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(name.to_string()).unwrap(), stream)
            .await
            .expect("the TLS handshake inside the tunnel")
    }

    /// A TLS server that sends back what it receives.
    async fn tls_echo(name: &str) -> (testkit::ServerHandle, rustls::RootCertStore) {
        let (acceptor, roots) = testkit::tls_acceptor(name);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(stream) = acceptor.accept(socket).await else {
                        return;
                    };
                    let (mut read, mut write) = tokio::io::split(stream);
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                    let _ = write.shutdown().await;
                });
            }
        });
        (testkit::ServerHandle::new(port, task), roots)
    }

    /// Talks to an echo server the way an application talks: a short
    /// exchange first, then `size` bytes each way at once.
    async fn echo_round_trip(
        mut stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        size: usize,
    ) {
        for word in [&b"first"[..], b"second", b"third"] {
            stream.write_all(word).await.unwrap();
            let mut back = vec![0u8; word.len()];
            stream.read_exact(&mut back).await.unwrap();
            assert_eq!(back, word);
        }
        let data: Vec<u8> = (0..size).map(|index| (index % 253) as u8).collect();
        let (mut read, mut write) = tokio::io::split(stream);
        let sent = data.clone();
        let writer = tokio::spawn(async move {
            for piece in sent.chunks(7919) {
                write.write_all(piece).await.unwrap();
            }
            write.shutdown().await.unwrap();
        });
        let mut received = Vec::with_capacity(size);
        read.read_to_end(&mut received).await.unwrap();
        writer.await.unwrap();
        assert_eq!(received.len(), data.len());
        assert!(received == data, "the echoed bytes differ");
    }

    #[test]
    fn record_length_rejects_a_declared_length_over_max_record_and_accepts_the_boundary() {
        // A handshake record (0x16) whose length field claims exactly
        // MAX_RECORD and one claiming one byte over it: the 5-byte header
        // alone is enough to decide, before the rest of the record (which
        // never arrives here) would need to.
        let at_the_limit = [0x16, 0x03, 0x03, 0x41, 0x00];
        assert_eq!(record_length(&at_the_limit).unwrap(), None);
        let over = [0x16, 0x03, 0x03, 0x41, 0x01];
        assert!(record_length(&over).is_err());

        // Fewer than 5 bytes: nothing can be decided yet, not even
        // whether the first byte is in range.
        assert_eq!(record_length(&[0x16, 0x03]).unwrap(), None);

        // A first byte outside 0x14..=0x17 is never a TLS record,
        // whatever the declared length says.
        let not_tls = [0x18, 0x03, 0x03, 0x00, 0x05, 1, 2, 3, 4, 5];
        assert!(record_length(&not_tls).is_err());

        // A well-formed, in-range record: None while incomplete,
        // Some(length) once all of it (and only it) has arrived.
        let mut record = vec![0x17, 0x03, 0x03, 0x00, 0x05, 1, 2, 3, 4, 5];
        assert_eq!(record_length(&record[..7]).unwrap(), None);
        assert_eq!(record_length(&record).unwrap(), Some(10));
        record.push(0xff); // the start of the next record
        assert_eq!(record_length(&record).unwrap(), Some(10));
    }

    #[tokio::test]
    async fn the_plain_flow_without_outer_security() {
        let origin = HttpOrigin::start(OriginBehavior::text("hello through vless")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: false,
            outer: Outer::None,
            map_all_to: origin.port(),
        })
        .await;
        let config = config(&server, Flow::Plain, Security::None);
        let (stream, timings) = connect(
            &config,
            &Target::new("site.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .unwrap();
        assert!(timings.ready >= timings.connect);
        let answer = get(stream, "site.example").await;
        assert!(answer.ends_with("hello through vless"), "{answer}");
        // The name went to the server as a name: it is the server that
        // resolves it.
        assert_eq!(
            server.seen().requests,
            vec![("site.example".to_string(), 80)]
        );
        assert_eq!(origin.requests().len(), 1);
    }

    #[tokio::test]
    async fn tls_outside_and_the_plain_flow() {
        let origin = HttpOrigin::start(OriginBehavior::text("over tls")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: false,
            outer: Outer::Tls {
                name: "vpn.example".into(),
                old: false,
            },
            map_all_to: origin.port(),
        })
        .await;
        let trusted = TlsSettings::with_roots(server.roots()).unwrap();
        let config = config(&server, Flow::Plain, tls("vpn.example"));
        let (stream, _) = connect(
            &config,
            &Target::new("203.0.113.9", 8080),
            &trusted,
            &options(),
        )
        .await
        .unwrap();
        assert!(get(stream, "site.example").await.ends_with("over tls"));
        assert_eq!(
            server.seen().requests,
            vec![("203.0.113.9".to_string(), 8080)]
        );

        // A certificate nobody vouches for is refused...
        let failure = connect(
            &config,
            &Target::new("a.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .err()
        .expect("an untrusted certificate");
        assert_eq!(failure.kind, FailureKind::Tls);
        assert_eq!(failure.stage, Stage::Proxy);
        assert!(failure.detail.contains("certificate"), "{failure}");
        // ...unless the link says not to look and the user agreed.
        let mut careless = config.clone();
        careless.security = Security::Tls {
            server_name: "vpn.example".into(),
            alpn: vec!["h2".into()],
            allow_insecure: true,
        };
        let (stream, _) = connect(
            &careless,
            &Target::new("a.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .unwrap();
        assert!(get(stream, "a.example").await.ends_with("over tls"));
    }

    #[tokio::test]
    async fn vision_passes_inner_tls13_outside_the_outer_connection() {
        let (echo, inner_roots) = tls_echo("echo.example").await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: true,
            outer: Outer::Tls {
                name: "vpn.example".into(),
                old: false,
            },
            map_all_to: echo.port(),
        })
        .await;
        let trusted = TlsSettings::with_roots(server.roots()).unwrap();
        let config = config(&server, Flow::Vision, tls("vpn.example"));
        let (stream, _) = connect(
            &config,
            &Target::new("echo.example", 443),
            &trusted,
            &options(),
        )
        .await
        .unwrap();
        let stream = inner_tls(stream, "echo.example", inner_roots).await;
        // The handshake inside is over; what follows is application data,
        // as after a page's first request.
        tokio::time::sleep(Duration::from_millis(50)).await;
        echo_round_trip(stream, 256 * 1024).await;
        // Both directions left the outer TLS layer once the connection
        // inside turned out to be TLS 1.3 - and the bytes still arrived.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let seen = server.seen();
        assert_eq!(seen.requests, vec![("echo.example".to_string(), 443)]);
        assert_eq!(seen.client_direct, 1, "{seen:?}");
        assert_eq!(seen.server_direct, 1, "{seen:?}");
    }

    #[tokio::test]
    async fn a_short_exchange_through_vision() {
        // A request that travels with the end of the handshake and an
        // answer in one piece: nothing is left to pass outside, and
        // nothing is lost.
        let (origin, inner_roots) =
            HttpOrigin::start_tls(OriginBehavior::text("seen through vision"), "site.example")
                .await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: true,
            outer: Outer::Tls {
                name: "vpn.example".into(),
                old: false,
            },
            map_all_to: origin.port(),
        })
        .await;
        let trusted = TlsSettings::with_roots(server.roots()).unwrap();
        let config = config(&server, Flow::Vision, tls("vpn.example"));
        let (stream, _) = connect(
            &config,
            &Target::new("site.example", 443),
            &trusted,
            &options(),
        )
        .await
        .unwrap();
        let stream = inner_tls(stream, "site.example", inner_roots).await;
        let answer = get(stream, "site.example").await;
        assert!(answer.ends_with("seen through vision"), "{answer}");
        assert_eq!(origin.requests().len(), 1);
    }

    #[tokio::test]
    async fn reality_with_vision_carries_a_lot_both_ways() {
        let (echo, inner_roots) = tls_echo("echo.example").await;
        for hybrid in [false, true] {
            let server = VlessServer::start(Setup {
                id: ID,
                vision: true,
                outer: Outer::Reality {
                    private_key: reality_keys().0,
                    short_id: SHORT_ID,
                    name: "www.example.com".into(),
                    hybrid,
                },
                map_all_to: echo.port(),
            })
            .await;
            let config = config(&server, Flow::Vision, reality("www.example.com"));
            let (stream, _) = connect(
                &config,
                &Target::new("echo.example", 443),
                &no_roots(),
                &options(),
            )
            .await
            .unwrap_or_else(|err| panic!("hybrid {hybrid}: {err}"));
            let stream = inner_tls(stream, "echo.example", inner_roots.clone()).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            echo_round_trip(stream, 3 * 1024 * 1024).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let seen = server.seen();
            assert_eq!(seen.turned_away, 0, "hybrid {hybrid}");
            assert_eq!(seen.client_direct, 1, "hybrid {hybrid}: {seen:?}");
            assert_eq!(seen.server_direct, 1, "hybrid {hybrid}: {seen:?}");
        }
    }

    #[tokio::test]
    async fn reality_with_the_plain_flow() {
        let origin = HttpOrigin::start(OriginBehavior::text("through reality")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: false,
            outer: Outer::Reality {
                private_key: reality_keys().0,
                short_id: SHORT_ID,
                name: "www.example.com".into(),
                hybrid: true,
            },
            map_all_to: origin.port(),
        })
        .await;
        let config = config(&server, Flow::Plain, reality("www.example.com"));
        let (stream, _) = connect(
            &config,
            &Target::new("site.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .unwrap();
        assert!(get(stream, "site.example")
            .await
            .ends_with("through reality"));
    }

    #[tokio::test]
    async fn a_server_without_the_key_never_sees_the_user_id() {
        let origin = HttpOrigin::start(OriginBehavior::text("must not be reached")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: true,
            outer: Outer::Reality {
                private_key: reality_keys().0,
                short_id: SHORT_ID,
                name: "www.example.com".into(),
                hybrid: false,
            },
            map_all_to: origin.port(),
        })
        .await;
        // A link with somebody else's public key, and one with a short id
        // the server does not know: the server answers as the website it
        // stands in for, and the client stops there.
        let mut wrong_key = config(&server, Flow::Vision, reality("www.example.com"));
        if let Security::Reality { public_key, .. } = &mut wrong_key.security {
            *public_key =
                x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from([9u8; 32]))
                    .to_bytes();
        }
        let mut wrong_short_id = config(&server, Flow::Vision, reality("www.example.com"));
        if let Security::Reality { short_id, .. } = &mut wrong_short_id.security {
            short_id[0] ^= 1;
        }
        for (index, link) in [wrong_key, wrong_short_id].iter().enumerate() {
            let failure = connect(
                link,
                &Target::new("site.example", 443),
                &no_roots(),
                &options(),
            )
            .await
            .err()
            .expect("the server is not the holder of the key");
            assert_eq!(failure.kind, FailureKind::Tls, "{failure}");
            assert_eq!(failure.stage, Stage::Proxy);
            assert!(failure.detail.contains("did not prove"), "{failure}");
            tokio::time::sleep(Duration::from_millis(50)).await;
            let seen = server.seen();
            assert_eq!(seen.turned_away, index + 1);
            assert!(seen.requests.is_empty(), "the request was sent: {seen:?}");
        }
        assert!(origin.requests().is_empty());
    }

    #[tokio::test]
    async fn vision_is_refused_over_tls_older_than_13() {
        let origin = HttpOrigin::start(OriginBehavior::text("x")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: true,
            outer: Outer::Tls {
                name: "vpn.example".into(),
                old: true,
            },
            map_all_to: origin.port(),
        })
        .await;
        let trusted = TlsSettings::with_roots(server.roots()).unwrap();
        let config = config(&server, Flow::Vision, tls("vpn.example"));
        let failure = connect(
            &config,
            &Target::new("a.example", 443),
            &trusted,
            &options(),
        )
        .await
        .err()
        .expect("TLS 1.2 outside");
        assert_eq!(failure.kind, FailureKind::Tls);
        assert!(failure.detail.contains("older than 1.3"), "{failure}");
        assert!(server.seen().requests.is_empty());
    }

    #[tokio::test]
    async fn data_that_is_not_tls_goes_through_vision_too() {
        let echo = testkit::echo_server().await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: true,
            outer: Outer::Tls {
                name: "vpn.example".into(),
                old: false,
            },
            map_all_to: echo.port(),
        })
        .await;
        let trusted = TlsSettings::with_roots(server.roots()).unwrap();
        let config = config(&server, Flow::Vision, tls("vpn.example"));
        let (stream, _) = connect(
            &config,
            &Target::new("echo.example", 7),
            &trusted,
            &options(),
        )
        .await
        .unwrap();
        echo_round_trip(stream, 1024 * 1024).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Nothing to pass as it is: both directions stayed inside.
        let seen = server.seen();
        assert_eq!((seen.client_direct, seen.server_direct), (0, 0), "{seen:?}");
    }

    #[tokio::test]
    async fn a_browser_that_speaks_late_is_waited_for() {
        let origin = HttpOrigin::start(OriginBehavior::text("late but fine")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: true,
            outer: Outer::Reality {
                private_key: reality_keys().0,
                short_id: SHORT_ID,
                name: "www.example.com".into(),
                hybrid: false,
            },
            map_all_to: origin.port(),
        })
        .await;
        let config = config(&server, Flow::Vision, reality("www.example.com"));
        let (stream, _) = connect(
            &config,
            &Target::new("site.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .unwrap();
        // Longer than the request waits for company: it leaves with a
        // block of padding, and the server connects meanwhile.
        tokio::time::sleep(FIRST_BYTES_WAIT + Duration::from_millis(250)).await;
        assert_eq!(server.seen().requests.len(), 1);
        assert!(get(stream, "site.example").await.ends_with("late but fine"));
    }

    #[tokio::test]
    async fn a_wrong_user_id_ends_the_stream_without_a_byte() {
        let origin = HttpOrigin::start(OriginBehavior::text("must not be reached")).await;
        let server = VlessServer::start(Setup {
            id: ID,
            vision: false,
            outer: Outer::Tls {
                name: "vpn.example".into(),
                old: false,
            },
            map_all_to: origin.port(),
        })
        .await;
        let trusted = TlsSettings::with_roots(server.roots()).unwrap();
        let mut config = config(&server, Flow::Plain, tls("vpn.example"));
        config.id[0] ^= 1;
        // The outer handshake is all a client can wait for...
        let (mut stream, _) = connect(&config, &Target::new("a.example", 80), &trusted, &options())
            .await
            .unwrap();
        // ...and a server that does not know the id says nothing at all.
        stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let mut answer = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut answer))
            .await
            .expect("the stream ends");
        assert_eq!(read.unwrap_or(0), 0);
        assert!(origin.requests().is_empty());
        assert_eq!(server.seen().turned_away, 1);
    }

    #[tokio::test]
    async fn a_server_that_is_not_there() {
        let (_reservation, port) = testkit::closed_port();
        let config = VlessConfig {
            id: ID,
            host: "127.0.0.1".into(),
            port,
            flow: Flow::Plain,
            security: Security::None,
            transport: Transport::Tcp,
            name: String::new(),
        };
        let failure = connect(
            &config,
            &Target::new("a.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .err()
        .expect("nothing listens there");
        assert_eq!(failure.kind, FailureKind::Refused);
        assert_eq!(failure.stage, Stage::Proxy);
        // Something that is not a TLS server, for a link that expects one.
        let garbage = testkit::garbage_server(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
        let mut config = config;
        config.port = garbage.port();
        config.security = tls("vpn.example");
        let failure = connect(
            &config,
            &Target::new("a.example", 80),
            &no_roots(),
            &options(),
        )
        .await
        .err()
        .expect("not a TLS server");
        assert_eq!(failure.stage, Stage::Proxy);
        assert!(
            matches!(
                failure.kind,
                FailureKind::Protocol | FailureKind::Tls | FailureKind::Closed
            ),
            "{failure:?}"
        );
    }

    #[tokio::test]
    async fn stalling_ws_and_httpupgrade_transports_time_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accept connections and keep them open silently without replying.
        let holder = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let opts = ConnectOptions {
            connect_timeout: Duration::from_secs(2),
            handshake_timeout: Duration::from_millis(120),
        };
        let transports = [
            Transport::Ws {
                path: "/ws".into(),
                host: Some("vpn.example".into()),
            },
            Transport::HttpUpgrade {
                path: "/up".into(),
                host: Some("vpn.example".into()),
            },
        ];

        for transport in transports {
            let cfg = VlessConfig {
                id: ID,
                host: "127.0.0.1".into(),
                port,
                flow: Flow::Plain,
                security: Security::None,
                transport,
                name: String::new(),
            };
            let started = Instant::now();
            let err = connect(&cfg, &Target::new("a.example", 80), &no_roots(), &opts)
                .await
                .err()
                .expect("stalling transport must time out");
            assert_eq!(err.kind, FailureKind::Timeout, "{err:?}");
            assert_eq!(err.stage, Stage::Proxy);
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "timeout took too long: {:?}",
                started.elapsed()
            );
        }

        // Also verify the shared timeout guard used by gRPC/XHTTP/WebSocket.
        let pending = std::future::pending::<Result<BoxIo, ConnectError>>();
        let err = finish_transport(Duration::from_millis(40), pending, "gRPC")
            .await
            .err()
            .expect("pending transport future must time out");
        assert_eq!(err.kind, FailureKind::Timeout);
        assert!(err.detail.contains("gRPC"), "{err:?}");

        holder.abort();
    }

    #[test]
    fn grpc_and_xhttp_force_h2_alpn_even_when_http11_is_listed() {
        for transport in [
            Transport::Grpc {
                service_name: "Tun".into(),
                authority: None,
            },
            Transport::Xhttp {
                path: "/".into(),
                host: None,
                no_grpc_header: false,
            },
        ] {
            let cfg = VlessConfig {
                id: ID,
                host: "vpn.example".into(),
                port: 443,
                flow: Flow::Plain,
                security: Security::Tls {
                    server_name: "vpn.example".into(),
                    alpn: vec!["http/1.1".into(), "h2".into()],
                    allow_insecure: false,
                },
                transport,
                name: String::new(),
            };
            let (mut conn, _) = prepare_outer(&cfg, &no_roots()).unwrap().unwrap();
            let mut client_hello = Vec::new();
            conn.write_tls(&mut client_hello).unwrap();
            // ClientHello ALPN extension carries "h2" and must not advertise "http/1.1".
            assert!(client_hello.windows(2).any(|w| w == b"h2"));
            assert!(!client_hello.windows(8).any(|w| w == b"http/1.1"));
        }
    }

    #[test]
    fn authority_or_host_brackets_bare_ipv6_fallback() {
        let v6_cfg = VlessConfig {
            id: ID,
            host: "2001:db8::1".into(),
            port: 443,
            flow: Flow::Plain,
            security: Security::None,
            transport: Transport::Tcp,
            name: String::new(),
        };
        assert_eq!(authority_or_host(None, &v6_cfg), "[2001:db8::1]");
        assert_eq!(
            authority_or_host(Some("cdn.example"), &v6_cfg),
            "cdn.example"
        );
        assert_eq!(
            authority_or_host(Some("2001:db8::2"), &v6_cfg),
            "[2001:db8::2]"
        );
        assert_eq!(
            authority_or_host(Some("[2001:db8::2]"), &v6_cfg),
            "[2001:db8::2]"
        );
        assert_eq!(
            authority_or_host(Some("example.com:8443"), &v6_cfg),
            "example.com:8443"
        );
        assert_eq!(
            authority_or_host(Some("[2001:db8::2]:8443"), &v6_cfg),
            "[2001:db8::2]:8443"
        );
    }
}
