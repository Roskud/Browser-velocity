//! REALITY: the outer connection of a VLESS link with `security=reality`.
//!
//! A REALITY server answers the TLS port of a machine that pretends to be
//! somebody else's website (the *target*): to anyone who does not hold the
//! right key it relays the target's real TLS handshake, certificate and all.
//! A client that does hold it is recognised in its very first message and
//! gets a TLS 1.3 handshake with the REALITY server itself.
//!
//! How a client is recognised, and how it recognises the server:
//!
//! * The client's hello carries a 32-byte session id that otherwise means
//!   nothing in TLS 1.3. Here it is a sealed message. The key (`auth key`)
//!   is derived from an X25519 agreement between the client's key share and
//!   the server's long-term public key (`pbk` of the link) and the first 20
//!   bytes of the hello's random; the message is the client's version, the
//!   time and the short id (`sid`); and the whole hello is authenticated
//!   with it.
//! * The server then presents a throw-away Ed25519 certificate whose
//!   signature field is `HMAC-SHA512(auth key, the certificate's public
//!   key)`. Only a server that holds the private half of `pbk` can compute
//!   the auth key, so this proves who answered. Anything else - the
//!   target's real certificate, in particular - means the peer is not that
//!   server, and the connection is dropped before the VLESS request (which
//!   contains the user id) is sent.
//!
//! The hello has to be built by the TLS library and yet contain a value
//! computed from itself. It is therefore built twice from the same
//! randomness: once with an all-zero session id, to compute the seal over
//! it, and again with the sealed value in place. The library takes its
//! randomness and its key shares from a provider; the provider used here
//! replays, on the thread that builds the hello, what it is told to.
//!
//! The current server only accepts a hello that offers the hybrid key share
//! X25519MLKEM768 ahead of a plain X25519 one, so that is what is offered;
//! the handshake is completed with whichever of the two the target chose.
//!
//! Not implemented: the optional post-quantum check of the certificate
//! (`pqv`); links that ask for it are refused when they are read.

use std::{
    cell::RefCell,
    collections::VecDeque,
    fmt,
    sync::{Arc, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use ml_kem::{
    array::Array, kem::Decapsulate, DecapsulationKey, KeyExport, MlKem768, Seed, TryKeyInit,
};
use ring::{aead, hkdf, hmac};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{
        ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, GetRandomFailed, SecureRandom,
        SharedSecret, SupportedKxGroup, WebPkiSupportedAlgorithms,
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, NamedGroup,
    ProtocolVersion, SignatureScheme,
};
use x25519_dalek::{PublicKey, StaticSecret};

/// The version a client states in its hello. Servers can be told to refuse
/// clients older than some version of the reference implementation; this is
/// the version of it whose behaviour this client follows.
const CLIENT_VERSION: [u8; 3] = [26, 11, 9];

/// Where the session id sits in a client hello: after the handshake header
/// (4), the version (2), the random (32) and the length byte.
const SESSION_ID_AT: usize = 39;
/// A TLS record header.
const RECORD_HEADER: usize = 5;

const MLKEM_PUBLIC: usize = 1184;
const MLKEM_CIPHERTEXT: usize = 1088;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RealityError {
    #[error("the server name of the link is not a name TLS can carry")]
    ServerName,
    #[error("the REALITY public key of the link is not a usable key")]
    PublicKey,
    #[error("the client hello could not be prepared: {0}")]
    Hello(String),
}

/// What a link says about its REALITY server.
#[derive(Clone, PartialEq, Eq)]
pub struct Params {
    pub server_name: String,
    pub public_key: [u8; 32],
    pub short_id: [u8; 8],
}

impl fmt::Debug for Params {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Params({})", self.server_name)
    }
}

/// A TLS client connection whose hello a REALITY server will recognise,
/// and that hello: the first bytes to send.
pub fn start(params: &Params) -> Result<(ClientConnection, Vec<u8>), RealityError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as u32)
        .unwrap_or(0);
    let mut secrets = Secrets::default();
    getrandom::fill(&mut secrets.x25519)
        .and_then(|()| getrandom::fill(&mut secrets.mlkem))
        .and_then(|()| getrandom::fill(&mut secrets.random))
        .and_then(|()| getrandom::fill(&mut secrets.extension_order))
        .map_err(|err| RealityError::Hello(err.to_string()))?;
    start_with(params, &secrets, now)
}

/// The randomness of one hello.
#[derive(Clone)]
struct Secrets {
    x25519: [u8; 32],
    mlkem: [u8; 64],
    random: [u8; 32],
    extension_order: [u8; 2],
}

impl Secrets {
    /// Clears the two private key-share halves - not `random` or
    /// `extension_order`, which the hello sends in the clear anyway.
    /// Whatever still holds a copy of either, once wrapped
    /// ([`StaticSecret`], and `DecapsulationKey` once `ml-kem`'s own
    /// `zeroize` feature is on), clears itself the same way; this clears
    /// the one copy that is never wrapped at all.
    fn clear_key_share(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.x25519);
        zeroize::Zeroize::zeroize(&mut self.mlkem);
    }
}

impl Drop for Secrets {
    fn drop(&mut self) {
        self.clear_key_share();
    }
}

impl Default for Secrets {
    fn default() -> Self {
        Secrets {
            x25519: [0; 32],
            mlkem: [0; 64],
            random: [0; 32],
            extension_order: [0; 2],
        }
    }
}

fn start_with(
    params: &Params,
    secrets: &Secrets,
    now: u32,
) -> Result<(ClientConnection, Vec<u8>), RealityError> {
    let name = ServerName::try_from(params.server_name.clone())
        .ok()
        .filter(|name| matches!(name, ServerName::DnsName(_)))
        .ok_or(RealityError::ServerName)?;
    let key = zeroize::Zeroizing::new(
        auth_key(&secrets.x25519, &params.public_key, &secrets.random)
            .ok_or(RealityError::PublicKey)?,
    );
    let config = Arc::new(client_config(*key));

    // First with an empty session id: the seal is computed over this hello.
    let (_, blank) = build(config.clone(), name.clone(), secrets, [0u8; 32])?;
    let at = RECORD_HEADER + SESSION_ID_AT;
    let one_record = blank.len() > at + 32
        && blank[0] == 0x16
        && usize::from(blank[3]) << 8 | usize::from(blank[4]) == blank.len() - RECORD_HEADER
        && blank[RECORD_HEADER] == 0x01;
    let as_expected = one_record
        && blank[RECORD_HEADER + 6..RECORD_HEADER + 38] == secrets.random
        && blank[at - 1] == 32
        && blank[at..at + 32] == [0u8; 32];
    if !as_expected {
        return Err(RealityError::Hello(
            "the TLS library built a hello of an unexpected shape".into(),
        ));
    }
    let mut message = [0u8; 16];
    message[..3].copy_from_slice(&CLIENT_VERSION);
    message[4..8].copy_from_slice(&now.to_be_bytes());
    message[8..].copy_from_slice(&params.short_id);
    let session_id = seal(&key, &secrets.random, &message, &blank[RECORD_HEADER..])
        .ok_or_else(|| RealityError::Hello("the session id could not be sealed".into()))?;

    // Then the same hello with the sealed session id in place.
    let (connection, hello) = build(config, name, secrets, session_id)?;
    let same = hello.len() == blank.len()
        && hello[..at] == blank[..at]
        && hello[at..at + 32] == session_id
        && hello[at + 32..] == blank[at + 32..];
    if !same {
        return Err(RealityError::Hello(
            "the TLS library did not build the same hello twice".into(),
        ));
    }
    Ok((connection, hello))
}

/// The key both ends derive from the X25519 agreement between the client's
/// key share and the server's long-term key.
fn auth_key(secret: &[u8; 32], server_public: &[u8; 32], random: &[u8; 32]) -> Option<[u8; 32]> {
    let shared = StaticSecret::from(*secret).diffie_hellman(&PublicKey::from(*server_public));
    if !shared.was_contributory() {
        return None;
    }
    derive_auth_key(shared.as_bytes(), random)
}

fn derive_auth_key(shared: &[u8; 32], random: &[u8; 32]) -> Option<[u8; 32]> {
    struct Length;
    impl hkdf::KeyType for Length {
        fn len(&self) -> usize {
            32
        }
    }
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    hkdf::Salt::new(hkdf::HKDF_SHA256, &random[..20])
        .extract(shared)
        .expand(&[b"REALITY"], Length)
        .ok()?
        .fill(&mut *key)
        .ok()?;
    Some(*key)
}

/// Seals `message` into the 32 bytes of a session id; `hello` is the client
/// hello (the handshake message, without the record header) with an
/// all-zero session id.
fn seal(key: &[u8; 32], random: &[u8; 32], message: &[u8; 16], hello: &[u8]) -> Option<[u8; 32]> {
    let sealing = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, key).ok()?);
    let nonce = aead::Nonce::try_assume_unique_for_key(&random[20..]).ok()?;
    let mut sealed = *message;
    let tag = sealing
        .seal_in_place_separate_tag(nonce, aead::Aad::from(hello), &mut sealed)
        .ok()?;
    let mut session_id = [0u8; 32];
    session_id[..16].copy_from_slice(&sealed);
    session_id[16..].copy_from_slice(tag.as_ref());
    Some(session_id)
}

/// Builds a client connection whose hello uses exactly the given
/// randomness, and takes the hello out of it.
fn build(
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
    secrets: &Secrets,
    session_id: [u8; 32],
) -> Result<(ClientConnection, Vec<u8>), RealityError> {
    // The library asks for randomness in this order.
    let script = Script {
        random: VecDeque::from([
            session_id.to_vec(),
            secrets.extension_order.to_vec(),
            secrets.random.to_vec(),
        ]),
        key_share: Some((secrets.x25519, secrets.mlkem)),
        off_script: false,
    };
    struct ClearScript;
    impl Drop for ClearScript {
        fn drop(&mut self) {
            SCRIPT.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }
    SCRIPT.with(|slot| *slot.borrow_mut() = Some(script));
    let clear = ClearScript;
    let connection = ClientConnection::new(config, name);
    let script = SCRIPT.with(|slot| slot.borrow_mut().take());
    drop(clear);
    let mut connection = connection.map_err(|err| RealityError::Hello(err.to_string()))?;
    let followed = script.is_some_and(|script| {
        !script.off_script && script.random.is_empty() && script.key_share.is_none()
    });
    if !followed {
        return Err(RealityError::Hello(
            "the TLS library asked for its randomness in an unexpected order".into(),
        ));
    }
    let mut hello = Vec::with_capacity(2048);
    while connection.wants_write() {
        connection
            .write_tls(&mut hello)
            .map_err(|err| RealityError::Hello(err.to_string()))?;
    }
    Ok((connection, hello))
}

fn client_config(auth_key: [u8; 32]) -> ClientConfig {
    let provider = provider();
    let verifier = Arc::new(Verifier {
        auth_key,
        algorithms: provider.signature_verification_algorithms,
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("the provider has TLS 1.3 cipher suites")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    // Every connection proves itself anew; nothing is resumed.
    config.resumption = rustls::client::Resumption::disabled();
    // What a browser would offer the website the server stands in for.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    config
}

/// The TLS provider of REALITY connections: TLS 1.3 only, the hybrid key
/// share first, and randomness that can be scripted.
fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            let ring = rustls::crypto::ring::default_provider();
            Arc::new(CryptoProvider {
                cipher_suites: ring
                    .cipher_suites
                    .iter()
                    .copied()
                    .filter(|suite| suite.tls13().is_some())
                    .collect(),
                kx_groups: vec![
                    &HYBRID,
                    rustls::crypto::ring::kx_group::X25519,
                    rustls::crypto::ring::kx_group::SECP256R1,
                    rustls::crypto::ring::kx_group::SECP384R1,
                ],
                secure_random: &SCRIPTED,
                ..ring
            })
        })
        .clone()
}

// --------------------------------------------------- scripted randomness --

/// What the provider hands out on this thread while a hello is being built.
struct Script {
    /// The answers to the library's requests for random bytes, in order.
    random: VecDeque<Vec<u8>>,
    /// The private halves of the key share: X25519 and the ML-KEM seed.
    key_share: Option<([u8; 32], [u8; 64])>,
    /// Something was asked for that the script does not have.
    off_script: bool,
}

impl Script {
    /// Clears `key_share`, if it is still here to clear. Normally already
    /// `None` by this point: `Hybrid::start` (the one reader of
    /// `key_share`) takes it out and clears its own copy once wrapped.
    /// This is only for the copy still sitting here if that never
    /// happened - the connection failed before a key exchange was even
    /// asked for, say.
    fn clear_key_share(&mut self) {
        if let Some((x25519, mlkem)) = &mut self.key_share {
            zeroize::Zeroize::zeroize(x25519);
            zeroize::Zeroize::zeroize(mlkem);
        }
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        self.clear_key_share();
    }
}

thread_local! {
    static SCRIPT: RefCell<Option<Script>> = const { RefCell::new(None) };
}

#[derive(Debug)]
struct Scripted;
static SCRIPTED: Scripted = Scripted;

impl SecureRandom for Scripted {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), GetRandomFailed> {
        let scripted = SCRIPT.with(|slot| {
            let mut slot = slot.borrow_mut();
            let script = slot.as_mut()?;
            match script.random.pop_front() {
                Some(bytes) if bytes.len() == buffer.len() => Some(bytes),
                _ => {
                    script.off_script = true;
                    None
                }
            }
        });
        match scripted {
            Some(bytes) => {
                buffer.copy_from_slice(&bytes);
                Ok(())
            }
            None => getrandom::fill(buffer).map_err(|_| GetRandomFailed),
        }
    }
}

// ------------------------------------------------------ X25519MLKEM768 ----

/// The hybrid key exchange X25519MLKEM768: an ML-KEM-768 encapsulation next
/// to an X25519 agreement, the two secrets concatenated.
///
/// A client's share is the ML-KEM public key followed by the X25519 one; a
/// server's, the ML-KEM ciphertext followed by its X25519 key.
#[derive(Debug)]
pub(super) struct Hybrid;
pub(super) static HYBRID: Hybrid = Hybrid;

/// The hybrid key exchange, for a TLS endpoint that wants to offer or
/// accept it (the interoperability test's stand-in website does).
pub fn hybrid_key_exchange() -> &'static dyn SupportedKxGroup {
    &HYBRID
}

impl SupportedKxGroup for Hybrid {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        let scripted = SCRIPT.with(|slot| slot.borrow_mut().as_mut()?.key_share.take());
        let (mut x25519_raw, mut mlkem_raw) = match scripted {
            Some(keys) => keys,
            None => {
                let (mut x25519, mut mlkem) = ([0u8; 32], [0u8; 64]);
                getrandom::fill(&mut x25519)
                    .and_then(|()| getrandom::fill(&mut mlkem))
                    .map_err(|_| rustls::Error::FailedToGetRandomBytes)?;
                (x25519, mlkem)
            }
        };
        // Both raw copies are redundant, and cleared, the moment each is
        // wrapped: `StaticSecret` zeroizes itself on drop on its own
        // (`x25519-dalek`'s own default feature), and so does
        // `DecapsulationKey` once `ml-kem`'s own `zeroize` feature is on -
        // but the copy passed in to build either is a separate one, which
        // neither wrapper reaches back to clear.
        let x25519 = StaticSecret::from(x25519_raw);
        zeroize::Zeroize::zeroize(&mut x25519_raw);
        let x25519_public = PublicKey::from(&x25519).to_bytes();
        let mlkem = DecapsulationKey::<MlKem768>::from_seed(Seed::from(mlkem_raw));
        zeroize::Zeroize::zeroize(&mut mlkem_raw);
        let mut share = Vec::with_capacity(MLKEM_PUBLIC + 32);
        share.extend_from_slice(&mlkem.encapsulation_key().to_bytes());
        share.extend_from_slice(&x25519_public);
        Ok(Box::new(HybridShare {
            x25519,
            x25519_public,
            mlkem: Box::new(mlkem),
            share,
        }))
    }

    /// The server's side: used by the test server.
    fn start_and_complete(&self, client: &[u8]) -> Result<CompletedKeyExchange, rustls::Error> {
        let bad = || rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare);
        if client.len() != MLKEM_PUBLIC + 32 {
            return Err(bad());
        }
        let (mlkem_public, x25519_public) = client.split_at(MLKEM_PUBLIC);
        let mlkem_public = Array::try_from(mlkem_public).map_err(|_| bad())?;
        let mlkem = <ml_kem::EncapsulationKey<MlKem768> as TryKeyInit>::new(&mlkem_public)
            .map_err(|_| bad())?;
        let (mut randomness, mut x25519) = ([0u8; 32], [0u8; 32]);
        getrandom::fill(&mut randomness)
            .and_then(|()| getrandom::fill(&mut x25519))
            .map_err(|_| rustls::Error::FailedToGetRandomBytes)?;
        let (ciphertext, mlkem_secret) = mlkem.encapsulate_deterministic(&Array::from(randomness));
        let x25519 = StaticSecret::from(x25519);
        let mut peer = [0u8; 32];
        peer.copy_from_slice(x25519_public);
        let agreed = x25519.diffie_hellman(&PublicKey::from(peer));
        if !agreed.was_contributory() {
            return Err(bad());
        }
        let mut share = Vec::with_capacity(MLKEM_CIPHERTEXT + 32);
        share.extend_from_slice(&ciphertext);
        share.extend_from_slice(PublicKey::from(&x25519).as_bytes());
        let mut secret = Vec::with_capacity(64);
        secret.extend_from_slice(&mlkem_secret);
        secret.extend_from_slice(agreed.as_bytes());
        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key: share,
            secret: SharedSecret::from(secret),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct HybridShare {
    x25519: StaticSecret,
    x25519_public: [u8; 32],
    mlkem: Box<DecapsulationKey<MlKem768>>,
    share: Vec<u8>,
}

impl HybridShare {
    fn x25519_with(&self, peer: &[u8]) -> Result<[u8; 32], rustls::Error> {
        let bad = || rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare);
        let peer: [u8; 32] = peer.try_into().map_err(|_| bad())?;
        let agreed = self.x25519.diffie_hellman(&PublicKey::from(peer));
        if !agreed.was_contributory() {
            return Err(bad());
        }
        Ok(agreed.to_bytes())
    }
}

impl ActiveKeyExchange for HybridShare {
    fn complete(self: Box<Self>, server: &[u8]) -> Result<SharedSecret, rustls::Error> {
        let bad = || rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare);
        if server.len() != MLKEM_CIPHERTEXT + 32 {
            return Err(bad());
        }
        let (ciphertext, x25519_public) = server.split_at(MLKEM_CIPHERTEXT);
        let mlkem_secret = self
            .mlkem
            .decapsulate_slice(ciphertext)
            .map_err(|_| bad())?;
        let x25519_secret = self.x25519_with(x25519_public)?;
        let mut secret = Vec::with_capacity(64);
        secret.extend_from_slice(&mlkem_secret);
        secret.extend_from_slice(&x25519_secret);
        Ok(SharedSecret::from(secret))
    }

    /// The X25519 half is also offered as a key share of its own.
    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((NamedGroup::X25519, &self.x25519_public))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        server: &[u8],
    ) -> Result<SharedSecret, rustls::Error> {
        Ok(SharedSecret::from(&self.x25519_with(server)?[..]))
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

// ------------------------------------------------------------- verifier ---

/// Accepts the certificate of the REALITY server that holds the key this
/// connection was addressed to - and nothing else.
struct Verifier {
    auth_key: [u8; 32],
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("reality::Verifier")
    }
}

impl Verifier {
    /// `auth_key` seals the client hello's session id and HMAC-verifies the
    /// server's proof certificate for as long as the connection lives - the
    /// same HKDF-derived secret `Secrets`/`Script` already clear their own
    /// copies of once a key exchange has wrapped or dropped them; this is
    /// the one copy that lives for the connection's own lifetime instead,
    /// so it is cleared here rather than right after deriving it.
    fn clear_auth_key(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.auth_key);
    }
}

impl Drop for Verifier {
    fn drop(&mut self) {
        self.clear_auth_key();
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Any other certificate - the genuine one of the website the server
        // stands in for, above all - means that whoever answered does not
        // hold the key.
        let refused =
            || rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure);
        let (public_key, signature) = ed25519_key_and_signature(end_entity).ok_or_else(refused)?;
        let key = hmac::Key::new(hmac::HMAC_SHA512, &self.auth_key);
        hmac::verify(&key, public_key, signature).map_err(|_| refused())?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        // The whole list: the hello is also what the stood-in website sees.
        self.algorithms.supported_schemes()
    }
}

/// One DER element at the start of `input`: its tag, its contents and what
/// follows it.
fn der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 3 || rest.len() < count {
            return None;
        }
        let length = rest[..count]
            .iter()
            .fold(0usize, |length, &byte| length << 8 | usize::from(byte));
        (length, &rest[count..])
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

/// The Ed25519 public key of an X.509 certificate and the bytes of the
/// certificate's signature field. `None` for anything else.
fn ed25519_key_and_signature(certificate: &[u8]) -> Option<(&[u8], &[u8])> {
    const SEQUENCE: u8 = 0x30;
    const BIT_STRING: u8 = 0x03;
    const OID: u8 = 0x06;
    /// 1.3.101.112
    const ED25519: [u8; 3] = [0x2b, 0x65, 0x70];
    let expect = |input, wanted: u8| der(input).filter(|(tag, _, _)| *tag == wanted);

    let (_, certificate, _) = expect(certificate, SEQUENCE)?;
    let (_, mut tbs, rest) = expect(certificate, SEQUENCE)?;
    let (_, _, rest) = expect(rest, SEQUENCE)?;
    let (_, signature, _) = expect(rest, BIT_STRING)?;

    // version (optional), serial number, signature algorithm, issuer,
    // validity, subject - and then the key.
    if tbs.first() == Some(&0xa0) {
        tbs = der(tbs)?.2;
    }
    for _ in 0..5 {
        tbs = der(tbs)?.2;
    }
    let (_, key_info, _) = expect(tbs, SEQUENCE)?;
    let (_, algorithm, rest) = expect(key_info, SEQUENCE)?;
    let (_, oid, _) = expect(algorithm, OID)?;
    if oid != ED25519 {
        return None;
    }
    let (_, key, _) = expect(rest, BIT_STRING)?;
    // A bit string begins with the number of unused bits: none here.
    match (key.split_first(), signature.split_first()) {
        (Some((0, key)), Some((0, signature))) if key.len() == 32 => Some((key, signature)),
        _ => None,
    }
}

// ----------------------------------------------------------- test server --

/// The server's side of the recognition, for the test server: reads a
/// client hello and, if it was addressed to `private_key` with one of
/// `short_ids`, returns the auth key.
#[cfg(test)]
pub(super) mod server {
    use super::*;

    /// What a hello tells the server.
    pub struct Recognised {
        pub auth_key: [u8; 32],
        /// The message sealed in the session id: version, time, short id.
        pub message: [u8; 16],
    }

    /// `record` is the first TLS record of the connection.
    pub fn recognise(record: &[u8], private_key: &[u8; 32]) -> Option<Recognised> {
        let hello = record.get(RECORD_HEADER..)?;
        if record.first() != Some(&0x16) || hello.first() != Some(&0x01) {
            return None;
        }
        let random: [u8; 32] = hello.get(6..38)?.try_into().ok()?;
        if *hello.get(38)? != 32 {
            return None;
        }
        let session_id: [u8; 32] = hello
            .get(SESSION_ID_AT..SESSION_ID_AT + 32)?
            .try_into()
            .ok()?;
        let share = x25519_share(hello)?;
        let shared = StaticSecret::from(*private_key).diffie_hellman(&PublicKey::from(share));
        let auth_key = derive_auth_key(shared.as_bytes(), &random)?;
        let mut blank = hello.to_vec();
        blank[SESSION_ID_AT..SESSION_ID_AT + 32].fill(0);
        let opening =
            aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &auth_key).ok()?);
        let nonce = aead::Nonce::try_assume_unique_for_key(&random[20..]).ok()?;
        let mut sealed = session_id;
        let message = opening
            .open_in_place(nonce, aead::Aad::from(&blank[..]), &mut sealed)
            .ok()?;
        Some(Recognised {
            auth_key,
            message: message.try_into().ok()?,
        })
    }

    /// The X25519 key of the hello's key shares: the share of its own, or
    /// the X25519 half of the hybrid one - which must come first.
    fn x25519_share(hello: &[u8]) -> Option<[u8; 32]> {
        let mut at = SESSION_ID_AT + 32;
        let suites = usize::from(*hello.get(at)?) << 8 | usize::from(*hello.get(at + 1)?);
        at += 2 + suites;
        at += 1 + usize::from(*hello.get(at)?); // compression methods
        let total = usize::from(*hello.get(at)?) << 8 | usize::from(*hello.get(at + 1)?);
        at += 2;
        let mut extensions = hello.get(at..at + total)?;
        while extensions.len() >= 4 {
            let kind = u16::from(extensions[0]) << 8 | u16::from(extensions[1]);
            let length = usize::from(extensions[2]) << 8 | usize::from(extensions[3]);
            let body = extensions.get(4..4 + length)?;
            extensions = &extensions[4 + length..];
            if kind != 0x0033 {
                continue;
            }
            let mut shares = body.get(2..)?;
            let (mut hybrid, mut plain) = (None, None);
            while shares.len() >= 4 {
                let group = u16::from(shares[0]) << 8 | u16::from(shares[1]);
                let length = usize::from(shares[2]) << 8 | usize::from(shares[3]);
                let key = shares.get(4..4 + length)?;
                shares = &shares[4 + length..];
                match group {
                    0x11ec if plain.is_none() && key.len() == MLKEM_PUBLIC + 32 => {
                        hybrid = key[MLKEM_PUBLIC..].try_into().ok();
                    }
                    0x001d if key.len() == 32 => plain = key.try_into().ok(),
                    _ => {}
                }
            }
            // A current server turns away a hello without the hybrid share.
            hybrid?;
            return plain.or(hybrid);
        }
        None
    }

    /// A throw-away certificate for `name` as the server presents it: its
    /// signature field is the proof, not a signature. Returns it with the
    /// key that signs the handshake.
    pub fn certificate(
        name: &str,
        auth_key: &[u8; 32],
    ) -> (
        CertificateDer<'static>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ) {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
        let certificate = rcgen::CertificateParams::new(vec![name.to_string()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let mut der = certificate.der().to_vec();
        let proof = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA512, auth_key),
            key.public_key_raw(),
        );
        // An Ed25519 signature and the proof are both 64 bytes, and the
        // signature is the last thing in a certificate.
        let at = der.len() - 64;
        der[at..].copy_from_slice(proof.as_ref());
        (
            CertificateDer::from(der),
            rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_keys() -> ([u8; 32], [u8; 32]) {
        let private = [0x42u8; 32];
        let public = PublicKey::from(&StaticSecret::from(private)).to_bytes();
        (private, public)
    }

    fn secrets() -> Secrets {
        Secrets {
            x25519: [7; 32],
            mlkem: [9; 64],
            random: std::array::from_fn(|index| index as u8),
            extension_order: [0x12, 0x34],
        }
    }

    fn params() -> Params {
        Params {
            server_name: "www.example.com".into(),
            public_key: server_keys().1,
            short_id: [0x6b, 0xa8, 0x51, 0x79, 0xe3, 0x0d, 0x4f, 0xc2],
        }
    }

    #[test]
    fn a_dropped_secrets_no_longer_holds_its_key_share() {
        let mut secrets = secrets();
        secrets.clear_key_share();
        assert_eq!(secrets.x25519, [0; 32]);
        assert_eq!(secrets.mlkem, [0; 64]);
        // Not secret, and not this method's business: untouched.
        assert_ne!(secrets.random, [0; 32]);
        assert_eq!(secrets.extension_order, [0x12, 0x34]);
    }

    #[test]
    fn a_dropped_verifier_no_longer_holds_its_auth_key() {
        let mut verifier = Verifier {
            auth_key: [7; 32],
            algorithms: provider().signature_verification_algorithms,
        };
        verifier.clear_auth_key();
        assert_eq!(verifier.auth_key, [0; 32]);
    }

    #[test]
    fn a_dropped_script_no_longer_holds_its_key_share() {
        let mut script = Script {
            random: VecDeque::new(),
            key_share: Some(([7; 32], [9; 64])),
            off_script: false,
        };
        script.clear_key_share();
        assert_eq!(script.key_share, Some(([0; 32], [0; 64])));
        // Already taken (the ordinary case, once `Hybrid::start` has run):
        // nothing to clear, and nothing to panic on either.
        let mut taken = Script {
            random: VecDeque::new(),
            key_share: None,
            off_script: false,
        };
        taken.clear_key_share();
        assert_eq!(taken.key_share, None);
    }

    #[test]
    fn the_server_recognises_the_hello() {
        let (_, hello) = start_with(&params(), &secrets(), 1_800_000_000).unwrap();
        // An ordinary TLS 1.3 client hello in one record...
        assert_eq!(hello[0], 0x16);
        assert_eq!(hello[5], 0x01);
        assert_eq!(&hello[11..43], &secrets().random);
        // ...that names the website the server stands in for...
        assert!(hello.windows(15).any(|window| window == b"www.example.com"));
        // ...and that the holder of the private key can open.
        let recognised = server::recognise(&hello, &server_keys().0).expect("recognised");
        assert_eq!(&recognised.message[..3], &CLIENT_VERSION);
        assert_eq!(recognised.message[3], 0);
        assert_eq!(&recognised.message[4..8], &1_800_000_000u32.to_be_bytes());
        assert_eq!(&recognised.message[8..], &params().short_id);
        // Both ends hold the same key.
        assert_eq!(
            Some(recognised.auth_key),
            auth_key(&secrets().x25519, &server_keys().1, &secrets().random)
        );
    }

    #[test]
    fn nobody_else_can_open_it_and_a_changed_hello_is_not_recognised() {
        let (_, hello) = start_with(&params(), &secrets(), 1_800_000_000).unwrap();
        assert!(server::recognise(&hello, &[0x43; 32]).is_none());
        // One bit of the hello changed on the way (the server name, here).
        let at = hello
            .windows(15)
            .position(|window| window == b"www.example.com")
            .unwrap();
        let mut changed = hello.clone();
        changed[at] ^= 0x20;
        assert!(server::recognise(&changed, &server_keys().0).is_none());
        assert!(server::recognise(&hello, &server_keys().0).is_some());
    }

    #[test]
    fn the_hybrid_share_comes_first_and_shares_its_x25519_key() {
        let (_, hello) = start_with(&params(), &secrets(), 0).unwrap();
        let public = PublicKey::from(&StaticSecret::from(secrets().x25519)).to_bytes();
        // The key share extension: the hybrid share, then X25519 on its own.
        let hybrid_at = hello
            .windows(4)
            .position(|window| window == [0x11, 0xec, 0x04, 0xc0])
            .expect("the hybrid share");
        let hybrid = &hello[hybrid_at + 4..hybrid_at + 4 + MLKEM_PUBLIC + 32];
        assert_eq!(&hybrid[MLKEM_PUBLIC..], &public);
        let plain = &hello[hybrid_at + 4 + MLKEM_PUBLIC + 32..][..4 + 32];
        assert_eq!(&plain[..4], &[0x00, 0x1d, 0x00, 0x20]);
        assert_eq!(&plain[4..], &public);
    }

    #[test]
    fn each_hello_is_different_and_nothing_stays_scripted() {
        let (_, first) = start(&params()).unwrap();
        let (_, second) = start(&params()).unwrap();
        assert_ne!(first, second);
        assert_ne!(first[11..43], second[11..43], "the random");
        assert!(server::recognise(&first, &server_keys().0).is_some());
        assert!(server::recognise(&second, &server_keys().0).is_some());
        // After a hello has been built the provider is an ordinary one.
        assert!(SCRIPT.with(|slot| slot.borrow().is_none()));
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        SCRIPTED.fill(&mut a).unwrap();
        SCRIPTED.fill(&mut b).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn unusable_parameters_are_refused() {
        let mut bad = params();
        bad.server_name = "203.0.113.7".into();
        assert_eq!(start(&bad).err(), Some(RealityError::ServerName));
        // A public key of low order would make the auth key the same for
        // everybody.
        let mut bad = params();
        bad.public_key = [0; 32];
        assert_eq!(start(&bad).err(), Some(RealityError::PublicKey));
    }

    #[test]
    fn the_hybrid_key_exchange_agrees_on_both_sides() {
        let client = HYBRID.start().unwrap();
        assert_eq!(client.pub_key().len(), MLKEM_PUBLIC + 32);
        let server = HYBRID.start_and_complete(client.pub_key()).unwrap();
        assert_eq!(server.pub_key.len(), MLKEM_CIPHERTEXT + 32);
        let agreed = client.complete(&server.pub_key).unwrap();
        assert_eq!(agreed.secret_bytes(), server.secret.secret_bytes());
        assert_eq!(agreed.secret_bytes().len(), 64);

        // A server that chose plain X25519 gets the X25519 half.
        let client = HYBRID.start().unwrap();
        let (group, share) = client.hybrid_component().unwrap();
        assert_eq!(group, NamedGroup::X25519);
        let server = StaticSecret::from([5u8; 32]);
        let share: [u8; 32] = share.try_into().unwrap();
        let expected = server.diffie_hellman(&PublicKey::from(share));
        let agreed = client
            .complete_hybrid_component(PublicKey::from(&server).as_bytes())
            .unwrap();
        assert_eq!(agreed.secret_bytes(), expected.as_bytes());

        // Shares of the wrong size are refused.
        assert!(HYBRID.start().unwrap().complete(&[0u8; 100]).is_err());
        assert!(HYBRID.start_and_complete(&[0u8; 100]).is_err());
    }

    #[test]
    fn only_the_certificate_with_the_proof_is_accepted() {
        let key = [0x11u8; 32];
        let verifier = Verifier {
            auth_key: key,
            algorithms: provider().signature_verification_algorithms,
        };
        let name = ServerName::try_from("www.example.com").unwrap();
        let verify = |certificate: &CertificateDer<'_>| {
            verifier.verify_server_cert(certificate, &[], &name, &[], UnixTime::now())
        };
        let (genuine, _) = server::certificate("www.example.com", &key);
        assert!(verify(&genuine).is_ok());
        // The proof of another connection.
        let (other, _) = server::certificate("www.example.com", &[0x12; 32]);
        assert!(verify(&other).is_err());
        // An ordinary certificate, as the stood-in website presents.
        let ordinary = rcgen::generate_simple_self_signed(vec!["www.example.com".into()]).unwrap();
        assert!(verify(ordinary.cert.der()).is_err());
        // An ordinary Ed25519 certificate.
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
        let ed25519 = rcgen::CertificateParams::new(vec!["www.example.com".to_string()])
            .unwrap()
            .self_signed(&pair)
            .unwrap();
        assert!(verify(ed25519.der()).is_err());
        // Garbage.
        assert!(verify(&CertificateDer::from(vec![0x30, 0x03, 0x01, 0x02, 0x03])).is_err());
        assert!(verify(&CertificateDer::from(Vec::new())).is_err());
    }
    /// The throw-away certificate exactly as the reference server builds
    /// it (a bare template: serial number zero, no names, the year 1 for
    /// both dates), for the Ed25519 key with the seed `0x21 * 32` and with
    /// the proof for the auth key `0x11 * 32` in place of the signature.
    const REFERENCE_CERTIFICATE: &str = "3081af3063a003020102020100300506032b657030003022180f30303031303130313030303030305a180f30303031303130313030303030305a3000302a300506032b6570032100884b8857f4eaa1613c61504db34d4beaf346517a0e31de3cddd4d9b4201d9d0b300506032b65700341005d001bf4f403f51f8f33aeb0144a0a35aab9b811594fe96d4d7543acb451f4a32a8c94c4878d16638f686ec9197384f03aaaf3e5509ce446c7fc4a6e7be66754";

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn the_certificate_of_the_reference_server_is_accepted() {
        let certificate = CertificateDer::from(unhex(REFERENCE_CERTIFICATE));
        let name = ServerName::try_from("www.example.com").unwrap();
        let verifier = |auth_key: [u8; 32]| Verifier {
            auth_key,
            algorithms: provider().signature_verification_algorithms,
        };
        assert!(verifier([0x11; 32])
            .verify_server_cert(&certificate, &[], &name, &[], UnixTime::now())
            .is_ok());
        assert!(verifier([0x12; 32])
            .verify_server_cert(&certificate, &[], &name, &[], UnixTime::now())
            .is_err());

        // And a whole handshake with a server that presents it and signs
        // with its key: the TLS library has to read this certificate to
        // check the handshake's signature.
        let mut key = unhex("302e020100300506032b657004220420");
        key.extend_from_slice(&[0x21; 32]);
        let key = rustls::pki_types::PrivateKeyDer::try_from(key).unwrap();
        let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .expect("the server's library reads the certificate");
        for (auth_key, accepted) in [([0x11u8; 32], true), ([0x12u8; 32], false)] {
            let mut client =
                ClientConnection::new(Arc::new(client_config(auth_key)), name.clone()).unwrap();
            let mut server =
                rustls::ServerConnection::new(Arc::new(server_config.clone())).unwrap();
            let mut outcome = Ok(());
            for _ in 0..10 {
                let mut wire = Vec::new();
                while client.wants_write() {
                    client.write_tls(&mut wire).unwrap();
                }
                if !wire.is_empty() {
                    server.read_tls(&mut &wire[..]).unwrap();
                    if server.process_new_packets().is_err() {
                        break;
                    }
                }
                let mut wire = Vec::new();
                while server.wants_write() {
                    server.write_tls(&mut wire).unwrap();
                }
                if !wire.is_empty() {
                    let mut rest = &wire[..];
                    while !rest.is_empty() {
                        client.read_tls(&mut rest).unwrap();
                        if let Err(err) = client.process_new_packets() {
                            outcome = Err(err);
                            break;
                        }
                    }
                }
                if outcome.is_err() || !(client.is_handshaking() || server.is_handshaking()) {
                    break;
                }
            }
            if accepted {
                assert_eq!(outcome, Ok(()), "the handshake failed");
                assert!(!client.is_handshaking(), "the handshake did not complete");
                assert_eq!(client.protocol_version(), Some(ProtocolVersion::TLSv1_3));
            } else {
                assert!(
                    outcome.is_err(),
                    "a proof for another connection was accepted"
                );
            }
        }
    }

    #[test]
    fn der_and_verifier_reject_malformed_lengths_tls12_and_low_order_keys() {
        // DER length parsing boundaries.
        assert_eq!(der(&[]), None);
        assert_eq!(der(&[0x30, 0x80]), None); // indefinite length
        assert_eq!(der(&[0x30, 0x84, 0, 0, 0, 1, 0]), None); // > 3 length bytes
        assert_eq!(der(&[0x30, 0x82, 0x01]), None); // truncated length
        assert_eq!(der(&[0x30, 0x02, 0xaa]), None); // truncated body
        assert_eq!(
            der(&[0x04, 0x02, 0xaa, 0xbb, 0xcc]),
            Some((0x04, &[0xaa, 0xbb][..], &[0xcc][..]))
        );

        // REALITY client config refuses a TLS 1.2-only server end-to-end.
        let pair = rcgen::generate_simple_self_signed(vec!["www.example.com".into()]).unwrap();
        let tls12_server = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![pair.cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::try_from(pair.signing_key.serialize_der())
                    .unwrap(),
            )
            .unwrap(),
        );
        let name = ServerName::try_from("www.example.com").unwrap();
        let mut client = ClientConnection::new(Arc::new(client_config([0x11; 32])), name).unwrap();
        let mut server = rustls::ServerConnection::new(tls12_server).unwrap();
        let mut wire = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut wire).unwrap();
        }
        server.read_tls(&mut &wire[..]).unwrap();
        assert!(server.process_new_packets().is_err());

        // Low-order Curve25519 public key (order 1) is rejected.
        let mut low_order = [0u8; 32];
        low_order[0] = 1;
        assert!(auth_key(&[0x22; 32], &low_order, &[0x33; 32]).is_none());
    }
}
