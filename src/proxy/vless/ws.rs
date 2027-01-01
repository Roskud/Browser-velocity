//! The WebSocket transports of VLESS, as Xray has them:
//!
//! * `ws` - the VLESS stream in binary WebSocket messages (RFC 6455);
//! * `httpupgrade` - the same opening request, after which the stream goes
//!   on as it is, without WebSocket framing.
//!
//! Both start with an HTTP/1.1 `GET` that asks to switch to WebSocket. The
//! server answers `101 Switching Protocols`; anything else is a refusal.
//! Xray's "early data" (`?ed=` in the path) is an option of the client: the
//! server takes the first bytes either way, so they are simply sent as the
//! first message.

use std::sync::Arc;

use base64::Engine;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf},
    sync::Mutex,
};

use super::codec;
use crate::proxy::upstream::{BoxIo, ConnectError, FailureKind, Stage};

/// Bytes read from either side at a time.
const CHUNK: usize = 16 * 1024;
/// Bytes buffered between the browser's side of the stream and the task.
const PIPE: usize = 64 * 1024;
/// The longest answer head of the server accepted.
const MAX_HEAD: usize = 16 * 1024;
/// The largest message accepted from the server.
const MAX_MESSAGE: u64 = 4 * 1024 * 1024;
/// The `User-Agent` of the opening request: that of a common browser, as
/// Xray sends it (servers behind a CDN may refuse unusual ones).
const AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// The GUID of RFC 6455 that the accept key is made with.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Whether the stream is framed as WebSocket messages after the opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `ws`: binary messages.
    Framed,
    /// `httpupgrade`: the bytes as they are.
    Raw,
}

fn failed(detail: impl Into<String>) -> ConnectError {
    ConnectError::new(FailureKind::Protocol, Stage::Proxy, detail.into())
}

/// The path to request: `path` without Xray's early-data option `ed`, which
/// only tells the client how much to put in the opening request.
pub fn request_path(path: &str) -> String {
    let path = if path.is_empty() { "/" } else { path };
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, query),
        None => (path, ""),
    };
    let route = if route.starts_with('/') {
        route.to_string()
    } else {
        format!("/{route}")
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|part| !part.is_empty() && !part.starts_with("ed="))
        .collect();
    if kept.is_empty() {
        route
    } else {
        format!("{route}?{}", kept.join("&"))
    }
}

/// The value the server must answer for `key` (RFC 6455, 4.2.2).
pub fn accept_key(key: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}{GUID}").as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
}

/// Opens the WebSocket over `io` (TLS, REALITY, or a plain socket) and
/// returns a byte stream to the destination. `header` (the VLESS request)
/// goes first; the VLESS response header is taken off what comes back.
pub async fn connect<IO>(
    mut io: IO,
    host: &str,
    path: &str,
    mode: Mode,
    header: Vec<u8>,
) -> Result<BoxIo, ConnectError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let header = zeroize::Zeroizing::new(header);
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@'))
        || path.chars().any(char::is_control)
    {
        return Err(failed(
            "the WebSocket host or path contains a disallowed character or empty host",
        ));
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|err| failed(format!("no random numbers: {err}")))?;
    let key = base64::engine::general_purpose::STANDARD.encode(nonce);
    let opening = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {AGENT}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        request_path(path)
    );
    let broke = |err: std::io::Error| failed(format!("the WebSocket request failed: {err}"));
    io.write_all(opening.as_bytes()).await.map_err(broke)?;
    io.flush().await.map_err(broke)?;

    // The answer head; what follows it already belongs to the stream.
    let (received, leftover) = crate::proxy::upstream::read_head(&mut io, MAX_HEAD)
        .await
        .map_err(broke)?;
    let status = crate::proxy::upstream::parse_status_line(&received);
    if status != Some(101) {
        return Err(failed(format!(
            "the server refused the WebSocket (status {})",
            status.map_or_else(|| "none".into(), |code| code.to_string())
        )));
    }
    let head = String::from_utf8_lossy(&received);
    if mode == Mode::Framed {
        let accept = head.lines().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("sec-websocket-accept")
                .then(|| value.trim())
        });
        // A server that says nothing is let through, as Xray does; a wrong
        // key is an answer to someone else.
        if accept.is_some_and(|accept| accept != accept_key(&key)) {
            return Err(failed(
                "the server answered the WebSocket request with a wrong key",
            ));
        }
    }

    let (app, theirs) = tokio::io::duplex(PIPE);
    let (from_app, to_app) = tokio::io::split(app);
    let (server_read, server_write) = tokio::io::split(io);
    let server_write = Arc::new(Mutex::new(server_write));
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(uplink(server_write.clone(), from_app, mode, header));
    tokio::spawn(downlink(
        server_read,
        server_write,
        to_app,
        mode,
        leftover,
        cancelled.clone(),
        flag.clone(),
    ));
    Ok(Box::new(WatchOnDrop {
        inner: theirs,
        cancelled,
        flag,
    }))
}

/// Signals `downlink` only when the caller actually drops the stream (never
/// on a graceful half-close via `shutdown()`).
struct WatchOnDrop<S> {
    inner: S,
    cancelled: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
}

impl<S> Drop for WatchOnDrop<S> {
    fn drop(&mut self) {
        self.flag.store(true, std::sync::atomic::Ordering::Release);
        self.cancelled.notify_waiters();
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for WatchOnDrop<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WatchOnDrop<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A client message (always masked, RFC 6455 5.3) of `opcode` carrying
/// `payload`.
pub fn client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0f));
    let length = payload.len();
    if length < 126 {
        frame.push(0x80 | length as u8);
    } else if length <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(length as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    frame
}

fn new_mask() -> [u8; 4] {
    let mut mask = [0u8; 4];
    let _ = getrandom::fill(&mut mask);
    mask
}

async fn send<W: AsyncWrite + Unpin>(
    write: &Mutex<W>,
    mode: Mode,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut write = write.lock().await;
    match mode {
        Mode::Framed => {
            let frame = zeroize::Zeroizing::new(client_frame(opcode, payload, new_mask()));
            write.write_all(&frame).await?
        }
        Mode::Raw => write.write_all(payload).await?,
    }
    write.flush().await
}

/// The browser's side: the VLESS request first, then what the browser sends.
async fn uplink<IO: AsyncWrite + Unpin>(
    server: Arc<Mutex<WriteHalf<IO>>>,
    mut from_app: impl AsyncRead + Unpin,
    mode: Mode,
    header: zeroize::Zeroizing<Vec<u8>>,
) {
    let sent = send(&server, mode, 0x2, &header).await;
    drop(header);
    if sent.is_err() {
        return;
    }
    let mut buffer = vec![0u8; CHUNK];
    loop {
        match from_app.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if send(&server, mode, 0x2, &buffer[..read]).await.is_err() {
                    return;
                }
            }
        }
    }
    if mode == Mode::Framed {
        let _ = send(&server, mode, 0x8, &[0x03, 0xe8]).await;
    }
    let _ = server.lock().await.shutdown().await;
}

/// What a server frame turned out to be.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Data(Vec<u8>),
    Ping(Vec<u8>),
    Close,
    /// A pong, or another control message: nothing to do.
    Other,
}

/// A frame larger than [`MAX_MESSAGE`].
#[derive(Debug, PartialEq, Eq)]
pub struct TooLarge;

/// Takes the complete frames out of what the server sent.
#[derive(Default)]
pub struct Frames {
    buffer: Vec<u8>,
    offset: usize,
}

impl Frames {
    pub fn push(&mut self, bytes: &[u8]) {
        if self.offset == self.buffer.len() {
            self.buffer.clear();
            self.offset = 0;
        } else if self.offset >= 4096 && self.offset * 2 >= self.buffer.len() {
            self.buffer.drain(..self.offset);
            self.offset = 0;
        }
        self.buffer.extend_from_slice(bytes);
    }

    /// The next complete frame, if one is complete; `Err` for a frame
    /// larger than accepted.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, TooLarge> {
        let b = &self.buffer[self.offset..];
        if b.len() < 2 {
            return Ok(None);
        }
        let opcode = b[0] & 0x0f;
        let masked = b[1] & 0x80 != 0;
        let (length, mut at) = match b[1] & 0x7f {
            126 => {
                if b.len() < 4 {
                    return Ok(None);
                }
                (u64::from(u16::from_be_bytes([b[2], b[3]])), 4)
            }
            127 => {
                if b.len() < 10 {
                    return Ok(None);
                }
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&b[2..10]);
                (u64::from_be_bytes(bytes), 10)
            }
            short => (u64::from(short), 2),
        };
        // RFC 6455 section 5.5: control frames (opcode >= 0x8) must have
        // payload length <= 125 bytes.
        if (opcode & 0x08) != 0 && length > 125 {
            return Err(TooLarge);
        }
        if length > MAX_MESSAGE {
            return Err(TooLarge);
        }
        let mask = if masked {
            if b.len() < at + 4 {
                return Ok(None);
            }
            let mask = [b[at], b[at + 1], b[at + 2], b[at + 3]];
            at += 4;
            Some(mask)
        } else {
            None
        };
        let end = usize::try_from(length)
            .ok()
            .and_then(|length| at.checked_add(length))
            .ok_or(TooLarge)?;
        if b.len() < end {
            return Ok(None);
        }
        let mut payload = match opcode {
            0x0..=0x2 | 0x9 => b[at..end].to_vec(),
            _ => Vec::new(),
        };
        if let Some(mask) = mask {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        self.offset += end;
        if self.offset == self.buffer.len() {
            self.buffer.clear();
            self.offset = 0;
        } else if self.offset >= 4096 && self.offset * 2 >= self.buffer.len() {
            self.buffer.drain(..self.offset);
            self.offset = 0;
        }
        Ok(Some(match opcode {
            0x0..=0x2 => Frame::Data(payload),
            0x8 => Frame::Close,
            0x9 => Frame::Ping(payload),
            _ => Frame::Other,
        }))
    }
}

/// The VLESS response header: taken off the front of what the server sends.
#[derive(Default)]
struct ResponseHeader {
    buffer: Vec<u8>,
    done: bool,
}

impl ResponseHeader {
    fn payload(&mut self, bytes: Vec<u8>) -> Result<Vec<u8>, codec::CodecError> {
        if self.done {
            return Ok(bytes);
        }
        if self.buffer.is_empty() {
            self.buffer = bytes;
        } else {
            self.buffer.extend_from_slice(&bytes);
        }
        match codec::response_len(&self.buffer)? {
            Some(length) => {
                self.done = true;
                let mut payload = std::mem::take(&mut self.buffer);
                payload.drain(..length);
                Ok(payload)
            }
            None => Ok(Vec::new()),
        }
    }
}

/// The server's side: what it sends, without the framing and the VLESS
/// response header, goes to the browser. Pings are answered.
async fn downlink<IO: AsyncRead + AsyncWrite + Unpin>(
    mut server: ReadHalf<IO>,
    server_write: Arc<Mutex<WriteHalf<IO>>>,
    mut to_app: impl AsyncWrite + Unpin,
    mode: Mode,
    leftover: Vec<u8>,
    cancelled: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut frames = Frames::default();
    let mut header = ResponseHeader::default();
    let mut buffer = vec![0u8; CHUNK];
    let mut incoming = leftover;
    loop {
        if flag.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        if !incoming.is_empty() {
            match mode {
                Mode::Raw => {
                    let payload = std::mem::take(&mut incoming);
                    let Ok(out) = header.payload(payload) else {
                        return;
                    };
                    if !out.is_empty() && to_app.write_all(&out).await.is_err() {
                        return;
                    }
                }
                Mode::Framed => {
                    frames.push(&incoming);
                    incoming.clear();
                    loop {
                        match frames.next_frame() {
                            Ok(Some(Frame::Data(payload))) => {
                                let Ok(out) = header.payload(payload) else {
                                    return;
                                };
                                if !out.is_empty() && to_app.write_all(&out).await.is_err() {
                                    return;
                                }
                            }
                            Ok(Some(Frame::Ping(payload))) => {
                                let _ = send(&server_write, mode, 0xA, &payload).await;
                            }
                            Ok(Some(Frame::Close)) | Err(TooLarge) => {
                                let _ = to_app.shutdown().await;
                                return;
                            }
                            Ok(Some(Frame::Other)) => {}
                            Ok(None) => break,
                        }
                    }
                }
            }
        }
        let read = tokio::select! {
            biased;
            _ = cancelled.notified() => return,
            read = server.read(&mut buffer) => read,
        };
        match read {
            Ok(0) | Err(_) => break,
            // After stripping the response header, raw transfers need
            // neither an intermediate Vec nor a copy per read.
            Ok(read) if mode == Mode::Raw && header.done => {
                if to_app.write_all(&buffer[..read]).await.is_err() {
                    return;
                }
            }
            Ok(read) => incoming.extend_from_slice(&buffer[..read]),
        }
    }
    let _ = to_app.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_accept_key_of_the_rfc_example() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn early_data_is_left_out_of_the_path() {
        assert_eq!(request_path(""), "/");
        assert_eq!(request_path("ws"), "/ws");
        assert_eq!(request_path("/ws?ed=2048"), "/ws");
        assert_eq!(request_path("/ws?a=1&ed=2560&b=2"), "/ws?a=1&b=2");
    }

    #[test]
    fn client_frames_are_masked_and_read_back() {
        let mask = [1, 2, 3, 4];
        for size in [0usize, 5, 125, 126, 300, 70_000] {
            let payload: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let frame = client_frame(0x2, &payload, mask);
            assert_eq!(frame[0], 0x82);
            assert_ne!(frame[1] & 0x80, 0, "masked");
            let mut frames = Frames::default();
            // Split anywhere: the frame still comes back whole.
            let (a, b) = frame.split_at(frame.len() / 2);
            frames.push(a);
            if !b.is_empty() {
                assert_eq!(frames.next_frame(), Ok(None));
            }
            frames.push(b);
            assert_eq!(frames.next_frame(), Ok(Some(Frame::Data(payload))));
        }
    }

    #[test]
    fn server_frames_control_messages_and_limits() {
        let mut frames = Frames::default();
        // Unmasked binary "hi", a ping "p", a close.
        frames.push(&[0x82, 2, b'h', b'i', 0x89, 1, b'p', 0x88, 0]);
        assert_eq!(frames.next_frame(), Ok(Some(Frame::Data(b"hi".to_vec()))));
        assert_eq!(frames.next_frame(), Ok(Some(Frame::Ping(b"p".to_vec()))));
        assert_eq!(frames.next_frame(), Ok(Some(Frame::Close)));
        assert_eq!(frames.next_frame(), Ok(None));
        let mut big = Frames::default();
        let mut head = vec![0x82, 127];
        head.extend_from_slice(&(MAX_MESSAGE + 1).to_be_bytes());
        big.push(&head);
        assert_eq!(big.next_frame(), Err(TooLarge));
        // RFC 6455: control frames (Ping/Pong/Close) cannot exceed 125 bytes.
        for opcode in [0x88u8, 0x89u8, 0x8au8] {
            let mut big_ctrl = Frames::default();
            let mut head = vec![opcode, 126];
            head.extend_from_slice(&126u16.to_be_bytes());
            big_ctrl.push(&head);
            assert_eq!(big_ctrl.next_frame(), Err(TooLarge));
        }
    }

    #[tokio::test]
    async fn a_stream_through_a_websocket_server() {
        // A server that opens the WebSocket, checks the VLESS request,
        // answers with a response header and echoes the payload.
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                server.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
            }
            let head = String::from_utf8(head).unwrap();
            assert!(head.starts_with("GET /path HTTP/1.1\r\n"), "{head}");
            assert!(head.contains("Host: cdn.example\r\n"));
            let key = head
                .lines()
                .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap()
                .to_string();
            let answer = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_key(&key)
            );
            server.write_all(answer.as_bytes()).await.unwrap();
            let mut frames = Frames::default();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while got.len() < 3 + 5 {
                let n = server.read(&mut buf).await.unwrap();
                frames.push(&buf[..n]);
                while let Ok(Some(Frame::Data(d))) = frames.next_frame() {
                    got.extend(d);
                }
            }
            assert_eq!(&got[..3], b"REQ");
            assert_eq!(&got[3..], b"hello");
            // VLESS response header (version 0, no addons) and the echo.
            let mut reply = vec![0x82, 2 + 5, 0, 0];
            reply.extend_from_slice(b"hello");
            server.write_all(&reply).await.unwrap();
        });
        let mut stream = connect(
            client,
            "cdn.example",
            "/path?ed=2048",
            Mode::Framed,
            b"REQ".to_vec(),
        )
        .await
        .unwrap();
        stream.write_all(b"hello").await.unwrap();
        let mut back = [0u8; 5];
        stream.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"hello");
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn a_refusal_is_an_error() {
        let (client, mut server) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            let _ = server.read(&mut buf).await;
            let _ = server
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await;
        });
        let Err(err) = connect(client, "a.example", "/", Mode::Framed, Vec::new()).await else {
            panic!("a 404 opened the WebSocket");
        };
        assert!(err.to_string().contains("404"), "{err}");
    }

    #[test]
    fn batched_server_frames_drain_and_compact_cleanly() {
        let mut wire = Vec::new();
        for i in 0u32..200 {
            wire.push(0x82);
            wire.push(64);
            wire.extend(std::iter::repeat_n(i as u8, 64));
        }
        let mut frames = Frames::default();
        frames.push(&wire);
        for i in 0u32..200 {
            assert_eq!(
                frames.next_frame(),
                Ok(Some(Frame::Data(vec![i as u8; 64])))
            );
        }
        assert_eq!(frames.next_frame(), Ok(None));
        assert!(frames.buffer.is_empty());
        assert_eq!(frames.offset, 0);
    }

    #[tokio::test]
    async fn crlf_in_host_or_path_is_rejected_before_writing() {
        let (client, _server) = tokio::io::duplex(256);
        let err = connect(
            client,
            "a.example\r\nX-Evil: 1",
            "/ws",
            Mode::Framed,
            Vec::new(),
        )
        .await
        .err()
        .expect("CRLF in host must be rejected");
        assert_eq!(err.kind, FailureKind::Protocol);

        let (client, _server) = tokio::io::duplex(256);
        let err = connect(
            client,
            "a.example",
            "/ws\r\nX-Evil: 1",
            Mode::Framed,
            Vec::new(),
        )
        .await
        .err()
        .expect("CRLF in path must be rejected");
        assert_eq!(err.kind, FailureKind::Protocol);

        let (client, _server) = tokio::io::duplex(256);
        let err = connect(client, "a.example\0", "/ws", Mode::Framed, Vec::new())
            .await
            .err()
            .expect("NUL in host must be rejected");
        assert_eq!(err.kind, FailureKind::Protocol);
    }

    #[tokio::test]
    async fn raw_mode_streams_payload_after_vless_header() {
        let (client, mut server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(async move {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                server.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
            }
            server
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n\x00\x00early")
                .await
                .unwrap();
            let mut req = [0u8; 3];
            server.read_exact(&mut req).await.unwrap();
            assert_eq!(&req, b"REQ");
            server.write_all(b"-more").await.unwrap();
        });
        let mut stream = connect(client, "cdn.example", "/up", Mode::Raw, b"REQ".to_vec())
            .await
            .unwrap();
        let mut got = [0u8; 10];
        stream.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"early-more");
        server_task.await.unwrap();
    }

    #[test]
    fn frames_reject_64bit_overflow_length() {
        let mut frames = Frames::default();
        let mut head = vec![0x82, 127];
        head.extend_from_slice(&u64::MAX.to_be_bytes());
        frames.push(&head);
        assert_eq!(frames.next_frame(), Err(TooLarge));
    }

    #[test]
    fn response_header_drains_in_place_and_ignores_pong_payloads() {
        let mut frames = Frames::default();
        // Masked Pong (opcode 0xA) with 4-byte payload followed by binary "ok".
        frames.push(&[
            0x8a, 0x84, 1, 2, 3, 4, 0xaa, 0xbb, 0xcc, 0xdd, 0x82, 2, b'o', b'k',
        ]);
        assert_eq!(frames.next_frame(), Ok(Some(Frame::Other)));
        assert_eq!(frames.next_frame(), Ok(Some(Frame::Data(b"ok".to_vec()))));

        let mut hdr = ResponseHeader::default();
        assert_eq!(hdr.payload(vec![0]), Ok(Vec::new()));
        assert_eq!(hdr.payload(vec![1, 9, b'h', b'i']), Ok(b"hi".to_vec()));
        assert!(hdr.done);
        assert_eq!(hdr.payload(b"next".to_vec()), Ok(b"next".to_vec()));
    }

    #[tokio::test]
    async fn connect_rejects_empty_or_malformed_hosts_before_io() {
        for bad_host in [
            "",
            "cdn.example\r\nX: 1",
            "cdn.example ",
            "cdn.example/path",
            "cdn.example?x=1",
            "cdn.example#frag",
            "user@cdn.example",
        ] {
            let (client, _server) = tokio::io::duplex(64);
            let err = connect(client, bad_host, "/ws", Mode::Framed, b"REQ".to_vec())
                .await
                .err()
                .expect("malformed host must be rejected");
            assert_eq!(err.kind, FailureKind::Protocol, "{bad_host:?}");
        }
    }

    #[tokio::test]
    async fn dropping_raw_stream_cancels_downlink_immediately() {
        let (client, mut server) = tokio::io::duplex(4096);
        let cancelled = Arc::new(tokio::sync::Notify::new());
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (server_read, server_write) = tokio::io::split(client);
        let server_write = Arc::new(Mutex::new(server_write));
        let (app, theirs) = tokio::io::duplex(4096);
        let (_from_app, to_app) = tokio::io::split(app);
        let handle = tokio::spawn(downlink(
            server_read,
            server_write,
            to_app,
            Mode::Raw,
            Vec::new(),
            cancelled.clone(),
            flag.clone(),
        ));
        let wrapped = WatchOnDrop {
            inner: theirs,
            cancelled,
            flag,
        };
        drop(wrapped);
        tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("downlink must exit when caller drops stream")
            .expect("downlink task panicked");
        // Keep server alive until after downlink exited to prove it did not
        // rely on server EOF.
        let _ = server.write(&[]).await;
    }
}
