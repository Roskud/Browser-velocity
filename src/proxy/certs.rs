//! TLS client settings that check a server's certificate differently from the
//! platform's rules: not at all, or by its fingerprint. Both are asked for by
//! a link (`allowInsecure` of VLESS, `insecure` and `pinSHA256` of Hysteria
//! 2), never chosen by the browser on its own.

use std::sync::Arc;

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::WebPkiSupportedAlgorithms,
    pki_types::{CertificateDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, SignatureScheme,
};

/// Accepts the certificate the server presents. With a fingerprint, only the
/// certificate with that SHA-256 is accepted, whoever signed it.
#[derive(Debug)]
struct Verifier {
    algorithms: WebPkiSupportedAlgorithms,
    pin: Option<[u8; 32]>,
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
        match self.pin {
            None => Ok(ServerCertVerified::assertion()),
            Some(pin) => {
                let digest = ring::digest::digest(&ring::digest::SHA256, end_entity.as_ref());
                if digest.as_ref() == pin {
                    Ok(ServerCertVerified::assertion())
                } else {
                    Err(rustls::Error::General(
                        "the server's certificate is not the one the link pins".into(),
                    ))
                }
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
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
        self.algorithms.supported_schemes()
    }
}

fn config(pin: Option<[u8; 32]>) -> ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let algorithms = provider.signature_verification_algorithms;
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Verifier { algorithms, pin }))
        .with_no_client_auth()
}

/// A configuration that accepts any certificate. The handshake's signature is
/// still checked against the certificate, so the server holds its key.
pub fn unverified() -> ClientConfig {
    config(None)
}

/// A configuration that accepts only the certificate with this SHA-256.
pub fn pinned(pin: [u8; 32]) -> ClientConfig {
    config(Some(pin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pinned_certificate_is_matched_by_its_digest() {
        let certificate = CertificateDer::from(b"not really a certificate".to_vec());
        let digest = ring::digest::digest(&ring::digest::SHA256, certificate.as_ref());
        let mut pin = [0u8; 32];
        pin.copy_from_slice(digest.as_ref());
        let name = ServerName::try_from("example.com").unwrap();
        let now = UnixTime::now();
        let provider = rustls::crypto::ring::default_provider();
        let accept = Verifier {
            algorithms: provider.signature_verification_algorithms,
            pin: Some(pin),
        };
        assert!(accept
            .verify_server_cert(&certificate, &[], &name, &[], now)
            .is_ok());
        let other = CertificateDer::from(b"another".to_vec());
        assert!(accept
            .verify_server_cert(&other, &[], &name, &[], now)
            .is_err());
    }
}
