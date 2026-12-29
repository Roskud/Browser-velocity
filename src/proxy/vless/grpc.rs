//! The gRPC transport of VLESS: a bidirectional gRPC stream whose messages
//! carry the bytes of the VLESS stream, as Xray's `grpc` transport does.
//!
//! A message is `Hunk { bytes data = 1; }` in protobuf, sent in gRPC's
//! framing: one byte (0: not compressed), the length of the message as four
//! bytes big-endian, then the message. The stream is a POST to
//! `/<service name>/Tun` over HTTP/2.

use http::{header, Method, Request, Version};
use tokio::io::{AsyncRead, AsyncWrite};

use super::h2link::{self, Framing};
use crate::proxy::upstream::{BoxIo, ConnectError, FailureKind, Stage};

/// The name of the stream: the last part of the path, as Xray's default
/// configuration uses it.
const STREAM: &str = "Tun";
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
    let mut framed = Vec::with_capacity(data.len() + 21);
    // Reserve the 5-byte gRPC prefix (uncompressed flag + 4-byte length),
    // encode the protobuf Hunk directly after it, then backfill the length.
    framed.extend_from_slice(&[0u8; 5]);
    // Field 1 (`data`), wire type 2: a tag, the length, the bytes.
    framed.push(0x0a);
    push_varint(&mut framed, data.len() as u64);
    framed.extend_from_slice(data);
    let message_len = (framed.len() - 5) as u32;
    framed[1..5].copy_from_slice(&message_len.to_be_bytes());
    framed
}

/// Takes the complete gRPC messages out of what the server sent.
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

    /// The data of the next complete message, if one is complete. An empty
    /// message has no data.
    pub fn next_data(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        let pending = &self.buffer[self.offset..];
        if pending.len() < 5 {
            return Ok(None);
        }
        if pending[0] != 0 {
            return Err(FrameError::Compressed);
        }
        let length = u32::from_be_bytes([pending[1], pending[2], pending[3], pending[4]]) as usize;
        if length > MAX_MESSAGE {
            return Err(FrameError::TooLarge(length));
        }
        if pending.len() < 5 + length {
            return Ok(None);
        }
        let data = hunk_data(&pending[5..5 + length])?;
        self.offset += 5 + length;
        if self.offset == self.buffer.len() {
            self.buffer.clear();
            self.offset = 0;
        } else if self.offset >= 4096 && self.offset * 2 >= self.buffer.len() {
            self.buffer.drain(..self.offset);
            self.offset = 0;
        }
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
                let length = usize::try_from(read_varint(message, &mut position)?)
                    .map_err(|_| FrameError::NotHunk)?;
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
        // On the 10th byte (shift 63) only bit 0 fits in u64.
        if shift == 63 && byte > 0x01 {
            return Err(FrameError::NotHunk);
        }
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
/// returns a byte stream to the destination. `scheme` is `https` for a
/// secured connection and `http` otherwise.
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
    connect_with_fault(io, scheme, authority, service, header, None).await
}

/// Like [`connect`], also reporting pre-response HTTP/2 failures via `on_fault`.
pub async fn connect_with_fault<IO>(
    io: IO,
    scheme: &str,
    authority: &str,
    service: &str,
    header: Vec<u8>,
    on_fault: Option<h2link::FaultHook>,
) -> Result<BoxIo, ConnectError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut header = zeroize::Zeroizing::new(header);
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@'))
        || service.chars().any(char::is_control)
    {
        return Err(ConnectError::new(
            FailureKind::Protocol,
            Stage::Proxy,
            "the gRPC address contains a disallowed scheme, character, or empty host".to_string(),
        ));
    }
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("{scheme}://{authority}/{service}/{STREAM}"))
        .version(Version::HTTP_2)
        .header(header::CONTENT_TYPE, "application/grpc")
        .header("te", "trailers")
        .header(header::USER_AGENT, "Velocity-Browser")
        .body(())
        .map_err(|err| {
            ConnectError::new(
                FailureKind::Protocol,
                Stage::Proxy,
                format!("the gRPC request could not be made: {err}"),
            )
        })?;
    h2link::connect_with_fault(
        io,
        request,
        Framing::Grpc,
        std::mem::take(&mut *header),
        on_fault,
    )
    .await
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

    #[test]
    fn batched_frames_drain_and_compact_cleanly() {
        let mut wire = Vec::new();
        for i in 0u32..200 {
            wire.extend(frame(&[i as u8; 64]));
        }
        let mut frames = Frames::default();
        frames.push(&wire);
        for i in 0u32..200 {
            let payload = frames.next_data().unwrap().expect("frame present");
            assert_eq!(payload, vec![i as u8; 64]);
        }
        assert_eq!(frames.next_data().unwrap(), None);
        assert!(frames.buffer.is_empty());
        assert_eq!(frames.offset, 0);
    }

    #[test]
    fn overlong_10th_byte_varint_is_rejected() {
        let mut pos = 0;
        let max_valid = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(read_varint(&max_valid, &mut pos), Ok(u64::MAX));
        let mut pos = 0;
        let overflowing = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02];
        assert_eq!(
            read_varint(&overflowing, &mut pos),
            Err(FrameError::NotHunk)
        );
    }

    #[test]
    fn hunk_data_skips_fixed_fields_and_concatenates_chunks() {
        // field 2 fixed64 (tag 0x11), field 1 "hi", field 3 fixed32 (tag 0x1d), field 1 "!"
        let msg = [
            0x11, 1, 2, 3, 4, 5, 6, 7, 8, 0x0a, 2, b'h', b'i', 0x1d, 1, 2, 3, 4, 0x0a, 1, b'!',
        ];
        assert_eq!(hunk_data(&msg), Ok(b"hi!".to_vec()));
        assert_eq!(hunk_data(&[0x11, 1, 2, 3]), Err(FrameError::NotHunk));
        assert_eq!(hunk_data(&[0x1d, 1, 2]), Err(FrameError::NotHunk));
    }

    #[tokio::test]
    async fn connect_rejects_empty_or_control_address_parts() {
        for (scheme, authority, service) in [
            ("https", "", "svc"),
            ("https", "example.com\r\n", "svc"),
            ("https", "example.com/evil", "svc"),
            ("https", "example.com?x=1", "svc"),
            ("https", "example.com#frag", "svc"),
            ("https", "user@example.com", "svc"),
            ("https", "example.com ", "svc"),
            ("https", "example.com", "svc\0"),
            ("http\n", "example.com", "svc"),
            ("ftp", "example.com", "svc"),
        ] {
            let (client, _server) = tokio::io::duplex(64);
            let err = connect(client, scheme, authority, service, b"secret".to_vec())
                .await
                .err()
                .expect("invalid gRPC address must be rejected");
            assert_eq!(
                err.kind,
                FailureKind::Protocol,
                "{scheme}://{authority}/{service}"
            );
        }
    }

    #[test]
    fn frames_reject_invalid_wire_types_and_accept_exact_max_message() {
        for bad_tag in [0x0bu8, 0x0c, 0x0e, 0x0f] {
            assert_eq!(hunk_data(&[bad_tag]), Err(FrameError::NotHunk));
        }
        let mut frames = Frames::default();
        let max_len = (MAX_MESSAGE as u32).to_be_bytes();
        frames.push(&[0, max_len[0], max_len[1], max_len[2], max_len[3]]);
        // Header is valid and at the exact limit, just waiting for payload bytes.
        assert_eq!(frames.next_data(), Ok(None));
    }
}
