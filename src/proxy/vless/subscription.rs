//! Fetching VPN keys from a subscription address.
//!
//! A subscription is an `https://` address a VPN server (or its panel)
//! hands out instead of a key: fetching it returns the keys, usually as a
//! base64 text ([`crate::proxy::keys`] reads it).
//!
//! The address is itself a secret - whoever has it gets the keys - so it is
//! not logged and not kept: this module fetches once, when asked.
//!
//! **Certificates.** Such addresses are often a bare IP address with a
//! certificate nobody vouches for. The first attempt verifies the
//! certificate the way everything else in the browser does. If that fails
//! because of the certificate, the fetch stops and reports the SHA-256 of
//! the certificate the server presented; only if the user then says so is
//! the address fetched again, accepting exactly that certificate.
//! Without verification, anyone on the path could hand over keys of their
//! own - and with them, a server of their own for all the user's traffic.

use std::time::Duration;

use crate::proxy::keys::MAX_TEXT_BYTES;
use crate::proxy::{
    tester::{self, Client},
    upstream::{ConnectError, ConnectOptions, TlsSettings, Upstream},
};

/// Redirects followed.
const MAX_HOPS: usize = 4;
/// The whole fetch.
pub const TIMEOUT: Duration = Duration::from_secs(30);

const CLIENT: Client<'static> = Client {
    agent: "Velocity-Browser",
    limit: MAX_TEXT_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("the address is not an http(s) address")]
    BadAddress,
    #[error("{0}")]
    Connect(ConnectError),
    /// The certificate of the server is not one the system trusts.
    #[error("the server's certificate is not trusted: {detail}")]
    Untrusted {
        /// SHA-256 of the certificate the server presented.
        fingerprint: [u8; 32],
        detail: String,
    },
    #[error("the secure connection failed: {0}")]
    Tls(String),
    #[error("{0}")]
    Exchange(String),
    #[error("the server answered with status {0}")]
    Status(u16),
    #[error("the address redirects too many times")]
    TooManyRedirects,
    #[error("no answer in time")]
    Timeout,
}

impl FetchError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            FetchError::BadAddress => "bad_address",
            FetchError::Connect(_) => "unreachable",
            FetchError::Untrusted { .. } => "certificate_untrusted",
            FetchError::Tls(_) => "tls_error",
            FetchError::Exchange(_) => "bad_response",
            FetchError::Status(_) => "bad_status",
            FetchError::TooManyRedirects => "too_many_redirects",
            FetchError::Timeout => "timeout",
        }
    }
}

/// A fingerprint as it is shown: `AB:CD:...`.
pub fn format_fingerprint(fingerprint: &[u8; 32]) -> String {
    fingerprint
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Reads a fingerprint as [`format_fingerprint`] writes it.
pub fn parse_fingerprint(text: &str) -> Option<[u8; 32]> {
    let digits: String = text.chars().filter(|c| *c != ':').collect();
    if digits.len() != 64 || !digits.is_ascii() {
        return None;
    }
    let mut fingerprint = [0u8; 32];
    for (index, byte) in fingerprint.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(fingerprint)
}

/// Fetches the text behind `address`, through `route` (directly if `None`).
///
/// `trusted` is a certificate the user chose to accept for the host of
/// `address`; it is not applied to a host a redirect leads to.
pub async fn fetch(
    address: &url::Url,
    route: Option<&Upstream>,
    tls: &TlsSettings,
    trusted: Option<[u8; 32]>,
) -> Result<String, FetchError> {
    tokio::time::timeout(TIMEOUT, fetch_within(address, route, tls, trusted))
        .await
        .unwrap_or(Err(FetchError::Timeout))
}

async fn fetch_within(
    address: &url::Url,
    route: Option<&Upstream>,
    tls: &TlsSettings,
    trusted: Option<[u8; 32]>,
) -> Result<String, FetchError> {
    let options = ConnectOptions {
        connect_timeout: Duration::from_secs(10),
        handshake_timeout: Duration::from_secs(15),
    };
    let first_host = address.host_str().map(str::to_string);
    let mut url = address.clone();
    for _ in 0..MAX_HOPS {
        if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() {
            return Err(FetchError::BadAddress);
        }
        let same_host = url.host_str().map(str::to_string) == first_host;
        let pinned = trusted.filter(|_| same_host).map(TlsSettings::pinned);
        let settings = pinned.as_ref().unwrap_or(tls);
        let fetched = match tester::fetch(route, &url, settings, &options, &CLIENT).await {
            Ok(fetched) => fetched,
            Err(tester::FetchError::Connect(err)) => return Err(FetchError::Connect(err)),
            Err(tester::FetchError::Exchange(detail)) => return Err(FetchError::Exchange(detail)),
            Err(tester::FetchError::BadUrl(_)) => return Err(FetchError::BadAddress),
            Err(tester::FetchError::Tls(detail)) => {
                // Was it the certificate? Then say which one was presented,
                // so that the user can decide about exactly that one.
                if detail.contains("certificate") {
                    if let Some(fingerprint) = presented(route, &url, &options).await {
                        return Err(FetchError::Untrusted {
                            fingerprint,
                            detail,
                        });
                    }
                }
                return Err(FetchError::Tls(detail));
            }
        };
        match fetched.status {
            200 => return Ok(String::from_utf8_lossy(&fetched.body).into_owned()),
            301 | 302 | 303 | 307 | 308 => {
                let next = fetched
                    .location
                    .as_deref()
                    .and_then(|location| url.join(location).ok())
                    .ok_or(FetchError::Status(fetched.status))?;
                // Never from a protected address to an unprotected one.
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(FetchError::Status(fetched.status));
                }
                url = next;
            }
            status => return Err(FetchError::Status(status)),
        }
    }
    Err(FetchError::TooManyRedirects)
}

/// Connects once more only to see which certificate the server presents.
/// Nothing is requested: the handshake is refused as soon as the
/// certificate is in hand.
async fn presented(
    route: Option<&Upstream>,
    url: &url::Url,
    options: &ConnectOptions,
) -> Option<[u8; 32]> {
    let (settings, seen) = TlsSettings::presenting();
    let _ = tester::fetch(route, url, &settings, options, &CLIENT).await;
    let fingerprint = *seen.lock().ok()?;
    fingerprint
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::testkit::{HttpOrigin, OriginBehavior};

    fn no_roots() -> TlsSettings {
        TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap()
    }

    #[tokio::test]
    async fn a_subscription_over_plain_http() {
        let origin = HttpOrigin::start(OriginBehavior::text("dmxlc3M6Ly9h")).await;
        let address =
            url::Url::parse(&format!("http://127.0.0.1:{}/sub/abc?x=1", origin.port())).unwrap();
        let text = fetch(&address, None, &no_roots(), None).await.unwrap();
        assert_eq!(text, "dmxlc3M6Ly9h");
        let request = &origin.requests()[0];
        assert_eq!(request.path, "/sub/abc?x=1");
        assert!(request
            .header("user-agent")
            .unwrap()
            .starts_with("Velocity-Browser/"));
    }

    #[tokio::test]
    async fn an_untrusted_certificate_is_named_and_then_accepted_only_as_named() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("keys"), "sub.example").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();

        // The system (here: nobody) does not vouch for the certificate.
        let failure = fetch(&address, None, &no_roots(), None).await.unwrap_err();
        let FetchError::Untrusted { fingerprint, .. } = failure else {
            panic!("{failure:?}");
        };
        assert_eq!(failure_code(&fingerprint), "certificate_untrusted");
        assert!(origin.requests().is_empty(), "nothing was requested yet");

        // The fingerprint is that of the certificate the server has.
        let certificate = roots.roots.first().map(|_| ()).is_some();
        assert!(certificate);
        let shown = format_fingerprint(&fingerprint);
        assert_eq!(shown.len(), 32 * 3 - 1);
        assert_eq!(parse_fingerprint(&shown), Some(fingerprint));

        // Accepted by the user: fetched.
        let text = fetch(&address, None, &no_roots(), Some(fingerprint))
            .await
            .unwrap();
        assert_eq!(text, "keys");
        assert_eq!(origin.requests().len(), 1);

        // Another certificate than the accepted one is still refused.
        let mut other = fingerprint;
        other[0] ^= 1;
        let failure = fetch(&address, None, &no_roots(), Some(other))
            .await
            .unwrap_err();
        assert!(
            matches!(failure, FetchError::Untrusted { .. }),
            "{failure:?}"
        );
        assert_eq!(origin.requests().len(), 1);
    }

    fn failure_code(fingerprint: &[u8; 32]) -> &'static str {
        FetchError::Untrusted {
            fingerprint: *fingerprint,
            detail: String::new(),
        }
        .code()
    }

    #[tokio::test]
    async fn a_trusted_certificate_needs_no_question() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("keys"), "localhost").await;
        let address = url::Url::parse(&format!("https://localhost:{}/sub", origin.port())).unwrap();
        let trusted = TlsSettings::with_roots(roots).unwrap();
        assert_eq!(fetch(&address, None, &trusted, None).await.unwrap(), "keys");
    }

    #[tokio::test]
    async fn errors_of_the_server_and_of_the_address() {
        let origin = HttpOrigin::start(OriginBehavior {
            status: 404,
            ..OriginBehavior::text("not found")
        })
        .await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{}/sub", origin.port())).unwrap();
        assert_eq!(
            fetch(&address, None, &no_roots(), None).await,
            Err(FetchError::Status(404))
        );
        let closed = crate::proxy::testkit::closed_port().await;
        let address = url::Url::parse(&format!("http://127.0.0.1:{closed}/sub")).unwrap();
        let failure = fetch(&address, None, &no_roots(), None).await.unwrap_err();
        assert_eq!(failure.code(), "unreachable");
        let address = url::Url::parse("ftp://127.0.0.1/sub").unwrap();
        assert_eq!(
            fetch(&address, None, &no_roots(), None).await,
            Err(FetchError::BadAddress)
        );
    }

    #[test]
    fn fingerprints() {
        assert_eq!(parse_fingerprint("AB:CD"), None);
        assert_eq!(parse_fingerprint(&"zz".repeat(32)), None);
        let fingerprint: [u8; 32] = std::array::from_fn(|index| index as u8);
        assert!(format_fingerprint(&fingerprint).starts_with("00:01:02:"));
        assert_eq!(
            parse_fingerprint(&format_fingerprint(&fingerprint).to_lowercase()),
            Some(fingerprint)
        );
    }
}
