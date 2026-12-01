//! Interoperability of the Hysteria 2 client with the reference server
//! (Xray-core).
//!
//! It starts an `xray` with a Hysteria 2 inbound (over QUIC, with a
//! certificate of its own), connects through it with the browser's client,
//! and checks that what is sent comes back from a local echo server. It also
//! checks the refusals: a wrong password, a fingerprint that is not the
//! server's, and a destination nothing listens on.
//!
//! **It is not run automatically.** It runs only when somebody names an
//! `xray` binary they obtained themselves:
//!
//! ```text
//! VELOCITY_XRAY=/path/to/xray cargo test --test hysteria2_interop -- --ignored --nocapture
//! ```

use std::{
    net::UdpSocket,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use velocity_browser::proxy::{
    hysteria2::{connect, link},
    upstream::{BoxIo, ConnectError, ConnectOptions, FailureKind, Stage, Target, TlsSettings},
};

const PASSWORD: &str = "velocity-test-password";
/// The name the server's certificate is issued for, and the link's sni.
const NAME: &str = "vpn.example";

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

/// A UDP port nothing is listening on at the moment.
fn free_udp_port() -> u16 {
    UdpSocket::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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

/// The certificate the server presents: a fresh one for `NAME`, as DER and
/// as the PEM files Xray reads.
struct Certificate {
    der: Vec<u8>,
    pem: String,
    key_pem: String,
}

fn certificate() -> Certificate {
    let generated = rcgen::generate_simple_self_signed(vec![NAME.to_string()]).unwrap();
    Certificate {
        der: generated.cert.der().to_vec(),
        pem: generated.cert.pem(),
        key_pem: generated.signing_key.serialize_pem(),
    }
}

/// Starts `xray` with a Hysteria 2 inbound on `port` (UDP) that uses
/// `certificate`, and a freedom outbound that may reach this test's own
/// loopback servers. Xray is not waited for here: the client retries.
fn start_xray(binary: &Path, port: u16, certificate: &Certificate) -> Xray {
    let dir = std::env::temp_dir().join(format!("velocity-hysteria-{port}"));
    std::fs::create_dir_all(&dir).unwrap();
    let certificate_file = dir.join("server.crt");
    let key_file = dir.join("server.key");
    std::fs::write(&certificate_file, &certificate.pem).unwrap();
    std::fs::write(&key_file, &certificate.key_pem).unwrap();
    let config = serde_json::json!({
        "log": { "loglevel": "warning" },
        "inbounds": [{
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "hysteria",
            "settings": {
                "version": 2,
                "clients": [{ "auth": PASSWORD, "email": "velocity@example.test" }]
            },
            "streamSettings": {
                "network": "hysteria",
                "security": "tls",
                "tlsSettings": {
                    "alpn": ["h3"],
                    "certificates": [{
                        "certificateFile": certificate_file,
                        "keyFile": key_file
                    }]
                },
                "hysteriaSettings": { "version": 2, "auth": PASSWORD }
            }
        }],
        // Xray blocks private addresses by default; the destinations here are
        // this test's own servers on the loopback interface.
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
    Xray { child, dir }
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

/// Connects, again and again while the server is still starting. The first
/// connection that works is returned; the last failure otherwise.
async fn connect_when_ready(
    xray: &Xray,
    config: &velocity_browser::proxy::hysteria2::Hysteria2Config,
    target: &Target,
    tls: &TlsSettings,
) -> BoxIo {
    let mut last = None;
    for _ in 0..40 {
        match connect(config, target, tls, &options()).await {
            Ok((stream, _)) => return stream,
            Err(err) => {
                last = Some(err);
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
    panic!(
        "the Hysteria 2 stream did not open: {:?}; the server said:\n{}",
        last,
        xray.log_tail()
    );
}

/// Sends a short message and then a long one through the stream, and checks
/// that both come back as they went.
async fn check_round_trip(xray: &Xray, mut stream: BoxIo) {
    if let Err(err) = stream.write_all(b"hello over QUIC").await {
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
    assert_eq!(&back, b"hello over QUIC");

    // Long enough for the QUIC flow control windows to open.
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
async fn hysteria2_reaches_the_echo_through_xray_and_a_second_stream_reuses_the_connection() {
    let certificate = certificate();
    let port = free_udp_port();
    let xray = start_xray(&binary(), port, &certificate);
    let destination = echo().await;

    let config = link::parse(
        &format!("hysteria2://{PASSWORD}@127.0.0.1:{port}/?sni={NAME}#test"),
        false,
    )
    .expect("the link of the test is valid");
    // The server's certificate is issued for NAME and is the only one trusted.
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.der.clone().into()).unwrap();
    let tls = TlsSettings::with_roots(roots).unwrap();
    let target = Target::new("127.0.0.1", destination);

    let stream = connect_when_ready(&xray, &config, &target, &tls).await;
    check_round_trip(&xray, stream).await;

    // The connection made for the first stream is kept: the second one needs
    // no new handshake and no new authentication to work.
    let stream = connect(&config, &target, &tls, &options())
        .await
        .expect("a second stream opens over the kept connection")
        .0;
    check_round_trip(&xray, stream).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an xray binary: set VELOCITY_XRAY to its path"]
async fn a_wrong_password_and_a_wrong_fingerprint_are_refused_by_name() {
    let certificate = certificate();
    let port = free_udp_port();
    let xray = start_xray(&binary(), port, &certificate);
    let destination = echo().await;
    let target = Target::new("127.0.0.1", destination);
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.der.clone().into()).unwrap();
    let tls = TlsSettings::with_roots(roots).unwrap();

    // Wait until the server answers at all, with the right password.
    let good = link::parse(
        &format!("hysteria2://{PASSWORD}@127.0.0.1:{port}/?sni={NAME}"),
        false,
    )
    .unwrap();
    drop(connect_when_ready(&xray, &good, &target, &tls).await);

    let wrong = link::parse(
        &format!("hysteria2://not-the-password@127.0.0.1:{port}/?sni={NAME}"),
        false,
    )
    .unwrap();
    let err = connect(&wrong, &target, &tls, &options())
        .await
        .err()
        .expect("a wrong password is refused");
    assert_eq!(err.kind, FailureKind::AuthFailed, "{err}");
    assert_eq!(err.stage, Stage::Proxy);

    // The fingerprint of the server's own certificate is accepted; another is
    // refused, whoever signed the certificate.
    let pin = ring::digest::digest(&ring::digest::SHA256, &certificate.der);
    let hex: String = pin
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let pinned = link::parse(
        &format!("hysteria2://{PASSWORD}@127.0.0.1:{port}/?sni={NAME}&pinSHA256={hex}"),
        false,
    )
    .unwrap();
    let (stream, _) = connect(
        &pinned,
        &target,
        &TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap(),
        &options(),
    )
    .await
    .expect("the pinned certificate is the server's");
    check_round_trip(&xray, stream).await;

    let other = link::parse(
        &format!(
            "hysteria2://{PASSWORD}@127.0.0.1:{port}/?sni={NAME}&pinSHA256={}",
            "11".repeat(32)
        ),
        false,
    )
    .unwrap();
    let err: ConnectError = connect(&other, &target, &tls, &options())
        .await
        .err()
        .expect("a different fingerprint is refused");
    assert_eq!(err.kind, FailureKind::Tls, "{err}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an xray binary: set VELOCITY_XRAY to its path"]
async fn a_destination_nothing_listens_on_ends_the_stream_without_data() {
    let certificate = certificate();
    let port = free_udp_port();
    let xray = start_xray(&binary(), port, &certificate);
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.der.clone().into()).unwrap();
    let tls = TlsSettings::with_roots(roots).unwrap();
    let config = link::parse(
        &format!("hysteria2://{PASSWORD}@127.0.0.1:{port}/?sni={NAME}"),
        false,
    )
    .unwrap();
    // A port that is closed: the server cannot connect to it.
    let closed = {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let echo_port = echo().await;
    drop(connect_when_ready(&xray, &config, &Target::new("127.0.0.1", echo_port), &tls).await);

    // Xray answers the request before it dials, so the stream opens; when it
    // cannot reach the destination it closes the stream, and nothing comes.
    let (mut stream, _) = connect(&config, &Target::new("127.0.0.1", closed), &tls, &options())
        .await
        .expect("the server accepts the request");
    let mut byte = [0u8; 1];
    let ended = tokio::time::timeout(Duration::from_secs(20), stream.read(&mut byte))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the stream was not closed in time; the server said:\n{}",
                xray.log_tail()
            )
        });
    match ended {
        Ok(0) | Err(_) => {}
        Ok(read) => panic!("{read} byte(s) came from a destination nothing listens on"),
    }
}
