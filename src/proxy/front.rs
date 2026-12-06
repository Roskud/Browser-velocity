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
    let key = secret.clone();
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

/// Is the front door in use (the engine's one proxy)?
pub fn is_started() -> bool {
    FRONT.get().is_some()
}

fn new_secret() -> std::io::Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|err| std::io::Error::other(err.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

async fn serve(listener: TcpListener, secret: String, routes: Routes) {
    loop {
        let Ok((client, peer)) = listener.accept().await else {
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let secret = secret.clone();
        let routes = routes.clone();
        tokio::spawn(async move {
            let _ = handle(client, &secret, &routes).await;
        });
    }
}

/// What the head of a request says about where it goes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Door {
    /// To this context's gateway, with this head (credentials taken out).
    Through { context: String, head: Vec<u8> },
    /// Ask for credentials.
    Challenge,
}

/// Decides on a complete request head.
pub(crate) fn decide(head: &[u8], secret: &str, routes: &HashMap<String, u16>) -> Door {
    let Ok(text) = std::str::from_utf8(head) else {
        return Door::Challenge;
    };
    let mut credentials = None;
    let mut kept = String::with_capacity(text.len());
    for line in text.split_inclusive("\r\n") {
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        if name.trim().eq_ignore_ascii_case("proxy-authorization") {
            credentials = basic(value.trim());
            continue;
        }
        kept.push_str(line);
    }
    match credentials {
        Some((context, key)) if key == secret && routes.contains_key(&context) => Door::Through {
            context,
            head: kept.into_bytes(),
        },
        _ => Door::Challenge,
    }
}

fn basic(value: &str) -> Option<(String, String)> {
    use base64::Engine;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(token.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    // Context names have colons ("proxy:7"); the secret has none.
    let (user, password) = text.rsplit_once(':')?;
    Some((user.to_string(), password.to_string()))
}

async fn handle(mut client: TcpStream, secret: &str, routes: &Routes) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(1024);
    let mut buffer = [0u8; 4096];
    let read = async {
        loop {
            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                return Ok(());
            }
            if head.len() > MAX_HEAD {
                return Err(std::io::Error::other("request head too large"));
            }
            let n = client.read(&mut buffer).await?;
            if n == 0 {
                return Err(std::io::Error::other("closed before its head"));
            }
            head.extend_from_slice(&buffer[..n]);
        }
    };
    tokio::time::timeout(HEAD_TIMEOUT, read)
        .await
        .map_err(|_| std::io::Error::other("no request head in time"))??;
    // The head, and what came after it in the same reads (a body's start).
    let end = head
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4)
        .unwrap_or(head.len());
    let (head_part, rest) = head.split_at(end);
    let table = routes
        .read()
        .map(|routes| routes.clone())
        .unwrap_or_default();
    let decided = decide(head_part, secret, &table);
    match &decided {
        Door::Through { context, .. } => {
            tracing::debug!(context, "the front door lets a connection through")
        }
        Door::Challenge => tracing::debug!(
            credentials = head_part
                .windows(20)
                .any(|window| window.eq_ignore_ascii_case(b"proxy-authorization:")),
            contexts = ?table.keys().collect::<Vec<_>>(),
            "the front door asks a connection for credentials"
        ),
    }
    match decided {
        Door::Challenge => {
            client.write_all(CHALLENGE).await?;
            client.shutdown().await
        }
        Door::Through { context, head } => {
            let port = table[&context];
            let mut gateway = TcpStream::connect(("127.0.0.1", port)).await?;
            gateway.write_all(&head).await?;
            gateway.write_all(rest).await?;
            tokio::io::copy_bidirectional(&mut client, &mut gateway).await?;
            Ok(())
        }
    }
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

    #[test]
    fn a_connection_without_credentials_is_asked_for_them() {
        assert_eq!(decide(&head(None), "s3cret", &routes()), Door::Challenge);
    }

    #[test]
    fn the_context_and_secret_open_that_contexts_gateway_without_the_credentials() {
        match decide(&head(Some("proxy:7:s3cret")), "s3cret", &routes()) {
            Door::Through { context, head } => {
                assert_eq!(context, "proxy:7");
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
}
