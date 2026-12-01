//! Interoperability of the gRPC transport of VLESS with the reference server
//! (Xray-core).
//!
//! Each test starts an `xray` with a VLESS inbound on the `grpc` transport on
//! the loopback interface, connects through it with the browser's client, and
//! checks that what is sent comes back from a local echo server: once without
//! outer security, once behind REALITY (the form most VPN keys use).
//!
//! **It is not run automatically.** It runs only when somebody names an
//! `xray` binary they obtained themselves:
//!
//! ```text
//! VELOCITY_XRAY=/path/to/xray cargo test --test grpc_interop -- --ignored --nocapture
//! ```

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use base64::Engine;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use velocity_browser::proxy::{
    upstream::{BoxIo, ConnectOptions, Target, TlsSettings},
    vless::{
        connect,
        link::{self, Flow, Security, Transport, VlessConfig},
    },
};

const USER: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
const SERVICE: &str = "GunService";
const WEBSITE: &str = "www.example.com";
const SHORT_ID: &str = "6ba85179e30d4fc2";

/// A running `xray`, stopped and cleaned up when dropped.
struct Xray {
    child: Child,
    dir: PathBuf,
}

impl Drop for Xray {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Xray {
    fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(self.dir.join("xray.log")).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(40)..].join("\n")
    }
}

async fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    listener.local_addr().unwrap().port()
}

/// A TCP server that sends back what it receives.
async fn echo() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut chunk = [0u8; 16 * 1024];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => {
                            if socket.write_all(&chunk[..read]).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    port
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A TLS 1.3 server configuration with a fresh certificate for `name`.
fn tls_server(name: &str) -> Arc<rustls::ServerConfig> {
    let generated = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    let certificate = generated.cert.der().clone();
    let key =
        rustls::pki_types::PrivateKeyDer::try_from(generated.signing_key.serialize_der()).unwrap();
    Arc::new(
        rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap(),
    )
}

/// The website the REALITY inbound stands in for: a TLS server that accepts
/// connections and reads them, as the REALITY probes see it.
async fn website() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tokio_rustls::TlsAcceptor::from(tls_server(WEBSITE));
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

/// Starts `xray` with `inbound` (a VLESS inbound on the loopback interface)
/// and a freedom outbound that may reach this test's own loopback servers.
async fn start_xray(binary: &Path, port: u16, inbound: serde_json::Value) -> Xray {
    let dir = std::env::temp_dir().join(format!("velocity-grpc-{port}"));
    std::fs::create_dir_all(&dir).unwrap();
    let config = serde_json::json!({
        "log": { "loglevel": "warning" },
        "inbounds": [inbound],
        // Xray blocks private addresses by default; the destination here is
        // this test's own echo server on the loopback interface.
        "outbounds": [{
            "protocol": "freedom",
            "settings": { "firewall": [{ "action": "allow" }] }
        }],
    });
    let config_file = dir.join("config.json");
    std::fs::write(&config_file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let log = std::fs::File::create(dir.join("xray.log")).unwrap();
    let child = Command::new(binary)
        .arg("run")
        .arg("-c")
        .arg(&config_file)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap_or_else(|err| panic!("cannot start {}: {err}", binary.display()));
    let xray = Xray { child, dir };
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
    xray
}

fn binary() -> PathBuf {
    PathBuf::from(
        std::env::var_os("VELOCITY_XRAY")
            .expect("VELOCITY_XRAY names the xray binary to test against"),
    )
}

fn options() -> ConnectOptions {
    ConnectOptions {
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(10),
    }
}

/// Sends a short message and then a long one through the stream, and checks
/// that both come back as they went.
async fn check_round_trip(xray: &Xray, mut stream: BoxIo) {
    if let Err(err) = stream.write_all(b"hello over gRPC").await {
        panic!(
            "the request was not sent ({err}); the server said:\n{}",
            xray.log_tail()
        );
    }
    let mut back = [0u8; 15];
    match tokio::time::timeout(Duration::from_secs(20), stream.read_exact(&mut back)).await {
        Err(_) => panic!("no answer in time; the server said:\n{}", xray.log_tail()),
        Ok(Err(err)) => panic!(
            "the answer ended ({err}); the server said:\n{}",
            xray.log_tail()
        ),
        Ok(Ok(_)) => {}
    }
    assert_eq!(&back, b"hello over gRPC");

    // Long enough for the HTTP/2 windows to open and for several gRPC
    // messages to carry it.
    let payload: Vec<u8> = (0..512 * 1024).map(|index| (index % 251) as u8).collect();
    let (mut reader, mut writer) = tokio::io::split(stream);
    let sent = payload.clone();
    let writing = tokio::spawn(async move {
        writer.write_all(&sent).await.unwrap();
        writer
    });
    let mut received = vec![0u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(60), reader.read_exact(&mut received))
        .await
        .expect("the long answer comes in time")
        .unwrap();
    assert!(received == payload, "the long stream came back changed");
    let _ = writing.await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an xray binary: set VELOCITY_XRAY to its path"]
async fn grpc_without_outer_security_reaches_the_echo_through_xray() {
    let port = free_port().await;
    let destination = echo().await;
    let xray = start_xray(
        &binary(),
        port,
        serde_json::json!({
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "vless",
            "settings": { "clients": [{ "id": USER }], "decryption": "none" },
            "streamSettings": {
                "network": "grpc",
                "security": "none",
                "grpcSettings": { "serviceName": SERVICE }
            }
        }),
    )
    .await;
    let config = VlessConfig {
        id: link::parse(&format!("vless://{USER}@127.0.0.1:1?security=none"), false)
            .unwrap()
            .id,
        host: "127.0.0.1".into(),
        port,
        flow: Flow::Plain,
        security: Security::None,
        transport: Transport::Grpc {
            service_name: SERVICE.into(),
            authority: None,
        },
        name: String::new(),
    };
    let tls = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
    let (stream, _) = connect(
        &config,
        &Target::new("127.0.0.1", destination),
        &tls,
        &options(),
    )
    .await
    .expect("the gRPC stream through xray opens");
    check_round_trip(&xray, stream).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an xray binary: set VELOCITY_XRAY to its path"]
async fn grpc_behind_reality_reaches_the_echo_through_xray() {
    // The server's REALITY key pair.
    let private = [0x5au8; 32];
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(private));
    let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let private_text = url_safe.encode(private);
    let public_text = url_safe.encode(public.as_bytes());

    let site = website().await;
    let destination = echo().await;
    let port = free_port().await;
    let xray = start_xray(
        &binary(),
        port,
        serde_json::json!({
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "vless",
            "settings": { "clients": [{ "id": USER }], "decryption": "none" },
            "streamSettings": {
                "network": "grpc",
                "security": "reality",
                "realitySettings": {
                    "show": false,
                    "target": format!("127.0.0.1:{site}"),
                    "xver": 0,
                    "serverNames": [WEBSITE],
                    "privateKey": private_text,
                    "shortIds": [SHORT_ID],
                },
                "grpcSettings": { "serviceName": SERVICE }
            }
        }),
    )
    .await;
    let config = link::parse(
        &format!(
            "vless://{USER}@127.0.0.1:{port}?type=grpc&serviceName={SERVICE}&security=reality&sni={WEBSITE}&pbk={public_text}&sid={SHORT_ID}"
        ),
        false,
    )
    .expect("the link of the test is valid");
    let tls = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
    let (stream, _) = connect(
        &config,
        &Target::new("127.0.0.1", destination),
        &tls,
        &options(),
    )
    .await
    .expect("the gRPC stream behind REALITY through xray opens");
    check_round_trip(&xray, stream).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an xray binary: set VELOCITY_XRAY to its path"]
async fn grpc_behind_tls_reaches_the_echo_through_xray() {
    // A certificate of the test's own, which the link trusts by consent
    // (allowInsecure), as a server with a bare address and its own
    // certificate would be used.
    let generated = rcgen::generate_simple_self_signed(vec!["vpn.example".to_string()]).unwrap();
    let dir = std::env::temp_dir().join(format!("velocity-grpc-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let certificate_file = dir.join("vpn.crt");
    let key_file = dir.join("vpn.key");
    std::fs::write(&certificate_file, generated.cert.pem()).unwrap();
    std::fs::write(&key_file, generated.signing_key.serialize_pem()).unwrap();

    let destination = echo().await;
    let port = free_port().await;
    let xray = start_xray(
        &binary(),
        port,
        serde_json::json!({
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "vless",
            "settings": { "clients": [{ "id": USER }], "decryption": "none" },
            "streamSettings": {
                "network": "grpc",
                "security": "tls",
                "tlsSettings": {
                    "alpn": ["h2"],
                    "certificates": [{
                        "certificateFile": certificate_file.display().to_string(),
                        "keyFile": key_file.display().to_string(),
                    }],
                },
                "grpcSettings": { "serviceName": SERVICE }
            }
        }),
    )
    .await;
    let config = link::parse(
        &format!(
            "vless://{USER}@127.0.0.1:{port}?type=grpc&serviceName={SERVICE}&security=tls&sni=vpn.example&alpn=h2&allowInsecure=1"
        ),
        true,
    )
    .expect("the link of the test is valid");
    let tls = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
    let (stream, _) = connect(
        &config,
        &Target::new("127.0.0.1", destination),
        &tls,
        &options(),
    )
    .await
    .expect("the gRPC stream behind TLS through xray opens");
    check_round_trip(&xray, stream).await;
    let _ = std::fs::remove_dir_all(&dir);
}
