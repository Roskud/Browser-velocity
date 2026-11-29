//! Fetching a file for the browser itself - not for a page: the package of
//! an extension, for one.
//!
//! Such a fetch does not go through the web engine, so it has to be told
//! its route here: for every address it asks - the first one and every one
//! a redirect leads to - the caller says how that host is reached under the
//! current settings (a proxy, directly, or not at all).
//!
//! Only `https` addresses are fetched, and a redirect to anything else ends
//! the fetch.

use std::{sync::Arc, time::Duration};

use super::{
    tester::{self, Client},
    upstream::{ConnectError, ConnectOptions, TlsSettings, Upstream},
};

/// Redirects followed.
const MAX_HOPS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    #[error("only https addresses are fetched")]
    NotSecure,
    /// The current settings do not let this host be reached.
    #[error("{0}")]
    Blocked(String),
    #[error("{0}")]
    Connect(ConnectError),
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

impl DownloadError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            DownloadError::NotSecure => "download_not_secure",
            DownloadError::Blocked(_) => "download_blocked",
            DownloadError::Connect(_) => "download_unreachable",
            DownloadError::Tls(_) => "download_tls",
            DownloadError::Exchange(_) => "download_failed",
            DownloadError::Status(_) => "download_status",
            DownloadError::TooManyRedirects => "download_failed",
            DownloadError::Timeout => "download_timeout",
        }
    }
}

/// How a host is reached: through a proxy, directly (`None`), or - `Err` -
/// not at all, with the reason.
pub type RouteFor<'a> = &'a (dyn Fn(&str) -> Result<Option<Arc<Upstream>>, String> + Send + Sync);

/// Fetches what is behind `address`: at most `limit` bytes, within
/// `timeout` for the whole of it.
pub async fn download(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, DownloadError> {
    tokio::time::timeout(timeout, follow(address, route_for, tls, agent, limit))
        .await
        .unwrap_or(Err(DownloadError::Timeout))
}

async fn follow(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    limit: usize,
) -> Result<Vec<u8>, DownloadError> {
    let options = ConnectOptions {
        connect_timeout: Duration::from_secs(15),
        handshake_timeout: Duration::from_secs(20),
    };
    let client = Client { agent, limit };
    let mut url = address.clone();
    for _ in 0..=MAX_HOPS {
        let host = match (url.scheme(), url.host_str()) {
            ("https", Some(host)) => host.trim_matches(['[', ']']).to_string(),
            _ => return Err(DownloadError::NotSecure),
        };
        let route = route_for(&host).map_err(DownloadError::Blocked)?;
        let fetched = tester::fetch(route.as_deref(), &url, tls, &options, &client)
            .await
            .map_err(|err| match err {
                tester::FetchError::Connect(err) => DownloadError::Connect(err),
                tester::FetchError::Tls(detail) => DownloadError::Tls(detail),
                tester::FetchError::Exchange(detail) => DownloadError::Exchange(detail),
                tester::FetchError::BadUrl(_) => DownloadError::NotSecure,
            })?;
        match fetched.status {
            200 => return Ok(fetched.body),
            301 | 302 | 303 | 307 | 308 => {
                url = fetched
                    .location
                    .as_deref()
                    .and_then(|location| url.join(location).ok())
                    .ok_or(DownloadError::Status(fetched.status))?;
            }
            status => return Err(DownloadError::Status(status)),
        }
    }
    Err(DownloadError::TooManyRedirects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::testkit::{HttpOrigin, OriginBehavior};

    const SECOND: Duration = Duration::from_secs(10);

    fn direct(_: &str) -> Result<Option<Arc<Upstream>>, String> {
        Ok(None)
    }

    #[tokio::test]
    async fn a_file_is_fetched_over_a_verified_connection() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("the file"), "localhost").await;
        let tls = TlsSettings::with_roots(roots).unwrap();
        let address =
            url::Url::parse(&format!("https://localhost:{}/file.crx?x=1", origin.port())).unwrap();
        let bytes = download(&address, &direct, &tls, "Velocity-Test", 1024, SECOND)
            .await
            .unwrap();
        assert_eq!(bytes, b"the file");
        let request = &origin.requests()[0];
        assert_eq!(request.path, "/file.crx?x=1");
        assert!(request
            .header("user-agent")
            .unwrap()
            .starts_with("Velocity-Test/"));
    }

    #[tokio::test]
    async fn only_https_and_only_to_where_the_settings_let() {
        let origin = HttpOrigin::start(OriginBehavior::text("plain")).await;
        let tls = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
        let plain = url::Url::parse(&format!("http://127.0.0.1:{}/file", origin.port())).unwrap();
        assert_eq!(
            download(&plain, &direct, &tls, "T", 1024, SECOND).await,
            Err(DownloadError::NotSecure)
        );
        assert!(origin.requests().is_empty());
        // A host the settings do not let be reached is not asked.
        let (secure, roots) = HttpOrigin::start_tls(OriginBehavior::text("x"), "localhost").await;
        let tls = TlsSettings::with_roots(roots).unwrap();
        let address =
            url::Url::parse(&format!("https://localhost:{}/file", secure.port())).unwrap();
        let blocked = |host: &str| -> Result<Option<Arc<Upstream>>, String> {
            Err(format!("no working proxy for {host}"))
        };
        assert_eq!(
            download(&address, &blocked, &tls, "T", 1024, SECOND).await,
            Err(DownloadError::Blocked(
                "no working proxy for localhost".into()
            ))
        );
        assert!(secure.requests().is_empty());
        // A certificate nobody vouches for.
        let nobody = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
        let failure = download(&address, &direct, &nobody, "T", 1024, SECOND)
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "download_tls");
        assert!(secure.requests().is_empty());
    }

    #[tokio::test]
    async fn statuses_that_are_not_a_file() {
        let (origin, roots) = HttpOrigin::start_tls(
            OriginBehavior {
                status: 204,
                ..OriginBehavior::text("")
            },
            "localhost",
        )
        .await;
        let tls = TlsSettings::with_roots(roots).unwrap();
        let address =
            url::Url::parse(&format!("https://localhost:{}/file", origin.port())).unwrap();
        assert_eq!(
            download(&address, &direct, &tls, "T", 1024, SECOND).await,
            Err(DownloadError::Status(204))
        );
    }
}
