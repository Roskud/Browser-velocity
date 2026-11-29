//! A VLESS server for the tests: no outer security, TLS or REALITY, the
//! plain flow or Vision.
//!
//! It shares the mechanics of a connection with the client (the TLS layer
//! driven record by record, the padding) and adds the server's part: it
//! recognises a REALITY hello, reads the request, connects to the
//! destination and relays.
//!
//! Being written against the same understanding of the protocol as the
//! client, it shows that the pieces work together - not that they agree
//! with other implementations. That is what the interoperability test with
//! the reference server is for.

use std::{
    io,
    net::IpAddr,
    sync::{atomic::Ordering, Arc, Mutex},
};

use rustls::{crypto::CryptoProvider, Connection, ServerConfig, ServerConnection};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use super::{
    conn::{downlink, handshake, record_length, uplink, Link},
    reality,
};

/// What protects connections to the server.
pub enum Outer {
    None,
    /// TLS with a certificate for `name`, signed by a root of its own.
    Tls {
        name: String,
        /// Offer TLS 1.2 only.
        old: bool,
    },
    Reality {
        private_key: [u8; 32],
        short_id: [u8; 8],
        /// The website the server stands in for.
        name: String,
        /// Complete the handshake with the hybrid key exchange (as a
        /// stood-in website that supports it would have chosen); otherwise
        /// with X25519.
        hybrid: bool,
    },
}

pub struct Setup {
    pub id: [u8; 16],
    pub vision: bool,
    pub outer: Outer,
    /// Every destination is reached at this local port.
    pub map_all_to: u16,
}

/// What the server saw.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    /// The destinations asked for.
    pub requests: Vec<(String, u16)>,
    /// Connections that were not the holder's of the key or the id.
    pub turned_away: usize,
    /// Connections whose client left the outer connection (Vision).
    pub client_direct: usize,
    /// Connections whose server's direction left it.
    pub server_direct: usize,
}

pub struct VlessServer {
    port: u16,
    seen: Arc<Mutex<Seen>>,
    roots: rustls::RootCertStore,
    task: JoinHandle<()>,
}

impl Drop for VlessServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl VlessServer {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn seen(&self) -> Seen {
        self.seen.lock().unwrap().clone()
    }

    /// The roots that vouch for the server's TLS certificate.
    pub fn roots(&self) -> rustls::RootCertStore {
        self.roots.clone()
    }

    pub async fn start(setup: Setup) -> VlessServer {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let mut roots = rustls::RootCertStore::empty();
        let tls = match &setup.outer {
            Outer::Tls { name, old } => {
                let generated = rcgen::generate_simple_self_signed(vec![name.clone()]).unwrap();
                let certificate = generated.cert.der().clone();
                roots.add(certificate.clone()).unwrap();
                let key = rustls::pki_types::PrivateKeyDer::try_from(
                    generated.signing_key.serialize_der(),
                )
                .unwrap();
                let versions: &[&rustls::SupportedProtocolVersion] = if *old {
                    &[&rustls::version::TLS12]
                } else {
                    &[&rustls::version::TLS13]
                };
                let config = ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_protocol_versions(versions)
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![certificate], key)
                .unwrap();
                Some(Arc::new(config))
            }
            _ => None,
        };
        let setup = Arc::new(setup);
        let shared = seen.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let (setup, tls, seen) = (setup.clone(), tls.clone(), shared.clone());
                tokio::spawn(async move {
                    let _ = socket.set_nodelay(true);
                    let _ = serve(socket, setup, tls, seen).await;
                });
            }
        });
        VlessServer {
            port,
            seen,
            roots,
            task,
        }
    }
}

fn other(err: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{err:?}"))
}

async fn serve(
    mut socket: TcpStream,
    setup: Arc<Setup>,
    tls: Option<Arc<ServerConfig>>,
    seen: Arc<Mutex<Seen>>,
) -> io::Result<()> {
    let mut inbound = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    let layer = match &setup.outer {
        Outer::None => None,
        Outer::Tls { .. } => {
            let config = tls.expect("a TLS configuration");
            let mut layer = Connection::Server(ServerConnection::new(config).map_err(other)?);
            handshake(&mut socket, &mut layer, &[], &mut inbound)
                .await
                .map_err(other)?;
            Some(layer)
        }
        Outer::Reality {
            private_key,
            short_id,
            name,
            hybrid,
        } => {
            // The client's hello, as it came.
            let length = loop {
                if let Some(length) = record_length(&inbound)? {
                    break length;
                }
                let read = socket.read(&mut chunk).await?;
                if read == 0 {
                    return Ok(());
                }
                inbound.extend_from_slice(&chunk[..read]);
            };
            let recognised = reality::server::recognise(&inbound[..length], private_key)
                .filter(|hello| hello.message[8..] == short_id[..]);
            let config = match &recognised {
                Some(hello) => reality_config(name, &hello.auth_key, *hybrid),
                None => {
                    // Not the holder of the key: the stood-in website
                    // answers, with a certificate of its own.
                    seen.lock().unwrap().turned_away += 1;
                    website_config(name)
                }
            };
            let mut layer = Connection::Server(ServerConnection::new(config).map_err(other)?);
            handshake(&mut socket, &mut layer, &[], &mut inbound)
                .await
                .map_err(other)?;
            if recognised.is_none() {
                return Ok(());
            }
            Some(layer)
        }
    };
    let has_layer = layer.is_some();
    let (mut read, write) = socket.into_split();
    let link = Link::new(layer, write, setup.id);

    // The request, which comes before anything that is padded.
    let mut plain = Vec::new();
    let (target, first) = loop {
        if has_layer {
            while let Some(length) = record_length(&inbound)? {
                link.open(&inbound[..length], &mut plain)?;
                inbound.drain(..length);
            }
        } else {
            plain.append(&mut inbound);
        }
        match parse_request(&plain, &setup) {
            Ok(Some((target, used))) => break (target, plain.split_off(used)),
            Ok(None) => {}
            Err(()) => {
                seen.lock().unwrap().turned_away += 1;
                return Ok(());
            }
        }
        let count = read.read(&mut chunk).await?;
        if count == 0 {
            return Ok(());
        }
        inbound.extend_from_slice(&chunk[..count]);
    };
    seen.lock().unwrap().requests.push(target);

    let destination = TcpStream::connect(("127.0.0.1", setup.map_all_to)).await?;
    let _ = destination.set_nodelay(true);
    let (from_destination, to_destination) = destination.into_split();
    let vision = setup.vision.then_some(setup.id);
    // The answer is the response header and whatever the destination says.
    let sending = uplink(&link, from_destination, vec![0, 0], vision, None);
    let receiving = downlink(
        &link,
        to_destination,
        read,
        inbound,
        setup.vision,
        None,
        first,
    );
    let _ = tokio::join!(sending, receiving);
    let mut seen = seen.lock().unwrap();
    if link.sending_direct.load(Ordering::Relaxed) {
        seen.server_direct += 1;
    }
    if link.receiving_direct.load(Ordering::Relaxed) {
        seen.client_direct += 1;
    }
    Ok(())
}

/// A destination and the length of the request header that named it.
type Request = ((String, u16), usize);

/// Reads a request header. `Ok(None)` while it is incomplete, `Err` when it
/// is not a request of the holder of the id.
#[allow(clippy::result_unit_err)]
fn parse_request(bytes: &[u8], setup: &Setup) -> Result<Option<Request>, ()> {
    if bytes.len() < 18 {
        return Ok(None);
    }
    if bytes[0] != 0 || bytes[1..17] != setup.id {
        return Err(());
    }
    let addons = usize::from(bytes[17]);
    let mut at = 18 + addons;
    if bytes.len() < at + 4 {
        return Ok(None);
    }
    let flow = &bytes[18..at];
    let asks_vision = flow.ends_with(b"xtls-rprx-vision");
    if asks_vision != setup.vision || bytes[at] != 1 {
        return Err(());
    }
    let port = u16::from(bytes[at + 1]) << 8 | u16::from(bytes[at + 2]);
    let kind = bytes[at + 3];
    at += 4;
    let (host, used) = match kind {
        1 => {
            let Some(address) = bytes.get(at..at + 4) else {
                return Ok(None);
            };
            let address: [u8; 4] = address.try_into().unwrap();
            (IpAddr::from(address).to_string(), 4)
        }
        2 => {
            let Some(&length) = bytes.get(at) else {
                return Ok(None);
            };
            let Some(name) = bytes.get(at + 1..at + 1 + usize::from(length)) else {
                return Ok(None);
            };
            (
                String::from_utf8_lossy(name).into_owned(),
                1 + usize::from(length),
            )
        }
        3 => {
            let Some(address) = bytes.get(at..at + 16) else {
                return Ok(None);
            };
            let address: [u8; 16] = address.try_into().unwrap();
            (IpAddr::from(address).to_string(), 16)
        }
        _ => return Err(()),
    };
    Ok(Some(((host, port), at + used)))
}

/// The server's TLS configuration for a client it recognised: a throw-away
/// certificate that carries the proof.
fn reality_config(name: &str, auth_key: &[u8; 32], hybrid: bool) -> Arc<ServerConfig> {
    let (certificate, key) = reality::server::certificate(name, auth_key);
    let ring = rustls::crypto::ring::default_provider();
    let provider = CryptoProvider {
        kx_groups: if hybrid {
            vec![&reality::HYBRID]
        } else {
            vec![rustls::crypto::ring::kx_group::X25519]
        },
        ..ring
    };
    Arc::new(
        ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap(),
    )
}

/// The TLS configuration of the website a REALITY server stands in for.
fn website_config(name: &str) -> Arc<ServerConfig> {
    let generated = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    let key =
        rustls::pki_types::PrivateKeyDer::try_from(generated.signing_key.serialize_der()).unwrap();
    Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![generated.cert.der().clone()], key)
            .unwrap(),
    )
}
