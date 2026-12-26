//! The `.crx` package: a ZIP archive with a signed header in front.
//!
//! ```text
//! "Cr24" | version (3) | header length | header | ZIP archive
//! ```
//!
//! The header (a protocol buffer) holds proofs - a public key and a
//! signature each, RSA or ECDSA - over the archive and a small signed part
//! of the header that names the identifier of the extension. A package is
//! accepted when
//!
//! * every proof in it verifies, and
//! * one of them is made with the key the identifier stands for (the
//!   identifier is a hash of that key).
//!
//! That is what proves a package to be the extension its identifier names:
//! nobody without the developer's key can make another package of the same
//! identifier. Whether an extension is one to trust is a different question,
//! and is the user's.

use ring::signature::{
    UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY,
};

use super::id::id_of_hash;

/// Why a package was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CrxError {
    #[error("this is not a .crx package")]
    NotCrx,
    #[error("the package is in the format of version 2, which is no longer accepted anywhere")]
    OldFormat,
    #[error("the package is damaged ({0})")]
    Damaged(&'static str),
    #[error("the package carries no proof made with the key of its own identifier")]
    NoDeveloperProof,
    #[error("a signature of the package does not verify")]
    BadSignature,
    #[error("the package is signed with a kind of key that is not supported")]
    UnsupportedKey,
}

/// A package whose proofs have been verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crx<'a> {
    /// The ZIP archive inside.
    pub archive: &'a [u8],
    /// The identifier the package is proven to be of.
    pub id: String,
    /// The key that identifier stands for (DER, SubjectPublicKeyInfo).
    pub public_key: Vec<u8>,
}

const MAGIC: &[u8; 4] = b"Cr24";
const SIGNED_PREFIX: &[u8] = b"CRX3 SignedData\0";
/// Most proofs looked at: real packages have two or three.
/// The engine itself reads no header larger than this.
const MAX_HEADER_BYTES: usize = 256 * 1024;
const MAX_PROOFS: usize = 8;

/// Does `bytes` begin like a `.crx` package?
pub fn looks_like_crx(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

// ---- protocol buffers, as much as the header needs ----------------------------

enum Field<'a> {
    Bytes(&'a [u8]),
    Other,
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.bytes.split_first()?;
            self.bytes = rest;
            if shift == 63 && (byte & 0x7E) != 0 {
                return None;
            }
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.bytes.split_at_checked(length)?;
        self.bytes = rest;
        Some(head)
    }

    /// The next field: its number and what it holds. `None` at the end;
    /// `Some(Err(()))` if what is there is not a field.
    fn field(&mut self) -> Option<Result<(u64, Field<'a>), ()>> {
        if self.bytes.is_empty() {
            return None;
        }
        let mut read = || {
            let tag = self.varint()?;
            let field = match tag & 7 {
                0 => {
                    self.varint()?;
                    Field::Other
                }
                1 => {
                    self.take(8)?;
                    Field::Other
                }
                2 => {
                    let length = usize::try_from(self.varint()?).ok()?;
                    Field::Bytes(self.take(length)?)
                }
                5 => {
                    self.take(4)?;
                    Field::Other
                }
                _ => return None,
            };
            Some((tag >> 3, field))
        };
        Some(read().ok_or(()))
    }
}

/// The fields of a message that hold bytes, by number.
fn byte_fields(message: &[u8]) -> Result<Vec<(u64, &[u8])>, CrxError> {
    let mut reader = Reader { bytes: message };
    let mut fields = Vec::new();
    while let Some(field) = reader.field() {
        match field.map_err(|()| CrxError::Damaged("the header cannot be read"))? {
            (number, Field::Bytes(bytes)) => fields.push((number, bytes)),
            (_, Field::Other) => {}
        }
    }
    Ok(fields)
}

// ---- keys ---------------------------------------------------------------------

/// One item of DER: its tag, its content, and what follows it.
fn der_item(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 {
            return None;
        }
        let (digits, rest) = rest.split_at_checked(count)?;
        let length = digits
            .iter()
            .fold(0usize, |length, &digit| (length << 8) | usize::from(digit));
        (length, rest)
    };
    let (content, rest) = rest.split_at_checked(length)?;
    Some((tag, content, rest))
}

const OID_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];

enum KeyKind {
    Rsa,
    EcdsaP256,
}

/// The kind of a public key (SubjectPublicKeyInfo) and the key itself as
/// the verifier wants it.
fn read_public_key(spki: &[u8]) -> Option<(KeyKind, &[u8])> {
    let (0x30, body, []) = der_item(spki)? else {
        return None;
    };
    let (0x30, algorithm, rest) = der_item(body)? else {
        return None;
    };
    let (0x03, bits, []) = der_item(rest)? else {
        return None;
    };
    // A bit string: the number of unused bits, then the bytes.
    let (&0, key) = bits.split_first()? else {
        return None;
    };
    let (0x06, oid, parameters) = der_item(algorithm)? else {
        return None;
    };
    if oid == OID_RSA {
        Some((KeyKind::Rsa, key))
    } else if oid == OID_EC && matches!(der_item(parameters), Some((0x06, OID_P256, []))) {
        Some((KeyKind::EcdsaP256, key))
    } else {
        None
    }
}

// ---- the package --------------------------------------------------------------

/// Reads a package and verifies its proofs.
pub fn open(bytes: &[u8]) -> Result<Crx<'_>, CrxError> {
    let Some(rest) = bytes.strip_prefix(MAGIC) else {
        return Err(CrxError::NotCrx);
    };
    let word = |at: usize| {
        rest.get(at..at + 4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .ok_or(CrxError::Damaged("the package is cut short"))
    };
    match word(0)? {
        3 => {}
        2 => return Err(CrxError::OldFormat),
        _ => return Err(CrxError::Damaged("an unknown version of the format")),
    }
    let header_length = word(4)? as usize;
    // Real headers are a kilobyte or two. Every field of one is looked at,
    // so its size is limited before that, not after.
    if header_length > MAX_HEADER_BYTES {
        return Err(CrxError::Damaged("the header is too large"));
    }
    let header = rest
        .get(8..8usize.saturating_add(header_length))
        .ok_or(CrxError::Damaged("the header is cut short"))?;
    let archive = &rest[8 + header_length..];

    let mut proofs: Vec<(bool, &[u8])> = Vec::new();
    let mut signed_data: Option<&[u8]> = None;
    for (number, value) in byte_fields(header)? {
        match number {
            2 => proofs.push((true, value)),
            3 => proofs.push((false, value)),
            10000 => signed_data = Some(value),
            _ => {}
        }
    }
    let signed_data = signed_data.ok_or(CrxError::Damaged("the header names no identifier"))?;
    let declared = byte_fields(signed_data)?
        .into_iter()
        .find_map(|(number, value)| (number == 1).then_some(value))
        .filter(|id| id.len() == 16)
        .ok_or(CrxError::Damaged("the header names no identifier"))?;
    if proofs.is_empty() {
        return Err(CrxError::NoDeveloperProof);
    }
    if proofs.len() > MAX_PROOFS {
        return Err(CrxError::Damaged("more proofs than a package has"));
    }

    // What every proof signs.
    let signed_length = u32::try_from(signed_data.len())
        .map_err(|_| CrxError::Damaged("the header is too large"))?;
    let mut message =
        Vec::with_capacity(SIGNED_PREFIX.len() + 4 + signed_data.len() + archive.len());
    message.extend_from_slice(SIGNED_PREFIX);
    message.extend_from_slice(&signed_length.to_le_bytes());
    message.extend_from_slice(signed_data);
    message.extend_from_slice(archive);

    let mut developer_key = None;
    for (is_rsa, proof) in proofs {
        let fields = byte_fields(proof)?;
        let part = |number: u64| {
            fields
                .iter()
                .find_map(|(field, value)| (*field == number).then_some(*value))
                .ok_or(CrxError::Damaged("a proof is incomplete"))
        };
        let (public_key, signature) = (part(1)?, part(2)?);
        let (kind, key) = read_public_key(public_key).ok_or(CrxError::UnsupportedKey)?;
        let verified = match (kind, is_rsa) {
            (KeyKind::Rsa, true) => {
                UnparsedPublicKey::new(&RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, key)
                    .verify(&message, signature)
            }
            (KeyKind::EcdsaP256, false) => {
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, key).verify(&message, signature)
            }
            // A key of one kind in the list of the other.
            _ => return Err(CrxError::UnsupportedKey),
        };
        if verified.is_err() {
            return Err(CrxError::BadSignature);
        }
        let hash = ring::digest::digest(&ring::digest::SHA256, public_key);
        if &hash.as_ref()[..16] == declared {
            developer_key = Some(public_key.to_vec());
        }
    }
    let public_key = developer_key.ok_or(CrxError::NoDeveloperProof)?;
    Ok(Crx {
        archive,
        id: id_of_hash(declared),
        public_key,
    })
}

/// Makes packages for the tests.
#[cfg(test)]
pub(crate) mod testkit {
    use base64::Engine;
    use ring::{
        rand::SystemRandom,
        signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING, RSA_PKCS1_SHA256},
    };

    use super::*;

    /// An RSA key made for these tests (RSAPrivateKey, base64). It
    /// protects nothing.
    const TEST_RSA_KEY: &str = "
        MIIEpAIBAAKCAQEAlbGVZ9YYNQi2bynGsuVV1ktF8e2vclZn5P/HxayoXc+tr7VXxAzh5O1IYJVF
        G/OsYRj3AOKuNyqy3SOB7P3kn+edfnSHbizR3M6zDSNtnxNufoRYCmgBEBPefCx+UfdjjUbZy2Ar
        k0ez3bdS+YBf15aSW6olrZ/B3nJWoJ2QOH3Fd6KzrnBZgTRoqJ1L8fTBoJoRJd54/akoKkq8muXe
        niFfmzQiJOOmGNZ0Fn5pOdtoQDyHrsTyEIPGIl9ZVvl3hjtUKkjViIwlahPTU9tEtPIwIuJKWCV2
        zPQ59kUcNM4ZubaSOSrIMsMWuOiOE+SXbE65C2ZiHiPkuJQLE/zCeQIDAQABAoIBADcSxDyVJIfS
        gkgorw1fWbLDM+MbxupChuvV/PopmTIWd7jG95jOAof2kqPSF0B+6IM6q5l8TItIXtEEQMdf6663
        CJcfKTpsK/PYakChsbGOdR7/8uI1PHrdTIQT3I+sfEhcckGkSrPfc/nU+iaIR/qpz4QA9+bGeY2t
        NFjYT1iwwPyp0OSBopJqvr4Kc1eGCfZtQ3xbNTmQ+5OIzx1xBECxCdLaX1D4++C5pk6GkZkYMLpq
        FPjEsKkY1j1fwfNrbxBrIYEwlaeBvHAqdEx5boeEWghcl8fDy7+8RENyD5M5v/dlbj9K1JF92yOz
        yZbQzw9fOhWfD2varKG4M0fBxAcCgYEAy/6c3TR9/Y6xpyo+4AZ8hdcILCeYokfcC5vZCbM02L6E
        SdggubAns3tHT/lxNkkAmfiZ8ai6oxfCj99F+cCoGggjTlchlszBt9l0yTddEoomkXvyPsly5Gwk
        CMJwk9mzJRfS+mvCvxSJZYyiG+e3HJNUq5Iz6/2PvL8275RaW08CgYEAu9sbnmGrfNLHCMUltHlC
        nF5OSh3pEZ90bxsm0uMaeOkAZkIvPVXW/zoFcyLwsKtuH43wmSAdX2d/udcvOyWGlxEP8vcLVW61
        ww0uAfaXh2X+Xr569KLWfBukH/vz+Gne3V5EroVncUlkFfJiiU/dFjF5fNsy7ZrnyKW87c1Pc7cC
        gYAUCt0QosKqMeXkfbMVwa1kXP8xj2Zgs1y8S0CkwlWz4ewPcUut0s/jw337Lo/f/IYxmopNgv1r
        Xr8/8Xjnk/UwMZJ+dPMY5N83mAbwah8b3jTx4FKptpMyPCnCLpBvBlmikFerQQEuUu846ftXcIm+
        Jf+Qp9mwGwaPTd4w5cuG4wKBgQCjPH3/XneZe76gDE/7RvNu1TPKi7sfKSQP99QApH84WZ+TPCe4
        cILmPRDHP7FOk2iZ2skbBiD/6fu/DRFpn+4YDyeAxNMAZbdjymwUIKcDbMlgorxNH8KpDYvMjy8s
        yTJzwZqE3D9K3a8usvSUxOUkh9E9gWv7tAN9Ayfsq99CeQKBgQCxOoEYhT21uclvrFWkCOW4g3up
        eXyYXtQnTTnSqAUzHjFFRK5nPYgdz1ebkfJsesFh4cKm+PuJfVvdNy2SD1eHe9ee3/tiD9xzsZ6H
        o4Pw9oyhk5SUMuk0Djzb/rgzDnBQqmMJk8LxzppkXD1nzu7U3h14U93DlyNty2bxGKQmCQ==
    ";

    pub fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        match content.len() {
            length if length < 0x80 => out.push(length as u8),
            length if length <= 0xFF => out.extend_from_slice(&[0x81, length as u8]),
            length => out.extend_from_slice(&[0x82, (length >> 8) as u8, length as u8]),
        }
        out.extend_from_slice(content);
        out
    }

    pub fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    pub fn bytes_field(number: u64, value: &[u8]) -> Vec<u8> {
        let mut out = varint(number << 3 | 2);
        out.extend(varint(value.len() as u64));
        out.extend_from_slice(value);
        out
    }

    /// Somebody who signs packages.
    pub enum Signer {
        Rsa(ring::rsa::KeyPair),
        Ecdsa(EcdsaKeyPair, Vec<u8>),
    }

    impl Signer {
        /// The RSA key of the tests: always the same, so the identifier is.
        pub fn rsa() -> Signer {
            let text: String = TEST_RSA_KEY.split_whitespace().collect();
            let der = base64::engine::general_purpose::STANDARD
                .decode(text)
                .unwrap();
            Signer::Rsa(ring::rsa::KeyPair::from_der(&der).unwrap())
        }

        /// A new ECDSA key.
        pub fn ecdsa() -> Signer {
            let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
            let pair = EcdsaKeyPair::from_pkcs8(
                &ECDSA_P256_SHA256_ASN1_SIGNING,
                &key.serialize_der(),
                &SystemRandom::new(),
            )
            .unwrap();
            Signer::Ecdsa(pair, rcgen::PublicKeyData::subject_public_key_info(&key))
        }

        /// The public key as packages carry it.
        pub fn public_key(&self) -> Vec<u8> {
            match self {
                Signer::Rsa(pair) => {
                    let algorithm = der(0x30, &[der(0x06, OID_RSA), der(0x05, &[])].concat());
                    let mut bits = vec![0u8];
                    bits.extend_from_slice(pair.public().as_ref());
                    der(0x30, &[algorithm, der(0x03, &bits)].concat())
                }
                Signer::Ecdsa(_, spki) => spki.clone(),
            }
        }

        pub fn id(&self) -> String {
            crate::extensions::id::id_of_key(&self.public_key())
        }

        fn sign(&self, message: &[u8]) -> Vec<u8> {
            let random = SystemRandom::new();
            match self {
                Signer::Rsa(pair) => {
                    let mut signature = vec![0u8; pair.public().modulus_len()];
                    pair.sign(&RSA_PKCS1_SHA256, &random, message, &mut signature)
                        .unwrap();
                    signature
                }
                Signer::Ecdsa(pair, _) => pair.sign(&random, message).unwrap().as_ref().to_vec(),
            }
        }

        fn field(&self) -> u64 {
            match self {
                Signer::Rsa(_) => 2,
                Signer::Ecdsa(..) => 3,
            }
        }
    }

    /// A package of `archive` that says it is `declared` and is signed by
    /// `signers`.
    pub fn package_as(archive: &[u8], declared: &[u8], signers: &[&Signer]) -> Vec<u8> {
        let signed_data = bytes_field(1, declared);
        let mut message = SIGNED_PREFIX.to_vec();
        message.extend_from_slice(&(signed_data.len() as u32).to_le_bytes());
        message.extend_from_slice(&signed_data);
        message.extend_from_slice(archive);
        let mut header = Vec::new();
        for signer in signers {
            let proof = [
                bytes_field(1, &signer.public_key()),
                bytes_field(2, &signer.sign(&message)),
            ]
            .concat();
            header.extend(bytes_field(signer.field(), &proof));
        }
        header.extend(bytes_field(10000, &signed_data));
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(archive);
        out
    }

    /// A package of `archive` by `developer`, countersigned by `others`.
    pub fn package(archive: &[u8], developer: &Signer, others: &[&Signer]) -> Vec<u8> {
        let key_hash = ring::digest::digest(&ring::digest::SHA256, &developer.public_key());
        let mut signers = vec![developer];
        signers.extend_from_slice(others);
        package_as(archive, &key_hash.as_ref()[..16], &signers)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        testkit::{package, package_as, Signer},
        *,
    };
    use crate::extensions::id::is_valid_id;

    const ARCHIVE: &[u8] = b"PK\x05\x06 this stands in for an archive; the header does not care";

    #[test]
    fn a_package_signed_by_its_developer_is_accepted() {
        for developer in [Signer::rsa(), Signer::ecdsa()] {
            let bytes = package(ARCHIVE, &developer, &[]);
            assert!(looks_like_crx(&bytes));
            let crx = open(&bytes).unwrap();
            assert_eq!(crx.archive, ARCHIVE);
            assert_eq!(crx.id, developer.id());
            assert!(is_valid_id(&crx.id));
            assert_eq!(crx.public_key, developer.public_key());
        }
        // The key of the tests always gives the same identifier.
        assert_eq!(Signer::rsa().id(), Signer::rsa().id());
    }

    #[test]
    fn a_package_countersigned_by_the_store_is_accepted() {
        let developer = Signer::rsa();
        let (store, another) = (Signer::ecdsa(), Signer::ecdsa());
        // In either order: the developer's proof is found by its key.
        let bytes = package(ARCHIVE, &developer, &[&store, &another]);
        assert_eq!(open(&bytes).unwrap().id, developer.id());
        let key_hash = ring::digest::digest(&ring::digest::SHA256, &developer.public_key());
        let bytes = package_as(ARCHIVE, &key_hash.as_ref()[..16], &[&store, &developer]);
        assert_eq!(open(&bytes).unwrap().id, developer.id());
    }

    #[test]
    fn a_package_that_was_changed_is_refused() {
        let developer = Signer::rsa();
        let good = package(ARCHIVE, &developer, &[&Signer::ecdsa()]);
        // Any byte of the archive.
        for at in [good.len() - 1, good.len() - ARCHIVE.len(), good.len() - 20] {
            let mut bytes = good.clone();
            bytes[at] ^= 1;
            assert_eq!(open(&bytes), Err(CrxError::BadSignature), "{at}");
        }
        // Something appended, or cut off.
        let mut longer = good.clone();
        longer.extend_from_slice(b"extra");
        assert_eq!(open(&longer), Err(CrxError::BadSignature));
        assert_eq!(open(&good[..good.len() - 1]), Err(CrxError::BadSignature));
    }

    #[test]
    fn a_package_that_claims_an_identifier_it_has_no_key_for_is_refused() {
        let developer = Signer::rsa();
        let impostor = Signer::ecdsa();
        // Says it is the developer's extension, signed by somebody else:
        // every signature verifies, and none is the developer's.
        let key_hash = ring::digest::digest(&ring::digest::SHA256, &developer.public_key());
        let bytes = package_as(ARCHIVE, &key_hash.as_ref()[..16], &[&impostor]);
        assert_eq!(open(&bytes), Err(CrxError::NoDeveloperProof));
        // No proof at all.
        let bytes = package_as(ARCHIVE, &key_hash.as_ref()[..16], &[]);
        assert_eq!(open(&bytes), Err(CrxError::NoDeveloperProof));
        // An identifier of the wrong length.
        let bytes = package_as(ARCHIVE, &key_hash.as_ref()[..15], &[&developer]);
        assert!(matches!(open(&bytes), Err(CrxError::Damaged(_))));
    }

    #[test]
    fn one_bad_proof_among_good_ones_is_enough_to_refuse() {
        let developer = Signer::rsa();
        let store = Signer::ecdsa();
        let good = package(ARCHIVE, &developer, &[&store]);
        // Break the last byte of the store's signature, which is the last
        // thing in its proof - found from the end of the header.
        let header_length = u32::from_le_bytes(good[8..12].try_into().unwrap()) as usize;
        let header_end = 12 + header_length;
        // The signed data (2 + 2 + 16 bytes with its field tags) ends the
        // header; the store's proof ends right before it.
        let signed_part = 3 + 1 + 2 + 16;
        let mut bytes = good.clone();
        bytes[header_end - signed_part - 1] ^= 0x40;
        assert_eq!(open(&bytes), Err(CrxError::BadSignature));
        assert!(open(&good).is_ok());
    }

    #[test]
    fn what_is_not_a_package_of_this_format() {
        assert_eq!(open(b""), Err(CrxError::NotCrx));
        assert_eq!(open(b"PK\x03\x04 a plain archive"), Err(CrxError::NotCrx));
        assert!(!looks_like_crx(b"PK\x03\x04"));
        let mut old = b"Cr24".to_vec();
        old.extend_from_slice(&2u32.to_le_bytes());
        old.extend_from_slice(&[0u8; 64]);
        assert_eq!(open(&old), Err(CrxError::OldFormat));
        assert!(matches!(open(b"Cr24\x03\x00"), Err(CrxError::Damaged(_))));
        let mut unknown = b"Cr24".to_vec();
        unknown.extend_from_slice(&9u32.to_le_bytes());
        unknown.extend_from_slice(&[0u8; 16]);
        assert!(matches!(open(&unknown), Err(CrxError::Damaged(_))));
        // A header longer than the file.
        let mut cut = b"Cr24".to_vec();
        cut.extend_from_slice(&3u32.to_le_bytes());
        cut.extend_from_slice(&1000u32.to_le_bytes());
        cut.extend_from_slice(&[0u8; 10]);
        assert!(matches!(open(&cut), Err(CrxError::Damaged(_))));
        // A header that is not a message.
        let mut garbage = b"Cr24".to_vec();
        garbage.extend_from_slice(&3u32.to_le_bytes());
        garbage.extend_from_slice(&4u32.to_le_bytes());
        garbage.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(matches!(open(&garbage), Err(CrxError::Damaged(_))));
    }

    #[test]
    fn keys_of_other_kinds_are_not_guessed_at() {
        use super::testkit::{bytes_field, der};
        // A proof whose key is not a key the verifier knows.
        let signed_data = bytes_field(1, &[7u8; 16]);
        let odd_key = der(
            0x30,
            &[
                der(0x30, &der(0x06, &[0x2B, 0x65, 0x70])),
                der(0x03, &[0; 33]),
            ]
            .concat(),
        );
        let proof = [bytes_field(1, &odd_key), bytes_field(2, &[1u8; 64])].concat();
        let header = [bytes_field(2, &proof), bytes_field(10000, &signed_data)].concat();
        let mut bytes = b"Cr24".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(ARCHIVE);
        assert_eq!(open(&bytes), Err(CrxError::UnsupportedKey));
        // An ECDSA key in the list of RSA proofs.
        let ecdsa = Signer::ecdsa();
        let proof = [
            bytes_field(1, &ecdsa.public_key()),
            bytes_field(2, &[1u8; 64]),
        ]
        .concat();
        let header = [bytes_field(2, &proof), bytes_field(10000, &signed_data)].concat();
        let mut bytes = b"Cr24".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&header);
        assert_eq!(open(&bytes), Err(CrxError::UnsupportedKey));
    }

    #[test]
    fn a_header_larger_than_any_real_one_is_refused_before_it_is_read() {
        let mut bytes = b"Cr24".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        let header = [0x12u8, 0x00].repeat(MAX_HEADER_BYTES / 2 + 1);
        bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&header);
        assert!(matches!(
            open(&bytes),
            Err(CrxError::Damaged("the header is too large"))
        ));
    }

    #[test]
    fn overlong_and_overflowing_varints_are_rejected() {
        let max_bytes: Vec<u8> = [0xFF; 9].into_iter().chain([0x01]).collect();
        let mut max_ok = Reader { bytes: &max_bytes };
        assert_eq!(max_ok.varint(), Some(u64::MAX));

        // 10th byte sets bits above bit 63 (0x02 << 63 would overflow u64).
        let overflowing: Vec<u8> = [0xFF; 9].into_iter().chain([0x02]).collect();
        let mut reader = Reader {
            bytes: &overflowing,
        };
        assert_eq!(reader.varint(), None);

        // 11 bytes (continuation bit still set on 10th byte).
        let too_long: Vec<u8> = [0xFF; 10].into_iter().chain([0x00]).collect();
        let mut reader = Reader { bytes: &too_long };
        assert_eq!(reader.varint(), None);
    }
}
