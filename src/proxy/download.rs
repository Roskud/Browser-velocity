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

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{
    tester::{self, Client},
    upstream::{self, ConnectError, ConnectOptions, Target, TlsSettings, Upstream},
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
                && !host.starts_with('.')
                && host.len() > suffix.len()
                && host.as_bytes()[host.len() - suffix.len()..]
                    .eq_ignore_ascii_case(suffix.as_bytes())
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

fn parse_ascii_u64(raw: &str) -> Option<u64> {
    let text = raw.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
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
    let (Some(first), Some(last)) = (parse_ascii_u64(first), parse_ascii_u64(last)) else {
        return false;
    };
    let total = total.trim();
    if total != "*" {
        let Some(total_len) = parse_ascii_u64(total) else {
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

/// Like [`download`], but streams the response directly into `writer` with
/// incremental SHA-256 hashing instead of buffering the full body in memory.
/// Enforces `https`-only hops, `route_for`, redirects, `max_bytes`, and
/// `timeout`. Returns `(bytes_written, lowercase_sha256_hex)`.
pub async fn download_to_writer<W: Write>(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    max_bytes: u64,
    timeout: Duration,
    writer: &mut W,
) -> Result<(u64, String), DownloadError> {
    tokio::time::timeout(
        timeout,
        follow_to_writer(address, route_for, tls, agent, max_bytes, writer),
    )
    .await
    .unwrap_or(Err(DownloadError::Timeout))
}

/// Streams what is behind `address` directly into a newly created exclusive
/// file at `path` (refusing to overwrite an existing file) while computing its
/// SHA-256. Removes `path` on any error, limit violation, or timeout after
/// closing the file handle. Returns `(bytes_written, lowercase_sha256_hex)`.
pub async fn download_to_file(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    max_bytes: u64,
    timeout: Duration,
    path: &Path,
) -> Result<(u64, String), DownloadError> {
    let file = open_exclusive_new(path).map_err(|err| {
        DownloadError::Exchange(format!("could not create destination file: {err}"))
    })?;
    let mut guard = TempFileGuard {
        path: Some(path.to_path_buf()),
    };
    let result: Result<(u64, String), DownloadError> = async {
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
        let streamed = download_to_writer(
            address,
            route_for,
            tls,
            agent,
            max_bytes,
            timeout,
            &mut writer,
        )
        .await?;
        writer.flush().map_err(|err| {
            DownloadError::Exchange(format!("could not flush destination file: {err}"))
        })?;
        let file = writer.into_inner().map_err(|err| {
            DownloadError::Exchange(format!("could not finish destination file: {err}"))
        })?;
        file.sync_all().map_err(|err| {
            DownloadError::Exchange(format!("could not sync destination file: {err}"))
        })?;
        Ok(streamed)
    }
    .await;
    if result.is_ok() {
        guard.path = None;
    }
    result
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(windows)]
fn open_exclusive_new(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)
}

#[cfg(not(windows))]
fn open_exclusive_new(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

fn check_hop_route(
    url: &url::Url,
    route_for: RouteFor<'_>,
    pin: Option<&Pin>,
    plain: &mut bool,
) -> Result<Option<Arc<Upstream>>, DownloadError> {
    // Every hop is judged on its own: a redirect from a host the pin
    // allows leads nowhere else without encryption.
    let host = match (url.scheme(), url.host()) {
        ("https", Some(host)) => host.to_string(),
        ("http", Some(url::Host::Domain(host)))
            if pin.is_some_and(|pin| pin.allows_plain(host)) =>
        {
            *plain = true;
            host.to_string()
        }
        _ => return Err(DownloadError::NotSecure),
    };
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(&host);
    route_for(host).map_err(DownloadError::Blocked)
}

fn next_redirect(
    url: &url::Url,
    location: Option<&str>,
    status: u16,
) -> Result<url::Url, DownloadError> {
    location
        .filter(|location| !location.chars().any(char::is_control))
        .and_then(|location| url.join(location).ok())
        .ok_or(DownloadError::Status(status))
}

fn user_agent(agent: &str) -> String {
    if agent.contains('/') {
        agent.to_string()
    } else {
        format!("{agent}/{}", crate::VERSION)
    }
}

fn digest_to_hex(digest: ring::digest::Digest) -> String {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

enum StreamOutcome {
    Done(u64, String),
    Redirect(u16, Option<String>),
}

enum ChunkState {
    SizeLine,
    Data(u64),
    DataEnd,
    Done,
}

struct StreamChunkedDecoder {
    buf: Vec<u8>,
    state: ChunkState,
}

impl Default for StreamChunkedDecoder {
    fn default() -> Self {
        Self {
            buf: Vec::new(),
            state: ChunkState::SizeLine,
        }
    }
}

impl StreamChunkedDecoder {
    fn push(
        &mut self,
        bytes: &[u8],
        emit: &mut impl FnMut(&[u8]) -> Result<(), DownloadError>,
    ) -> Result<bool, DownloadError> {
        self.buf.extend_from_slice(bytes);
        loop {
            match self.state {
                ChunkState::SizeLine => {
                    let Some(nl) = self.buf.iter().position(|&b| b == b'\n') else {
                        if self.buf.len() > 8 * 1024 {
                            return Err(DownloadError::Exchange(
                                "chunk size line is too long".into(),
                            ));
                        }
                        return Ok(false);
                    };
                    let mut line = &self.buf[..nl];
                    if line.ends_with(b"\r") {
                        line = &line[..line.len() - 1];
                    }
                    let size_part = line.split(|&b| b == b';').next().unwrap_or_default();
                    let size_text = std::str::from_utf8(size_part)
                        .map_err(|_| DownloadError::Exchange("invalid chunk size".into()))?
                        .trim();
                    if size_text.is_empty() || !size_text.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(DownloadError::Exchange("invalid chunk size".into()));
                    }
                    let size = u64::from_str_radix(size_text, 16)
                        .map_err(|_| DownloadError::Exchange("invalid chunk size".into()))?;
                    self.buf.drain(..=nl);
                    if size == 0 {
                        self.state = ChunkState::Done;
                        return Ok(true);
                    }
                    self.state = ChunkState::Data(size);
                }
                ChunkState::Data(remaining) => {
                    if self.buf.is_empty() {
                        return Ok(false);
                    }
                    let take = (self.buf.len() as u64).min(remaining) as usize;
                    emit(&self.buf[..take])?;
                    self.buf.drain(..take);
                    let left = remaining - take as u64;
                    self.state = if left == 0 {
                        ChunkState::DataEnd
                    } else {
                        ChunkState::Data(left)
                    };
                }
                ChunkState::DataEnd => {
                    if self.buf.is_empty() {
                        return Ok(false);
                    }
                    if self.buf[0] == b'\r' {
                        if self.buf.len() < 2 {
                            return Ok(false);
                        }
                        if self.buf[1] != b'\n' {
                            return Err(DownloadError::Exchange("invalid chunk terminator".into()));
                        }
                        self.buf.drain(..2);
                        self.state = ChunkState::SizeLine;
                    } else if self.buf[0] == b'\n' {
                        self.buf.drain(..1);
                        self.state = ChunkState::SizeLine;
                    } else {
                        return Err(DownloadError::Exchange("invalid chunk terminator".into()));
                    }
                }
                ChunkState::Done => return Ok(true),
            }
        }
    }
}

async fn follow_to_writer<W: Write>(
    address: &url::Url,
    route_for: RouteFor<'_>,
    tls: &TlsSettings,
    agent: &str,
    max_bytes: u64,
    writer: &mut W,
) -> Result<(u64, String), DownloadError> {
    let options = ConnectOptions {
        connect_timeout: Duration::from_secs(15),
        handshake_timeout: Duration::from_secs(20),
    };
    let mut url = address.clone();
    let mut unused_plain = false;
    for _ in 0..=MAX_HOPS {
        let route = check_hop_route(&url, route_for, None, &mut unused_plain)?;
        match stream_once(
            route.as_deref(),
            &url,
            tls,
            &options,
            agent,
            max_bytes,
            writer,
        )
        .await?
        {
            StreamOutcome::Done(written, digest) => return Ok((written, digest)),
            StreamOutcome::Redirect(status, location) => {
                url = next_redirect(&url, location.as_deref(), status)?;
            }
        }
    }
    Err(DownloadError::TooManyRedirects)
}

async fn stream_once<W: Write>(
    upstream: Option<&Upstream>,
    url: &url::Url,
    tls: &TlsSettings,
    options: &ConnectOptions,
    agent: &str,
    max_bytes: u64,
    writer: &mut W,
) -> Result<StreamOutcome, DownloadError> {
    let host = url.host_str().ok_or(DownloadError::NotSecure)?;
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
        .to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let target = Target::new(host.clone(), port);
    let origin_form = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let host_header = &url[url::Position::BeforeHost..url::Position::AfterPort];

    let stream = upstream::open_tunnel(upstream, &target, tls, options)
        .await
        .map_err(DownloadError::Connect)?
        .0;
    let handshake = tokio::time::timeout(options.handshake_timeout, tls.handshake(stream, &host))
        .await
        .map_err(|_| DownloadError::Tls("the server did not complete TLS in time".into()))?;
    let mut stream = handshake.map_err(DownloadError::Tls)?;

    let request = zeroize::Zeroizing::new(
        format!(
            "GET {origin_form} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: {}\r\n\
             Accept: */*\r\nConnection: close\r\n\r\n",
            user_agent(agent),
        )
        .into_bytes(),
    );
    let exchange =
        |err: std::io::Error| DownloadError::Exchange(format!("the connection broke: {err}"));
    let sent = stream.write_all(&request).await;
    drop(request);
    sent.map_err(exchange)?;
    stream.flush().await.map_err(exchange)?;

    let mut head_buf = Vec::with_capacity(2048);
    let mut chunk = vec![0u8; 64 * 1024];
    let head_end = loop {
        if let Some(end) = upstream::find_head_end(&head_buf) {
            break end;
        }
        if head_buf.len() >= upstream::MAX_HEAD_BYTES {
            return Err(DownloadError::Exchange(
                "the answer head is too large".into(),
            ));
        }
        let n = stream.read(&mut chunk).await.map_err(exchange)?;
        if n == 0 {
            return Err(DownloadError::Exchange(
                "the connection closed without a complete answer".into(),
            ));
        }
        head_buf.extend_from_slice(&chunk[..n]);
    };
    let status = upstream::parse_status_line(&head_buf[..head_end])
        .ok_or_else(|| DownloadError::Exchange("the server sent an invalid status line".into()))?;
    let head = String::from_utf8_lossy(&head_buf[..head_end]);
    match status {
        301 | 302 | 303 | 307 | 308 => {
            let location = tester::header(&head, "location").map(str::to_string);
            return Ok(StreamOutcome::Redirect(status, location));
        }
        200 => {}
        other => return Err(DownloadError::Status(other)),
    }

    let mut is_chunked = false;
    for raw in tester::header_values(&head, "transfer-encoding") {
        if raw.trim().eq_ignore_ascii_case("chunked") && !is_chunked {
            is_chunked = true;
        } else {
            return Err(DownloadError::Exchange(
                "unsupported Transfer-Encoding header".into(),
            ));
        }
    }
    let content_length = if is_chunked {
        None
    } else {
        let mut parsed: Option<u64> = None;
        for raw in tester::header_values(&head, "content-length") {
            let text = raw.trim();
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(DownloadError::Exchange(
                    "invalid Content-Length header".into(),
                ));
            }
            let len = text
                .parse::<u64>()
                .map_err(|_| DownloadError::Exchange("invalid Content-Length header".into()))?;
            if parsed.is_some_and(|prev| prev != len) {
                return Err(DownloadError::Exchange(
                    "conflicting Content-Length headers".into(),
                ));
            }
            parsed = Some(len);
        }
        if parsed.is_some_and(|len| len > max_bytes) {
            return Err(DownloadError::Exchange("the answer is too large".into()));
        }
        parsed
    };

    let mut written: u64 = 0;
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut emit = |bytes: &[u8]| -> Result<(), DownloadError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let next = written
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| DownloadError::Exchange("the answer is too large".into()))?;
        if next > max_bytes {
            return Err(DownloadError::Exchange("the answer is too large".into()));
        }
        hasher.update(bytes);
        writer
            .write_all(bytes)
            .map_err(|err| DownloadError::Exchange(format!("could not write answer: {err}")))?;
        written = next;
        Ok(())
    };

    let initial = &head_buf[head_end..];
    if is_chunked {
        let mut decoder = StreamChunkedDecoder::default();
        if decoder.push(initial, &mut emit)? {
            return Ok(StreamOutcome::Done(written, digest_to_hex(hasher.finish())));
        }
        loop {
            let n = stream.read(&mut chunk).await.map_err(exchange)?;
            if n == 0 {
                return Err(DownloadError::Exchange(
                    "the connection closed without a complete answer".into(),
                ));
            }
            if decoder.push(&chunk[..n], &mut emit)? {
                return Ok(StreamOutcome::Done(written, digest_to_hex(hasher.finish())));
            }
        }
    } else if let Some(expected) = content_length {
        let mut remaining = expected;
        let take = (initial.len() as u64).min(remaining) as usize;
        emit(&initial[..take])?;
        remaining -= take as u64;
        while remaining > 0 {
            let n = stream.read(&mut chunk).await.map_err(exchange)?;
            if n == 0 {
                return Err(DownloadError::Exchange(
                    "the connection closed without a complete answer".into(),
                ));
            }
            let take = (n as u64).min(remaining) as usize;
            emit(&chunk[..take])?;
            remaining -= take as u64;
        }
        Ok(StreamOutcome::Done(written, digest_to_hex(hasher.finish())))
    } else {
        emit(initial)?;
        loop {
            let n = stream.read(&mut chunk).await.map_err(exchange)?;
            if n == 0 {
                return Ok(StreamOutcome::Done(written, digest_to_hex(hasher.finish())));
            }
            emit(&chunk[..n])?;
        }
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
        let route = check_hop_route(&url, route_for, pin, &mut plain)?;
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
                url = next_redirect(&url, fetched.location.as_deref(), fetched.status)?;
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
        let bare = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(&host);
        let route = route_for(bare).map_err(DownloadError::Blocked)?;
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
        assert!(!content_range_is("bytes +100-199/1000", 100, 100));
        assert!(!content_range_is("bytes 100-+199/1000", 100, 100));
        assert!(!content_range_is("bytes 100-199/+1000", 100, 100));
        let base = url::Url::parse("https://example.com/start").unwrap();
        assert_eq!(
            next_redirect(&base, Some("https://example.com/ok\r\nX:1"), 302),
            Err(DownloadError::Status(302))
        );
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

    #[tokio::test]
    async fn download_to_file_streams_payload_and_cleans_up_on_errors() {
        let payload = b"streamed installer payload";
        let expected_hex = digest_to_hex(ring::digest::digest(&ring::digest::SHA256, payload));
        let (origin, roots) = HttpOrigin::start_tls(
            OriginBehavior::text("streamed installer payload"),
            "localhost",
        )
        .await;
        let tls = TlsSettings::with_roots(roots).unwrap();
        let address =
            url::Url::parse(&format!("https://localhost:{}/setup.exe", origin.port())).unwrap();

        let temp_path = |label: &str| {
            std::env::temp_dir().join(format!(
                "velocity-dl-test-{label}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ))
        };

        // Valid payload writes exact bytes and returns matching SHA-256 hex.
        let ok_path = temp_path("ok");
        let _ = std::fs::remove_file(&ok_path);
        let (written, digest) = download_to_file(
            &address,
            &direct,
            &tls,
            "Velocity-Test",
            1024,
            SECOND,
            &ok_path,
        )
        .await
        .unwrap();
        assert_eq!(written, payload.len() as u64);
        assert_eq!(digest, expected_hex);
        assert_eq!(std::fs::read(&ok_path).unwrap(), payload);
        std::fs::remove_file(&ok_path).unwrap();

        // max_bytes overflow is rejected and removes the destination file.
        let big_path = temp_path("overflow");
        let _ = std::fs::remove_file(&big_path);
        let err = download_to_file(
            &address,
            &direct,
            &tls,
            "Velocity-Test",
            4,
            SECOND,
            &big_path,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DownloadError::Exchange(_)));
        assert!(!big_path.exists());

        // HTTP error status removes the destination file.
        origin.set_behavior(OriginBehavior {
            status: 404,
            ..OriginBehavior::text("missing")
        });
        let err_path = temp_path("404");
        let _ = std::fs::remove_file(&err_path);
        assert_eq!(
            download_to_file(&address, &direct, &tls, "T", 1024, SECOND, &err_path).await,
            Err(DownloadError::Status(404))
        );
        assert!(!err_path.exists());

        // Non-HTTPS URL fails closed and removes the destination file.
        let plain_url =
            url::Url::parse(&format!("http://localhost:{}/setup.exe", origin.port())).unwrap();
        let plain_path = temp_path("plain");
        let _ = std::fs::remove_file(&plain_path);
        assert_eq!(
            download_to_file(&plain_url, &direct, &tls, "T", 1024, SECOND, &plain_path).await,
            Err(DownloadError::NotSecure)
        );
        assert!(!plain_path.exists());

        // HTTP redirect missing Location preserves exact status (307) and cleans up.
        origin.set_behavior(OriginBehavior {
            status: 307,
            ..OriginBehavior::text("")
        });
        let redir_path = temp_path("307");
        let _ = std::fs::remove_file(&redir_path);
        assert_eq!(
            download_to_file(&address, &direct, &tls, "T", 1024, SECOND, &redir_path).await,
            Err(DownloadError::Status(307))
        );
        assert!(!redir_path.exists());

        // Existing file is never overwritten.
        let existing_path = temp_path("existing");
        std::fs::write(&existing_path, b"keep").unwrap();
        assert!(matches!(
            download_to_file(&address, &direct, &tls, "T", 1024, SECOND, &existing_path).await,
            Err(DownloadError::Exchange(_))
        ));
        assert_eq!(std::fs::read(&existing_path).unwrap(), b"keep");
        std::fs::remove_file(&existing_path).unwrap();
    }

    #[test]
    fn stream_chunked_decoder_handles_split_chunks_extensions_and_limits() {
        let mut decoder = StreamChunkedDecoder::default();
        let mut out = Vec::new();
        let mut emit = |bytes: &[u8]| -> Result<(), DownloadError> {
            if out.len() + bytes.len() > 16 {
                return Err(DownloadError::Exchange("the answer is too large".into()));
            }
            out.extend_from_slice(bytes);
            Ok(())
        };
        assert!(!decoder.push(b"5;ext=1", &mut emit).unwrap());
        assert!(!decoder.push(b"\r\nhel", &mut emit).unwrap());
        assert!(!decoder.push(b"lo\r", &mut emit).unwrap());
        assert!(!decoder.push(b"\n6\r\n world\r\n", &mut emit).unwrap());
        assert!(decoder.push(b"0\r\n\r\n", &mut emit).unwrap());

        let mut bad = StreamChunkedDecoder::default();
        assert!(bad.push(b"zz\r\n", &mut emit).is_err());
        let mut plus = StreamChunkedDecoder::default();
        assert!(plus.push(b"+5\r\nhello\r\n0\r\n\r\n", &mut emit).is_err());
        assert_eq!(out, b"hello world");

        let mut capped = StreamChunkedDecoder::default();
        let mut tiny = Vec::new();
        let mut tiny_emit = |bytes: &[u8]| -> Result<(), DownloadError> {
            if tiny.len() + bytes.len() > 3 {
                return Err(DownloadError::Exchange("the answer is too large".into()));
            }
            tiny.extend_from_slice(bytes);
            Ok(())
        };
        assert!(matches!(
            capped.push(b"5\r\nhello\r\n0\r\n\r\n", &mut tiny_emit),
            Err(DownloadError::Exchange(_))
        ));
    }

    #[test]
    fn pin_allows_plain_is_case_insensitive_and_rejects_apex_or_leading_dot() {
        let pin = Pin {
            sha256: [0u8; 32],
            plain_host_suffix: Some(".example.com"),
        };
        assert!(pin.allows_plain("cdn.EXAMPLE.COM"));
        assert!(pin.allows_plain("a.b.example.com"));
        assert!(!pin.allows_plain("example.com"));
        assert!(!pin.allows_plain(".example.com"));
        assert!(!pin.allows_plain("evilexample.com"));
        assert!(content_range_is("bytes 10-19/*", 10, 10));
        assert!(!content_range_is("bytes 10-19/15", 10, 10));
        assert!(!content_range_is("bytes 10-19/20", 10, 11));
        assert!(!content_range_is("items 10-19/20", 10, 10));
    }

    #[test]
    fn digest_to_hex_formats_lowercase_sha256() {
        let digest = ring::digest::digest(&ring::digest::SHA256, b"velocity");
        let hex = digest_to_hex(digest);
        assert_eq!(hex.len(), 64);
        assert!(hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }
}
