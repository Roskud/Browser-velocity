//! The gRPC transport of VLESS: a bidirectional gRPC stream whose messages
//! carry the bytes of the VLESS stream, as Xray's `grpc` transport does.
//!
//! A message is `Hunk { bytes data = 1; }` in protobuf, sent in gRPC's
//! framing: one byte (0: not compressed), the length of the message as four
//! bytes big-endian, then the message. The stream is a POST to
//! `/<service name>/Tun` over HTTP/2.

use std::{io, time::Duration};

use bytes::Bytes;
use h2::{client::SendRequest, RecvStream, SendStream};
use http::{header, Method, Request, StatusCode, Version};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::codec;
use crate::proxy::upstream::{BoxIo, ConnectError, FailureKind, Stage};

/// The name of the stream: the last part of the path, as Xray's default
/// configuration uses it.
const STREAM: &str = "Tun";
/// Bytes read from the browser's side at a time, in one message.
const CHUNK: usize = 16 * 1024;
/// Bytes buffered between the browser's side of the stream and the task.
const PIPE: usize = 64 * 1024;
/// The largest message accepted from the server.
pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// What goes wrong with the framing of a message.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("a compressed gRPC message")]
    Compressed,
    #[error("a message of {0} bytes is larger than the import takes")]
    TooLarge(usize),
    #[error("a message that is not a protobuf Hunk")]
    NotHunk,
}

/// A message carrying `data`, in gRPC's framing.
pub fn frame(data: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(data.len() + 16);
    // Field 1 (`data`), wire type 2: a tag, the length, the bytes.
    message.push(0x0a);
    push_varint(&mut message, data.len() as u64);
    message.extend_from_slice(data);
    let mut framed = Vec::with_capacity(message.len() + 5);
    framed.push(0);
    framed.extend_from_slice(&(message.len() as u32).to_be_bytes());
    framed.extend_from_slice(&message);
    framed
}

/// Takes the complete gRPC messages out of what the server sent.
#[derive(Default)]
pub struct Frames {
    buffer: Vec<u8>,
}

impl Frames {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The data of the next complete message, if one is complete. An empty
    /// message has no data.
    pub fn next_data(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if self.buffer.len() < 5 {
            return Ok(None);
        }
        if self.buffer[0] != 0 {
            return Err(FrameError::Compressed);
        }
        let length = u32::from_be_bytes([
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
            self.buffer[4],
        ]) as usize;
        if length > MAX_MESSAGE {
            return Err(FrameError::TooLarge(length));
        }
        if self.buffer.len() < 5 + length {
            return Ok(None);
        }
        let data = hunk_data(&self.buffer[5..5 + length])?;
        self.buffer.drain(..5 + length);
        Ok(Some(data))
    }
}

/// The `data` field of a protobuf message: the bytes of its field 1.
fn hunk_data(message: &[u8]) -> Result<Vec<u8>, FrameError> {
    let mut data = Vec::new();
    let mut position = 0;
    while position < message.len() {
        let key = read_varint(message, &mut position)?;
        let field = key >> 3;
        match key & 7 {
            // Length-delimited.
            2 => {
                let length = read_varint(message, &mut position)? as usize;
                let end = position
                    .checked_add(length)
                    .filter(|end| *end <= message.len())
                    .ok_or(FrameError::NotHunk)?;
                if field == 1 {
                    data.extend_from_slice(&message[position..end]);
                }
                position = end;
            }
            // Varint.
            0 => {
                read_varint(message, &mut position)?;
            }
            // Fixed 64-bit and 32-bit.
            1 => position = skip(message, position, 8)?,
            5 => position = skip(message, position, 4)?,
            _ => return Err(FrameError::NotHunk),
        }
    }
    Ok(data)
}

fn skip(message: &[u8], position: usize, count: usize) -> Result<usize, FrameError> {
    position
        .checked_add(count)
        .filter(|end| *end <= message.len())
        .ok_or(FrameError::NotHunk)
}

fn read_varint(message: &[u8], position: &mut usize) -> Result<u64, FrameError> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *message.get(*position).ok_or(FrameError::NotHunk)?;
        *position += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(FrameError::NotHunk)
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Opens the gRPC stream over `io` (TLS, REALITY, or a plain socket) and
/// returns a byte stream to the destination: `header` (the VLESS request)
/// goes first, and the response header of VLESS is taken off what comes
/// back. `scheme` is `https` for a secured connection and `http` otherwise.
pub async fn connect<IO>(
    io: IO,
    scheme: &str,
    authority: &str,
    service: &str,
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
    let mut sender: SendRequest<Bytes> = sender
        .ready()
        .await
        .map_err(|err| failed(format!("HTTP/2 is not ready: {err}")))?;
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("{scheme}://{authority}/{service}/{STREAM}"))
        .version(Version::HTTP_2)
        .header(header::CONTENT_TYPE, "application/grpc")
        .header("te", "trailers")
        .header(header::USER_AGENT, "Velocity-Browser")
        .body(())
        .map_err(|err| failed(format!("the gRPC request could not be made: {err}")))?;
    let (response, send) = sender
        .send_request(request, false)
        .map_err(|err| failed(format!("the gRPC stream could not be opened: {err}")))?;

    let (app, theirs) = tokio::io::duplex(PIPE);
    let (from_app, to_app) = tokio::io::split(app);
    tokio::spawn(uplink(send, from_app, header));
    tokio::spawn(downlink(response, to_app));
    Ok(Box::new(theirs))
}

/// The browser's side: the VLESS request first, then what the browser sends,
/// each read as one message.
async fn uplink(
    mut send: SendStream<Bytes>,
    mut from_app: impl AsyncRead + Unpin,
    header: Vec<u8>,
) {
    if send_bytes(&mut send, &frame(&header)).await.is_err() {
        return;
    }
    let mut buffer = vec![0u8; CHUNK];
    loop {
        match from_app.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if send_bytes(&mut send, &frame(&buffer[..read]))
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

/// Sends `bytes` through the stream, waiting for the window to allow it.
async fn send_bytes(send: &mut SendStream<Bytes>, bytes: &[u8]) -> io::Result<()> {
    let mut rest = Bytes::copy_from_slice(bytes);
    while !rest.is_empty() {
        send.reserve_capacity(rest.len());
        let available = std::future::poll_fn(|cx| send.poll_capacity(cx))
            .await
            .ok_or(io::ErrorKind::BrokenPipe)?
            .map_err(io::Error::other)?;
        if available == 0 {
            continue;
        }
        let part = rest.split_to(available.min(rest.len()));
        send.send_data(part, false).map_err(io::Error::other)?;
    }
    Ok(())
}

/// The server's side: the messages it sends, with the VLESS response header
/// taken off, go to the browser.
async fn downlink(response: h2::client::ResponseFuture, mut to_app: impl AsyncWrite + Unpin) {
    let response = match tokio::time::timeout(Duration::from_secs(60), response).await {
        Ok(Ok(response)) => response,
        _ => return,
    };
    if response.status() != StatusCode::OK {
        return;
    }
    let mut body: RecvStream = response.into_body();
    let mut frames = Frames::default();
    let mut header = Vec::new();
    let mut header_done = false;
    while let Some(next) = body.data().await {
        let Ok(chunk) = next else { return };
        let _ = body.flow_control().release_capacity(chunk.len());
        frames.push(&chunk);
        loop {
            let data = match frames.next_data() {
                Ok(Some(data)) => data,
                Ok(None) => break,
                Err(_) => return,
            };
            let payload = if header_done {
                data
            } else {
                header.extend_from_slice(&data);
                match codec::response_len(&header) {
                    Ok(Some(length)) => {
                        header_done = true;
                        header.split_off(length)
                    }
                    Ok(None) => continue,
                    Err(_) => return,
                }
            };
            if !payload.is_empty() && to_app.write_all(&payload).await.is_err() {
                return;
            }
        }
    }
    let _ = to_app.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_framed_as_a_hunk() {
        // data = "hi": tag 0x0a, length 2, the bytes; prefixed with the
        // compression flag and the length of that message (4 bytes).
        assert_eq!(frame(b"hi"), [0, 0, 0, 0, 4, 0x0a, 2, b'h', b'i']);
        assert_eq!(frame(b""), [0, 0, 0, 0, 2, 0x0a, 0]);
    }

    #[test]
    fn frames_come_back_whole_however_they_are_split() {
        let mut wire = frame(b"hello");
        wire.extend(frame(&[7u8; 300]));
        let mut frames = Frames::default();
        let mut out = Vec::new();
        for byte in &wire {
            frames.push(&[*byte]);
            while let Some(data) = frames.next_data().unwrap() {
                out.push(data);
            }
        }
        assert_eq!(out, vec![b"hello".to_vec(), vec![7u8; 300]]);
    }

    #[test]
    fn an_empty_message_has_no_data_and_unknown_fields_are_skipped() {
        let mut frames = Frames::default();
        // A message with an unknown varint field 2 (tag 0x10) and then data.
        let message = [0x10, 0x05, 0x0a, 0x01, b'x'];
        let mut wire = vec![0, 0, 0, 0, message.len() as u8];
        wire.extend_from_slice(&message);
        frames.push(&wire);
        assert_eq!(frames.next_data().unwrap(), Some(b"x".to_vec()));
        frames.push(&[0, 0, 0, 0, 0]);
        assert_eq!(frames.next_data().unwrap(), Some(Vec::new()));
    }

    #[test]
    fn compressed_and_oversized_messages_are_refused() {
        let mut frames = Frames::default();
        frames.push(&[1, 0, 0, 0, 0]);
        assert_eq!(frames.next_data(), Err(FrameError::Compressed));
        let mut frames = Frames::default();
        let length = (MAX_MESSAGE as u32 + 1).to_be_bytes();
        frames.push(&[0, length[0], length[1], length[2], length[3]]);
        assert_eq!(
            frames.next_data(),
            Err(FrameError::TooLarge(MAX_MESSAGE + 1))
        );
    }

    #[test]
    fn a_message_that_is_not_a_hunk_is_refused() {
        // Field 1 with a length that runs past the message.
        let message = [0x0a, 0x09, b'x'];
        let mut wire = vec![0, 0, 0, 0, message.len() as u8];
        wire.extend_from_slice(&message);
        let mut frames = Frames::default();
        frames.push(&wire);
        assert_eq!(frames.next_data(), Err(FrameError::NotHunk));
    }
}
