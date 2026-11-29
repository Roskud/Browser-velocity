//! Extensions from the Chrome Web Store.
//!
//! The store hands out the package of an extension by its identifier, at an
//! address every browser of the Chromium family uses to install and update
//! extensions. What comes back is a signed `.crx`; it is accepted only if
//! its signature proves it to be the extension that was asked for
//! ([`super::crx`]) - so neither the store's network nor a proxy on the way
//! can substitute another one.

use super::id::is_valid_id;

/// An extension in a store, as the user named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceError {
    #[error("this is neither a Chrome Web Store address nor the identifier of an extension")]
    NotAReference,
    /// A store whose packages are not fetched (yet): they can be installed
    /// from a file.
    #[error("extensions of this store are not fetched; install the package from a file")]
    OtherStore,
}

impl ReferenceError {
    pub fn code(&self) -> &'static str {
        match self {
            ReferenceError::NotAReference => "extension_bad_reference",
            ReferenceError::OtherStore => "extension_other_store",
        }
    }
}

/// Hosts of the Chrome Web Store, old and new.
const STORE_HOSTS: [&str; 2] = ["chromewebstore.google.com", "chrome.google.com"];
/// Other stores of extensions, recognised to say that they are not fetched.
const OTHER_STORES: [&str; 3] = [
    "microsoftedge.microsoft.com",
    "addons.opera.com",
    "addons.mozilla.org",
];

/// Reads what the user pasted: the identifier of an extension, or the
/// address of its page in the Chrome Web Store.
pub fn parse_reference(text: &str) -> Result<Reference, ReferenceError> {
    let text = text.trim();
    if is_valid_id(text) {
        return Ok(Reference {
            id: text.to_string(),
        });
    }
    if text.len() > 2048 || text.contains(char::is_whitespace) {
        return Err(ReferenceError::NotAReference);
    }
    let url = url::Url::parse(text).map_err(|_| ReferenceError::NotAReference)?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if OTHER_STORES.contains(&host.as_str()) {
        return Err(ReferenceError::OtherStore);
    }
    if url.scheme() != "https" || !STORE_HOSTS.contains(&host.as_str()) {
        return Err(ReferenceError::NotAReference);
    }
    // ".../detail/<name>/<id>" or ".../detail/<id>": the identifier is the
    // last part of the path that is one.
    url.path_segments()
        .into_iter()
        .flatten()
        .rev()
        .find(|segment| is_valid_id(segment))
        .map(|id| Reference { id: id.to_string() })
        .ok_or(ReferenceError::NotAReference)
}

/// Where the store hands out the package of `reference`, for an engine of
/// the given Chromium version ("157.0.4341.60"). The store answers with a
/// redirect to the package, or with nothing if it has none for that engine.
pub fn package_address(reference: &Reference, engine_version: Option<&str>) -> url::Url {
    // A version the store accepts as recent, if the engine does not say.
    let version = engine_version
        .filter(|version| {
            !version.is_empty()
                && version.len() <= 32
                && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
        .unwrap_or("140.0.0.0");
    let mut address = url::Url::parse("https://clients2.google.com/service/update2/crx")
        .expect("a fixed address");
    address
        .query_pairs_mut()
        .append_pair("response", "redirect")
        .append_pair("prodversion", version)
        .append_pair("acceptformat", "crx3")
        .append_pair(
            "x",
            &format!("id={}&installsource=ondemand&uc", reference.id),
        );
    address
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";

    #[test]
    fn references() {
        for text in [
            ID.to_string(),
            format!("  {ID}\n"),
            format!("https://chromewebstore.google.com/detail/ublock-origin-lite/{ID}"),
            format!("https://chromewebstore.google.com/detail/ublock-origin-lite/{ID}?hl=ru&utm_source=x#reviews"),
            format!("https://chromewebstore.google.com/detail/{ID}"),
            format!("https://chrome.google.com/webstore/detail/some-name/{ID}/reviews"),
            format!("https://CHROMEWEBSTORE.google.com/detail/x/{ID}"),
        ] {
            assert_eq!(parse_reference(&text), Ok(Reference { id: ID.into() }), "{text}");
        }
        for text in [
            "",
            "ublock",
            &ID[..31],
            &format!("{ID}a"),
            &ID.to_uppercase(),
            "https://chromewebstore.google.com/category/extensions",
            &format!("http://chromewebstore.google.com/detail/x/{ID}"),
            &format!("https://chromewebstore.google.com.evil.example/detail/x/{ID}"),
            &format!("https://evil.example/chromewebstore.google.com/detail/x/{ID}"),
            &format!("https://user@evil.example/detail/x/{ID}"),
            &format!("https://chromewebstore.google.com/detail/x/{ID} and more"),
            &format!("javascript:alert('{ID}')"),
        ] {
            assert_eq!(
                parse_reference(text),
                Err(ReferenceError::NotAReference),
                "{text}"
            );
        }
        for text in [
            "https://microsoftedge.microsoft.com/addons/detail/ublock-origin/odfafepnkmbhccpbejgmiehpchacaeak",
            "https://addons.mozilla.org/ru/firefox/addon/ublock-origin/",
        ] {
            assert_eq!(parse_reference(text), Err(ReferenceError::OtherStore), "{text}");
        }
        assert_eq!(ReferenceError::OtherStore.code(), "extension_other_store");
    }

    #[test]
    fn the_address_of_a_package() {
        let reference = Reference { id: ID.into() };
        let address = package_address(&reference, Some("157.0.4341.60"));
        assert_eq!(address.scheme(), "https");
        assert_eq!(address.host_str(), Some("clients2.google.com"));
        let query: Vec<(String, String)> = address
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(
            query,
            [
                ("response".into(), "redirect".into()),
                ("prodversion".into(), "157.0.4341.60".into()),
                ("acceptformat".into(), "crx3".into()),
                ("x".into(), format!("id={ID}&installsource=ondemand&uc")),
            ]
        );
        // A version that is not one does not get into the address.
        for odd in [None, Some(""), Some("157&x=evil"), Some("latest")] {
            assert!(package_address(&reference, odd)
                .as_str()
                .contains("prodversion=140.0.0.0&"));
        }
    }
}
