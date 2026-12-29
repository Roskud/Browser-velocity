//! The bytes of Hysteria 2 on a QUIC stream: QUIC's variable-length
//! integers, the request that opens a TCP connection, and the answer to it.
//!
//! ```text
//! request:  varint 0x401 | varint address length | address | varint padding length | padding
//! answer:   status byte (0: connected) | varint message length | message | varint padding length | padding
//! ```
//!
//! The padding only hides the lengths of the messages; its bytes do not
//! matter, so it is random.

use tokio::io::{AsyncRead, AsyncReadExt};

/// The frame type that opens a TCP connection on a new stream.
pub const TCP_REQUEST: u64 = 0x401;
/// The longest address the server takes (its own limit).
pub const MAX_ADDRESS_BYTES: usize = 2048;
/// The longest message in an answer, and the longest padding either way.
const MAX_MESSAGE_BYTES: usize = 2048;
const MAX_PADDING_BYTES: usize = 4096;
/// The padding of a request and of an answer: lengths drawn from these ranges.
const REQUEST_PADDING: (usize, usize) = (64, 512);

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("the address is longer than the server takes ({0} bytes)")]
    AddressTooLong(usize),
    #[error("the server sent a message or padding that is too long ({0} bytes)")]
    TooLong(u64),
    #[error("the stream ended in the middle of the server's answer")]
    Truncated,
    #[error("the random bytes for the padding could not be made")]
    Random,
}

/// Appends `value` as a QUIC variable-length integer (RFC 9000, 16). The
/// values written here are lengths and frame types: far below 2^62.
pub fn push_varint(out: &mut Vec<u8>, value: u64) {
    debug_assert!(value < 1 << 62, "a QUIC varint holds less than 2^62");
    match value {
        0..=0x3f => out.push(value as u8),
        0x40..=0x3fff => out.extend_from_slice(&((value as u16) | 0x4000).to_be_bytes()),
        0x4000..=0x3fff_ffff => {
            out.extend_from_slice(&((value as u32) | 0x8000_0000).to_be_bytes())
        }
        _ => out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

/// Reads a QUIC variable-length integer.
pub async fn read_varint<R: AsyncRead + Unpin>(reader: &mut R) -> Result<u64, FrameError> {
    let first = reader.read_u8().await.map_err(|_| FrameError::Truncated)?;
    let length = 1usize << (first >> 6);
    let mut value = u64::from(first & 0x3f);
    for _ in 1..length {
        let byte = reader.read_u8().await.map_err(|_| FrameError::Truncated)?;
        value = (value << 8) | u64::from(byte);
    }
    Ok(value)
}

/// Random padding of a length in `range` (both ends included).
pub fn padding(range: (usize, usize)) -> Result<Vec<u8>, FrameError> {
    let (low, high) = range;
    let mut draw = [0u8; 2];
    getrandom::fill(&mut draw).map_err(|_| FrameError::Random)?;
    let length = low + usize::from(u16::from_le_bytes(draw)) % (high - low + 1);
    let mut bytes = vec![0u8; length];
    getrandom::fill(&mut bytes).map_err(|_| FrameError::Random)?;
    Ok(bytes)
}

/// The request that opens a TCP connection to `address` (`host:port`, the
/// host in brackets if it is an IPv6 address).
pub fn tcp_request(address: &str) -> Result<Vec<u8>, FrameError> {
    if address.len() > MAX_ADDRESS_BYTES {
        return Err(FrameError::AddressTooLong(address.len()));
    }
    let padding = padding(REQUEST_PADDING)?;
    let mut out = Vec::with_capacity(address.len() + padding.len() + 8);
    push_varint(&mut out, TCP_REQUEST);
    push_varint(&mut out, address.len() as u64);
    out.extend_from_slice(address.as_bytes());
    push_varint(&mut out, padding.len() as u64);
    out.extend_from_slice(&padding);
    Ok(out)
}

/// What the server answered to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The server connected to the destination: the stream carries its bytes.
    Connected,
    /// The server could not, and says why.
    Refused(String),
}

async fn discard_bytes<R: AsyncRead + Unpin>(
    reader: &mut R,
    length: usize,
) -> Result<(), FrameError> {
    let mut remaining = length;
    let mut discard = [0u8; 512];
    while remaining > 0 {
        let take = remaining.min(discard.len());
        reader
            .read_exact(&mut discard[..take])
            .await
            .map_err(|_| FrameError::Truncated)?;
        remaining -= take;
    }
    Ok(())
}

/// Reads the server's answer to a request, and the padding after it.
pub async fn read_answer<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Answer, FrameError> {
    let status = reader.read_u8().await.map_err(|_| FrameError::Truncated)?;
    let message_length = read_varint(reader).await?;
    if message_length > MAX_MESSAGE_BYTES as u64 {
        return Err(FrameError::TooLong(message_length));
    }
    let message = if status == 0 {
        discard_bytes(reader, message_length as usize).await?;
        Vec::new()
    } else {
        let mut bytes = vec![0; message_length as usize];
        reader
            .read_exact(&mut bytes)
            .await
            .map_err(|_| FrameError::Truncated)?;
        bytes
    };
    let padding_length = read_varint(reader).await?;
    if padding_length > MAX_PADDING_BYTES as u64 {
        return Err(FrameError::TooLong(padding_length));
    }
    discard_bytes(reader, padding_length as usize).await?;
    Ok(if status == 0 {
        Answer::Connected
    } else {
        Answer::Refused(String::from_utf8_lossy(&message).into_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The padding a server's answer carries (the client only reads answers;
    /// the test makes one the way the server does).
    const ANSWER_PADDING: (usize, usize) = (128, 1024);

    #[test]
    fn varints_are_the_quic_encoding() {
        // RFC 9000, appendix A.1: 37 -> 25; 15293 -> 7b bd; 494878333 -> 9d 7f 3e 7d.
        let mut out = Vec::new();
        push_varint(&mut out, 37);
        assert_eq!(out, [0x25]);
        out.clear();
        push_varint(&mut out, 15293);
        assert_eq!(out, [0x7b, 0xbd]);
        out.clear();
        push_varint(&mut out, 494_878_333);
        assert_eq!(out, [0x9d, 0x7f, 0x3e, 0x7d]);
        // The frame type 0x401 takes two bytes.
        out.clear();
        push_varint(&mut out, TCP_REQUEST);
        assert_eq!(out, [0x44, 0x01]);
    }

    #[tokio::test]
    async fn varints_read_back_whatever_was_written() {
        for value in [0u64, 1, 63, 64, 16383, 16384, 1 << 30, (1 << 62) - 1] {
            let mut out = Vec::new();
            push_varint(&mut out, value);
            let mut reader = &out[..];
            assert_eq!(read_varint(&mut reader).await.unwrap(), value);
            assert!(reader.is_empty());
        }
    }

    #[tokio::test]
    async fn a_request_carries_the_address_and_padding_in_range() {
        let request = tcp_request("example.com:443").unwrap();
        let mut reader = &request[..];
        assert_eq!(read_varint(&mut reader).await.unwrap(), TCP_REQUEST);
        let length = read_varint(&mut reader).await.unwrap() as usize;
        let (address, rest) = reader.split_at(length);
        assert_eq!(address, b"example.com:443");
        let mut rest = rest;
        let padding = read_varint(&mut rest).await.unwrap() as usize;
        assert!((REQUEST_PADDING.0..=REQUEST_PADDING.1).contains(&padding));
        assert_eq!(rest.len(), padding);
    }

    #[test]
    fn an_address_longer_than_the_server_takes_is_refused() {
        let long = "a".repeat(MAX_ADDRESS_BYTES + 1);
        assert!(matches!(
            tcp_request(&long),
            Err(FrameError::AddressTooLong(_))
        ));
    }

    #[tokio::test]
    async fn the_answer_says_whether_the_server_connected() {
        let mut ok = vec![0u8];
        push_varint(&mut ok, 0);
        let padding = padding(ANSWER_PADDING).unwrap();
        push_varint(&mut ok, padding.len() as u64);
        ok.extend_from_slice(&padding);
        // Bytes of the stream follow the answer; they are not read here.
        ok.extend_from_slice(b"HTTP/1.1 200");
        let mut reader = &ok[..];
        assert_eq!(read_answer(&mut reader).await.unwrap(), Answer::Connected);
        assert_eq!(reader, b"HTTP/1.1 200");

        let mut refused = vec![1u8];
        push_varint(&mut refused, 4);
        refused.extend_from_slice(b"dial");
        push_varint(&mut refused, 0);
        let mut reader = &refused[..];
        assert_eq!(
            read_answer(&mut reader).await.unwrap(),
            Answer::Refused("dial".into())
        );
    }

    #[tokio::test]
    async fn an_answer_that_is_cut_short_or_too_long_is_refused() {
        let mut reader = &[0u8, 5, b'a'][..];
        assert!(matches!(
            read_answer(&mut reader).await,
            Err(FrameError::Truncated)
        ));
        let mut huge = vec![0u8];
        push_varint(&mut huge, MAX_MESSAGE_BYTES as u64 + 1);
        let mut reader = &huge[..];
        assert!(matches!(
            read_answer(&mut reader).await,
            Err(FrameError::TooLong(_))
        ));

        // Max valid padding (4096 bytes) drains cleanly across 512-byte chunks.
        let mut max_pad = vec![0u8, 0u8];
        push_varint(&mut max_pad, MAX_PADDING_BYTES as u64);
        max_pad.extend(std::iter::repeat_n(0xaa, MAX_PADDING_BYTES));
        max_pad.extend_from_slice(b"OK");
        let mut reader = &max_pad[..];
        assert_eq!(read_answer(&mut reader).await.unwrap(), Answer::Connected);
        assert_eq!(reader, b"OK");

        // Oversized padding is refused before reading.
        let mut over_pad = vec![0u8, 0u8];
        push_varint(&mut over_pad, MAX_PADDING_BYTES as u64 + 1);
        let mut reader = &over_pad[..];
        assert!(matches!(
            read_answer(&mut reader).await,
            Err(FrameError::TooLong(_))
        ));
    }

    #[tokio::test]
    async fn discard_bytes_handles_zero_chunk_boundaries_and_truncation() {
        let mut empty = &[][..];
        discard_bytes(&mut empty, 0).await.unwrap();

        for length in [1usize, 511, 512, 513, 1500] {
            let mut data: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
            data.extend_from_slice(b"TAIL");
            let mut reader = &data[..];
            discard_bytes(&mut reader, length).await.unwrap();
            assert_eq!(reader, b"TAIL", "length={length}");
        }

        let short = [0xaa; 512];
        let mut reader = &short[..];
        assert!(matches!(
            discard_bytes(&mut reader, 513).await,
            Err(FrameError::Truncated)
        ));
    }

    #[tokio::test]
    async fn read_answer_discards_ok_message_and_handles_max_address_and_bad_varints() {
        // Status 0 with max-length message and zero padding discards message cleanly.
        let mut ok_with_msg = vec![0u8];
        push_varint(&mut ok_with_msg, MAX_MESSAGE_BYTES as u64);
        ok_with_msg.extend(std::iter::repeat_n(b'm', MAX_MESSAGE_BYTES));
        push_varint(&mut ok_with_msg, 0);
        ok_with_msg.extend_from_slice(b"NEXT");
        let mut reader = &ok_with_msg[..];
        assert_eq!(read_answer(&mut reader).await.unwrap(), Answer::Connected);
        assert_eq!(reader, b"NEXT");

        // Non-UTF-8 refusal message is lossily decoded without panicking.
        let mut refused = vec![2u8];
        push_varint(&mut refused, 3);
        refused.extend_from_slice(&[b'x', 0xff, b'y']);
        push_varint(&mut refused, 0);
        let mut reader = &refused[..];
        assert_eq!(
            read_answer(&mut reader).await.unwrap(),
            Answer::Refused("x\u{fffd}y".into())
        );

        // Exact MAX_ADDRESS_BYTES succeeds; +1 fails.
        let exact = "a".repeat(MAX_ADDRESS_BYTES);
        assert!(tcp_request(&exact).is_ok());
        assert_eq!(padding((16, 16)).unwrap().len(), 16);

        // Truncated varints at every width fail with FrameError::Truncated.
        for truncated in [&[][..], &[0x44], &[0x80, 0x00, 0x01], &[0xc0, 0, 0, 0, 0]] {
            let mut reader = truncated;
            assert!(
                matches!(read_varint(&mut reader).await, Err(FrameError::Truncated)),
                "{truncated:?}"
            );
        }
    }
}
