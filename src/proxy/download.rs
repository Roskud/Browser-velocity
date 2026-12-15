//! Fetching a file for the browser itself - not for a page: the package of
//! an extension, for one.
//!
//! Such a fetch does not go through the web engine, so it has to be told
//! its route here: for every address it asks - the first one and every one
//! a redirect leads to - the caller says how that host is reached under the
//! current settings (a proxy, directly, or not at all).
//!
//! Only `https` addresses are fetched, and a redirect to anything else ends
//! the fetch. The one exception is a file whose SHA-256 the caller already
//! has from a secure source ([`Pin`]): it may come over plain `http` from
//! the hosts the pin names, and is accepted only if it has that hash.

use std::{sync::Arc, time::Duration};

use super::{
    tester::{self, Client},
    upstream::{ConnectError, ConnectOptions, TlsSettings, Upstream},
};

/// Redirects followed.
const MAX_HOPS: usize = 5;

/// What a fetched file must be, and where it may come from without
/// encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    /// The SHA-256 the file must have, learnt over a secure connection.
    pub sha256: [u8; 32],
    /// Hosts whose names end in this (".example.com": its subdomains, not
    /// the name itself) may be asked over plain `http`. `None` keeps every
    /// hop on `https`: the hash is then checked on top of it.
    pub plain_host_suffix: Option<&'static str>,
}

impl Pin {
    /// May `host` be asked over plain `http`?
    fn allows_plain(&self, host: &str) -> bool {
        self.plain_host_suffix.is_some_and(|suffix| {
            suffix.starts_with('.')
                && host.len() > suffix.len()
                && host.ends_with(suffix)
                && !host.starts_with('.')
        })
    }
}

/// A file fetched under a [`Pin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    pub body: Vec<u8>,
    /// Some hop went over plain `http`, as the pin allowed: what came is
    /// trusted for its hash alone, and whoever was on the way saw it.
    pub plain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    #[error("only https addresses are fetched")]
    NotSecure,
    /// The file is not the one the pin names.
    #[error("the file does not have the checksum it should have")]
    Mismatch,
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
            DownloadError::Mismatch => "download_mismatch",
            DownloadError::Blocked(_) => "download_blocked",
            DownloadError::Connect(_) => "download_unreachable",
            DownloadError::Tls(_) => "download_tls",
            DownloadError::Exchange(_) => "download_failed",
            DownloadError::Status(_) => "download_status",
            DownloadError::TooManyRedirects => "download_too_many_redirects",
            DownloadError::Timeout => "download_timeout",
        }
    }
}

/// How a host is reached: through a proxy, directly (`None`), or - `Err` -
/// not at all, with the reason.
pub type Route<'a> = dyn Fn(&str) -> Result<Option<Arc<Upstream>>, String> + Send + Sync + 'a;
/// A [`Route`] borrowed for one fetch.
pub type RouteFor<'a> = &'a Route<'a>;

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
    tokio::time::timeout(
        timeout,
        follow(address, route_for, tls, agent, limit, None, None),
    )
    .await
    .unwrap_or(Err(DownloadError::Timeout))
    .map(|downloaded| downloaded.body)
}

/// Fetches bytes `start..start + len` of what is behind `address` (an HTTP
/// `Range` request): exactly that many bytes, or an error - a server that
/// answers with the whole file instead, or with another part of it, is not
/// taken at its word.
pub async fn download_range(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    start: u64,
    len: usize,
    timeout: Duration,
) -> Result<Vec<u8>, DownloadError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    tokio::time::timeout(
        timeout,
        follow(
            address,
            route_for,
            tls,
            agent,
            len,
            None,
            Some((start, len)),
        ),
    )
    .await
    .unwrap_or(Err(DownloadError::Timeout))
    .map(|downloaded| downloaded.body)
}

/// Does a `Content-Range` value (`bytes 100-199/1000`) name exactly the part
/// asked for?
fn content_range_is(value: &str, start: u64, len: usize) -> bool {
    let Some((unit, rest)) = value.trim().split_once(char::is_whitespace) else {
        return false;
    };
    if !unit.eq_ignore_ascii_case("bytes") {
        return false;
    }
    let Some((range, total)) = rest.trim().split_once('/') else {
        return false;
    };
    let Some((first, last)) = range.split_once('-') else {
        return false;
    };
    let (Ok(first), Ok(last)) = (first.trim().parse::<u64>(), last.trim().parse::<u64>()) else {
        return false;
    };
    let total = total.trim();
    if total != "*" {
        let Ok(total_len) = total.parse::<u64>() else {
            return false;
        };
        if last >= total_len {
            return false;
        }
    }
    first == start && last.checked_sub(first).and_then(|n| n.checked_add(1)) == Some(len as u64)
}

/// Like [`download`], for a file that must have the hash `pin` names - and
/// that may then come over plain `http` from the hosts the pin allows.
pub async fn download_pinned(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    limit: usize,
    timeout: Duration,
    pin: &Pin,
) -> Result<Downloaded, DownloadError> {
    tokio::time::timeout(
        timeout,
        follow(address, route_for, tls, agent, limit, Some(pin), None),
    )
    .await
    .unwrap_or(Err(DownloadError::Timeout))
}

/// What fetches files for the browser itself: the routes the settings give
/// each host, and how certificates are verified. Owned, so that a fetch of
/// several steps can carry it from one to the next.
#[derive(Clone)]
pub struct Fetcher {
    route_for: Arc<Route<'static>>,
    tls: TlsSettings,
}

impl Fetcher {
    pub fn new(
        route_for: impl Fn(&str) -> Result<Option<Arc<Upstream>>, String> + Send + Sync + 'static,
        tls: TlsSettings,
    ) -> Fetcher {
        Fetcher {
            route_for: Arc::new(route_for),
            tls,
        }
    }

    /// [`download`] by this fetcher's routes.
    pub async fn get(
        &self,
        address: &url::Url,
        agent: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, DownloadError> {
        download(
            address,
            self.route_for.as_ref(),
            &self.tls,
            agent,
            limit,
            timeout,
        )
        .await
    }

    /// [`post`] by this fetcher's routes.
    pub async fn post(
        &self,
        address: &url::Url,
        agent: &str,
        limit: usize,
        timeout: Duration,
        content_type: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, DownloadError> {
        post(
            address,
            self.route_for.as_ref(),
            &self.tls,
            agent,
            limit,
            timeout,
            content_type,
            body,
        )
        .await
    }

    /// [`download_pinned`] by this fetcher's routes.
    pub async fn get_pinned(
        &self,
        address: &url::Url,
        agent: &str,
        limit: usize,
        timeout: Duration,
        pin: &Pin,
    ) -> Result<Downloaded, DownloadError> {
        download_pinned(
            address,
            self.route_for.as_ref(),
            &self.tls,
            agent,
            limit,
            timeout,
            pin,
        )
        .await
    }
}

async fn follow(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    limit: usize,
    pin: Option<&Pin>,
    range: Option<(u64, usize)>,
) -> Result<Downloaded, DownloadError> {
    let options = ConnectOptions {
        connect_timeout: Duration::from_secs(15),
        handshake_timeout: Duration::from_secs(20),
    };
    let range_value = match range {
        Some((start, len)) => {
            let end = start
                .checked_add(len.saturating_sub(1) as u64)
                .ok_or_else(|| DownloadError::Exchange("invalid byte range".into()))?;
            Some(format!("bytes={start}-{end}"))
        }
        None => None,
    };
    let extra_headers = range_value.as_deref().map(|value| [("Range", value)]);
    let client = Client {
        agent,
        limit,
        extra: extra_headers
            .as_ref()
            .map_or(&[][..], |headers| &headers[..]),
        body: None,
    };
    let mut url = address.clone();
    let mut plain = false;
    for _ in 0..=MAX_HOPS {
        // Every hop is judged on its own: a redirect from a host the pin
        // allows leads nowhere else without encryption.
        let host = match (url.scheme(), url.host()) {
            ("https", Some(host)) => host.to_string(),
            ("http", Some(url::Host::Domain(host)))
                if pin.is_some_and(|pin| pin.allows_plain(host)) =>
            {
                plain = true;
                host.to_string()
            }
            _ => return Err(DownloadError::NotSecure),
        };
        let host = host.trim_matches(['[', ']']).to_string();
        let route = route_for(&host).map_err(DownloadError::Blocked)?;
        let fetched = tester::fetch(route.as_deref(), &url, tls, &options, &client)
            .await
            .map_err(from_fetch)?;
        match fetched.status {
            206 if range.is_some() => {
                let (start, len) = range.expect("checked above");
                let named = tester::header(&fetched.head, "content-range")
                    .is_some_and(|value| content_range_is(value, start, len));
                if !named || fetched.body.len() != len {
                    return Err(DownloadError::Exchange(
                        "the server sent another part of the file than the one asked for".into(),
                    ));
                }
                return Ok(Downloaded {
                    body: fetched.body,
                    plain,
                });
            }
            // A server that ignores the range sends the whole file: taken
            // only when that is exactly what was asked for.
            200 if range.is_some() => {
                let (start, len) = range.expect("checked above");
                if start != 0 || fetched.body.len() != len {
                    return Err(DownloadError::Exchange(
                        "the server does not send parts of a file".into(),
                    ));
                }
                return Ok(Downloaded {
                    body: fetched.body,
                    plain,
                });
            }
            200 => {
                if let Some(pin) = pin {
                    let digest = ring::digest::digest(&ring::digest::SHA256, &fetched.body);
                    if digest.as_ref() != pin.sha256.as_slice() {
                        return Err(DownloadError::Mismatch);
                    }
                }
                return Ok(Downloaded {
                    body: fetched.body,
                    plain,
                });
            }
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

fn from_fetch(err: tester::FetchError) -> DownloadError {
    match err {
        tester::FetchError::Connect(err) => DownloadError::Connect(err),
        tester::FetchError::Tls(detail) => DownloadError::Tls(detail),
        tester::FetchError::Exchange(detail) => DownloadError::Exchange(detail),
        tester::FetchError::BadUrl(_) => DownloadError::NotSecure,
    }
}

/// Sends `body` to `address` with a `POST` and returns the answer, at most
/// `limit` bytes, within `timeout`. Over `https` only, and in one step: a
/// `POST` is not repeated at another address a redirect names.
#[allow(clippy::too_many_arguments)]
pub async fn post(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    limit: usize,
    timeout: Duration,
    content_type: &str,
    body: &[u8],
) -> Result<Vec<u8>, DownloadError> {
    let send = async {
        let host = match (address.scheme(), address.host()) {
            ("https", Some(host)) => host.to_string(),
            _ => return Err(DownloadError::NotSecure),
        };
        let route = route_for(host.trim_matches(['[', ']'])).map_err(DownloadError::Blocked)?;
        let options = ConnectOptions {
            connect_timeout: Duration::from_secs(15),
            handshake_timeout: Duration::from_secs(20),
        };
        let client = Client {
            agent,
            limit,
            extra: &[],
            body: Some(tester::Body {
                content_type,
                bytes: body,
            }),
        };
        let fetched = tester::fetch(route.as_deref(), address, tls, &options, &client)
            .await
            .map_err(from_fetch)?;
        match fetched.status {
            200..=299 => Ok(fetched.body),
            status => Err(DownloadError::Status(status)),
        }
    };
    tokio::time::timeout(timeout, send)
        .await
        .unwrap_or(Err(DownloadError::Timeout))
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

    #[test]
    fn a_content_range_must_name_the_part_asked_for() {
        assert!(content_range_is("bytes 100-199/1000", 100, 100));
        assert!(content_range_is("bytes 0-0/*", 0, 1));
        assert!(!content_range_is("bytes 100-199/1000", 0, 100));
        assert!(!content_range_is("bytes 100-198/1000", 100, 100));
        assert!(!content_range_is("bytes */1000", 100, 100));
        assert!(!content_range_is("items 100-199/1000", 100, 100));
        assert!(!content_range_is("bytes 199-100/1000", 199, 1));
        // RFC 9110: range unit is case-insensitive, total must be "*" or > last,
        // and u64::MAX must not overflow.
        assert!(content_range_is("Bytes 100-199/1000", 100, 100));
        assert!(content_range_is("BYTES  0-0/1", 0, 1));
        assert!(!content_range_is("bytes 100-199/150", 100, 100));
        assert!(!content_range_is("bytes 100-199/not-a-number", 100, 100));
        assert!(!content_range_is(&format!("bytes 0-{}/*", u64::MAX), 0, 1));
    }

    #[tokio::test]
    async fn a_part_of_a_file_is_fetched_with_a_range() {
        let (origin, roots) = HttpOrigin::start_tls(
            OriginBehavior {
                status: 206,
                headers: vec![("Content-Range".into(), "bytes 4-7/20".into())],
                ..OriginBehavior::text("PART")
            },
            "localhost",
        )
        .await;
        let tls = TlsSettings::with_roots(roots).unwrap();
        let address =
            url::Url::parse(&format!("https://localhost:{}/files.zip", origin.port())).unwrap();
        let part = download_range(&address, &direct, &tls, "T", 4, 4, SECOND)
            .await
            .unwrap();
        assert_eq!(part, b"PART");
        assert_eq!(origin.requests()[0].header("range"), Some("bytes=4-7"));

        // Another part than the one asked for is refused.
        let wrong = download_range(&address, &direct, &tls, "T", 8, 4, SECOND).await;
        assert!(matches!(wrong, Err(DownloadError::Exchange(_))));

        // So is the whole file from a server that ignores ranges - unless
        // the whole file is what was asked for.
        origin.set_behavior(OriginBehavior::text("WHOLE"));
        let whole = download_range(&address, &direct, &tls, "T", 1, 4, SECOND).await;
        assert!(whole.is_err());
        let whole = download_range(&address, &direct, &tls, "T", 0, 5, SECOND)
            .await
            .unwrap();
        assert_eq!(whole, b"WHOLE");

        // An overflowing byte range fails cleanly instead of panicking.
        let overflow = download_range(&address, &direct, &tls, "T", u64::MAX, 16, SECOND).await;
        assert!(matches!(overflow, Err(DownloadError::Exchange(_))));
    }

    #[tokio::test]
    async fn a_post_carries_its_body_and_is_not_redirected() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("{\"ok\":true}"), "localhost").await;
        let tls = TlsSettings::with_roots(roots).unwrap();
        let address =
            url::Url::parse(&format!("https://localhost:{}/report", origin.port())).unwrap();
        let body = "{\"version\":\"1.2.3\",\"text\":\"ошибка\"}".as_bytes();
        let answer = post(
            &address,
            &direct,
            &tls,
            "Velocity-Test",
            1024,
            SECOND,
            "application/json",
            body,
        )
        .await
        .unwrap();
        assert_eq!(answer, b"{\"ok\":true}");
        let request = &origin.requests()[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/report");
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(
            request.header("content-length"),
            Some(body.len().to_string().as_str())
        );
        assert_eq!(request.body, body);

        // A redirect is an answer, not a second POST somewhere else.
        origin.set_behavior(OriginBehavior {
            status: 307,
            headers: vec![("Location".into(), "https://elsewhere.invalid/".into())],
            ..OriginBehavior::text("")
        });
        let redirected = post(
            &address,
            &direct,
            &tls,
            "Velocity-Test",
            1024,
            SECOND,
            "application/json",
            body,
        )
        .await;
        assert!(matches!(redirected, Err(DownloadError::Status(307))));
        assert_eq!(origin.requests().len(), 2);

        // Never in the clear, and never where the settings forbid.
        let plain = url::Url::parse("http://localhost/report").unwrap();
        let refused = post(&plain, &direct, &tls, "T", 1024, SECOND, "text/plain", b"x").await;
        assert!(matches!(refused, Err(DownloadError::NotSecure)));
        let blocked = |_: &str| -> Result<Option<Arc<Upstream>>, String> {
            Err("the mandatory proxy is down".into())
        };
        let refused = post(
            &address,
            &blocked,
            &tls,
            "T",
            1024,
            SECOND,
            "text/plain",
            b"x",
        )
        .await;
        assert!(matches!(refused, Err(DownloadError::Blocked(_))));
        assert_eq!(origin.requests().len(), 2);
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

    // ---- a file pinned by its hash -------------------------------------------

    use crate::proxy::{
        model::ProxyKind,
        testkit::{tls_acceptor, MockProxy, ProxyBehavior, ServerHandle},
        upstream::{read_head, MAX_HEAD_BYTES},
    };
    use tokio::io::AsyncWriteExt;

    const SUFFIX: &str = ".dl.delivery.mp.microsoft.com";
    const PLAIN_HOST: &str = "msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com";
    const SECURE_HOST: &str = "msedgeextensions.sf.tlu.dl.delivery.mp.microsoft.com";
    const LOOP_HOST: &str = "redirect-loop.example";
    const LOOP_LOCATION: &str = "https://redirect-loop.example/next";
    /// The address of a file as Microsoft hands it out: signed, with
    /// escapes in its query that must reach the server as they are.
    const FILE: &str =
        "/filestreamingservice/files/e7b68c5f?P1=1796583651&P2=404&P4=SFZf%2bmWg%3d%3d";

    fn sha256(bytes: &[u8]) -> [u8; 32] {
        ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .try_into()
            .unwrap()
    }

    /// The mock proxy as a route: real host names, loopback servers.
    fn via(proxy: &MockProxy) -> Option<Arc<Upstream>> {
        Some(Arc::new(Upstream {
            id: 1,
            name: "mock".into(),
            kind: ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: proxy.port(),
            credentials: None,
            vless: None,
            hysteria2: None,
        }))
    }

    async fn mapped_to(port: u16) -> MockProxy {
        MockProxy::http(ProxyBehavior {
            map_all_to: Some(port),
            ..ProxyBehavior::default()
        })
        .await
    }

    /// A server that answers every request with a redirect to `location`,
    /// over TLS when given an acceptor.
    async fn redirecting(
        location: &'static str,
        tls: Option<tokio_rustls::TlsAcceptor>,
    ) -> ServerHandle {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let tls = tls.clone();
                tokio::spawn(async move {
                    let answer = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    match tls {
                        Some(acceptor) => {
                            if let Ok(mut stream) = acceptor.accept(stream).await {
                                let _ = read_head(&mut stream, MAX_HEAD_BYTES).await;
                                let _ = stream.write_all(answer.as_bytes()).await;
                                let _ = stream.shutdown().await;
                            }
                        }
                        None => {
                            let mut stream = stream;
                            let _ = read_head(&mut stream, MAX_HEAD_BYTES).await;
                            let _ = stream.write_all(answer.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                    }
                });
            }
        });
        ServerHandle::new(port, task)
    }

    #[tokio::test]
    async fn a_pinned_file_may_come_over_plain_http_from_the_hosts_the_pin_names() {
        let origin = HttpOrigin::start(OriginBehavior::text("the package")).await;
        let proxy = mapped_to(origin.port()).await;
        let route = via(&proxy);
        let route_for =
            move |_: &str| -> Result<Option<Arc<Upstream>>, String> { Ok(route.clone()) };
        let tls = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
        let address = url::Url::parse(&format!("http://{PLAIN_HOST}{FILE}")).unwrap();
        let pin = Pin {
            sha256: sha256(b"the package"),
            plain_host_suffix: Some(SUFFIX),
        };
        let fetched = download_pinned(&address, &route_for, &tls, "T", 1024, SECOND, &pin)
            .await
            .unwrap();
        assert_eq!(
            fetched,
            Downloaded {
                body: b"the package".to_vec(),
                plain: true
            }
        );
        // Through the proxy, as the settings route that host; the signed
        // address reaches the server exactly as it was given.
        assert_eq!(proxy.requests()[0].method, "GET");
        assert_eq!(proxy.requests()[0].target, format!("{PLAIN_HOST}:80"));
        assert_eq!(origin.requests()[0].path, FILE);

        // Another file than the one pinned: refused, whatever came.
        let older = Pin {
            sha256: sha256(b"an older version"),
            ..pin
        };
        let failure = download_pinned(&address, &route_for, &tls, "T", 1024, SECOND, &older)
            .await
            .unwrap_err();
        assert_eq!(failure, DownloadError::Mismatch);
        assert_eq!(failure.code(), "download_mismatch");

        // Without a pin, or with one that keeps to https, nothing goes
        // over plain http; nor to a host the pin does not name.
        let asked = origin.requests().len();
        assert_eq!(
            download(&address, &route_for, &tls, "T", 1024, SECOND).await,
            Err(DownloadError::NotSecure)
        );
        let secure_only = Pin {
            plain_host_suffix: None,
            ..pin
        };
        assert_eq!(
            download_pinned(&address, &route_for, &tls, "T", 1024, SECOND, &secure_only).await,
            Err(DownloadError::NotSecure)
        );
        for elsewhere in [
            "http://dl.delivery.mp.microsoft.com/file",
            "http://evil-dl.delivery.mp.microsoft.com/file",
            "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com.evil.example/file",
            "http://evil.example/msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/file",
            "http://203.0.113.7/file",
            "ftp://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/file",
        ] {
            let address = url::Url::parse(elsewhere).unwrap();
            assert_eq!(
                download_pinned(&address, &route_for, &tls, "T", 1024, SECOND, &pin).await,
                Err(DownloadError::NotSecure),
                "{elsewhere}"
            );
        }
        assert_eq!(origin.requests().len(), asked);
    }

    #[tokio::test]
    async fn every_hop_of_a_redirect_is_judged_on_its_own() {
        // https on the host with a certificate, redirecting to the same file
        // over plain http; that host serves it.
        let origin = HttpOrigin::start(OriginBehavior::text("the package")).await;
        let (acceptor, roots) = tls_acceptor(SECURE_HOST);
        let secure = redirecting(
            "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/x",
            Some(acceptor),
        )
        .await;
        // A plain host of the network that sends the fetch elsewhere.
        let astray = redirecting("http://evil.example/package.crx", None).await;
        let (to_secure, to_plain, to_astray, to_evil) = (
            mapped_to(secure.port()).await,
            mapped_to(origin.port()).await,
            mapped_to(astray.port()).await,
            mapped_to(origin.port()).await,
        );
        let routes: std::collections::HashMap<&str, Option<Arc<Upstream>>> = [
            (SECURE_HOST, via(&to_secure)),
            (PLAIN_HOST, via(&to_plain)),
            ("astray.dl.delivery.mp.microsoft.com", via(&to_astray)),
            ("evil.example", via(&to_evil)),
        ]
        .into();
        let route_for = move |host: &str| -> Result<Option<Arc<Upstream>>, String> {
            routes
                .get(host)
                .cloned()
                .ok_or(format!("no route to {host}"))
        };
        let tls = TlsSettings::with_roots(roots).unwrap();
        let pin = Pin {
            sha256: sha256(b"the package"),
            plain_host_suffix: Some(SUFFIX),
        };

        let start = url::Url::parse(&format!("https://{SECURE_HOST}/start")).unwrap();
        assert_eq!(
            download_pinned(&start, &route_for, &tls, "T", 1024, SECOND, &pin).await,
            Ok(Downloaded {
                body: b"the package".to_vec(),
                plain: true
            })
        );
        assert_eq!(origin.requests()[0].path, "/filestreamingservice/files/x");

        // Kept to https, the same redirect ends the fetch.
        let secure_only = Pin {
            plain_host_suffix: None,
            ..pin
        };
        assert_eq!(
            download_pinned(&start, &route_for, &tls, "T", 1024, SECOND, &secure_only).await,
            Err(DownloadError::NotSecure)
        );
        // A plain hop the pin allows leads nowhere else without encryption.
        let astray_start =
            url::Url::parse("http://astray.dl.delivery.mp.microsoft.com/file").unwrap();
        assert_eq!(
            download_pinned(&astray_start, &route_for, &tls, "T", 1024, SECOND, &pin).await,
            Err(DownloadError::NotSecure)
        );
        assert_eq!(origin.requests().len(), 1);
        assert!(to_evil.requests().is_empty());
    }

    #[tokio::test]
    async fn too_many_redirects_gets_its_own_code_distinct_from_exchange() {
        let (acceptor, roots) = tls_acceptor(LOOP_HOST);
        let looping = redirecting(LOOP_LOCATION, Some(acceptor)).await;
        let proxy = mapped_to(looping.port()).await;
        let route = via(&proxy);
        let route_for =
            move |_: &str| -> Result<Option<Arc<Upstream>>, String> { Ok(route.clone()) };
        let tls = TlsSettings::with_roots(roots).unwrap();
        let start = url::Url::parse(LOOP_LOCATION).unwrap();

        let failure = download(&start, &route_for, &tls, "T", 1024, SECOND)
            .await
            .unwrap_err();
        assert_eq!(failure, DownloadError::TooManyRedirects);
        assert_eq!(failure.code(), "download_too_many_redirects");
        // Distinct from a mid-transfer break: the UI can tell the two
        // apart instead of showing the same generic message for both.
        assert_ne!(
            failure.code(),
            DownloadError::Exchange(String::new()).code()
        );
        // Every hop asked - it never gives up early.
        assert_eq!(proxy.requests().len(), MAX_HOPS + 1);
    }

    #[tokio::test]
    async fn the_fetcher_carries_its_routes_and_certificates() {
        let (origin, roots) =
            HttpOrigin::start_tls(OriginBehavior::text("the file"), "localhost").await;
        let fetcher = Fetcher::new(direct, TlsSettings::with_roots(roots).unwrap());
        let address =
            url::Url::parse(&format!("https://localhost:{}/file", origin.port())).unwrap();
        assert_eq!(
            fetcher.get(&address, "T", 1024, SECOND).await.unwrap(),
            b"the file"
        );
        let pin = Pin {
            sha256: sha256(b"the file"),
            plain_host_suffix: None,
        };
        assert_eq!(
            fetcher
                .get_pinned(&address, "T", 1024, SECOND, &pin)
                .await
                .unwrap(),
            Downloaded {
                body: b"the file".to_vec(),
                plain: false
            }
        );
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
