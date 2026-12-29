//! The VLESS request and response headers.
//!
//! A connection begins with the client's request:
//!
//! ```text
//! version (1) = 0 | user id (16) | addons | command (1) | port (2, big endian) | address
//! ```
//!
//! `addons` is one length byte followed by that many bytes: nothing for the
//! plain flow, a small message naming the flow for `xtls-rprx-vision`. The
//! address is a type byte (1 = IPv4, 2 = name, 3 = IPv6) and the address;
//! a name is preceded by its length.
//!
//! The server answers with `version (1) | addons length (1) | addons`,
//! which it sends together with the first bytes from the destination - a
//! server never confirms on its own that it reached the destination.

use std::net::IpAddr;

use super::link::Flow;

/// The only version of the protocol.
pub const VERSION: u8 = 0;
/// "Open a TCP connection to the address that follows."
const COMMAND_TCP: u8 = 1;

const ADDRESS_IPV4: u8 = 1;
const ADDRESS_NAME: u8 = 2;
const ADDRESS_IPV6: u8 = 3;

/// The longest response header: two bytes and up to 255 bytes of addons.
pub const MAX_RESPONSE_HEADER: usize = 2 + 255;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("the destination name is too long for a VLESS request")]
    NameTooLong,
    #[error("the destination has no name")]
    EmptyName,
    #[error("the server answered with version {0} of the protocol")]
    BadVersion(u8),
}

/// The request for a TCP connection to `host:port` on behalf of `id`.
///
/// `host` is an address literal or a name; a name is sent as it is, so it is
/// the server that resolves it.
pub fn request(id: &[u8; 16], flow: Flow, host: &str, port: u16) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::with_capacity(64 + host.len());
    out.push(VERSION);
    out.extend_from_slice(id);
    match flow {
        Flow::Plain => out.push(0),
        Flow::Vision => {
            // The message `{ flow: "xtls-rprx-vision" }`: field 1, a string.
            let name = flow.as_str().as_bytes();
            out.push((name.len() + 2) as u8);
            out.push(0x0a);
            out.push(name.len() as u8);
            out.extend_from_slice(name);
        }
    }
    out.push(COMMAND_TCP);
    out.extend_from_slice(&port.to_be_bytes());
    let literal = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    match literal.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            out.push(ADDRESS_IPV4);
            out.extend_from_slice(&address.octets());
        }
        Ok(IpAddr::V6(address)) => {
            out.push(ADDRESS_IPV6);
            out.extend_from_slice(&address.octets());
        }
        Err(_) => {
            let name = host.as_bytes();
            if name.is_empty() {
                return Err(CodecError::EmptyName);
            }
            let length = u8::try_from(name.len()).map_err(|_| CodecError::NameTooLong)?;
            out.push(ADDRESS_NAME);
            out.push(length);
            out.extend_from_slice(name);
        }
    }
    Ok(out)
}

/// Reads the response header at the start of `bytes`.
///
/// Returns how many bytes it takes, or `None` if more bytes are needed.
pub fn response_len(bytes: &[u8]) -> Result<Option<usize>, CodecError> {
    let Some(&version) = bytes.first() else {
        return Ok(None);
    };
    if version != VERSION {
        return Err(CodecError::BadVersion(version));
    }
    let Some(&addons) = bytes.get(1) else {
        return Ok(None);
    };
    let total = 2 + usize::from(addons);
    Ok((bytes.len() >= total).then_some(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 16] = [
        0xb8, 0x31, 0x38, 0x1d, 0x63, 0x24, 0x4d, 0x53, 0xad, 0x4f, 0x8c, 0xda, 0x48, 0xb3, 0x08,
        0x11,
    ];

    #[test]
    fn a_request_for_a_name() {
        let bytes = request(&ID, Flow::Plain, "example.com", 443).unwrap();
        let mut expected = vec![0u8];
        expected.extend_from_slice(&ID);
        expected.push(0); // no addons
        expected.push(1); // TCP
        expected.extend_from_slice(&[0x01, 0xbb]);
        expected.push(2);
        expected.push(11);
        expected.extend_from_slice(b"example.com");
        assert_eq!(bytes, expected);
    }

    #[test]
    fn a_request_with_the_vision_flow() {
        let bytes = request(&ID, Flow::Vision, "198.51.100.7", 8443).unwrap();
        // version, id, then the addons: length 18, field 1 (string) of
        // length 16, the name of the flow.
        assert_eq!(bytes[17], 18);
        assert_eq!(&bytes[18..20], &[0x0a, 0x10]);
        assert_eq!(&bytes[20..36], b"xtls-rprx-vision");
        assert_eq!(bytes[36], 1);
        assert_eq!(&bytes[37..39], &8443u16.to_be_bytes());
        assert_eq!(&bytes[39..], &[1, 198, 51, 100, 7]);
    }

    #[test]
    fn address_literals_are_sent_as_addresses() {
        let v6 = request(&ID, Flow::Plain, "[2001:db8::1]", 80).unwrap();
        assert_eq!(v6[21], 3);
        assert_eq!(v6.len(), 22 + 16);
        assert_eq!(&v6[22..24], &[0x20, 0x01]);
        let bare = request(&ID, Flow::Plain, "2001:db8::1", 80).unwrap();
        assert_eq!(bare, v6);
        let mismatched = request(&ID, Flow::Plain, "[2001:db8::1", 80).unwrap();
        assert_eq!(mismatched[21], 2);
    }

    #[test]
    fn names_that_cannot_be_sent() {
        assert_eq!(
            request(&ID, Flow::Plain, &"a".repeat(256), 80),
            Err(CodecError::NameTooLong)
        );
        assert_eq!(
            request(&ID, Flow::Plain, "", 80),
            Err(CodecError::EmptyName)
        );
        assert!(request(&ID, Flow::Plain, &"a".repeat(255), 80).is_ok());
    }

    #[test]
    fn the_response_header() {
        assert_eq!(response_len(&[]), Ok(None));
        assert_eq!(response_len(&[0]), Ok(None));
        assert_eq!(response_len(&[0, 0]), Ok(Some(2)));
        assert_eq!(response_len(&[0, 0, b'H', b'T']), Ok(Some(2)));
        // Addons the server may send are skipped.
        assert_eq!(response_len(&[0, 3, 1, 2]), Ok(None));
        assert_eq!(response_len(&[0, 3, 1, 2, 3, b'x']), Ok(Some(5)));
        // Anything else is not a VLESS server answering.
        assert_eq!(
            response_len(b"HTTP/1.1 400"),
            Err(CodecError::BadVersion(b'H'))
        );
    }

    #[test]
    fn response_len_accepts_max_addons_and_vision_supports_ipv6() {
        let mut max_head = vec![0u8, 255];
        max_head.extend(std::iter::repeat_n(0u8, 254));
        assert_eq!(response_len(&max_head), Ok(None));
        max_head.push(0);
        max_head.extend_from_slice(b"data");
        assert_eq!(response_len(&max_head), Ok(Some(MAX_RESPONSE_HEADER)));

        let v6 = request(&ID, Flow::Vision, "[2001:db8::1]", 443).unwrap();
        assert_eq!(v6[17], 18);
        assert_eq!(v6[36], COMMAND_TCP);
        assert_eq!(v6[39], ADDRESS_IPV6);
        assert_eq!(v6.len(), 40 + 16);
    }

    #[test]
    fn request_and_response_boundaries_cover_ports_ipv4_mapped_and_versions() {
        // Port 0 and 65535 big-endian encoding.
        let low = request(&ID, Flow::Plain, "127.0.0.1", 0).unwrap();
        assert_eq!(&low[19..21], &[0x00, 0x00]);
        let high = request(&ID, Flow::Plain, "127.0.0.1", u16::MAX).unwrap();
        assert_eq!(&high[19..21], &[0xff, 0xff]);

        // IPv4-mapped IPv6 literals are encoded as ADDRESS_IPV6 (16 bytes).
        let mapped = request(&ID, Flow::Plain, "[::ffff:192.0.2.1]", 443).unwrap();
        let bare = request(&ID, Flow::Plain, "::ffff:192.0.2.1", 443).unwrap();
        assert_eq!(mapped, bare);
        assert_eq!(mapped[21], ADDRESS_IPV6);
        assert_eq!(mapped.len(), 22 + 16);

        // Vision flow with 255-byte domain name succeeds; 256-byte fails.
        let ok = request(&ID, Flow::Vision, &"b".repeat(255), 443).unwrap();
        assert_eq!(ok[39], ADDRESS_NAME);
        assert_eq!(ok[40], 255);
        assert_eq!(ok.len(), 41 + 255);
        assert_eq!(
            request(&ID, Flow::Vision, &"b".repeat(256), 443),
            Err(CodecError::NameTooLong)
        );
        assert_eq!(
            request(&ID, Flow::Vision, "", 443),
            Err(CodecError::EmptyName)
        );

        // Invalid response versions always fail cleanly.
        for version in [1u8, 2, 127, 255] {
            assert_eq!(
                response_len(&[version, 0]),
                Err(CodecError::BadVersion(version))
            );
        }
    }
}
