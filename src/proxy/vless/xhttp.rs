//! The XHTTP transport of VLESS (Xray's `splithttp`), in its stream-one form:
//! one POST whose body carries what the browser sends and whose response
//! carries what the server sends, over HTTP/2 inside REALITY or TLS. This is
//! what Xray uses for XHTTP under REALITY in its default (`auto`) mode.
//!
//! The server accepts the request when the path is its own and the query of
//! the `Referer` header carries a padding of 100 to 1000 characters
//! (`x_padding`); nothing else of the request is checked.

use http::{header, Method, Request, Version};
use tokio::io::{AsyncRead, AsyncWrite};
use zeroize::Zeroizing;

use super::h2link::{self, Framing};
use crate::proxy::upstream::{BoxIo, ConnectError, FailureKind, Stage};

/// The lengths of padding the server accepts (inclusive).
pub const PADDING: (u32, u32) = (100, 1000);

/// Opens the stream over `io`. `path` is the path of the server's XHTTP
/// inbound, with a query if the link has one; `authority` is the host the
/// request names. `header` (the VLESS request) goes first.
pub async fn connect<IO>(
    io: IO,
    authority: &str,
    path: &str,
    no_grpc_header: bool,
    header: Vec<u8>,
) -> Result<BoxIo, ConnectError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    connect_with_fault(io, authority, path, no_grpc_header, header, None).await
}

/// Like [`connect`], also reporting pre-response HTTP/2 failures via `on_fault`.
pub async fn connect_with_fault<IO>(
    io: IO,
    authority: &str,
    path: &str,
    no_grpc_header: bool,
    header: Vec<u8>,
    on_fault: Option<h2link::FaultHook>,
) -> Result<BoxIo, ConnectError>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut header = Zeroizing::new(header);
    let request = build_request(authority, path, no_grpc_header)?;
    let raw = std::mem::take(&mut *header);
    h2link::connect_with_fault(io, request, Framing::Raw, raw, on_fault).await
}

fn build_request(
    authority: &str,
    path: &str,
    no_grpc_header: bool,
) -> Result<Request<()>, ConnectError> {
    let bad = |detail: String| ConnectError::new(FailureKind::Protocol, Stage::Proxy, detail);
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@'))
    {
        return Err(bad("the XHTTP authority is not valid".into()));
    }
    if path.chars().any(char::is_control) {
        return Err(bad("the XHTTP path is not valid".into()));
    }
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
    };
    let route = if route.starts_with('/') {
        route.to_string()
    } else {
        format!("/{route}")
    };
    let url = match query {
        Some(query) => format!("https://{authority}{route}?{query}"),
        None => format!("https://{authority}{route}"),
    };
    let referer = format!(
        "https://{authority}{route}?x_padding={}",
        "X".repeat(padding_length())
    );
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(url)
        .version(Version::HTTP_2)
        .header(header::REFERER, referer)
        .header(header::USER_AGENT, "Velocity-Browser");
    if !no_grpc_header {
        builder = builder.header(header::CONTENT_TYPE, "application/grpc");
    }
    builder
        .body(())
        .map_err(|err| bad(format!("the XHTTP request could not be made: {err}")))
}

/// A padding length in the range the server accepts.
fn padding_length() -> usize {
    let mut bytes = [0u8; 4];
    // Without randomness the minimum still passes the server's check.
    let drawn = match getrandom::fill(&mut bytes) {
        Ok(()) => u32::from_le_bytes(bytes),
        Err(_) => 0,
    };
    let span = PADDING.1 - PADDING.0 + 1;
    (PADDING.0 + drawn % span) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_padding_is_always_in_the_range_the_server_accepts() {
        for _ in 0..200 {
            let length = padding_length() as u32;
            assert!((PADDING.0..=PADDING.1).contains(&length), "{length}");
        }
    }

    #[test]
    fn build_request_normalizes_path_and_keeps_query_out_of_referer() {
        let req = build_request("example.com", "stream/?foo=bar", false).unwrap();
        assert_eq!(req.uri(), "https://example.com/stream/?foo=bar");
        assert_eq!(req.headers()[header::CONTENT_TYPE], "application/grpc");
        let referer = req.headers()[header::REFERER].to_str().unwrap();
        assert!(referer.starts_with("https://example.com/stream/?x_padding="));
        assert!(!referer.contains("foo=bar"));

        let no_ct = build_request("example.com", "", true).unwrap();
        assert_eq!(no_ct.uri(), "https://example.com/");
        assert!(!no_ct.headers().contains_key(header::CONTENT_TYPE));
    }

    #[test]
    fn build_request_rejects_empty_authority_and_control_chars() {
        for bad_auth in [
            "",
            "example.com\r\nX:1",
            "example.com\0",
            "example.com/evil",
            "example.com?x=1",
            "example.com#frag",
            "user@example.com",
            "example.com ",
        ] {
            assert!(
                build_request(bad_auth, "/x/", false).is_err(),
                "{bad_auth:?}"
            );
        }
        assert!(build_request("example.com", "/x/\n", false).is_err());
        assert!(build_request("example.com", "/x/\0", false).is_err());
        let v6 = build_request("[2001:db8::1]:443", "/x/", false).unwrap();
        assert_eq!(v6.uri(), "https://[2001:db8::1]:443/x/");
    }

    #[tokio::test]
    async fn connect_with_fault_rejects_invalid_authority_before_io() {
        let (client, _server) = tokio::io::duplex(64);
        let err = connect_with_fault(
            client,
            "evil@example.com",
            "/x/",
            false,
            b"secret-vless-uuid".to_vec(),
            None,
        )
        .await
        .err()
        .expect("invalid authority must be rejected");
        assert_eq!(err.kind, FailureKind::Protocol);
        assert_eq!(err.stage, Stage::Proxy);
    }
}
