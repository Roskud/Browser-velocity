//! Identifiers of extensions.
//!
//! An extension is known by 32 letters from `a` to `p`: the first 16 bytes
//! of the SHA-256 of its public key, a letter per half byte. The key is in
//! the package (the header of a `.crx`, or `key` in the manifest), so the
//! identifier of a package can be computed before it is installed, and is
//! the same as the one the engine computes.

/// Length of an identifier, in characters.
pub const ID_LEN: usize = 32;

/// Is `text` an identifier of an extension (and nothing more)?
pub fn is_valid_id(text: &str) -> bool {
    text.len() == ID_LEN && text.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
}

/// The identifier that goes with a public key.
pub fn id_of_key(public_key: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, public_key);
    id_of_hash(&digest.as_ref()[..16])
}

/// The identifier spelled out from the 16 bytes it stands for (fewer bytes
/// give a shorter text, which is not an identifier).
pub fn id_of_hash(hash: &[u8]) -> String {
    hash.iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0F])
        .map(|half| char::from(b'a' + half))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers() {
        assert_eq!(id_of_hash(&[0x00, 0x1F, 0xA5]), "aabpkf");
        assert_eq!(id_of_hash(&[0xFF; 16]), "p".repeat(32));
        let id = id_of_key(b"any bytes will do for a key");
        assert!(is_valid_id(&id), "{id}");
        assert_eq!(id, id_of_key(b"any bytes will do for a key"));
        assert_ne!(id, id_of_key(b"another key"));
        for wrong in [
            "",
            "abc",
            &"a".repeat(31),
            &"a".repeat(33),
            &"q".repeat(32),
            &"A".repeat(32),
            &format!("{}/", "a".repeat(31)),
            &format!("{}.", "a".repeat(31)),
        ] {
            assert!(!is_valid_id(wrong), "{wrong:?}");
        }
    }
}
