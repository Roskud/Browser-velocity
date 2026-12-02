//! Interoperability of XHTTP over TLS with the reference server (Xray-core)
//! whose inbound is in `auto` mode, the mode that subscription panels use.
//!
//! The client sends the stream-one form: one request whose body carries the
//! whole connection. For the same settings Xray's own client would use
//! packet-up, but the server accepts the stream-one form in `auto` mode, and
//! this test checks that it does.
//!
//! **It is not run automatically.** It runs only when somebody names an
//! `xray` binary they obtained themselves:
//!
//! ```text
//! VELOCITY_XRAY=/path/to/xray cargo test --test xhttp_tls_interop -- --ignored --nocapture
//! ```

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use velocity_browser::proxy::{
    upstream::{BoxIo, ConnectOptions, Target, TlsSettings},
    vless::{connect, link},
};

const USER: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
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

fn options() -> ConnectOptions {
    ConnectOptions {
        connect_timeout: Duration::from_secs(5),
        handshake_timeout: Duration::from_secs(10),
    }
}

/// Sends a short message and then a long one through the stream, and checks
/// that both come back as they went.
async fn check_round_trip(xray: &Xray, mut stream: BoxIo) {
    if let Err(err) = stream.write_all(b"hello over XHTTP").await {
        panic!(
            "the request was not sent ({err}); the server said:\n{}",
            xray.log_tail()
        );
    }
    let mut back = [0u8; 16];
    match tokio::time::timeout(Duration::from_secs(20), stream.read_exact(&mut back)).await {
        Err(_) => panic!("no answer in time; the server said:\n{}", xray.log_tail()),
        Ok(Err(err)) => panic!(
            "the answer ended ({err}); the server said:\n{}",
            xray.log_tail()
        ),
        Ok(Ok(_)) => {}
    }
    assert_eq!(&back, b"hello over XHTTP");

    // Long enough for the HTTP/2 flow control windows to open.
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
async fn xhttp_over_tls_reaches_the_echo_when_the_server_runs_in_auto_mode() {
    let binary = PathBuf::from(
        std::env::var_os("VELOCITY_XRAY")
            .expect("VELOCITY_XRAY names the xray binary to test against"),
    );
    let generated = rcgen::generate_simple_self_signed(vec![NAME.to_string()]).unwrap();
    let certificate_der = generated.cert.der().to_vec();

    let port = free_port().await;
    let dir = std::env::temp_dir().join(format!("velocity-xhttp-tls-{port}"));
    std::fs::create_dir_all(&dir).unwrap();
    let certificate_file = dir.join("server.crt");
    let key_file = dir.join("server.key");
    std::fs::write(&certificate_file, generated.cert.pem()).unwrap();
    std::fs::write(&key_file, generated.signing_key.serialize_pem()).unwrap();
    let config = serde_json::json!({
        "log": { "loglevel": "warning" },
        "inbounds": [{
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "vless",
            "settings": { "clients": [{ "id": USER }], "decryption": "none" },
            "streamSettings": {
                "network": "xhttp",
                "security": "tls",
                "tlsSettings": {
                    "alpn": ["h2"],
                    "certificates": [{
                        "certificateFile": certificate_file,
                        "keyFile": key_file
                    }]
                },
                "xhttpSettings": { "path": "/xhttp", "mode": "auto" }
            }
        }],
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
    let child = Command::new(&binary)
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

    let destination = echo().await;
    let config = link::parse(
        &format!(
            "vless://{USER}@127.0.0.1:{port}?type=xhttp&path=%2Fxhttp&mode=stream-one&security=tls&sni={NAME}&alpn=h2"
        ),
        false,
    )
    .expect("the link of the test is valid");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate_der.into()).unwrap();
    let tls = TlsSettings::with_roots(roots).unwrap();
    let (stream, _) = connect(
        &config,
        &Target::new("127.0.0.1", destination),
        &tls,
        &options(),
    )
    .await
    .expect("the stream opens through the auto-mode server");
    check_round_trip(&xray, stream).await;
}
