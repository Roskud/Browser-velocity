//! The HTTP/2 stream that carries a VLESS connection: one request whose body
//! holds what the browser sends and whose response body holds what the
//! server sends. The transports that use it (gRPC and XHTTP) differ only in
//! the request they make and in how the bytes are framed.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use h2::{client::ResponseFuture, RecvStream, SendStream};
use http::{Request, StatusCode};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    task::AbortHandle,
};
use zeroize::Zeroizing;

use super::{
    codec,
    grpc::{self, Frames},
};
use crate::proxy::upstream::{BoxIo, ConnectError, FailureKind, Stage};

/// Callback invoked if the HTTP/2 stream fails before delivering a 200 OK
/// response (e.g., 404/403/502 or response-header timeout).
pub type FaultHook = Arc<dyn Fn(ConnectError) + Send + Sync>;

/// Aborts the background HTTP/2 connection driver when both stream halves exit.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Bytes read from the browser's side at a time.
const CHUNK: usize = 16 * 1024;
/// Bytes buffered between the browser's side of the stream and the task.
const PIPE: usize = 64 * 1024;
/// How long the server may take to answer the request.
const ANSWER: Duration = Duration::from_secs(60);
/// Larger initial HTTP/2 flow-control windows than `h2`'s 64 KiB default so
/// high-latency gRPC/XHTTP tunnels do not stall on every round trip.
const INITIAL_STREAM_WINDOW: u32 = 1024 * 1024;
const INITIAL_CONN_WINDOW: u32 = 4 * 1024 * 1024;

/// How the bytes of the VLESS stream are put into the HTTP/2 body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    /// As gRPC messages (see [`grpc`]).
    Grpc,
    /// As they are (XHTTP, stream-one).
    Raw,
}

impl Framing {
    fn encode(self, data: &[u8]) -> Bytes {
        match self {
            Framing::Grpc => Bytes::from(grpc::frame(data)),
            Framing::Raw => Bytes::copy_from_slice(data),
        }
    }
}

/// Makes the request over `io` (TLS, REALITY, or a plain socket) and returns
/// a byte stream to the destination. `header` (the VLESS request) goes first;
/// the VLESS response header is taken off what the server sends back.
pub async fn connect<IO>(
    io: IO,
    request: Request<()>,
    framing: Framing,
    header: Vec<u8>,
) -> Result<BoxIo, ConnectError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    connect_with_fault(io, request, framing, header, None).await
}

/// Like [`connect`], also reporting pre-response HTTP/2 failures (non-200
/// status or header timeout) through `on_fault` so the router can fail over.
pub async fn connect_with_fault<IO>(
    io: IO,
    request: Request<()>,
    framing: Framing,
    header: Vec<u8>,
    on_fault: Option<FaultHook>,
) -> Result<BoxIo, ConnectError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let header = Zeroizing::new(header);
    let failed = |detail: String| ConnectError::new(FailureKind::Protocol, Stage::Proxy, detail);
    let (sender, connection) = h2::client::Builder::new()
        .initial_window_size(INITIAL_STREAM_WINDOW)
        .initial_connection_window_size(INITIAL_CONN_WINDOW)
        .handshake(io)
        .await
        .map_err(|err| failed(format!("HTTP/2 could not start: {err}")))?;
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    let driver_guard = Arc::new(AbortOnDrop(driver.abort_handle()));
    let mut sender = sender
        .ready()
        .await
        .map_err(|err| failed(format!("HTTP/2 is not ready: {err}")))?;
    let (response, send) = sender
        .send_request(request, false)
        .map_err(|err| failed(format!("the stream could not be opened: {err}")))?;

    let (app, theirs) = tokio::io::duplex(PIPE);
    let (from_app, to_app) = tokio::io::split(app);
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(uplink(
        send,
        from_app,
        framing,
        header,
        driver_guard.clone(),
        cancelled.clone(),
        flag.clone(),
    ));
    tokio::spawn(downlink(
        response,
        to_app,
        framing,
        on_fault,
        driver_guard,
        cancelled,
        flag,
    ));
    Ok(Box::new(theirs))
}

/// Signals `downlink` as soon as the browser stops writing (EOF, reset, or drop).
/// Disarmed on server-side write failures so `downlink` still reads an early
/// HTTP error response (e.g. 403/404) and fires `on_fault`.
struct CancelOnDrop {
    notify: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, std::sync::atomic::Ordering::Release);
            self.notify.notify_waiters();
        }
    }
}

/// The browser's side: the VLESS request first, then what the browser sends.
async fn uplink(
    mut send: SendStream<Bytes>,
    mut from_app: impl AsyncRead + Unpin,
    framing: Framing,
    header: Zeroizing<Vec<u8>>,
    _driver: Arc<AbortOnDrop>,
    cancelled: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut cancel = CancelOnDrop {
        notify: cancelled,
        flag,
        armed: true,
    };
    let encoded = framing.encode(&header);
    drop(header);
    if send_bytes(&mut send, encoded).await.is_err() {
        cancel.armed = false;
        return;
    }
    let mut buffer = vec![0u8; CHUNK];
    loop {
        match from_app.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if send_bytes(&mut send, framing.encode(&buffer[..read]))
                    .await
                    .is_err()
                {
                    cancel.armed = false;
                    return;
                }
            }
        }
    }
    let _ = send.send_data(Bytes::new(), true);
}

/// Sends `rest` through the stream, waiting for the window to allow it.
async fn send_bytes(send: &mut SendStream<Bytes>, mut rest: Bytes) -> std::io::Result<()> {
    while !rest.is_empty() {
        send.reserve_capacity(rest.len());
        let available = std::future::poll_fn(|cx| send.poll_capacity(cx))
            .await
            .ok_or(std::io::ErrorKind::BrokenPipe)?
            .map_err(std::io::Error::other)?;
        if available == 0 {
            continue;
        }
        let part = rest.split_to(available.min(rest.len()));
        send.send_data(part, false).map_err(std::io::Error::other)?;
    }
    Ok(())
}

/// The VLESS response header: taken off the front of what the server sends.
#[derive(Default)]
struct ResponseHeader {
    buffer: Vec<u8>,
    done: bool,
}

impl ResponseHeader {
    /// Buffers bytes until the VLESS response header is complete, then returns
    /// any trailing payload bytes from the header chunk. Once `self.done` is
    /// true, callers can forward slices directly without copying.
    fn consume_header(&mut self, bytes: &[u8]) -> Result<Vec<u8>, codec::CodecError> {
        self.buffer.extend_from_slice(bytes);
        match codec::response_len(&self.buffer)? {
            Some(length) => {
                self.done = true;
                let rest = self.buffer.split_off(length);
                self.buffer = Vec::new();
                Ok(rest)
            }
            None => Ok(Vec::new()),
        }
    }
}

async fn write_payload(
    header: &mut ResponseHeader,
    to_app: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
) -> bool {
    if header.done {
        return bytes.is_empty() || to_app.write_all(bytes).await.is_ok();
    }
    let Ok(payload) = header.consume_header(bytes) else {
        return false;
    };
    payload.is_empty() || to_app.write_all(&payload).await.is_ok()
}

/// The server's side: what it sends, without the VLESS response header and
/// the gRPC framing, goes to the browser.
async fn downlink(
    response: ResponseFuture,
    mut to_app: impl AsyncWrite + Unpin,
    framing: Framing,
    on_fault: Option<FaultHook>,
    _driver: Arc<AbortOnDrop>,
    cancelled: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
) {
    let response = if flag.load(std::sync::atomic::Ordering::Acquire) {
        let _ = to_app.shutdown().await;
        return;
    } else {
        tokio::select! {
            biased;
            _ = cancelled.notified() => {
                let _ = to_app.shutdown().await;
                return;
            }
            res = tokio::time::timeout(ANSWER, response) => match res {
                Ok(Ok(response)) => response,
                Ok(Err(err)) => {
                    if let Some(hook) = on_fault {
                        hook(ConnectError::proxy(
                            FailureKind::Closed,
                            format!("HTTP/2 stream failed before answering: {err}"),
                        ));
                    }
                    let _ = to_app.shutdown().await;
                    return;
                }
                Err(_) => {
                    if let Some(hook) = on_fault {
                        hook(ConnectError::proxy(
                            FailureKind::Timeout,
                            "the server did not answer the HTTP/2 stream in time",
                        ));
                    }
                    let _ = to_app.shutdown().await;
                    return;
                }
            }
        }
    };
    if response.status() != StatusCode::OK {
        if let Some(hook) = on_fault {
            hook(ConnectError::proxy(
                FailureKind::Protocol,
                format!(
                    "the server rejected the HTTP/2 stream with status {}",
                    response.status().as_u16()
                ),
            ));
        }
        let _ = to_app.shutdown().await;
        return;
    }
    let mut body: RecvStream = response.into_body();
    let mut frames = Frames::default();
    let mut header = ResponseHeader::default();
    'read: loop {
        if flag.load(std::sync::atomic::Ordering::Acquire) {
            break 'read;
        }
        let next = tokio::select! {
            biased;
            _ = cancelled.notified() => break 'read,
            item = body.data() => item,
        };
        let Some(next) = next else { break 'read };
        let Ok(chunk) = next else { break 'read };
        let _ = body.flow_control().release_capacity(chunk.len());
        match framing {
            Framing::Raw => {
                if !write_payload(&mut header, &mut to_app, &chunk).await {
                    break 'read;
                }
            }
            Framing::Grpc => {
                frames.push(&chunk);
                loop {
                    match frames.next_data() {
                        Ok(Some(data)) => {
                            if !write_payload(&mut header, &mut to_app, &data).await {
                                break 'read;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => break 'read,
                    }
                }
            }
        }
    }
    let _ = to_app.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_200_response_reports_proxy_fault_and_stops_driver() {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            let mut conn = h2::server::handshake(server).await.unwrap();
            if let Some(Ok((_req, mut respond))) = conn.accept().await {
                let reply = http::Response::builder().status(404).body(()).unwrap();
                let _ = respond.send_response(reply, true);
            }
            while conn.accept().await.is_some() {}
        });

        let reported = Arc::new(Mutex::new(Vec::new()));
        let sink = reported.clone();
        let hook: FaultHook = Arc::new(move |err| sink.lock().unwrap().push(err));
        let req = Request::builder()
            .method(http::Method::POST)
            .uri("https://example.com/Tun")
            .version(http::Version::HTTP_2)
            .body(())
            .unwrap();
        let mut stream = tokio::time::timeout(
            Duration::from_secs(5),
            connect_with_fault(client, req, Framing::Raw, b"REQ".to_vec(), Some(hook)),
        )
        .await
        .expect("connect_with_fault should not hang")
        .unwrap();
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .expect("non-200 stream should close promptly")
            .unwrap();
        assert_eq!(n, 0);
        drop(stream);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let faults = reported.lock().unwrap();
        assert_eq!(faults.len(), 1);
        assert!(faults[0].is_proxy_fault());
        assert_eq!(faults[0].kind, FailureKind::Protocol);
        assert!(faults[0].detail.contains("404"));
        server_task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_faults_and_abort_on_drop_clean_up_promptly() {
        // Direct AbortOnDrop check: dropping the last Arc cancels the driver task.
        let driver = tokio::spawn(std::future::pending::<()>());
        let guard = Arc::new(AbortOnDrop(driver.abort_handle()));
        let guard_clone = guard.clone();
        drop(guard);
        assert!(
            !driver.is_finished(),
            "driver stays alive while a clone remains"
        );
        drop(guard_clone);
        let joined = tokio::time::timeout(Duration::from_secs(2), driver)
            .await
            .expect("driver aborted promptly");
        assert!(joined.unwrap_err().is_cancelled());

        // Four concurrent streams mixing non-200 status codes and pre-response resets.
        let reported = Arc::new(Mutex::new(Vec::new()));
        let mut servers = Vec::new();
        let mut tasks = tokio::task::JoinSet::new();
        for case in [Some(502u16), Some(403u16), None, None] {
            let (client, server) = tokio::io::duplex(64 * 1024);
            servers.push(tokio::spawn(async move {
                let mut conn = h2::server::handshake(server).await.unwrap();
                if let Some(Ok((_req, mut respond))) = conn.accept().await {
                    match case {
                        Some(status) => {
                            let reply = http::Response::builder().status(status).body(()).unwrap();
                            let _ = respond.send_response(reply, true);
                        }
                        None => {
                            respond.send_reset(h2::Reason::CANCEL);
                        }
                    }
                }
                while conn.accept().await.is_some() {}
            }));
            let sink = reported.clone();
            let hook: FaultHook = Arc::new(move |err| sink.lock().unwrap().push(err));
            let req = Request::builder()
                .method(http::Method::POST)
                .uri("https://example.com/Tun")
                .version(http::Version::HTTP_2)
                .body(())
                .unwrap();
            tasks.spawn(async move {
                let mut stream =
                    connect_with_fault(client, req, Framing::Raw, b"REQ".to_vec(), Some(hook))
                        .await
                        .unwrap();
                let mut buf = [0u8; 16];
                let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
                    .await
                    .expect("stream closed promptly")
                    .unwrap();
                assert_eq!(n, 0);
                drop(stream);
            });
        }
        while let Some(res) = tasks.join_next().await {
            res.unwrap();
        }
        let faults = reported.lock().unwrap();
        assert_eq!(faults.len(), 4);
        assert!(faults.iter().all(|f| f.is_proxy_fault()));
        assert_eq!(
            faults
                .iter()
                .filter(|f| f.kind == FailureKind::Protocol)
                .count(),
            2
        );
        assert_eq!(
            faults
                .iter()
                .filter(|f| f.kind == FailureKind::Closed)
                .count(),
            2
        );
        assert!(faults.iter().any(|f| f.detail.contains("502")));
        assert!(faults.iter().any(|f| f.detail.contains("403")));
        drop(faults);
        for server in servers {
            server.abort();
        }
    }

    #[tokio::test]
    async fn downlink_shuts_down_on_malformed_grpc_frame_and_body_reset() {
        // Case 1: compressed flag (0x01) is unsupported in gRPC VLESS framing.
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            let mut conn = h2::server::handshake(server).await.unwrap();
            if let Some(Ok((_req, mut respond))) = conn.accept().await {
                let reply = http::Response::builder().status(200).body(()).unwrap();
                let mut send = respond.send_response(reply, false).unwrap();
                let _ = send.send_data(Bytes::from_static(&[1, 0, 0, 0, 1, 0]), true);
            }
            while conn.accept().await.is_some() {}
        });
        let req = Request::builder()
            .method(http::Method::POST)
            .uri("https://example.com/Tun")
            .version(http::Version::HTTP_2)
            .body(())
            .unwrap();
        let mut stream = connect_with_fault(client, req, Framing::Grpc, b"REQ".to_vec(), None)
            .await
            .unwrap();
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
            .await
            .expect("stream shut down on malformed gRPC frame")
            .unwrap();
        assert_eq!(n, 0);
        drop(stream);
        server_task.abort();

        // Case 2: mid-body RST after 200 OK still shuts down to_app cleanly.
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            let mut conn = h2::server::handshake(server).await.unwrap();
            if let Some(Ok((_req, mut respond))) = conn.accept().await {
                let reply = http::Response::builder().status(200).body(()).unwrap();
                let mut send = respond.send_response(reply, false).unwrap();
                // Send valid empty VLESS response header [0, 0], then reset stream.
                let _ = send.send_data(Bytes::from_static(&[0, 0]), false);
                send.send_reset(h2::Reason::CANCEL);
            }
            while conn.accept().await.is_some() {}
        });
        let req = Request::builder()
            .method(http::Method::POST)
            .uri("https://example.com/Tun")
            .version(http::Version::HTTP_2)
            .body(())
            .unwrap();
        let mut stream = connect_with_fault(client, req, Framing::Raw, b"REQ".to_vec(), None)
            .await
            .unwrap();
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
            .await
            .expect("stream shut down on mid-body RST")
            .unwrap();
        assert_eq!(n, 0);
        drop(stream);
        server_task.abort();
    }

    #[test]
    fn response_header_handles_byte_by_byte_addons_and_bad_version() {
        let mut header = ResponseHeader::default();
        assert_eq!(header.consume_header(&[0]).unwrap(), Vec::<u8>::new());
        assert!(!header.done);
        assert_eq!(header.consume_header(&[2]).unwrap(), Vec::<u8>::new());
        assert!(!header.done);
        assert_eq!(header.consume_header(&[9]).unwrap(), Vec::<u8>::new());
        assert!(!header.done);
        assert_eq!(
            header.consume_header(&[10, b'o', b'k']).unwrap(),
            b"ok".to_vec()
        );
        assert!(header.done);
        assert!(header.buffer.is_empty());

        let mut bad = ResponseHeader::default();
        assert_eq!(
            bad.consume_header(&[1, 0]),
            Err(codec::CodecError::BadVersion(1))
        );
    }
}
