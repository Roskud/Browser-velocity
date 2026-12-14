//! Local stand-ins for proxy servers and web servers.
//!
//! Used by the unit tests and by the built-in self-test (`--self-test`),
//! which is why this module is part of the normal build: the self-test runs
//! the real browser against these servers on the loopback interface, so the
//! whole proxy path can be verified without any external service.
//!
//! Everything binds to 127.0.0.1 on an ephemeral port and stops when its
//! handle is dropped.

use std::{
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use base64::Engine;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use super::upstream::{read_head, MAX_HEAD_BYTES};

/// A running test server. Stops on drop.
pub struct ServerHandle {
    port: u16,
    task: JoinHandle<()>,
}

impl ServerHandle {
    pub fn new(port: u16, task: JoinHandle<()>) -> ServerHandle {
        ServerHandle { port, task }
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind a loopback port");
    let port = listener.local_addr().expect("local address").port();
    (listener, port)
}

/// Keep the port bound but never listen. Dropping a listener before
/// connecting lets an unrelated parallel test take the port.
pub fn closed_port() -> (tokio::net::TcpSocket, u16) {
    let socket = tokio::net::TcpSocket::new_v4().expect("create a loopback socket");
    socket
        .bind(([127, 0, 0, 1], 0).into())
        .expect("reserve a port");
    let port = socket.local_addr().expect("local address").port();
    (socket, port)
}

/// Sends back whatever it receives.
pub async fn echo_server() -> ServerHandle {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buffer).await {
                    if n == 0 || stream.write_all(&buffer[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    ServerHandle { port, task }
}

/// Accepts connections and never says anything.
pub async fn silent_server() -> ServerHandle {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    ServerHandle { port, task }
}

/// Answers anything with fixed bytes and closes.
pub async fn garbage_server(reply: &'static [u8]) -> ServerHandle {
    let (listener, port) = listen().await;
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0u8; 512];
                let _ = stream.read(&mut buffer).await;
                let _ = stream.write_all(reply).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    ServerHandle { port, task }
}

/// How a mock proxy behaves.
#[derive(Clone, Debug, Default)]
pub struct ProxyBehavior {
    /// Require these credentials.
    pub credentials: Option<(String, String)>,
    /// Connect every request to this loopback port, whatever it asked for
    /// (lets tests use names that do not exist in DNS).
    pub map_all_to: Option<u16>,
    /// Answer every request with this HTTP status / SOCKS reply code.
    pub force_status: Option<u16>,
    /// Bytes sent in the same write as the successful CONNECT reply.
    pub greeting_after_connect: Option<Vec<u8>>,
}

/// One request a mock proxy received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenRequest {
    /// `CONNECT`, or the method of a forwarded plain-HTTP request.
    pub method: String,
    /// `host:port` the client asked for.
    pub target: String,
    /// Credentials presented, as `user:password`.
    pub authorization: Option<String>,
}

#[derive(Default)]
struct MockState {
    behavior: Mutex<ProxyBehavior>,
    requests: Mutex<Vec<SeenRequest>>,
    /// Drop every accepted connection immediately.
    failing: AtomicBool,
    accepted: AtomicUsize,
}

/// A proxy server on the loopback interface.
pub struct MockProxy {
    port: u16,
    state: Arc<MockState>,
    task: JoinHandle<()>,
}

impl Drop for MockProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockProxy {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn requests(&self) -> Vec<SeenRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    pub fn clear_requests(&self) {
        self.state.requests.lock().unwrap().clear();
    }

    /// Connections accepted so far.
    pub fn accepted(&self) -> usize {
        self.state.accepted.load(Ordering::SeqCst)
    }

    /// While failing, the proxy accepts connections and drops them at once.
    pub fn set_failing(&self, failing: bool) {
        self.state.failing.store(failing, Ordering::SeqCst);
    }

    pub fn set_behavior(&self, behavior: ProxyBehavior) {
        *self.state.behavior.lock().unwrap() = behavior;
    }

    /// Stops listening: further connections are refused.
    pub fn stop(&self) {
        self.task.abort();
    }

    /// An HTTP proxy (CONNECT and absolute-URI forwarding).
    pub async fn http(behavior: ProxyBehavior) -> MockProxy {
        let (listener, port) = listen().await;
        let state = Arc::new(MockState {
            behavior: Mutex::new(behavior),
            ..MockState::default()
        });
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                shared.accepted.fetch_add(1, Ordering::SeqCst);
                if shared.failing.load(Ordering::SeqCst) {
                    continue;
                }
                let state = shared.clone();
                tokio::spawn(async move {
                    let _ = serve_http_proxy(stream, state).await;
                });
            }
        });
        MockProxy { port, state, task }
    }

    /// A SOCKS5 proxy.
    pub async fn socks5(behavior: ProxyBehavior) -> MockProxy {
        let (listener, port) = listen().await;
        let state = Arc::new(MockState {
            behavior: Mutex::new(behavior),
            ..MockState::default()
        });
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                shared.accepted.fetch_add(1, Ordering::SeqCst);
                if shared.failing.load(Ordering::SeqCst) {
                    continue;
                }
                let state = shared.clone();
                tokio::spawn(async move {
                    let _ = serve_socks5(stream, state).await;
                });
            }
        });
        MockProxy { port, state, task }
    }

    /// An HTTP proxy behind TLS with a certificate for `name`. Returns the
    /// root store that trusts it.
    #[cfg(test)]
    pub async fn https(behavior: ProxyBehavior, name: &str) -> (MockProxy, rustls::RootCertStore) {
        let (acceptor, roots) = tls_acceptor(name);
        let (listener, port) = listen().await;
        let state = Arc::new(MockState {
            behavior: Mutex::new(behavior),
            ..MockState::default()
        });
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                shared.accepted.fetch_add(1, Ordering::SeqCst);
                if shared.failing.load(Ordering::SeqCst) {
                    continue;
                }
                let state = shared.clone();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(stream).await {
                        let _ = serve_http_proxy(stream, state).await;
                    }
                });
            }
        });
        (MockProxy { port, state, task }, roots)
    }
}

/// A TLS acceptor with a fresh self-signed certificate for `name`, and the
/// root store trusting it.
#[cfg(test)]
pub fn tls_acceptor(name: &str) -> (tokio_rustls::TlsAcceptor, rustls::RootCertStore) {
    let generated = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    let certificate = generated.cert.der().clone();
    let key =
        rustls::pki_types::PrivateKeyDer::try_from(generated.signing_key.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).unwrap();
    (tokio_rustls::TlsAcceptor::from(Arc::new(config)), roots)
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn decode_basic(value: &str) -> Option<String> {
    let encoded = value.strip_prefix("Basic ")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    String::from_utf8(bytes).ok()
}

async fn dial(behavior: &ProxyBehavior, host: &str, port: u16) -> std::io::Result<TcpStream> {
    match behavior.map_all_to {
        Some(mapped) => TcpStream::connect(("127.0.0.1", mapped)).await,
        None => TcpStream::connect((host.trim_matches(['[', ']']), port)).await,
    }
}

fn split_authority(authority: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(default_port);
            return (host.to_string(), port);
        }
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            (host.to_string(), port.parse().unwrap_or(default_port))
        }
        _ => (authority.to_string(), default_port),
    }
}

async fn serve_http_proxy<S>(mut client: S, state: Arc<MockState>) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (head, leftover) = read_head(&mut client, MAX_HEAD_BYTES).await?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let behavior = state.behavior.lock().unwrap().clone();
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let authorization = header(&head, "proxy-authorization").and_then(decode_basic);

    let (authority, path) = if method == "CONNECT" {
        (target.clone(), String::new())
    } else {
        let rest = target.strip_prefix("http://").unwrap_or(&target);
        match rest.find('/') {
            Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
            None => (rest.to_string(), "/".to_string()),
        }
    };
    let (host, port) = split_authority(&authority, if method == "CONNECT" { 443 } else { 80 });
    state.requests.lock().unwrap().push(SeenRequest {
        method: method.clone(),
        target: super::model::format_endpoint(&host, port),
        authorization: authorization.clone(),
    });

    if let Some((user, pass)) = &behavior.credentials {
        if authorization.as_deref() != Some(&format!("{user}:{pass}")) {
            client
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\n\
                      Proxy-Authenticate: Basic realm=\"mock\"\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return client.shutdown().await;
        }
    }
    if let Some(status) = behavior.force_status {
        let reply =
            format!("HTTP/1.1 {status} Forced\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        client.write_all(reply.as_bytes()).await?;
        return client.shutdown().await;
    }
    let mut upstream = match dial(&behavior, &host, port).await {
        Ok(stream) => stream,
        Err(_) => {
            client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return client.shutdown().await;
        }
    };
    if method == "CONNECT" {
        let mut reply = b"HTTP/1.1 200 Connection established\r\n\r\n".to_vec();
        if let Some(greeting) = &behavior.greeting_after_connect {
            reply.extend_from_slice(greeting);
        }
        client.write_all(&reply).await?;
    } else {
        // Forward in origin form, without the hop-by-hop proxy headers.
        let mut forwarded = format!("{method} {path} HTTP/1.1\r\n");
        for line in head.lines().skip(1) {
            if line.is_empty() {
                continue;
            }
            let name = line
                .split(':')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if name.starts_with("proxy-") {
                continue;
            }
            forwarded.push_str(line);
            forwarded.push_str("\r\n");
        }
        forwarded.push_str("\r\n");
        upstream.write_all(forwarded.as_bytes()).await?;
    }
    if !leftover.is_empty() {
        upstream.write_all(&leftover).await?;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

async fn serve_socks5(mut client: TcpStream, state: Arc<MockState>) -> std::io::Result<()> {
    let behavior = state.behavior.lock().unwrap().clone();
    let mut header = [0u8; 2];
    client.read_exact(&mut header).await?;
    if header[0] != 5 {
        return Ok(());
    }
    let mut methods = vec![0u8; header[1] as usize];
    client.read_exact(&mut methods).await?;
    let mut authorization = None;
    if let Some((user, pass)) = &behavior.credentials {
        if !methods.contains(&2) {
            client.write_all(&[5, 0xFF]).await?;
            return Ok(());
        }
        client.write_all(&[5, 2]).await?;
        let mut version_and_len = [0u8; 2];
        client.read_exact(&mut version_and_len).await?;
        let mut name = vec![0u8; version_and_len[1] as usize];
        client.read_exact(&mut name).await?;
        let mut len = [0u8; 1];
        client.read_exact(&mut len).await?;
        let mut secret = vec![0u8; len[0] as usize];
        client.read_exact(&mut secret).await?;
        let presented = format!(
            "{}:{}",
            String::from_utf8_lossy(&name),
            String::from_utf8_lossy(&secret)
        );
        let ok = presented == format!("{user}:{pass}");
        authorization = Some(presented);
        client.write_all(&[1, if ok { 0 } else { 1 }]).await?;
        if !ok {
            return Ok(());
        }
    } else {
        client.write_all(&[5, 0]).await?;
    }
    let mut request = [0u8; 4];
    client.read_exact(&mut request).await?;
    let host = match request[3] {
        1 => {
            let mut octets = [0u8; 4];
            client.read_exact(&mut octets).await?;
            IpAddr::from(octets).to_string()
        }
        4 => {
            let mut octets = [0u8; 16];
            client.read_exact(&mut octets).await?;
            IpAddr::from(octets).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            client.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        _ => return Ok(()),
    };
    let mut port = [0u8; 2];
    client.read_exact(&mut port).await?;
    let port = u16::from_be_bytes(port);
    state.requests.lock().unwrap().push(SeenRequest {
        method: "CONNECT".into(),
        target: super::model::format_endpoint(&host, port),
        authorization,
    });
    let reply = |code: u8| [5, code, 0, 1, 0, 0, 0, 0, 0, 0];
    if let Some(code) = behavior.force_status {
        client.write_all(&reply(code as u8)).await?;
        return Ok(());
    }
    let mut upstream = match dial(&behavior, &host, port).await {
        Ok(stream) => stream,
        Err(_) => {
            client.write_all(&reply(5)).await?;
            return Ok(());
        }
    };
    client.write_all(&reply(0)).await?;
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

/// One request an origin server received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginRequest {
    pub method: String,
    pub path: String,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    /// What came after the head, as its `Content-Length` said.
    pub body: Vec<u8>,
}

impl OriginRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// How an origin server answers.
#[derive(Clone, Debug)]
pub struct OriginBehavior {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    /// Keep the connection open after answering, like a real keep-alive
    /// server (the default closes).
    pub keep_alive: bool,
    /// Wait this long before answering.
    pub delay: std::time::Duration,
    /// Further headers of the answer, as name and value.
    pub headers: Vec<(String, String)>,
}

impl OriginBehavior {
    pub fn text(body: &str) -> OriginBehavior {
        OriginBehavior {
            status: 200,
            content_type: "text/plain; charset=utf-8".into(),
            body: body.as_bytes().to_vec(),
            keep_alive: false,
            delay: std::time::Duration::ZERO,
            headers: Vec::new(),
        }
    }
}

/// A minimal HTTP/1.1 origin server.
pub struct HttpOrigin {
    port: u16,
    requests: Arc<Mutex<Vec<OriginRequest>>>,
    behavior: Arc<Mutex<OriginBehavior>>,
    /// Bodies served instead of the behavior's to requests whose
    /// `User-Agent` starts with the given text.
    agents: AgentBodies,
    task: JoinHandle<()>,
}

type AgentBodies = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

impl Drop for HttpOrigin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HttpOrigin {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn requests(&self) -> Vec<OriginRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn set_behavior(&self, behavior: OriginBehavior) {
        *self.behavior.lock().unwrap() = behavior;
    }

    /// Answers requests whose `User-Agent` starts with `agent` with `body`
    /// (as subscription panels answer the clients they recognise).
    pub fn answer_agent(&self, agent: &str, body: &str) {
        self.agents
            .lock()
            .unwrap()
            .push((agent.to_string(), body.as_bytes().to_vec()));
    }

    pub async fn start(behavior: OriginBehavior) -> HttpOrigin {
        let (listener, port) = listen().await;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let behavior = Arc::new(Mutex::new(behavior));
        let agents: AgentBodies = Arc::new(Mutex::new(Vec::new()));
        let (seen, shared, by_agent) = (requests.clone(), behavior.clone(), agents.clone());
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (seen, shared, by_agent) = (seen.clone(), shared.clone(), by_agent.clone());
                tokio::spawn(async move {
                    let _ = serve_origin(stream, seen, shared, by_agent).await;
                });
            }
        });
        HttpOrigin {
            port,
            requests,
            behavior,
            agents,
            task,
        }
    }

    /// The same server behind TLS with a certificate for `name`.
    #[cfg(test)]
    pub async fn start_tls(
        behavior: OriginBehavior,
        name: &str,
    ) -> (HttpOrigin, rustls::RootCertStore) {
        let (acceptor, roots) = tls_acceptor(name);
        let (listener, port) = listen().await;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let behavior = Arc::new(Mutex::new(behavior));
        let agents: AgentBodies = Arc::new(Mutex::new(Vec::new()));
        let (seen, shared, by_agent) = (requests.clone(), behavior.clone(), agents.clone());
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (seen, shared, by_agent, acceptor) = (
                    seen.clone(),
                    shared.clone(),
                    by_agent.clone(),
                    acceptor.clone(),
                );
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(stream).await {
                        let _ = serve_origin(stream, seen, shared, by_agent).await;
                    }
                });
            }
        });
        (
            HttpOrigin {
                port,
                requests,
                behavior,
                agents,
                task,
            },
            roots,
        )
    }
}

async fn serve_origin<S>(
    mut stream: S,
    seen: Arc<Mutex<Vec<OriginRequest>>>,
    behavior: Arc<Mutex<OriginBehavior>>,
    agents: AgentBodies,
) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut pending = Vec::new();
    loop {
        let (head, leftover) = if super::upstream::find_head_end(&pending).is_some() {
            let end = super::upstream::find_head_end(&pending).unwrap_or(0);
            let rest = pending.split_off(end);
            (std::mem::take(&mut pending), rest)
        } else {
            let mut prefixed =
                super::upstream::Prefixed::new(std::mem::take(&mut pending), &mut stream);
            read_head(&mut prefixed, MAX_HEAD_BYTES).await?
        };
        pending = leftover;
        let text = String::from_utf8_lossy(&head).into_owned();
        let mut lines = text.lines();
        let request_line = lines.next().unwrap_or("");
        let mut parts = request_line.split(' ');
        let mut request = OriginRequest {
            method: parts.next().unwrap_or("").to_string(),
            path: parts.next().unwrap_or("").to_string(),
            headers: lines
                .filter_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    Some((key.trim().to_ascii_lowercase(), value.trim().to_string()))
                })
                .collect(),
            body: Vec::new(),
        };
        // A body as long as the head says (the tests send small ones).
        let length: usize = request
            .header("content-length")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
            .min(1 << 20);
        while pending.len() < length {
            let mut chunk = [0u8; 4096];
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&chunk[..n]);
        }
        let rest = pending.split_off(length.min(pending.len()));
        request.body = std::mem::replace(&mut pending, rest);
        let agent = request.header("user-agent").unwrap_or("").to_string();
        seen.lock().unwrap().push(request);
        let mut behavior = behavior.lock().unwrap().clone();
        if let Some((_, body)) = agents
            .lock()
            .unwrap()
            .iter()
            .find(|(prefix, _)| agent.starts_with(prefix.as_str()))
        {
            behavior.body = body.clone();
        }
        if !behavior.delay.is_zero() {
            tokio::time::sleep(behavior.delay).await;
        }
        let mut reply = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
            behavior.status,
            if behavior.status == 200 {
                "OK"
            } else {
                "Status"
            },
            behavior.content_type,
            behavior.body.len()
        );
        if !behavior.keep_alive {
            reply.push_str("Connection: close\r\n");
        }
        for (name, value) in &behavior.headers {
            reply.push_str(&format!("{name}: {value}\r\n"));
        }
        reply.push_str("\r\n");
        stream.write_all(reply.as_bytes()).await?;
        stream.write_all(&behavior.body).await?;
        stream.flush().await?;
        if !behavior.keep_alive {
            return stream.shutdown().await;
        }
    }
}
