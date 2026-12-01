//! Interoperability with the reference VLESS server (Xray-core).
//!
//! The unit tests check the VLESS client against a test server written
//! from the same understanding of the protocol. This test checks it against
//! the implementation servers actually run: it starts an `xray` with VLESS
//! inbounds on the loopback interface and connects through each of them.
//!
//! **It is not run automatically** - not by `cargo test`, not by CI. It runs
//! only when somebody asks for it and names an `xray` binary they obtained
//! themselves:
//!
//! ```text
//! VELOCITY_XRAY=/path/to/xray cargo test --test vless_interop -- --ignored --nocapture
//! ```
//!
//! Everything stays on 127.0.0.1: the destinations are servers of this test,
//! and so is the website the REALITY inbounds stand in for.

use std::{
    io::Write,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use base64::Engine;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use velocity_browser::proxy::{
    upstream::{BoxIo, ConnectOptions, FailureKind, Target, TlsSettings},
    vless::{conn::direct_switches, connect, link, reality::hybrid_key_exchange, VlessConfig},
};

const USER: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
const OTHER_USER: &str = "c931381d-6324-4d53-ad4f-8cda48b30811";
const SHORT_ID: &str = "6ba85179e30d4fc2";
const WEBSITE: &str = "www.example.com";
const ANSWER: &str = "hello from the origin";

struct Xray {
    child: Child,
    log: PathBuf,
}

impl Drop for Xray {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Xray {
    fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(60)..].join("\n")
    }
}

async fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    listener.local_addr().unwrap().port()
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A TLS 1.3 server configuration with a fresh certificate for `name`, and
/// the certificate and key as PEM.
fn tls_server(
    name: &str,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> (
    Arc<rustls::ServerConfig>,
    rustls::RootCertStore,
    String,
    String,
) {
    let generated = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    let certificate = generated.cert.der().clone();
    let key =
        rustls::pki_types::PrivateKeyDer::try_from(generated.signing_key.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate).unwrap();
    (
        Arc::new(config),
        roots,
        generated.cert.pem(),
        generated.signing_key.serialize_pem(),
    )
}

/// An HTTP server that answers every request with [`ANSWER`].
async fn http_origin() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 2048];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&chunk[..read]),
                    }
                }
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                    ANSWER.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    port
}

/// A TLS server that sends back what it receives.
async fn tls_echo(config: Arc<rustls::ServerConfig>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(socket).await else {
                    return;
                };
                let (mut read, mut write) = tokio::io::split(stream);
                let _ = tokio::io::copy(&mut read, &mut write).await;
                let _ = write.shutdown().await;
            });
        }
    });
    port
}

/// A website: completes TLS handshakes and says nothing. The REALITY
/// inbounds stand in for it.
async fn website(config: Arc<rustls::ServerConfig>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut stream) = acceptor.accept(socket).await {
                    let mut sink = [0u8; 1024];
                    while matches!(stream.read(&mut sink).await, Ok(read) if read > 0) {}
                }
            });
        }
    });
    port
}

fn options() -> ConnectOptions {
    ConnectOptions {
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(10),
    }
}

async fn get(mut stream: impl AsyncRead + AsyncWrite + Unpin, host: &str) -> String {
    let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    String::from_utf8_lossy(&answer).into_owned()
}

/// TLS over the tunnel, then a short exchange and `size` bytes each way.
async fn echo_through(
    stream: BoxIo,
    roots: rustls::RootCertStore,
    size: usize,
) -> Result<(), String> {
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect("echo.example".try_into().unwrap(), stream)
        .await
        .map_err(|err| format!("TLS inside the tunnel: {err}"))?;
    // The handshake is over; what follows is application data.
    tokio::time::sleep(Duration::from_millis(100)).await;
    for word in [&b"first"[..], b"second", b"third"] {
        stream
            .write_all(word)
            .await
            .map_err(|err| err.to_string())?;
        let mut back = vec![0u8; word.len()];
        stream
            .read_exact(&mut back)
            .await
            .map_err(|err| format!("the echo of {:?}: {err}", String::from_utf8_lossy(word)))?;
        if back != word {
            return Err("a short message came back changed".into());
        }
    }
    let data: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
    let (mut read, mut write) = tokio::io::split(stream);
    let sent = data.clone();
    let writer = tokio::spawn(async move {
        for piece in sent.chunks(7919) {
            if write.write_all(piece).await.is_err() {
                return;
            }
        }
        let _ = write.shutdown().await;
    });
    let mut received = Vec::with_capacity(size);
    read.read_to_end(&mut received)
        .await
        .map_err(|err| format!("after {} bytes: {err}", received.len()))?;
    let _ = writer.await;
    if received != data {
        return Err(format!(
            "{} of {} bytes came back, or came back changed",
            received.len(),
            data.len()
        ));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs an xray binary: set VELOCITY_XRAY to its path"]
async fn the_reference_server_understands_this_client() {
    let binary = PathBuf::from(
        std::env::var_os("VELOCITY_XRAY")
            .expect("VELOCITY_XRAY names the xray binary to test against"),
    );
    let dir = tempfile::tempdir().unwrap();

    // The server's REALITY key pair.
    let private = [0x5au8; 32];
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(private));
    let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let (private, public) = (url_safe.encode(private), url_safe.encode(public.as_bytes()));

    // Destinations, and the website the REALITY inbounds stand in for:
    // once choosing X25519, once the hybrid key exchange.
    let origin = http_origin().await;
    let (echo_config, echo_roots, _, _) = tls_server("echo.example", provider());
    let echo = tls_echo(echo_config).await;
    let (plain_site, _, _, _) = tls_server(WEBSITE, provider());
    let hybrid_provider = rustls::crypto::CryptoProvider {
        kx_groups: vec![hybrid_key_exchange()],
        ..rustls::crypto::ring::default_provider()
    };
    let (hybrid_site, _, _, _) = tls_server(WEBSITE, Arc::new(hybrid_provider));
    let site_x25519 = website(plain_site).await;
    let site_hybrid = website(hybrid_site).await;

    // The server's own certificate, for the TLS inbound.
    let (_, vpn_roots, certificate, key) = tls_server("vpn.example", provider());
    let (certificate_file, key_file) = (dir.path().join("vpn.crt"), dir.path().join("vpn.key"));
    std::fs::write(&certificate_file, certificate).unwrap();
    std::fs::write(&key_file, key).unwrap();

    let ports = [
        free_port().await,
        free_port().await,
        free_port().await,
        free_port().await,
        free_port().await,
    ];
    let reality = |port: u16, site: u16, flow: &str| {
        serde_json::json!({
            "listen": "127.0.0.1", "port": port, "protocol": "vless",
            "settings": { "clients": [{ "id": USER, "flow": flow }], "decryption": "none" },
            "streamSettings": {
                "network": "raw", "security": "reality",
                "realitySettings": {
                    "show": true,
                    "target": format!("127.0.0.1:{site}"),
                    "xver": 0,
                    "serverNames": [WEBSITE],
                    "privateKey": private,
                    "shortIds": [SHORT_ID],
                },
            },
        })
    };
    let config = serde_json::json!({
        "log": { "loglevel": "debug" },
        "inbounds": [
            reality(ports[0], site_x25519, "xtls-rprx-vision"),
            reality(ports[1], site_hybrid, "xtls-rprx-vision"),
            reality(ports[2], site_x25519, ""),
            {
                "listen": "127.0.0.1", "port": ports[3], "protocol": "vless",
                "settings": { "clients": [{ "id": USER, "flow": "xtls-rprx-vision" }], "decryption": "none" },
                "streamSettings": {
                    "network": "raw", "security": "tls",
                    "tlsSettings": { "certificates": [{ "certificateFile": certificate_file, "keyFile": key_file }] },
                },
            },
            {
                "listen": "127.0.0.1", "port": ports[4], "protocol": "vless",
                "settings": { "clients": [{ "id": USER }], "decryption": "none" },
                "streamSettings": { "network": "raw", "security": "none" },
            },
        ],
        // The destinations are on loopback, which freedom refuses by default.
        "outbounds": [{
            "protocol": "freedom",
            "settings": { "firewall": [{ "action": "allow" }] }
        }],
    });
    let config_file = dir.path().join("config.json");
    std::fs::write(&config_file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let log = dir.path().join("xray.log");
    let output = std::fs::File::create(&log).unwrap();
    let child = Command::new(&binary)
        .arg("run")
        .arg("-c")
        .arg(&config_file)
        .stdin(Stdio::null())
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap_or_else(|err| panic!("cannot start {}: {err}", binary.display()));
    let xray = Xray { child, log };
    // The server is up when every inbound accepts connections.
    for port in ports {
        let mut tries = 0;
        while TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            tries += 1;
            assert!(
                tries < 100,
                "xray did not start listening:\n{}",
                xray.log_tail()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    let no_roots = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
    let vpn_trusted = TlsSettings::with_roots(vpn_roots).unwrap();
    let key = |port: u16, query: &str| -> VlessConfig {
        link::parse(
            &format!("vless://{USER}@127.0.0.1:{port}?type=tcp&{query}"),
            false,
        )
        .unwrap_or_else(|err| panic!("{query}: {err}"))
    };
    let reality_query = |flow: &str| {
        format!("security=reality&pbk={public}&sni={WEBSITE}&sid={SHORT_ID}&fp=chrome{flow}")
    };
    let vision = "&flow=xtls-rprx-vision";
    // (what it is, the key, the TLS settings, whether Vision can leave the
    // outer connection)
    let inbounds: Vec<(&str, VlessConfig, &TlsSettings, bool)> = vec![
        (
            "REALITY (the website chose X25519) + Vision",
            key(ports[0], &reality_query(vision)),
            &no_roots,
            true,
        ),
        (
            "REALITY (the website chose X25519MLKEM768) + Vision",
            key(ports[1], &reality_query(vision)),
            &no_roots,
            true,
        ),
        (
            "REALITY, plain flow",
            key(ports[2], &reality_query("")),
            &no_roots,
            false,
        ),
        (
            "TLS + Vision",
            key(ports[3], &format!("security=tls&sni=vpn.example{vision}")),
            &vpn_trusted,
            true,
        ),
        (
            "no outer security, plain flow",
            key(ports[4], "security=none"),
            &no_roots,
            false,
        ),
    ];

    let mut failures: Vec<String> = Vec::new();
    for (what, config, tls, leaves) in &inbounds {
        // A page over plain HTTP.
        let page = async {
            let (stream, _) = connect(config, &Target::new("127.0.0.1", origin), tls, &options())
                .await
                .map_err(|err| format!("connect: {err}"))?;
            let answer = get(stream, "127.0.0.1").await;
            if answer.ends_with(ANSWER) {
                Ok(())
            } else {
                Err(format!("the answer was {answer:?}"))
            }
        };
        match tokio::time::timeout(Duration::from_secs(20), page).await {
            Ok(Ok(())) => println!("ok: {what}: a page over HTTP"),
            Ok(Err(err)) => failures.push(format!("{what}: a page over HTTP: {err}")),
            Err(_) => failures.push(format!("{what}: a page over HTTP: no answer in 20 s")),
        }

        // TLS inside, megabytes both ways.
        let before = direct_switches();
        let bulk = async {
            let (stream, _) = connect(config, &Target::new("127.0.0.1", echo), tls, &options())
                .await
                .map_err(|err| format!("connect: {err}"))?;
            echo_through(stream, echo_roots.clone(), 2 * 1024 * 1024).await
        };
        match tokio::time::timeout(Duration::from_secs(60), bulk).await {
            Ok(Ok(())) => {
                let after = direct_switches();
                let left = (after.0 - before.0, after.1 - before.1);
                println!("ok: {what}: 2 MiB each way over TLS; directions that left the outer connection: {left:?}");
                if *leaves && left != (1, 1) {
                    failures.push(format!(
                        "{what}: both directions should have left the outer connection, but {left:?} did"
                    ));
                }
                if !*leaves && left != (0, 0) {
                    failures.push(format!(
                        "{what}: nothing should leave the outer connection, but {left:?} did"
                    ));
                }
            }
            Ok(Err(err)) => failures.push(format!("{what}: 2 MiB each way over TLS: {err}")),
            Err(_) => failures.push(format!("{what}: 2 MiB each way over TLS: not done in 60 s")),
        }
    }

    // Somebody else's public key, and a short id the server does not know:
    // the server answers as the website, and the client stops there.
    let stranger = url_safe.encode(
        x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from([7u8; 32])).as_bytes(),
    );
    let refused = [
        (
            "a public key that is not the server's",
            key(
                ports[0],
                &format!("security=reality&pbk={stranger}&sni={WEBSITE}&sid={SHORT_ID}{vision}"),
            ),
        ),
        (
            "a short id the server does not know",
            key(
                ports[0],
                &format!(
                    "security=reality&pbk={public}&sni={WEBSITE}&sid=0011223344556677{vision}"
                ),
            ),
        ),
    ];
    for (what, config) in &refused {
        match tokio::time::timeout(
            Duration::from_secs(20),
            connect(
                config,
                &Target::new("127.0.0.1", origin),
                &no_roots,
                &options(),
            ),
        )
        .await
        {
            Ok(Err(err)) if err.kind == FailureKind::Tls => println!("ok: {what}: refused ({err})"),
            Ok(Err(err)) => failures.push(format!("{what}: failed, but as {:?}: {err}", err.kind)),
            Ok(Ok(_)) => failures.push(format!("{what}: the connection was accepted")),
            Err(_) => failures.push(format!("{what}: no outcome in 20 s")),
        }
    }

    // A user the server does not know: the outer connection is made (the
    // key is the server's), and the server then has nothing to say.
    let unknown = link::parse(
        &format!(
            "vless://{OTHER_USER}@127.0.0.1:{}?type=tcp&{}",
            ports[0],
            reality_query(vision)
        ),
        false,
    )
    .unwrap();
    let silent = async {
        let (mut stream, _) = connect(
            &unknown,
            &Target::new("127.0.0.1", origin),
            &no_roots,
            &options(),
        )
        .await
        .map_err(|err| format!("connect: {err}"))?;
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .map_err(|err| err.to_string())?;
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        if String::from_utf8_lossy(&answer).contains(ANSWER) {
            Err("the destination answered".to_string())
        } else {
            Ok(())
        }
    };
    match tokio::time::timeout(Duration::from_secs(30), silent).await {
        Ok(Ok(())) => println!("ok: an unknown user id: nothing came back"),
        Ok(Err(err)) => failures.push(format!("an unknown user id: {err}")),
        Err(_) => failures.push("an unknown user id: the stream did not end in 30 s".into()),
    }

    if !failures.is_empty() {
        let _ = std::io::stdout().flush();
        panic!(
            "{} check(s) failed:\n  {}\n\n--- the end of xray's log ---\n{}",
            failures.len(),
            failures.join("\n  "),
            xray.log_tail()
        );
    }
}
