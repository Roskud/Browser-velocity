//! The gateway's front door for an engine with one proxy for all its pages.
//!
//! WebView2 gives each network context an engine of its own, each started
//! in front of that context's gateway port. CEF runs every context in one
//! process with one proxy. The front door is that proxy: it asks every new
//! connection for proxy credentials (`407`), and the browser answers for
//! each page with the name of its network context and this run's secret
//! (CEF asks the browser, per context). The connection then goes, whole, to
//! the gateway of that context, with the credentials taken out - so a tab
//! bound to a proxy goes through that proxy's gateway, and nothing goes
//! anywhere without a known context and the secret.

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock, RwLock},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// The longest request head the front door reads before it decides.
const MAX_HEAD: usize = 32 * 1024;
/// How long a client has to send its request head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

const CHALLENGE: &[u8] = b"HTTP/1.1 407 Proxy Authentication Required\r\n\
Proxy-Authenticate: Basic realm=\"Velocity\"\r\n\
Content-Length: 0\r\n\
Connection: close\r\n\r\n";

/// A host the front door answers itself, for a context that gave its
/// credentials: a page of a profile loads it once so that the profile's
/// engine knows them before anything else of the profile - an extension's
/// service worker, which no page answers for - asks the front door.
pub const PRIMER_HOST: &str = "velocity-front.invalid";

/// The address of [`PRIMER_HOST`] a page loads.
pub const PRIMER_URL: &str = "http://velocity-front.invalid/";

const PRIMED: &[u8] = b"HTTP/1.1 204 No Content\r\n\
Cache-Control: no-store\r\n\
Content-Length: 0\r\n\
Connection: close\r\n\r\n";

/// Where each network context's connections go: its gateway's port.
pub type Routes = Arc<RwLock<HashMap<String, u16>>>;

/// The front door of this run, once started.
static FRONT: OnceLock<(u16, String, Routes)> = OnceLock::new();

/// Starts the front door on a loopback port (once). Returns its port.
pub fn start(runtime: &tokio::runtime::Handle) -> std::io::Result<u16> {
    if let Some((port, _, _)) = FRONT.get() {
        return Ok(*port);
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let secret = new_secret()?;
    let routes: Routes = Arc::default();
    let serving = routes.clone();
    let key: Arc<str> = Arc::from(secret.as_str());
    let _enter = runtime.enter();
    let listener = TcpListener::from_std(listener)?;
    runtime.spawn(async move { serve(listener, key, serving).await });
    let _ = FRONT.set((port, secret, routes));
    Ok(port)
}

/// Sends a network context's connections to its gateway on `port`.
pub fn route(context: &str, port: u16) {
    if let Some((_, _, routes)) = FRONT.get() {
        if let Ok(mut routes) = routes.write() {
            routes.insert(context.to_string(), port);
        }
    }
}

/// The credentials a page of `context` answers the front door with.
pub fn login(context: &str) -> Option<(String, String)> {
    FRONT
        .get()
        .map(|(_, secret, _)| (context.to_string(), secret.clone()))
}

/// Whether `context` currently has an active gateway route registered on the
/// front door.
pub fn has_route(context: &str) -> bool {
    FRONT
        .get()
        .and_then(|(_, _, routes)| routes.read().ok())
        .is_some_and(|routes| routes.contains_key(context))
}

/// Credentials for CEF's secondary/default client: only answers when the
/// front door is active and `context` actually has a registered route
/// (fail-closed for unrouted proxy contexts).
pub fn secondary_login(context: &str) -> Option<(String, String)> {
    if !has_route(context) {
        return None;
    }
    login(context)
}

/// Is the front door in use (the engine's one proxy)?
pub fn is_started() -> bool {
    FRONT.get().is_some()
}

fn new_secret() -> std::io::Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|err| std::io::Error::other(err.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The size of each direction's buffer of a connection let through.
const RELAY_BUFFER: usize = 64 * 1024;
/// Maximum concurrent pre-auth handshakes accepted at once.
const MAX_CONCURRENT_HANDSHAKES: usize = 64;

async fn serve(listener: TcpListener, secret: Arc<str>, routes: Routes) {
    let handshakes = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HANDSHAKES));
    loop {
        let Ok((client, peer)) = listener.accept().await else {
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Ok(permit) = handshakes.clone().try_acquire_owned() else {
            tracing::debug!("the front door handshake limit was reached");
            continue;
        };
        // Small writes (a request's head, then its body) go at once, as on
        // the gateway's sockets: Nagle's algorithm would hold the second
        // until the first is acknowledged.
        let _ = client.set_nodelay(true);
        let secret = Arc::clone(&secret);
        let routes = routes.clone();
        tokio::spawn(async move {
            let _ = handle(client, &secret, &routes, permit).await;
        });
    }
}

/// What the head of a request says about where it goes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Door {
    /// To this context's gateway, with this head (credentials taken out).
    Through {
        context: String,
        port: u16,
        head: Vec<u8>,
    },
    /// Ask for credentials.
    Challenge,
    /// A known context asked for [`PRIMER_HOST`]: answered here, nothing
    /// goes out.
    Primed { context: String },
}

/// Decides on a complete request head.
pub(crate) fn decide(head: &[u8], secret: &str, routes: &HashMap<String, u16>) -> Door {
    let Ok(text) = std::str::from_utf8(head) else {
        return Door::Challenge;
    };
    let mut credentials = None;
    let mut auth_span: Option<(usize, usize)> = None;
    let mut offset = 0usize;
    for (line_idx, line) in text.split_inclusive("\r\n").enumerate() {
        let end = offset + line.len();
        if line_idx > 0 {
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            if name.trim().eq_ignore_ascii_case("proxy-authorization") {
                if auth_span.is_some() {
                    return Door::Challenge;
                }
                auth_span = Some((offset, end));
                credentials = basic(value.trim());
            }
        }
        offset = end;
    }
    let Some((context, mut key)) = credentials else {
        return Door::Challenge;
    };
    let matched = constant_time_eq(key.as_bytes(), secret.as_bytes());
    zeroize::Zeroize::zeroize(&mut key);
    if !matched {
        return Door::Challenge;
    }
    let Some(&port) = routes.get(&context) else {
        return Door::Challenge;
    };
    if asks_for_primer(text) {
        Door::Primed { context }
    } else {
        let stripped = match auth_span {
            Some((start, end)) => {
                let mut out = Vec::with_capacity(head.len() - (end - start));
                out.extend_from_slice(&head[..start]);
                out.extend_from_slice(&head[end..]);
                out
            }
            None => head.to_vec(),
        };
        Door::Through {
            context,
            port,
            head: stripped,
        }
    }
}

/// Whether a request's target is [`PRIMER_HOST`] (as a proxy is asked: an
/// absolute address, or `CONNECT host:port`).
fn asks_for_primer(head: &str) -> bool {
    let target = head
        .split("\r\n")
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or("");
    let authority = if target.len() >= 7 && target[..7].eq_ignore_ascii_case("http://") {
        &target[7..]
    } else if target.len() >= 8 && target[..8].eq_ignore_ascii_case("https://") {
        &target[8..]
    } else {
        target
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = if authority.starts_with('[') {
        return false;
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
    };
    host.trim_end_matches('.').eq_ignore_ascii_case(PRIMER_HOST)
}

fn basic(value: &str) -> Option<(String, String)> {
    use base64::Engine;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = zeroize::Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(token.trim())
            .ok()?,
    );
    let text = zeroize::Zeroizing::new(std::str::from_utf8(&decoded).ok()?.to_string());
    // Context names have colons ("proxy:7"); the secret has none.
    let (user, password) = text.rsplit_once(':')?;
    Some((user.to_string(), password.to_string()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Reads the initial proxy request head, authenticates it, and opens the
/// routed gateway socket so all handshake buffers are dropped before relaying.
async fn open_gateway(
    client: &mut TcpStream,
    secret: &str,
    routes: &Routes,
) -> std::io::Result<Option<TcpStream>> {
    let mut head = zeroize::Zeroizing::new(Vec::with_capacity(1024));
    let mut buffer = zeroize::Zeroizing::new([0u8; 4096]);
    let read = async {
        let mut search_from = 0usize;
        loop {
            if let Some(pos) = head[search_from..]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
            {
                return Ok(search_from + pos + 4);
            }
            if head.len() >= MAX_HEAD {
                return Err(std::io::Error::other("request head too large"));
            }
            let n = client.read(&mut *buffer).await?;
            if n == 0 {
                return Err(std::io::Error::other("closed before its head"));
            }
            search_from = head.len().saturating_sub(3);
            head.extend_from_slice(&buffer[..n]);
        }
    };
    let end = tokio::time::timeout(HEAD_TIMEOUT, read)
        .await
        .map_err(|_| std::io::Error::other("no request head in time"))??;
    if end > MAX_HEAD {
        return Err(std::io::Error::other("request head too large"));
    }
    // The head, and what came after it in the same reads (a body's start).
    let (head_part, rest) = head.split_at(end);
    // Keep only the selected port and release the routing lock before I/O.
    let (decided, route_count) = routes
        .read()
        .map(|routes| (decide(head_part, secret, &routes), routes.len()))
        .unwrap_or((Door::Challenge, 0));
    match &decided {
        Door::Through { context, .. } => {
            tracing::debug!(context, "the front door lets a connection through")
        }
        Door::Primed { context } => {
            tracing::debug!(context, "the front door answers a profile's primer itself")
        }
        Door::Challenge => tracing::debug!(
            credentials = head_part
                .windows(20)
                .any(|window| window.eq_ignore_ascii_case(b"proxy-authorization:")),
            route_count,
            "the front door asks a connection for credentials"
        ),
    }
    match decided {
        Door::Challenge => {
            client.write_all(CHALLENGE).await?;
            client.shutdown().await?;
            Ok(None)
        }
        Door::Primed { .. } => {
            client.write_all(PRIMED).await?;
            client.shutdown().await?;
            Ok(None)
        }
        Door::Through { port, head, .. } => {
            let mut gateway = tokio::time::timeout(
                Duration::from_secs(5),
                TcpStream::connect(("127.0.0.1", port)),
            )
            .await
            .map_err(|_| std::io::Error::other("gateway connect timed out"))??;
            let _ = gateway.set_nodelay(true);
            gateway.write_all(&head).await?;
            if !rest.is_empty() {
                gateway.write_all(rest).await?;
            }
            Ok(Some(gateway))
        }
    }
}

async fn handle(
    mut client: TcpStream,
    secret: &str,
    routes: &Routes,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> std::io::Result<()> {
    let Some(mut gateway) = open_gateway(&mut client, secret, routes).await? else {
        return Ok(());
    };
    // Release the handshake slot before long-lived bidirectional relaying.
    drop(permit);
    // Every byte of the pages passes here: in 64 KiB pieces, as the
    // gateway copies, not tokio's default 8 KiB. Handshake buffers have
    // already been released by `open_gateway`.
    tokio::io::copy_bidirectional_with_sizes(&mut client, &mut gateway, RELAY_BUFFER, RELAY_BUFFER)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn routes() -> HashMap<String, u16> {
        HashMap::from([("default".to_string(), 1000), ("proxy:7".to_string(), 1007)])
    }

    fn head(credentials: Option<&str>) -> Vec<u8> {
        let auth = credentials
            .map(|text| {
                format!(
                    "Proxy-Authorization: Basic {}\r\n",
                    base64::engine::general_purpose::STANDARD.encode(text)
                )
            })
            .unwrap_or_default();
        format!("CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n{auth}\r\n")
            .into_bytes()
    }

    fn primer(credentials: Option<&str>, line: &str) -> Vec<u8> {
        let mut head = String::from_utf8(head(credentials)).unwrap();
        head.replace_range(..head.find("\r\n").unwrap(), line);
        head.into_bytes()
    }

    #[test]
    fn the_primer_is_answered_here_for_a_known_context_only() {
        let line = "GET http://velocity-front.invalid/ HTTP/1.1";
        assert_eq!(
            decide(&primer(Some("proxy:7:s3cret"), line), "s3cret", &routes()),
            Door::Primed {
                context: "proxy:7".into()
            }
        );
        assert_eq!(
            decide(
                &primer(
                    Some("default:s3cret"),
                    "CONNECT VELOCITY-FRONT.INVALID:443 HTTP/1.1"
                ),
                "s3cret",
                &routes()
            ),
            Door::Primed {
                context: "default".into()
            }
        );
        // Without the context's credentials it is asked for them.
        assert_eq!(
            decide(&primer(None, line), "s3cret", &routes()),
            Door::Challenge
        );
        assert_eq!(
            decide(&primer(Some("default:guess"), line), "s3cret", &routes()),
            Door::Challenge
        );
        // A look-alike goes through, as any other host.
        let other = "GET http://velocity-front.invalid.example/ HTTP/1.1";
        assert!(matches!(
            decide(&primer(Some("default:s3cret"), other), "s3cret", &routes()),
            Door::Through { .. }
        ));
    }

    #[test]
    fn a_connection_without_credentials_is_asked_for_them() {
        assert_eq!(decide(&head(None), "s3cret", &routes()), Door::Challenge);
    }

    #[test]
    fn the_context_and_secret_open_that_contexts_gateway_without_the_credentials() {
        match decide(&head(Some("proxy:7:s3cret")), "s3cret", &routes()) {
            Door::Through {
                context,
                port,
                head,
            } => {
                assert_eq!(context, "proxy:7");
                assert_eq!(port, 1007);
                let text = String::from_utf8(head).unwrap();
                assert!(!text.to_ascii_lowercase().contains("proxy-authorization"));
                assert!(text.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
                assert!(text.ends_with("\r\n\r\n"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_wrong_secret_or_an_unknown_context_goes_nowhere() {
        assert_eq!(
            decide(&head(Some("default:guess")), "s3cret", &routes()),
            Door::Challenge
        );
        assert_eq!(
            decide(&head(Some("proxy:9:s3cret")), "s3cret", &routes()),
            Door::Challenge
        );
    }

    #[test]
    fn duplicate_auth_headers_and_userinfo_primer_are_rejected() {
        let bad_b64 = base64::engine::general_purpose::STANDARD.encode("default:wrong");
        let good_b64 = base64::engine::general_purpose::STANDARD.encode("default:s3cret");
        let dup = format!(
            "CONNECT example.com:443 HTTP/1.1\r\n\
             Proxy-Authorization: Basic {bad_b64}\r\n\
             Proxy-Authorization: Basic {good_b64}\r\n\r\n"
        );
        assert_eq!(decide(dup.as_bytes(), "s3cret", &routes()), Door::Challenge);

        let userinfo = "GET http://evil.com@velocity-front.invalid/ HTTP/1.1";
        assert!(!asks_for_primer(userinfo));
        assert!(asks_for_primer(
            "GET HTTP://velocity-front.invalid/ HTTP/1.1"
        ));
        assert!(asks_for_primer(
            "GET http://velocity-front.invalid.:80/ HTTP/1.1"
        ));
        assert!(!has_route("proxy:does-not-exist"));
        assert!(secondary_login("proxy:does-not-exist").is_none());

        // Line 0 is never stripped as a Proxy-Authorization header.
        let weird = format!(
            "Proxy-Authorization:x\r\n\
             Proxy-Authorization: Basic {good_b64}\r\n\r\n"
        );
        match decide(weird.as_bytes(), "s3cret", &routes()) {
            Door::Through { head, .. } => {
                let text = String::from_utf8(head).unwrap();
                assert!(text.starts_with("Proxy-Authorization:x\r\n"));
            }
            other => panic!("expected request line preserved, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn open_gateway_rejects_head_ending_past_max_head() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let writer = tokio::spawn(async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            let mut payload = vec![b'A'; MAX_HEAD + 10];
            payload.extend_from_slice(b"\r\n\r\n");
            let _ = client.write_all(&payload).await;
        });
        let (mut server, _) = listener.accept().await.unwrap();
        let routes: Routes = Arc::default();
        let err = open_gateway(&mut server, "secret", &routes)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
        writer.await.unwrap();
    }
}
