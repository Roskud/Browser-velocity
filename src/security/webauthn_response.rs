//! What a page gets back from a WebAuthn ceremony: the authenticator's
//! answer as the page's script expects it (`PublicKeyCredential`), with
//! what browsers derive from it - the credential's public key as a
//! SubjectPublicKeyInfo (`getPublicKey()`), its algorithm, the
//! authenticator data (`getAuthenticatorData()`).
//!
//! The authenticator data is read as the specification lays it out; the
//! public key in it is COSE (a CBOR map), of which the three kinds sites
//! use are understood: EC2 P-256 (ES256), OKP Ed25519 (EdDSA) and RSA
//! (RS256). Anything else is passed on without a derived key (the page can
//! still read the attestation object), never guessed at.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};

/// A CBOR value, as much of it as COSE keys use.
#[derive(Debug, Clone, PartialEq)]
enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Map(Vec<(Cbor, Cbor)>),
    Array(Vec<Cbor>),
    Other,
}

/// Reads one CBOR item from `data` at `at`; None if it is not well formed
/// (or nests deeper than COSE ever does).
fn cbor(data: &[u8], at: &mut usize, depth: u8) -> Option<Cbor> {
    if depth > 8 {
        return None;
    }
    let first = *data.get(*at)?;
    *at += 1;
    let major = first >> 5;
    let info = first & 0x1f;
    let argument = match info {
        0..=23 => u64::from(info),
        24 => {
            let value = *data.get(*at)?;
            *at += 1;
            u64::from(value)
        }
        25..=27 => {
            let width = 1usize << (info - 24);
            let bytes = data.get(*at..*at + width)?;
            *at += width;
            bytes
                .iter()
                .fold(0u64, |value, byte| (value << 8) | u64::from(*byte))
        }
        // Indefinite lengths and reserved values: not in COSE keys.
        _ => return None,
    };
    let length = |argument: u64| {
        usize::try_from(argument)
            .ok()
            .filter(|len| *len <= data.len())
    };
    Some(match major {
        0 => Cbor::Int(i64::try_from(argument).ok()?),
        1 => Cbor::Int(-1 - i64::try_from(argument).ok()?),
        2 | 3 => {
            let len = length(argument)?;
            let bytes = data.get(*at..*at + len)?.to_vec();
            *at += len;
            if major == 2 {
                Cbor::Bytes(bytes)
            } else {
                Cbor::Text(String::from_utf8(bytes).ok()?)
            }
        }
        4 => {
            let count = length(argument)?;
            let mut items = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                items.push(cbor(data, at, depth + 1)?);
            }
            Cbor::Array(items)
        }
        5 => {
            let count = length(argument)?;
            let mut entries = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let key = cbor(data, at, depth + 1)?;
                let value = cbor(data, at, depth + 1)?;
                entries.push((key, value));
            }
            Cbor::Map(entries)
        }
        // Tags, floats, simple values: skipped over, not understood.
        6 => {
            cbor(data, at, depth + 1)?;
            Cbor::Other
        }
        _ => Cbor::Other,
    })
}

fn field<'a>(map: &'a [(Cbor, Cbor)], key: i64) -> Option<&'a Cbor> {
    map.iter()
        .find(|(k, _)| *k == Cbor::Int(key))
        .map(|(_, value)| value)
}

fn bytes_of(value: Option<&Cbor>) -> Option<&[u8]> {
    match value {
        Some(Cbor::Bytes(bytes)) => Some(bytes),
        _ => None,
    }
}

/// DER: a length.
fn der_length(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes: Vec<u8> = len
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der_length(content.len(), &mut out);
    out.extend_from_slice(content);
    out
}

/// DER: a positive INTEGER from big-endian bytes.
fn der_unsigned(bytes: &[u8]) -> Vec<u8> {
    let trimmed: Vec<u8> = bytes.iter().copied().skip_while(|b| *b == 0).collect();
    let mut content = Vec::with_capacity(trimmed.len() + 1);
    if trimmed.first().is_none_or(|b| b & 0x80 != 0) {
        content.push(0);
    }
    content.extend(trimmed);
    der(0x02, &content)
}

/// The SubjectPublicKeyInfo of a COSE key, and its COSE algorithm.
pub fn public_key_info(cose: &[u8]) -> Option<(Vec<u8>, i64)> {
    let mut at = 0;
    let Cbor::Map(map) = cbor(cose, &mut at, 0)? else {
        return None;
    };
    let Some(Cbor::Int(kty)) = field(&map, 1) else {
        return None;
    };
    let Some(Cbor::Int(alg)) = field(&map, 3) else {
        return None;
    };
    let info = match (*kty, *alg) {
        // EC2, ES256, curve P-256.
        (2, -7) => {
            if field(&map, -1) != Some(&Cbor::Int(1)) {
                return None;
            }
            let (x, y) = (bytes_of(field(&map, -2))?, bytes_of(field(&map, -3))?);
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            // SEQUENCE { SEQUENCE { id-ecPublicKey, prime256v1 }, BIT STRING 04||x||y }
            let mut out = vec![
                0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
                0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04,
            ];
            out.extend_from_slice(x);
            out.extend_from_slice(y);
            out
        }
        // OKP, EdDSA, curve Ed25519.
        (1, -8) => {
            if field(&map, -1) != Some(&Cbor::Int(6)) {
                return None;
            }
            let x = bytes_of(field(&map, -2))?;
            if x.len() != 32 {
                return None;
            }
            let mut out = vec![
                0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
            ];
            out.extend_from_slice(x);
            out
        }
        // RSA, RS256.
        (3, -257) => {
            let (n, e) = (bytes_of(field(&map, -1))?, bytes_of(field(&map, -2))?);
            if n.is_empty() || e.is_empty() || n.len() > 1024 || e.len() > 8 {
                return None;
            }
            let mut key = der_unsigned(n);
            key.extend(der_unsigned(e));
            let rsa_public_key = der(0x30, &key);
            let mut bit_string = vec![0];
            bit_string.extend(rsa_public_key);
            // AlgorithmIdentifier { rsaEncryption, NULL }
            let mut content = vec![
                0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05,
                0x00,
            ];
            content.extend(der(0x03, &bit_string));
            der(0x30, &content)
        }
        _ => return None,
    };
    Some((info, *alg))
}

/// The COSE public key in authenticator data that has attested credential
/// data (the AT flag): after the RP id hash (32), flags (1), counter (4),
/// AAGUID (16), the id's length (2) and the id.
pub fn credential_public_key(authenticator_data: &[u8]) -> Option<&[u8]> {
    let flags = *authenticator_data.get(32)?;
    if flags & 0x40 == 0 {
        return None;
    }
    let id_length = usize::from(u16::from_be_bytes([
        *authenticator_data.get(53)?,
        *authenticator_data.get(54)?,
    ]));
    let start = 55 + id_length;
    let rest = authenticator_data.get(start..)?;
    // The key is one CBOR item; extensions may follow it.
    let mut at = 0;
    cbor(rest, &mut at, 0)?;
    rest.get(..at)
}

/// What the system's authenticator gave for a new credential.
#[derive(Debug, Clone, Default)]
pub struct Attestation {
    pub credential_id: Vec<u8>,
    pub client_data_json: String,
    pub attestation_object: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub transports: Vec<String>,
    /// "platform" or "cross-platform", when the system says.
    pub attachment: Option<String>,
}

/// What it gave for a sign-in.
#[derive(Debug, Clone, Default)]
pub struct Signature {
    pub credential_id: Vec<u8>,
    pub client_data_json: String,
    pub authenticator_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user_handle: Option<Vec<u8>>,
    pub attachment: Option<String>,
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The JSON the page's script builds its `PublicKeyCredential` from, for a
/// registration (byte fields in base64url, as `toJSON()` gives them).
pub fn registration_json(answer: &Attestation) -> Value {
    let key = credential_public_key(&answer.authenticator_data).and_then(public_key_info);
    json!({
        "id": b64(&answer.credential_id),
        "rawId": b64(&answer.credential_id),
        "type": "public-key",
        "authenticatorAttachment": answer.attachment,
        "response": {
            "clientDataJSON": b64(answer.client_data_json.as_bytes()),
            "attestationObject": b64(&answer.attestation_object),
            "authenticatorData": b64(&answer.authenticator_data),
            "transports": answer.transports,
            "publicKey": key.as_ref().map(|(info, _)| b64(info)),
            "publicKeyAlgorithm": key.as_ref().map(|(_, alg)| *alg),
        },
        "clientExtensionResults": {},
    })
}

/// The same for a sign-in.
pub fn assertion_json(answer: &Signature) -> Value {
    json!({
        "id": b64(&answer.credential_id),
        "rawId": b64(&answer.credential_id),
        "type": "public-key",
        "authenticatorAttachment": answer.attachment,
        "response": {
            "clientDataJSON": b64(answer.client_data_json.as_bytes()),
            "authenticatorData": b64(&answer.authenticator_data),
            "signature": b64(&answer.signature),
            "userHandle": answer.user_handle.as_deref().map(b64),
        },
        "clientExtensionResults": {},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A COSE EC2 P-256 key: {1: 2, 3: -7, -1: 1, -2: x, -3: y}.
    fn es256_key(x: [u8; 32], y: [u8; 32]) -> Vec<u8> {
        let mut out = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        out.extend(x);
        out.extend([0x22, 0x58, 0x20]);
        out.extend(y);
        out
    }

    fn authenticator_data(credential_id: &[u8], key: &[u8]) -> Vec<u8> {
        let mut out = vec![0xaa; 32];
        out.push(0x45); // UP, UV, AT
        out.extend([0, 0, 0, 1]);
        out.extend([0x11; 16]);
        out.extend((credential_id.len() as u16).to_be_bytes());
        out.extend(credential_id);
        out.extend(key);
        out
    }

    #[test]
    fn an_es256_key_becomes_its_subject_public_key_info() {
        let key = es256_key([1; 32], [2; 32]);
        let (info, alg) = public_key_info(&key).unwrap();
        assert_eq!(alg, -7);
        assert_eq!(info.len(), 91);
        assert_eq!(&info[..4], &[0x30, 0x59, 0x30, 0x13]);
        assert_eq!(&info[27..59], &[1; 32]);
        assert_eq!(&info[59..], &[2; 32]);
        // From authenticator data, with an extension map after the key.
        let mut data = authenticator_data(&[9; 16], &key);
        data.extend([0xa1, 0x61, 0x78, 0x01]);
        assert_eq!(credential_public_key(&data), Some(&key[..]));
        // Without attested credential data there is no key.
        let mut bare = data.clone();
        bare[32] = 0x05;
        assert_eq!(credential_public_key(&bare), None);
    }

    #[test]
    fn ed25519_and_rsa_keys_too_and_nothing_else() {
        // {1: 1, 3: -8, -1: 6, -2: x}
        let mut ed = vec![0xa4, 0x01, 0x01, 0x03, 0x27, 0x20, 0x06, 0x21, 0x58, 0x20];
        ed.extend([7; 32]);
        let (info, alg) = public_key_info(&ed).unwrap();
        assert_eq!(alg, -8);
        assert_eq!(info.len(), 44);
        assert_eq!(&info[12..], &[7; 32]);

        // {1: 3, 3: -257, -1: n (256 bytes, top bit set), -2: e = 65537}
        let mut rsa = vec![
            0xa4, 0x01, 0x03, 0x03, 0x39, 0x01, 0x00, 0x20, 0x59, 0x01, 0x00,
        ];
        rsa.extend([0xc3; 256]);
        rsa.extend([0x21, 0x43, 0x01, 0x00, 0x01]);
        let (info, alg) = public_key_info(&rsa).unwrap();
        assert_eq!(alg, -257);
        // SEQUENCE (len 0x0122), then rsaEncryption, then the key.
        assert_eq!(&info[..4], &[0x30, 0x82, 0x01, 0x22]);
        assert_eq!(info.len(), 294);
        assert_eq!(&info[info.len() - 5..], &[0x02, 0x03, 0x01, 0x00, 0x01]);

        // A curve that is not P-256, an unknown kind, broken CBOR.
        let mut p384 = es256_key([1; 32], [2; 32]);
        p384[6] = 0x02;
        assert_eq!(public_key_info(&p384), None);
        assert_eq!(public_key_info(&[0xa2, 0x01, 0x04, 0x03, 0x26]), None);
        assert_eq!(public_key_info(&[0xa5, 0x01]), None);
        assert_eq!(public_key_info(&[0xbf]), None);
    }

    #[test]
    fn the_page_gets_what_it_builds_its_credential_from() {
        let key = es256_key([1; 32], [2; 32]);
        let answer = Attestation {
            credential_id: vec![9; 16],
            client_data_json: r#"{"type":"webauthn.create"}"#.into(),
            attestation_object: vec![0xa0],
            authenticator_data: authenticator_data(&[9; 16], &key),
            transports: vec!["internal".into()],
            attachment: Some("platform".into()),
        };
        let made = registration_json(&answer);
        assert_eq!(made["id"], b64(&[9; 16]));
        assert_eq!(made["response"]["publicKeyAlgorithm"], -7);
        assert_eq!(
            URL_SAFE_NO_PAD
                .decode(made["response"]["publicKey"].as_str().unwrap())
                .unwrap()
                .len(),
            91
        );
        assert_eq!(made["authenticatorAttachment"], "platform");

        let signed = assertion_json(&Signature {
            credential_id: vec![9; 16],
            client_data_json: "{}".into(),
            authenticator_data: vec![1; 37],
            signature: vec![3; 70],
            user_handle: None,
            attachment: None,
        });
        assert_eq!(signed["response"]["userHandle"], Value::Null);
        assert_eq!(signed["response"]["signature"], b64(&[3; 70]));
    }
}
