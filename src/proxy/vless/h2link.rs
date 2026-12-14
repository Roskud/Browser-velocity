//! The HTTP/2 stream that carries a VLESS connection: one request whose body
//! holds what the browser sends and whose response body holds what the
//! server sends. The transports that use it (gRPC and XHTTP) differ only in
//! the request they make and in how the bytes are framed.

use std::time::Duration;

use bytes::Bytes;
use h2::{client::ResponseFuture, RecvStream, SendStream};
use http::{Request, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    codec,
    grpc::{self, Frames},
};
use crate::proxy::upstream::{BoxIo, ConnectError, FailureKind, Stage};

/// Bytes read from the browser's side at a time.
const CHUNK: usize = 16 * 1024;
/// Bytes buffered between the browser's side of the stream and the task.
const PIPE: usize = 64 * 1024;
/// How long the server may take to answer the request.
const ANSWER: Duration = Duration::from_secs(60);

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
    let failed = |detail: String| ConnectError::new(FailureKind::Protocol, Stage::Proxy, detail);
    let (sender, connection) = h2::client::handshake(io)
        .await
        .map_err(|err| failed(format!("HTTP/2 could not start: {err}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut sender = sender
        .ready()
        .await
        .map_err(|err| failed(format!("HTTP/2 is not ready: {err}")))?;
    let (response, send) = sender
        .send_request(request, false)
        .map_err(|err| failed(format!("the stream could not be opened: {err}")))?;

    let (app, theirs) = tokio::io::duplex(PIPE);
    let (from_app, to_app) = tokio::io::split(app);
    tokio::spawn(uplink(send, from_app, framing, header));
    tokio::spawn(downlink(response, to_app, framing));
    Ok(Box::new(theirs))
}

/// The browser's side: the VLESS request first, then what the browser sends.
async fn uplink(
    mut send: SendStream<Bytes>,
    mut from_app: impl AsyncRead + Unpin,
    framing: Framing,
    header: Vec<u8>,
) {
    if send_bytes(&mut send, framing.encode(&header))
        .await
        .is_err()
    {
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
async fn downlink(response: ResponseFuture, mut to_app: impl AsyncWrite + Unpin, framing: Framing) {
    let response = match tokio::time::timeout(ANSWER, response).await {
        Ok(Ok(response)) => response,
        _ => return,
    };
    if response.status() != StatusCode::OK {
        return;
    }
    let mut body: RecvStream = response.into_body();
    let mut frames = Frames::default();
    let mut header = ResponseHeader::default();
    while let Some(next) = body.data().await {
        let Ok(chunk) = next else { return };
        let _ = body.flow_control().release_capacity(chunk.len());
        match framing {
            Framing::Raw => {
                if !write_payload(&mut header, &mut to_app, &chunk).await {
                    return;
                }
            }
            Framing::Grpc => {
                frames.push(&chunk);
                loop {
                    match frames.next_data() {
                        Ok(Some(data)) => {
                            if !write_payload(&mut header, &mut to_app, &data).await {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
            }
        }
    }
    let _ = to_app.shutdown().await;
}
