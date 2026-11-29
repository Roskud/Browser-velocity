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

/// A download that is the package of an extension from the Chrome Web Store,
/// as its pages start one when the user asks for an extension. Such a
/// download is not saved as a file: the browser installs the extension the
/// way it always does, fetching the package itself and showing what it asks
/// for. The identifier is told when the download says which extension it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePackage {
    pub id: Option<String>,
}

/// Recognises the download of a package from the store: `url` is where it
/// comes from, `file_name` the name it would be saved under and `page_url`
/// the page that started it. Packages are handed out at the address of
/// [`package_address`] and at the addresses it redirects to; a `.crx` that a
/// page of the store starts is one too. Anything else is an ordinary file.
pub fn store_package(url: &str, file_name: &str, page_url: &str) -> Option<StorePackage> {
    let address = url::Url::parse(url).ok()?;
    let host = address.host_str().unwrap_or("").to_ascii_lowercase();
    let https = address.scheme() == "https";
    let from_store = https
        && ((host == "clients2.google.com" && address.path().starts_with("/service/update2/crx"))
            || (host == "clients2.googleusercontent.com" && address.path().starts_with("/crx/")));
    let page = parse_reference(page_url).ok().map(|reference| reference.id);
    let crx_name = file_name.to_ascii_lowercase().ends_with(".crx");
    if !from_store && !(crx_name && page.is_some()) {
        return None;
    }
    // "x=id%3D<id>%26installsource..." in the address of the package.
    let asked = address
        .query_pairs()
        .filter(|(key, _)| key == "x")
        .find_map(|(_, value)| {
            url::form_urlencoded::parse(value.as_bytes())
                .find(|(key, id)| key == "id" && is_valid_id(id))
                .map(|(_, id)| id.into_owned())
        });
    // "<ID>_1_12_10_0.crx", the name the store gives a package.
    let named = || {
        let name = address
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|segment| segment.to_ascii_lowercase().ends_with(".crx"))
            .unwrap_or(file_name);
        let id = name
            .split(['_', '.'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        is_valid_id(&id).then_some(id)
    };
    Some(StorePackage {
        id: asked.or_else(named).or(page),
    })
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

    #[test]
    fn packages_the_store_hands_out_are_recognised() {
        const VOT: &str = "dnioaagdjgpcokckfpokpndoblenmfcg";
        let page = format!("https://chromewebstore.google.com/detail/vot/{VOT}");
        let asked = package_address(&Reference { id: VOT.into() }, None);
        // The address of the package, and the one it redirects to.
        for (url, name) in [
            (asked.as_str().to_string(), "download.crx".to_string()),
            (
                format!("https://clients2.googleusercontent.com/crx/blobs/ARGaeZKH_S8uDHn-w8i/{}_1_12_10_0.crx", VOT.to_uppercase()),
                format!("{}_1_12_10_0.crx", VOT.to_uppercase()),
            ),
        ] {
            for from in ["", page.as_str(), "https://example.com/"] {
                assert_eq!(
                    store_package(&url, &name, from),
                    Some(StorePackage { id: Some(VOT.into()) }),
                    "{url} from {from}"
                );
            }
        }
        // A package without a name that tells: the page that asked for it.
        assert_eq!(
            store_package(
                "https://clients2.googleusercontent.com/crx/blobs/AbC/file.crx",
                "file.crx",
                &page
            ),
            Some(StorePackage {
                id: Some(VOT.into())
            })
        );
        assert_eq!(
            store_package(
                "https://clients2.googleusercontent.com/crx/blobs/AbC/file.crx",
                "file.crx",
                ""
            ),
            Some(StorePackage { id: None })
        );
        // A .crx started by a page of the store, wherever it comes from.
        assert_eq!(
            store_package(
                &format!("https://cdn.example/{ID}_42113.crx"),
                &format!("{ID}_42113.crx"),
                &page
            ),
            Some(StorePackage {
                id: Some(ID.into())
            })
        );
        // Ordinary files stay downloads.
        let (named_url, named_file) = (
            format!("https://example.com/{VOT}_1.crx"),
            format!("{VOT}_1.crx"),
        );
        for (url, name, from) in [
            ("https://example.com/setup.exe", "setup.exe", page.as_str()),
            ("https://example.com/x.crx", "x.crx", "https://example.com/"),
            (named_url.as_str(), named_file.as_str(), ""),
            ("http://clients2.google.com/service/update2/crx?x=id%3Ddnioaagdjgpcokckfpokpndoblenmfcg", "a.crx", ""),
            ("https://clients2.google.com.evil.example/service/update2/crx", "a.crx", ""),
            ("https://clients2.google.com/other", "a.crx", ""),
            ("https://edge.microsoft.com/extensionwebstorebase/v1/crx?x=id%3Dodfafepnkmbhccpbejgmiehpchacaeak", "a.crx", ""),
            ("not an address", "a.crx", page.as_str()),
        ] {
            assert_eq!(store_package(url, name, from), None, "{url} from {from}");
        }
    }
}
