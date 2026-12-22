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
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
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
    let request = builder.body(()).map_err(|err| {
        ConnectError::new(
            FailureKind::Protocol,
            Stage::Proxy,
            format!("the XHTTP request could not be made: {err}"),
        )
    })?;
    h2link::connect_with_fault(io, request, Framing::Raw, header, on_fault).await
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
}
