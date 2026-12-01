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

/// The scheme of the addresses of an extension's own pages.
pub const EXTENSION_SCHEME: &str = "chrome-extension";

/// The address of a page of an extension.
pub fn page_url(id: &str, path: &str) -> String {
    format!("{EXTENSION_SCHEME}://{id}/{path}")
}

/// The extension whose options page an engine's own address asks for, as
/// the engine writes it when an extension says "options" -
/// `edge://extensions/?options=<identifier>` (or the chrome:// spelling).
pub fn options_request_of(url: &str) -> Option<&str> {
    let id = url
        .strip_prefix("edge://extensions/?options=")
        .or_else(|| url.strip_prefix("chrome://extensions/?options="))?;
    is_valid_id(id).then_some(id)
}

/// The extension an address belongs to, if it is the address of a page of
/// an extension: `chrome-extension://<identifier>/...`, spelled exactly so.
pub fn extension_of_url(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("chrome-extension://")?;
    let (id, _path) = rest.split_once('/')?;
    is_valid_id(id).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_address_of_an_options_page_names_its_extension() {
        let id = "a".repeat(32);
        assert_eq!(
            options_request_of(&format!("edge://extensions/?options={id}")),
            Some(id.as_str())
        );
        assert_eq!(
            options_request_of(&format!("chrome://extensions/?options={id}")),
            Some(id.as_str())
        );
        assert_eq!(
            options_request_of(&format!("edge://extensions/?options={id}x")),
            None
        );
        assert_eq!(options_request_of("edge://extensions/"), None);
        assert_eq!(
            options_request_of("https://example.com/?options=aaaa"),
            None
        );
    }

    #[test]
    fn addresses_of_extension_pages() {
        let id = "a".repeat(32);
        let url = page_url(&id, "options/index.html");
        assert_eq!(url, format!("chrome-extension://{id}/options/index.html"));
        assert_eq!(extension_of_url(&url), Some(id.as_str()));
        assert_eq!(
            extension_of_url(&format!("chrome-extension://{id}/")),
            Some(id.as_str())
        );
        for other in [
            format!("chrome-extension://{id}"),
            format!("CHROME-EXTENSION://{id}/x.html"),
            format!("chrome-extension://{}/x.html", "A".repeat(32)),
            format!("chrome-extension://user@{id}/x.html"),
            format!("chrome-extension://{id}:80/x.html"),
            format!("https://{id}/x.html"),
            "chrome-extension:///x.html".to_string(),
        ] {
            assert_eq!(extension_of_url(&other), None, "{other}");
        }
    }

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
