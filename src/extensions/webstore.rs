//! Extensions from the stores: the Chrome Web Store and Microsoft Edge
//! Add-ons.
//!
//! Each store hands out the package of an extension by its identifier, at
//! addresses every browser of the Chromium family uses to install and
//! update extensions. What comes back is a signed `.crx`; it is accepted
//! only if its signature proves it to be the extension that was asked for
//! ([`super::crx`]) - so neither a store's network nor a proxy on the way
//! can substitute another one.
//!
//! Edge Add-ons hands its packages out over plain `http` only (Edge itself
//! fetches them so). Velocity first asks Edge's update service, over
//! `https`, where the package is, which version it is and what its SHA-256
//! is. It then tries the same file over `https` on the host of Microsoft's
//! download network that has a certificate, and only if that fails takes
//! it over plain `http` - from that network alone, and only if the bytes
//! have that SHA-256 ([`fetch`]). The signature still has to prove the
//! identifier; the hash is what keeps someone on the way from handing out
//! an older version that is genuinely signed.

use std::time::Duration;

use super::{id::is_valid_id, package::MAX_PACKAGE_BYTES};
use crate::proxy::download::{DownloadError, Fetcher, Pin};

/// A store extensions are fetched from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Store {
    ChromeWebStore,
    EdgeAddons,
}

impl Store {
    /// The name an installed extension's source is recorded under, and
    /// pages are told.
    pub const fn source(self) -> &'static str {
        match self {
            Store::ChromeWebStore => "chrome_web_store",
            Store::EdgeAddons => "edge_addons",
        }
    }

    /// The store a [`source`](Store::source) names.
    pub fn from_source(source: &str) -> Option<Store> {
        [Store::ChromeWebStore, Store::EdgeAddons]
            .into_iter()
            .find(|store| store.source() == source)
    }
}

/// An extension in a store, as the user named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub id: String,
    /// The store whose page named it; `None` for an identifier alone,
    /// which may be either store's.
    pub store: Option<Store>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceError {
    #[error("this is neither the address of an extension's page in a store nor the identifier of an extension")]
    NotAReference,
    /// A store whose packages are not fetched.
    #[error("extensions of this store are not fetched")]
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
const CHROME_HOSTS: [&str; 2] = ["chromewebstore.google.com", "chrome.google.com"];
/// The host of the pages of Edge Add-ons.
const EDGE_HOST: &str = "microsoftedge.microsoft.com";
/// Other stores of extensions, recognised to say that they are not fetched.
const OTHER_STORES: [&str; 2] = ["addons.opera.com", "addons.mozilla.org"];

/// Microsoft's download network, where Edge Add-ons hands its packages out:
/// the only hosts a package is taken from over plain `http`.
pub const EDGE_DOWNLOAD_SUFFIX: &str = ".dl.delivery.mp.microsoft.com";
/// The host of that network that was seen with a valid certificate (for
/// `*.sf.tlu.dl.delivery.mp.microsoft.com`); the host the packages are
/// handed out at has none.
const EDGE_SECURE_HOST: &str = "msedgeextensions.sf.tlu.dl.delivery.mp.microsoft.com";

/// How the browser names itself to the stores.
const AGENT: &str = "Velocity-Browser";
/// How long fetching a package may take, each attempt.
pub const PACKAGE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long Edge's update service may take to say where a package is.
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest answer of the update service read.
const MAX_UPDATE_CHECK_BYTES: usize = 64 * 1024;

/// Reads what the user pasted: the identifier of an extension, or the
/// address of its page in the Chrome Web Store or Edge Add-ons.
pub fn parse_reference(text: &str) -> Result<Reference, ReferenceError> {
    let text = text.trim();
    if is_valid_id(text) {
        return Ok(Reference {
            id: text.to_string(),
            store: None,
        });
    }
    page_reference(text)
}

/// The extension the address of a store's page names (not an identifier
/// alone: that is no page).
fn page_reference(text: &str) -> Result<Reference, ReferenceError> {
    if text.len() > 2048 || text.contains(char::is_whitespace) {
        return Err(ReferenceError::NotAReference);
    }
    let url = url::Url::parse(text).map_err(|_| ReferenceError::NotAReference)?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if OTHER_STORES.contains(&host.as_str()) {
        return Err(ReferenceError::OtherStore);
    }
    let store = if CHROME_HOSTS.contains(&host.as_str()) {
        Store::ChromeWebStore
    } else if host == EDGE_HOST && is_edge_detail_path(url.path()) {
        // ".../addons/detail/<name>/<id>" or ".../<locale>/addons/detail/<name>/<id>":
        // the pages of extensions; the site's other pages name none.
        Store::EdgeAddons
    } else {
        return Err(ReferenceError::NotAReference);
    };
    if url.scheme() != "https" {
        return Err(ReferenceError::NotAReference);
    }
    // ".../detail/<name>/<id>" or ".../detail/<id>": the identifier is the
    // last part of the path that is one.
    url.path_segments()
        .into_iter()
        .flatten()
        .rev()
        .find(|segment| is_valid_id(segment))
        .map(|id| Reference {
            id: id.to_string(),
            store: Some(store),
        })
        .ok_or(ReferenceError::NotAReference)
}

/// Whether `path` on `microsoftedge.microsoft.com` is an extension detail page,
/// with or without a leading locale segment such as `/ru-ru/addons/detail/...`.
fn is_edge_detail_path(path: &str) -> bool {
    const DETAIL_PREFIX: &str = "addons/detail/";
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    if rest
        .get(..DETAIL_PREFIX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(DETAIL_PREFIX))
    {
        return true;
    }
    let Some((locale, tail)) = rest.split_once('/') else {
        return false;
    };
    let valid_locale = (2..=12).contains(&locale.len())
        && locale.bytes().take(2).all(|b| b.is_ascii_alphabetic())
        && locale
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid_locale
        && tail
            .get(..DETAIL_PREFIX.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(DETAIL_PREFIX))
}

/// The engine's version as a store is told it ("157.0.4341.60"), or
/// `fallback` if the engine does not say or says something that is not
/// one.
fn version_or<'a>(engine_version: Option<&'a str>, fallback: &'a str) -> &'a str {
    engine_version
        .filter(|version| {
            !version.is_empty()
                && version.len() <= 32
                && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
        .unwrap_or(fallback)
}

/// Where the Chrome Web Store hands out the package of the extension `id`,
/// for an engine of the given Chromium version. The store answers with a
/// redirect to the package, or with nothing if it has none for that
/// engine.
pub fn chrome_package_address(id: &str, engine_version: Option<&str>) -> url::Url {
    // A version the store accepts as recent, if the engine does not say.
    let version = version_or(engine_version, "140.0.0.0");
    let mut address = url::Url::parse("https://clients2.google.com/service/update2/crx")
        .expect("a fixed address");
    address
        .query_pairs_mut()
        .append_pair("response", "redirect")
        .append_pair("prodversion", version)
        .append_pair("acceptformat", "crx3")
        .append_pair("x", &format!("id={id}&installsource=ondemand&uc"));
    address
}

/// Where the Chrome Web Store answers over `https` whether an update of the
/// extension `id` is available (`response=updatecheck`), without downloading
/// the `.crx` package when up-to-date.
pub fn chrome_update_check(
    id: &str,
    current_version: Option<&str>,
    engine_version: Option<&str>,
) -> url::Url {
    let version = version_or(engine_version, "140.0.0.0");
    let installed = version_or(current_version, "0.0.0.0");
    let mut address = url::Url::parse("https://clients2.google.com/service/update2/crx")
        .expect("a fixed address");
    address
        .query_pairs_mut()
        .append_pair("response", "updatecheck")
        .append_pair("prodversion", version)
        .append_pair("acceptformat", "crx3")
        .append_pair(
            "x",
            &format!("id={id}&v={installed}&installsource=ondemand&uc"),
        );
    address
}

/// Where Edge's update service says, over `https`, where the package of the
/// extension `id` is, which version it is and what its SHA-256 is. The
/// query is the one seen answered: without `v=0.0.0.0` (a version older
/// than any) the service answered with an error.
pub fn edge_update_check(id: &str, engine_version: Option<&str>) -> url::Url {
    // The version of Edge an answer was seen for, if the engine does not say.
    let version = version_or(engine_version, "142.0.3595.53");
    let mut address = url::Url::parse("https://edge.microsoft.com/extensionwebstorebase/v1/crx")
        .expect("a fixed address");
    address
        .query_pairs_mut()
        .append_pair("response", "updatecheck")
        .append_pair("prod", "chromiumcrx")
        .append_pair("prodversion", version)
        .append_pair("x", &format!("id={id}&v=0.0.0.0&uc"));
    address
}

/// The package of an extension of Edge Add-ons, as its update service
/// describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgePackage {
    /// Where Microsoft hands it out: plain `http`, on its download network.
    pub codebase: url::Url,
    pub version: String,
    pub sha256: [u8; 32],
}

impl EdgePackage {
    /// The same file over `https`, on the host of the download network that
    /// has a certificate.
    pub fn secure_codebase(&self) -> url::Url {
        let mut url = self.codebase.clone();
        // Both are special schemes and the host is a name: neither fails.
        let _ = url.set_scheme("https");
        let _ = url.set_host(Some(EDGE_SECURE_HOST));
        url
    }
}

/// Why an answer of the update service gives no package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UpdateCheckError {
    /// The store has no such extension, or none for this engine.
    #[error("the store has no such extension for this browser")]
    NotInStore,
    #[error("the store's answer is not one the browser takes: {0}")]
    BadAnswer(&'static str),
}

/// Is `url` an address a package of Edge Add-ons may be taken from: on
/// Microsoft's download network, by name, with nothing else in it?
fn on_edge_download_network(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(url.host(), Some(url::Host::Domain(host))
            if host.len() > EDGE_DOWNLOAD_SUFFIX.len() && host.ends_with(EDGE_DOWNLOAD_SUFFIX))
}

/// The package of an extension of Chrome Web Store, as its update service
/// describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromePackage {
    pub codebase: url::Url,
    pub version: String,
    pub sha256: Option<[u8; 32]>,
}

/// Answer of the Chrome Web Store `response=updatecheck` service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChromeUpdate {
    UpToDate,
    Available(ChromePackage),
}

fn parse_extension_version(version: &str) -> Option<[u64; 4]> {
    if version.is_empty() {
        return None;
    }
    let mut out = [0u64; 4];
    for (count, part) in version.split('.').enumerate() {
        if count == 4
            || part.is_empty()
            || part.len() > 10
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        out[count] = part.parse::<u64>().ok()?;
    }
    Some(out)
}

fn is_valid_extension_version(version: &str) -> bool {
    parse_extension_version(version).is_some()
}

/// True when `candidate` is strictly newer than `current` (comparing up to
/// 4 numeric dot-separated components, trailing zeros padded).
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (
        parse_extension_version(candidate),
        parse_extension_version(current),
    ) {
        (Some(cand), Some(cur)) => cand > cur,
        _ => false,
    }
}

fn extract_app_updatecheck(
    answer: &[u8],
    id: &str,
) -> Result<Vec<(String, String)>, UpdateCheckError> {
    use UpdateCheckError::{BadAnswer, NotInStore};
    let text = std::str::from_utf8(answer).map_err(|_| BadAnswer("it is not text"))?;
    let mut app_ok: Option<bool> = None;
    let mut check: Option<Vec<(String, String)>> = None;
    let mut inside = false;
    for tag in xml_tags(text).map_err(BadAnswer)? {
        match tag {
            XmlTag::Start {
                name,
                attributes,
                closed,
            } if local_name(&name) == "app" => {
                inside = false;
                if attribute(&attributes, "appid") == Some(id) {
                    if app_ok.is_some() {
                        return Err(BadAnswer("it names the extension twice"));
                    }
                    app_ok = Some(attribute(&attributes, "status") == Some("ok"));
                    inside = !closed;
                }
            }
            XmlTag::Start {
                name, attributes, ..
            } if inside && local_name(&name) == "updatecheck" => {
                check.get_or_insert(attributes);
            }
            XmlTag::End { name } if local_name(&name) == "app" => inside = false,
            _ => {}
        }
    }
    let ok = app_ok.ok_or(BadAnswer("it is not about the extension asked for"))?;
    if !ok {
        return Err(NotInStore);
    }
    check.ok_or(BadAnswer("it names no package"))
}

/// Reads the answer of the Chrome Web Store `response=updatecheck` service
/// about the extension `id`.
pub fn parse_chrome_update_check(
    answer: &[u8],
    id: &str,
) -> Result<ChromeUpdate, UpdateCheckError> {
    use UpdateCheckError::{BadAnswer, NotInStore};
    let check = extract_app_updatecheck(answer, id)?;
    match attribute(&check, "status") {
        Some("noupdate") => return Ok(ChromeUpdate::UpToDate),
        Some("ok") => {}
        _ => return Err(NotInStore),
    }
    let codebase = attribute(&check, "codebase")
        .and_then(|codebase| url::Url::parse(codebase).ok())
        .ok_or(BadAnswer("it gives no address"))?;
    if codebase.scheme() != "https"
        || !codebase.username().is_empty()
        || codebase.password().is_some()
        || codebase.host_str().is_none()
    {
        return Err(BadAnswer("the address is not a safe https URL"));
    }
    let version = attribute(&check, "version")
        .filter(|version| is_valid_extension_version(version))
        .ok_or(BadAnswer("it gives no version"))?
        .to_string();
    let sha256 = match attribute(&check, "hash_sha256") {
        Some(raw) => Some(hex_sha256(raw).ok_or(BadAnswer("it gives a bad checksum"))?),
        None => None,
    };
    Ok(ChromeUpdate::Available(ChromePackage {
        codebase,
        version,
        sha256,
    }))
}

/// Reads the answer of Edge's update service about the extension `id`.
/// Only what the answer says about that extension counts, and only if both
/// it and its package are "ok"; the address must be on Microsoft's download
/// network, and the SHA-256 must be there.
pub fn parse_update_check(answer: &[u8], id: &str) -> Result<EdgePackage, UpdateCheckError> {
    use UpdateCheckError::{BadAnswer, NotInStore};
    let check = extract_app_updatecheck(answer, id)?;
    if attribute(&check, "status") != Some("ok") {
        return Err(NotInStore);
    }
    let codebase = attribute(&check, "codebase")
        .and_then(|codebase| url::Url::parse(codebase).ok())
        .ok_or(BadAnswer("it gives no address"))?;
    if !on_edge_download_network(&codebase) {
        return Err(BadAnswer(
            "the address is not on Microsoft's download network",
        ));
    }
    let version = attribute(&check, "version")
        .filter(|version| is_valid_extension_version(version))
        .ok_or(BadAnswer("it gives no version"))?
        .to_string();
    let sha256 = attribute(&check, "hash_sha256")
        .and_then(hex_sha256)
        .ok_or(BadAnswer("it gives no checksum"))?;
    Ok(EdgePackage {
        codebase,
        version,
        sha256,
    })
}

/// A SHA-256 written as 64 hexadecimal digits, of either case.
fn hex_sha256(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hash = [0u8; 32];
    for (index, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(hash)
}

// ---- XML, as much of it as an answer of the update service needs ----------

/// The start or the end of an element. Text between tags is of no interest.
#[derive(Debug, PartialEq, Eq)]
enum XmlTag {
    Start {
        name: String,
        /// Names and values, references in the values resolved.
        attributes: Vec<(String, String)>,
        /// `<name ... />`: nothing inside.
        closed: bool,
    },
    End {
        name: String,
    },
}

/// The name of an element without the prefix of its namespace.
fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn attribute<'a>(attributes: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// The tags of an XML text. A document type (which could define entities)
/// and CDATA sections are refused: an answer of the update service has
/// neither.
fn xml_tags(text: &str) -> Result<Vec<XmlTag>, &'static str> {
    let is_space = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    let is_name = |c: char| !is_space(c) && !matches!(c, '<' | '>' | '/' | '=' | '"' | '\'');
    let mut tags = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        if let Some(after) = rest.strip_prefix('?') {
            let end = after.find("?>").ok_or("a declaration does not end")?;
            rest = &after[end + 2..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("!--") {
            let end = after.find("-->").ok_or("a comment does not end")?;
            rest = &after[end + 3..];
            continue;
        }
        if rest.starts_with('!') {
            return Err("it holds a document type or a CDATA section");
        }
        if let Some(after) = rest.strip_prefix('/') {
            let end = after.find('>').ok_or("a tag does not end")?;
            let name = after[..end].trim_matches(is_space);
            if name.is_empty() || !name.chars().all(is_name) {
                return Err("a tag has no name");
            }
            tags.push(XmlTag::End { name: name.into() });
            rest = &after[end + 1..];
            continue;
        }
        let name_end = rest.find(|c: char| !is_name(c)).unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name.is_empty() {
            return Err("a tag has no name");
        }
        rest = &rest[name_end..];
        let mut attributes = Vec::new();
        let closed = loop {
            rest = rest.trim_start_matches(is_space);
            if let Some(after) = rest.strip_prefix("/>") {
                rest = after;
                break true;
            }
            if let Some(after) = rest.strip_prefix('>') {
                rest = after;
                break false;
            }
            let key_end = rest.find(|c: char| !is_name(c)).unwrap_or(rest.len());
            let key = &rest[..key_end];
            if key.is_empty() {
                return Err("a tag does not end");
            }
            rest = rest[key_end..].trim_start_matches(is_space);
            rest = rest
                .strip_prefix('=')
                .ok_or("an attribute has no value")?
                .trim_start_matches(is_space);
            let quote = rest
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\''))
                .ok_or("a value is not quoted")?;
            rest = &rest[1..];
            let value_end = rest.find(quote).ok_or("a value does not end")?;
            let raw = &rest[..value_end];
            if raw.contains('<') {
                return Err("a value holds a '<'");
            }
            attributes.push((key.to_string(), unescape(raw)?));
            rest = &rest[value_end + 1..];
        };
        tags.push(XmlTag::Start {
            name: name.into(),
            attributes,
            closed,
        });
    }
    Ok(tags)
}

/// An attribute's value with its references resolved: the five XML names
/// ("&amp;" in the address of a package) and numeric ones.
fn unescape(raw: &str) -> Result<String, &'static str> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let end = rest.find(';').ok_or("a reference does not end")?;
        let name = &rest[..end];
        let resolved = match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = name.strip_prefix("#x") {
                    (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                        .then(|| u32::from_str_radix(hex, 16).ok())
                        .flatten()
                } else if let Some(decimal) = name.strip_prefix('#') {
                    (!decimal.is_empty() && decimal.bytes().all(|b| b.is_ascii_digit()))
                        .then(|| decimal.parse::<u32>().ok())
                        .flatten()
                } else {
                    None
                };
                code.and_then(char::from_u32)
                    .ok_or("a reference to nothing known")?
            }
        };
        out.push(resolved);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

// ---- fetching -------------------------------------------------------------

/// A package as a store handed it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub bytes: Vec<u8>,
    /// The store it came from.
    pub store: Store,
    /// It came over plain `http` and is trusted for the SHA-256 the store
    /// named over `https` (and, like any package, for its signature).
    pub plain: bool,
}

/// Why a store's package could not be had.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("the store has no such extension for this browser")]
    NotInStore(Store),
    /// An identifier alone that neither store has.
    #[error("neither store has an extension of this identifier")]
    NotInAnyStore,
    #[error(transparent)]
    BadAnswer(UpdateCheckError),
    #[error(transparent)]
    Download(#[from] DownloadError),
}

impl FetchError {
    /// Stable code for the page, which has the words.
    pub fn code(&self) -> &'static str {
        match self {
            FetchError::NotInStore(Store::ChromeWebStore) => "extension_not_in_chrome_web_store",
            FetchError::NotInStore(Store::EdgeAddons) => "extension_not_in_edge_addons",
            FetchError::NotInAnyStore => "extension_not_in_stores",
            FetchError::BadAnswer(_) => "extension_store_answer",
            FetchError::Download(err) => err.code(),
        }
    }
}

/// Fetches the package of `reference` from the store it names. An
/// identifier alone is asked of the Chrome Web Store first, and of Edge
/// Add-ons if the Chrome Web Store has no such extension; [`Fetched::store`]
/// says where it was found. Nothing here judges the package: that is for
/// the caller, which must have it proven to be `reference.id`.
pub async fn fetch(
    fetcher: &Fetcher,
    reference: &Reference,
    engine_version: Option<&str>,
) -> Result<Fetched, FetchError> {
    match reference.store {
        Some(Store::ChromeWebStore) => fetch_chrome(fetcher, &reference.id, engine_version).await,
        Some(Store::EdgeAddons) => fetch_edge(fetcher, &reference.id, engine_version).await,
        None => match fetch_chrome(fetcher, &reference.id, engine_version).await {
            Err(FetchError::NotInStore(_)) => {
                match fetch_edge(fetcher, &reference.id, engine_version).await {
                    Err(FetchError::NotInStore(_)) => Err(FetchError::NotInAnyStore),
                    other => other,
                }
            }
            other => other,
        },
    }
}

/// Checks the Chrome Web Store for an update to `id` via lightweight XML
/// `response=updatecheck`, avoiding a full `.crx` download when up-to-date.
pub async fn check_chrome_update(
    fetcher: &Fetcher,
    id: &str,
    current_version: Option<&str>,
    engine_version: Option<&str>,
) -> Result<ChromeUpdate, FetchError> {
    let check = chrome_update_check(id, current_version, engine_version);
    let answer = match fetcher
        .get(&check, AGENT, MAX_UPDATE_CHECK_BYTES, UPDATE_CHECK_TIMEOUT)
        .await
    {
        Ok(answer) => answer,
        Err(DownloadError::Status(204 | 404)) => {
            return Err(FetchError::NotInStore(Store::ChromeWebStore))
        }
        Err(err) => return Err(err.into()),
    };
    let parsed = parse_chrome_update_check(&answer, id).map_err(|err| match err {
        UpdateCheckError::NotInStore => FetchError::NotInStore(Store::ChromeWebStore),
        bad => FetchError::BadAnswer(bad),
    })?;
    Ok(match (parsed, current_version) {
        (ChromeUpdate::Available(pkg), Some(current))
            if !is_newer_version(&pkg.version, current) =>
        {
            ChromeUpdate::UpToDate
        }
        (other, _) => other,
    })
}

async fn fetch_chrome(
    fetcher: &Fetcher,
    id: &str,
    engine_version: Option<&str>,
) -> Result<Fetched, FetchError> {
    let address = chrome_package_address(id, engine_version);
    match fetcher
        .get(&address, AGENT, MAX_PACKAGE_BYTES as usize, PACKAGE_TIMEOUT)
        .await
    {
        Ok(bytes) => Ok(Fetched {
            bytes,
            store: Store::ChromeWebStore,
            plain: false,
        }),
        // The store answers "no content" when it has no package of that
        // identifier for this engine.
        Err(DownloadError::Status(204 | 404)) => Err(FetchError::NotInStore(Store::ChromeWebStore)),
        Err(err) => Err(err.into()),
    }
}

async fn fetch_edge(
    fetcher: &Fetcher,
    id: &str,
    engine_version: Option<&str>,
) -> Result<Fetched, FetchError> {
    let check = edge_update_check(id, engine_version);
    let answer = match fetcher
        .get(&check, AGENT, MAX_UPDATE_CHECK_BYTES, UPDATE_CHECK_TIMEOUT)
        .await
    {
        Ok(answer) => answer,
        Err(DownloadError::Status(204 | 404)) => {
            return Err(FetchError::NotInStore(Store::EdgeAddons))
        }
        Err(err) => return Err(err.into()),
    };
    let package = parse_update_check(&answer, id).map_err(|err| match err {
        UpdateCheckError::NotInStore => FetchError::NotInStore(Store::EdgeAddons),
        bad => FetchError::BadAnswer(bad),
    })?;
    let limit = MAX_PACKAGE_BYTES as usize;
    // The same file where it can be had over https; checked against the
    // hash all the same.
    let secure = Pin {
        sha256: package.sha256,
        plain_host_suffix: None,
    };
    match fetcher
        .get_pinned(
            &package.secure_codebase(),
            AGENT,
            limit,
            PACKAGE_TIMEOUT,
            &secure,
        )
        .await
    {
        Ok(fetched) => {
            return Ok(Fetched {
                bytes: fetched.body,
                store: Store::EdgeAddons,
                plain: fetched.plain,
            })
        }
        Err(err) => tracing::info!(
            code = err.code(),
            "the package is not to be had over https; taking it over http by its checksum"
        ),
    }
    let plain = Pin {
        sha256: package.sha256,
        plain_host_suffix: Some(EDGE_DOWNLOAD_SUFFIX),
    };
    let fetched = fetcher
        .get_pinned(&package.codebase, AGENT, limit, PACKAGE_TIMEOUT, &plain)
        .await?;
    Ok(Fetched {
        bytes: fetched.body,
        store: Store::EdgeAddons,
        plain: fetched.plain,
    })
}

// ---- what a page of a store starts ----------------------------------------

/// A download that is the package of an extension from a store, as the
/// stores' pages start one when the user asks for an extension. Such a
/// download is not saved as a file: the browser installs the extension the
/// way it always does, fetching the package itself and showing what it asks
/// for. The identifier is told when the download says which extension it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePackage {
    pub id: Option<String>,
    pub store: Store,
}

/// Recognises the download of a package from a store: `url` is where it
/// comes from, `file_name` the name it would be saved under and `page_url`
/// the page that started it. Packages are handed out at the address of
/// [`chrome_package_address`] and at the addresses it redirects to, and at
/// Edge's own address for them; a `.crx` that a page of a store starts is
/// one too. Microsoft's download network serves all sorts of files, so a
/// file from it counts only when a page of Edge Add-ons started it.
/// Anything else is an ordinary file.
fn has_crx_extension(name: &str) -> bool {
    name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".crx")
}

pub fn store_package(url: &str, file_name: &str, page_url: &str) -> Option<StorePackage> {
    let address = url::Url::parse(url).ok()?;
    let host = address.host_str().unwrap_or("").to_ascii_lowercase();
    let https = address.scheme() == "https";
    let path = address.path();
    let page = page_reference(page_url).ok();
    let page_store = page.as_ref().and_then(|page| page.store);
    let crx_name = has_crx_extension(file_name);
    let store = if https
        && ((host == "clients2.google.com" && path.starts_with("/service/update2/crx"))
            || (host == "clients2.googleusercontent.com" && path.starts_with("/crx/")))
    {
        Store::ChromeWebStore
    } else if (https
        && host == "edge.microsoft.com"
        && path.starts_with("/extensionwebstorebase/v1/crx"))
        || (page_store == Some(Store::EdgeAddons)
            && on_edge_download_network(&address)
            && path.starts_with("/filestreamingservice/files/"))
    {
        // Edge's own address for packages, and the address on Microsoft's
        // download network it redirects to.
        Store::EdgeAddons
    } else if crx_name {
        page_store?
    } else {
        return None;
    };
    // "x=id%3D<id>%26installsource..." in the address of the package.
    let asked = address
        .query_pairs()
        .filter(|(key, _)| key == "x")
        .find_map(|(_, value)| {
            url::form_urlencoded::parse(value.as_bytes())
                .find(|(key, id)| key == "id" && is_valid_id(id))
                .map(|(_, id)| id.into_owned())
        });
    // "<ID>_1_12_10_0.crx", the name the Chrome Web Store gives a package.
    let named = || {
        let name = address
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|segment| has_crx_extension(segment))
            .unwrap_or(file_name);
        let id = name
            .split(['_', '.'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        is_valid_id(&id).then_some(id)
    };
    // The page that asked, if it is a page of the same store.
    let paged = page
        .filter(|page| page.store == Some(store))
        .map(|page| page.id);
    Some(StorePackage {
        id: asked.or_else(named).or(paged),
        store,
    })
}

/// The pages about an extension a person can open from its details, as
/// the extension itself and its install say them - never made up: its own
/// site (`homepage_url` of its manifest, web addresses only), and its page
/// in the store it came from - recorded when it was fetched from there, or
/// the store its manifest updates from, for an extension whose identifier
/// its signature proves.
pub fn pages_of(
    id: &str,
    source: &str,
    verified: bool,
    manifest: Option<&serde_json::Value>,
) -> (Option<String>, Option<String>) {
    let homepage = manifest
        .and_then(|manifest| manifest.get("homepage_url"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| url.len() <= 2048)
        .and_then(|url| url::Url::parse(url).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .map(|url| url.to_string());
    let store = match source {
        "chrome_web_store" => Some(Store::ChromeWebStore),
        "edge_addons" => Some(Store::EdgeAddons),
        _ if verified => manifest
            .and_then(|manifest| manifest.get("update_url"))
            .and_then(serde_json::Value::as_str)
            .and_then(|url| url::Url::parse(url.trim()).ok())
            .filter(|url| url.scheme() == "https")
            .and_then(|url| match url.host_str() {
                Some("clients2.google.com") => Some(Store::ChromeWebStore),
                Some("edge.microsoft.com") => Some(Store::EdgeAddons),
                _ => None,
            }),
        _ => None,
    };
    let store = store
        .filter(|_| super::id::is_valid_id(id))
        .map(|store| match store {
            Store::ChromeWebStore => format!("https://chromewebstore.google.com/detail/{id}"),
            Store::EdgeAddons => format!("https://microsoftedge.microsoft.com/addons/detail/{id}"),
        });
    (homepage, store)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_extension_s_pages_are_those_it_and_its_store_name() {
        use super::pages_of;
        use serde_json::json;
        let id = "nngceckbapebfimnlniiiahkandclblb";
        let manifest = json!({ "homepage_url": "https://bitwarden.com/" });
        assert_eq!(
            pages_of(id, "chrome_web_store", true, Some(&manifest)),
            (
                Some("https://bitwarden.com/".into()),
                Some(format!("https://chromewebstore.google.com/detail/{id}"))
            )
        );
        assert_eq!(
            pages_of(id, "edge_addons", true, None).1,
            Some(format!(
                "https://microsoftedge.microsoft.com/addons/detail/{id}"
            ))
        );
        let updates = json!({ "update_url": "https://clients2.google.com/service/update2/crx" });
        assert!(pages_of(id, "", true, Some(&updates)).1.is_some());
        assert_eq!(pages_of(id, "", false, Some(&updates)), (None, None));
        assert_eq!(pages_of(id, "", true, None), (None, None));
        for bad in [
            "javascript:alert(1)",
            "file:///C:/x",
            "chrome://settings",
            "not a url",
        ] {
            assert_eq!(
                pages_of(id, "", true, Some(&json!({ "homepage_url": bad }))).0,
                None,
                "{bad}"
            );
        }
        assert_eq!(
            pages_of("not-an-id", "chrome_web_store", true, None).1,
            None
        );
    }

    use super::*;

    const ID: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";
    /// uBlock Origin in Edge Add-ons: an identifier of its own there.
    const EDGE_ID: &str = "odfafepnkmbhccpbejgmiehpchacaeak";

    #[test]
    fn references() {
        let chrome = |id: &str| Reference {
            id: id.into(),
            store: Some(Store::ChromeWebStore),
        };
        let edge = |id: &str| Reference {
            id: id.into(),
            store: Some(Store::EdgeAddons),
        };
        for (text, expected) in [
            (ID.to_string(), Reference { id: ID.into(), store: None }),
            (format!("  {ID}\n"), Reference { id: ID.into(), store: None }),
            (format!("https://chromewebstore.google.com/detail/ublock-origin-lite/{ID}"), chrome(ID)),
            (format!("https://chromewebstore.google.com/detail/ublock-origin-lite/{ID}?hl=ru&utm_source=x#reviews"), chrome(ID)),
            (format!("https://chromewebstore.google.com/detail/{ID}"), chrome(ID)),
            (format!("https://chrome.google.com/webstore/detail/some-name/{ID}/reviews"), chrome(ID)),
            (format!("https://CHROMEWEBSTORE.google.com/detail/x/{ID}"), chrome(ID)),
            (format!("https://microsoftedge.microsoft.com/addons/detail/ublock-origin/{EDGE_ID}"), edge(EDGE_ID)),
            (format!("https://microsoftedge.microsoft.com/addons/detail/ublock-origin/{EDGE_ID}?hl=ru-RU"), edge(EDGE_ID)),
            (format!("https://microsoftedge.microsoft.com/addons/detail/{EDGE_ID}"), edge(EDGE_ID)),
            (format!("https://microsoftedge.microsoft.com/ru-ru/addons/detail/ublock-origin/{EDGE_ID}"), edge(EDGE_ID)),
            (format!("https://microsoftedge.microsoft.com/en-US/addons/detail/bitwarden/{EDGE_ID}"), edge(EDGE_ID)),
        ] {
            assert_eq!(parse_reference(&text), Ok(expected), "{text}");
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
            // Edge Add-ons: its pages of extensions only, over https only.
            &format!("http://microsoftedge.microsoft.com/addons/detail/x/{EDGE_ID}"),
            &format!("https://microsoftedge.microsoft.com/addons/search/{EDGE_ID}"),
            &format!("https://microsoftedge.microsoft.com/{EDGE_ID}"),
            "https://microsoftedge.microsoft.com/addons/detail/ublock-origin",
            &format!("https://microsoftedge.microsoft.com.evil.example/addons/detail/x/{EDGE_ID}"),
            &format!("https://edge.microsoft.com/addons/detail/x/{EDGE_ID}"),
        ] {
            assert_eq!(
                parse_reference(text),
                Err(ReferenceError::NotAReference),
                "{text}"
            );
        }
        for text in [
            "https://addons.opera.com/ru/extensions/details/ublock/",
            "https://addons.mozilla.org/ru/firefox/addon/ublock-origin/",
        ] {
            assert_eq!(
                parse_reference(text),
                Err(ReferenceError::OtherStore),
                "{text}"
            );
        }
        assert_eq!(ReferenceError::OtherStore.code(), "extension_other_store");
        // How a store is recorded, and read back.
        for store in [Store::ChromeWebStore, Store::EdgeAddons] {
            assert_eq!(Store::from_source(store.source()), Some(store));
        }
        assert_eq!(Store::EdgeAddons.source(), "edge_addons");
        assert_eq!(Store::from_source(""), None);
    }

    #[test]
    fn the_address_of_a_package() {
        let address = chrome_package_address(ID, Some("157.0.4341.60"));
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
            assert!(chrome_package_address(ID, odd)
                .as_str()
                .contains("prodversion=140.0.0.0&"));
        }
    }

    #[test]
    fn the_update_check_of_edge_is_the_query_seen_answered() {
        assert_eq!(
            edge_update_check(EDGE_ID, Some("142.0.3595.53")).as_str(),
            "https://edge.microsoft.com/extensionwebstorebase/v1/crx?response=updatecheck&prod=chromiumcrx&prodversion=142.0.3595.53&x=id%3Dodfafepnkmbhccpbejgmiehpchacaeak%26v%3D0.0.0.0%26uc"
        );
        for odd in [None, Some("142&x=evil")] {
            assert!(edge_update_check(EDGE_ID, odd)
                .as_str()
                .contains("prodversion=142.0.3595.53&"));
        }
    }

    #[test]
    fn chrome_update_check_xml_and_version_comparison() {
        let url = chrome_update_check(ID, Some("1.2.3"), Some("158.0.7.0"));
        assert_eq!(url.host_str(), Some("clients2.google.com"));
        assert!(url.as_str().contains("response=updatecheck"));
        assert!(url.as_str().contains("prodversion=158.0.7.0"));
        assert!(url.as_str().contains("v%3D1.2.3"));

        let up_to_date = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><gupdate xmlns="http://www.google.com/update2/response" protocol="2.0"><app appid="{ID}" status="ok"><updatecheck status="noupdate"/></app></gupdate>"#
        );
        assert_eq!(
            parse_chrome_update_check(up_to_date.as_bytes(), ID).unwrap(),
            ChromeUpdate::UpToDate
        );

        let available = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><gupdate xmlns="http://www.google.com/update2/response" protocol="2.0"><app appid="{ID}" status="ok"><updatecheck status="ok" codebase="https://clients2.googleusercontent.com/crx/blobs/abc?a=1&amp;b=2" version="1.10.0" hash_sha256="{}"/></app></gupdate>"#,
            "a".repeat(64)
        );
        assert_eq!(
            parse_chrome_update_check(available.as_bytes(), ID).unwrap(),
            ChromeUpdate::Available(ChromePackage {
                codebase: url::Url::parse(
                    "https://clients2.googleusercontent.com/crx/blobs/abc?a=1&b=2"
                )
                .unwrap(),
                version: "1.10.0".into(),
                sha256: Some([0xAA; 32]),
            })
        );

        // Plain HTTP codebase is refused for Chrome Web Store.
        let insecure = available.replace("https://", "http://");
        assert!(matches!(
            parse_chrome_update_check(insecure.as_bytes(), ID),
            Err(UpdateCheckError::BadAnswer(_))
        ));

        assert!(is_newer_version("1.10.0", "1.2.0"));
        assert!(is_newer_version("2.0", "1.9.9.9"));
        assert!(!is_newer_version("1.2.0.0", "1.2"));
        assert!(!is_newer_version("1.1.9", "1.2.0"));
        assert!(!is_newer_version("bad", "1.2.0"));
    }

    /// The answer of Edge's update service, as it was seen for uBlock Origin.
    const ANSWER: &str = r#"<?xml version="1.0" encoding="utf-8"?><gupdate xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema" server="prod" protocol="2.0" xmlns="http://www.google.com/update2/response"><daystart elapsed_days="2889" elapsed_seconds="81537" /><app appid="odfafepnkmbhccpbejgmiehpchacaeak" status="ok"><updatecheck status="ok" codebase="http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/e7b68c5f-5276-49e4-8983-8d9300c75c54?P1=1796583651&amp;P2=404&amp;P3=2&amp;P4=SFZfKUPTM0ooC3LmmCXXiShLvPmQaqXWxcAIcpEkT761biYNgVxEvO%2bmWgSek23Gx%2bf50SLKZZqZLvm1jHLztw%3d%3d" version="2026.1126.77.2" hash_sha256="307E647B8095EFF4035714172A1A697842BBF36B07C807376BA7D4A8E60840F7" /></app></gupdate>"#;

    #[test]
    fn the_answer_of_edge_names_the_package_and_its_checksum() {
        let package = parse_update_check(ANSWER.as_bytes(), EDGE_ID).unwrap();
        // "&amp;" is "&"; the escapes of the signed address stay as they are.
        assert_eq!(
            package.codebase.as_str(),
            "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/e7b68c5f-5276-49e4-8983-8d9300c75c54?P1=1796583651&P2=404&P3=2&P4=SFZfKUPTM0ooC3LmmCXXiShLvPmQaqXWxcAIcpEkT761biYNgVxEvO%2bmWgSek23Gx%2bf50SLKZZqZLvm1jHLztw%3d%3d"
        );
        assert_eq!(package.version, "2026.1126.77.2");
        assert_eq!(package.sha256[..4], [0x30, 0x7E, 0x64, 0x7B]);
        assert_eq!(package.sha256[31], 0xF7);
        assert_eq!(
            package.secure_codebase().as_str(),
            "https://msedgeextensions.sf.tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/e7b68c5f-5276-49e4-8983-8d9300c75c54?P1=1796583651&P2=404&P3=2&P4=SFZfKUPTM0ooC3LmmCXXiShLvPmQaqXWxcAIcpEkT761biYNgVxEvO%2bmWgSek23Gx%2bf50SLKZZqZLvm1jHLztw%3d%3d"
        );
        // Single quotes, spaces, a prefixed namespace, a comment, other
        // extensions before it: the same reading.
        let varied = format!(
            "<!-- x --><r:gupdate xmlns:r='u'><r:app appid='{ID}' status='ok'><r:updatecheck status='ok' codebase='http://a.dl.delivery.mp.microsoft.com/f' version='1' hash_sha256='{}'/></r:app>\n<r:app appid = '{EDGE_ID}' status = 'ok' >\n <r:updatecheck status='ok' codebase='http://b.dl.delivery.mp.microsoft.com/f?a=1&#38;b=2' version='9.1' hash_sha256='{}' />\n</r:app></r:gupdate>",
            "a".repeat(64),
            "b".repeat(64)
        );
        let package = parse_update_check(varied.as_bytes(), EDGE_ID).unwrap();
        assert_eq!(
            package.codebase.as_str(),
            "http://b.dl.delivery.mp.microsoft.com/f?a=1&b=2"
        );
        assert_eq!(package.sha256, [0xBB; 32]);
        assert_eq!(package.version, "9.1");
    }

    #[test]
    fn an_answer_that_is_not_about_the_package_asked_for_gives_none() {
        use UpdateCheckError::{BadAnswer, NotInStore};
        let with = |from: &str, to: &str| ANSWER.replacen(from, to, 1);
        // About another extension.
        assert!(matches!(
            parse_update_check(ANSWER.as_bytes(), ID),
            Err(BadAnswer(_))
        ));
        // The store has none, or none for this browser.
        for answer in [
            with(
                r#"appid="odfafepnkmbhccpbejgmiehpchacaeak" status="ok""#,
                r#"appid="odfafepnkmbhccpbejgmiehpchacaeak" status="error-unknownApplication""#,
            ),
            with(
                r#"updatecheck status="ok""#,
                r#"updatecheck status="noupdate""#,
            ),
            format!(
                r#"<gupdate><app appid="{EDGE_ID}" status="error-unknownApplication"/></gupdate>"#
            ),
        ] {
            assert_eq!(
                parse_update_check(answer.as_bytes(), EDGE_ID),
                Err(NotInStore),
                "{answer}"
            );
        }
        // What cannot be taken.
        for answer in [
            String::new(),
            "<html><body>Service unavailable</body></html>".to_string(),
            format!(r#"<gupdate><app appid="{EDGE_ID}" status="ok"></app></gupdate>"#),
            format!(
                r#"<gupdate><app appid="{EDGE_ID}" status="ok"/><updatecheck status="ok" codebase="http://a.dl.delivery.mp.microsoft.com/f" version="1" hash_sha256="{}"/></gupdate>"#,
                "a".repeat(64)
            ),
            ANSWER.replacen(
                "<app ",
                &format!(r#"<app appid="{EDGE_ID}" status="ok"></app><app "#),
                1,
            ),
            with(
                "hash_sha256=\"307E647B8095EFF4035714172A1A697842BBF36B07C807376BA7D4A8E60840F7\"",
                "",
            ),
            with(
                "307E647B8095EFF4035714172A1A697842BBF36B07C807376BA7D4A8E60840F7",
                "307E647B",
            ),
            with(
                "307E647B8095EFF4035714172A1A697842BBF36B07C807376BA7D4A8E60840F7",
                &"g".repeat(64),
            ),
            with(r#"version="2026.1126.77.2""#, r#"version="latest""#),
            with(
                "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
                "http://evil.example",
            ),
            with(
                "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
                "http://dl.delivery.mp.microsoft.com.evil.example",
            ),
            with(
                "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
                "http://user@msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
            ),
            with(
                "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
                "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com:8080",
            ),
            with(
                "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
                "file://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com",
            ),
            with("&amp;P2", "&nbsp;P2"),
            with("<?xml", "<!DOCTYPE x [<!ENTITY a 'b'>]><?xml"),
            with("status=\"ok\"", "status=ok"),
        ] {
            assert!(
                matches!(
                    parse_update_check(answer.as_bytes(), EDGE_ID),
                    Err(BadAnswer(_))
                ),
                "{answer}"
            );
        }
        assert!(matches!(
            parse_update_check(&[0xFF, 0xFE, b'<'], EDGE_ID),
            Err(BadAnswer(_))
        ));
    }

    #[test]
    fn packages_the_stores_hand_out_are_recognised() {
        const VOT: &str = "dnioaagdjgpcokckfpokpndoblenmfcg";
        let chrome = |id: Option<&str>| {
            Some(StorePackage {
                id: id.map(str::to_string),
                store: Store::ChromeWebStore,
            })
        };
        let edge = |id: Option<&str>| {
            Some(StorePackage {
                id: id.map(str::to_string),
                store: Store::EdgeAddons,
            })
        };
        let page = format!("https://chromewebstore.google.com/detail/vot/{VOT}");
        let edge_page =
            format!("https://microsoftedge.microsoft.com/addons/detail/ublock-origin/{EDGE_ID}");
        let asked = chrome_package_address(VOT, None);
        // The address of the package, and the one it redirects to.
        for (url, name) in [
            (asked.as_str().to_string(), "download.crx".to_string()),
            (
                format!("https://clients2.googleusercontent.com/crx/blobs/ARGaeZKH_S8uDHn-w8i/{}_1_12_10_0.crx", VOT.to_uppercase()),
                format!("{}_1_12_10_0.crx", VOT.to_uppercase()),
            ),
        ] {
            for from in ["", page.as_str(), "https://example.com/", edge_page.as_str()] {
                assert_eq!(store_package(&url, &name, from), chrome(Some(VOT)), "{url} from {from}");
            }
        }
        // A package without a name that tells: the page that asked for it.
        assert_eq!(
            store_package(
                "https://clients2.googleusercontent.com/crx/blobs/AbC/file.crx",
                "file.crx",
                &page
            ),
            chrome(Some(VOT))
        );
        for from in ["", edge_page.as_str()] {
            assert_eq!(
                store_package(
                    "https://clients2.googleusercontent.com/crx/blobs/AbC/file.crx",
                    "file.crx",
                    from
                ),
                chrome(None),
                "{from}"
            );
        }
        // A .crx started by a page of a store, wherever it comes from.
        assert_eq!(
            store_package(
                &format!("https://cdn.example/{ID}_42113.crx"),
                &format!("{ID}_42113.crx"),
                &page
            ),
            chrome(Some(ID))
        );
        assert_eq!(
            store_package("https://cdn.example/package.crx", "package.crx", &edge_page),
            edge(Some(EDGE_ID))
        );

        // Edge's own address for a package (its "Get" button), and where
        // that redirects to when a page of Edge Add-ons started it.
        let redirect = format!("https://edge.microsoft.com/extensionwebstorebase/v1/crx?response=redirect&prod=chromiumcrx&prodchannel=&x=id%3D{EDGE_ID}%26installsource%3Dondemand%26uc");
        for from in ["", edge_page.as_str(), "https://example.com/"] {
            assert_eq!(
                store_package(&redirect, "crx", from),
                edge(Some(EDGE_ID)),
                "{from}"
            );
        }
        assert_eq!(
            store_package(edge_update_check(EDGE_ID, None).as_str(), "crx", ""),
            edge(Some(EDGE_ID))
        );
        let cdn = "http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/e7b68c5f-5276-49e4-8983-8d9300c75c54?P1=1796583651&P2=404";
        assert_eq!(
            store_package(cdn, "e7b68c5f-5276-49e4-8983-8d9300c75c54", &edge_page),
            edge(Some(EDGE_ID))
        );
        assert_eq!(
            store_package(&cdn.replace("http://", "https://"), "x.crx", &edge_page),
            edge(Some(EDGE_ID))
        );

        // Ordinary files stay downloads.
        let (named_url, named_file) = (
            format!("https://example.com/{VOT}_1.crx"),
            format!("{VOT}_1.crx"),
        );
        for (url, name, from) in [
            ("https://example.com/setup.exe", "setup.exe", page.as_str()),
            ("https://example.com/setup.exe", "setup.exe", edge_page.as_str()),
            ("https://example.com/x.crx", "x.crx", "https://example.com/"),
            (named_url.as_str(), named_file.as_str(), ""),
            ("http://clients2.google.com/service/update2/crx?x=id%3Ddnioaagdjgpcokckfpokpndoblenmfcg", "a.crx", ""),
            ("https://clients2.google.com.evil.example/service/update2/crx", "a.crx", ""),
            ("https://clients2.google.com/other", "a.crx", ""),
            ("http://edge.microsoft.com/extensionwebstorebase/v1/crx?x=id%3Dodfafepnkmbhccpbejgmiehpchacaeak", "a", ""),
            ("https://edge.microsoft.com/other?x=id%3Dodfafepnkmbhccpbejgmiehpchacaeak", "a", ""),
            // Microsoft's download network serves Windows and much else.
            (cdn, "Windows11.iso", ""),
            (cdn, "Windows11.iso", page.as_str()),
            (cdn, "Windows11.iso", "https://www.microsoft.com/software-download/windows11"),
            ("http://msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com/other/file", "f", edge_page.as_str()),
            ("http://evil.example/filestreamingservice/files/x", "f", edge_page.as_str()),
            ("not an address", "a.crx", page.as_str()),
        ] {
            assert_eq!(store_package(url, name, from), None, "{url} from {from}");
        }
    }

    // ---- fetching from the stores, by their real names ------------------------

    use crate::{
        extensions::{
            crx::testkit::Signer,
            package::{
                testkit::{signed, MANIFEST},
                Package,
            },
        },
        proxy::{
            model::ProxyKind,
            testkit::{HttpOrigin, MockProxy, OriginBehavior, ProxyBehavior},
            upstream::{TlsSettings, Upstream},
        },
    };
    use std::{collections::HashMap, sync::Arc};

    const CHROME_HOST: &str = "clients2.google.com";
    const CHECK_HOST: &str = "edge.microsoft.com";
    const PLAIN_HOST: &str = "msedgeextensions.f.tlu.dl.delivery.mp.microsoft.com";

    fn sha256_hex(bytes: &[u8]) -> String {
        ring::digest::digest(&ring::digest::SHA256, bytes)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect()
    }

    fn answer(id: &str, package: &[u8]) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?><gupdate xmlns="http://www.google.com/update2/response" protocol="2.0"><app appid="{id}" status="ok"><updatecheck status="ok" codebase="http://{PLAIN_HOST}/filestreamingservice/files/e7b68c5f?P1=1796583651&amp;P2=404&amp;P4=SFZf%2bmWg%3d%3d" version="1.2.3" hash_sha256="{}" /></app></gupdate>"#,
            sha256_hex(package)
        )
    }

    fn bytes(status: u16, body: &[u8]) -> OriginBehavior {
        OriginBehavior {
            status,
            content_type: "application/octet-stream".into(),
            body: body.to_vec(),
            ..OriginBehavior::text("")
        }
    }

    /// The stores, each host a server of its own on the loopback interface,
    /// reached by its real name through a proxy that knows where it is.
    struct Stores {
        chrome: HttpOrigin,
        check: HttpOrigin,
        secure: HttpOrigin,
        plain: HttpOrigin,
        _proxies: Vec<MockProxy>,
        fetcher: Fetcher,
    }

    impl Stores {
        async fn start() -> Stores {
            let (chrome, mut roots) = HttpOrigin::start_tls(bytes(204, b""), CHROME_HOST).await;
            let (check, check_roots) = HttpOrigin::start_tls(bytes(404, b""), CHECK_HOST).await;
            let (secure, secure_roots) =
                HttpOrigin::start_tls(bytes(404, b""), EDGE_SECURE_HOST).await;
            let plain = HttpOrigin::start(bytes(404, b"")).await;
            roots.roots.extend(check_roots.roots);
            roots.roots.extend(secure_roots.roots);
            let mut proxies = Vec::new();
            let mut routes = HashMap::new();
            for (host, port) in [
                (CHROME_HOST, chrome.port()),
                (CHECK_HOST, check.port()),
                (EDGE_SECURE_HOST, secure.port()),
                (PLAIN_HOST, plain.port()),
            ] {
                let proxy = MockProxy::http(ProxyBehavior {
                    map_all_to: Some(port),
                    ..ProxyBehavior::default()
                })
                .await;
                routes.insert(
                    host.to_string(),
                    Arc::new(Upstream {
                        id: 1,
                        name: host.into(),
                        kind: ProxyKind::Http,
                        host: "127.0.0.1".into(),
                        port: proxy.port(),
                        credentials: None,
                        vless: None,
                        hysteria2: None,
                    }),
                );
                proxies.push(proxy);
            }
            let fetcher = Fetcher::new(
                move |host: &str| {
                    routes
                        .get(host)
                        .cloned()
                        .map(Some)
                        .ok_or(format!("no route to {host}"))
                },
                TlsSettings::with_roots(roots).unwrap(),
            );
            Stores {
                chrome,
                check,
                secure,
                plain,
                _proxies: proxies,
                fetcher,
            }
        }
    }

    fn edge_ref(id: &str) -> Reference {
        Reference {
            id: id.into(),
            store: Some(Store::EdgeAddons),
        }
    }

    /// What `extensions.fetch` then does with the package, unchanged: it
    /// must be proven to be the extension asked for.
    fn proven(fetched: &Fetched, id: &str) -> bool {
        let package = Package::from_bytes(&fetched.bytes, &["en"]).unwrap();
        package.verified && package.id == id
    }

    #[tokio::test]
    async fn a_package_of_edge_comes_over_http_only_with_the_checksum_of_the_secure_answer() {
        let developer = Signer::rsa();
        let id = developer.id();
        let package = signed(MANIFEST, &developer);
        let stores = Stores::start().await;
        stores
            .check
            .set_behavior(bytes(200, answer(&id, &package).as_bytes()));
        stores.plain.set_behavior(bytes(200, &package));

        let fetched = fetch(&stores.fetcher, &edge_ref(&id), Some("142.0.3595.53"))
            .await
            .unwrap();
        assert_eq!(fetched.store, Store::EdgeAddons);
        assert!(fetched.plain);
        assert_eq!(fetched.bytes, package);
        assert!(proven(&fetched, &id));
        // The update check as it was seen answered; then https on the host
        // with a certificate; only then the signed address over http.
        assert_eq!(
            stores.check.requests()[0].path,
            format!("/extensionwebstorebase/v1/crx?response=updatecheck&prod=chromiumcrx&prodversion=142.0.3595.53&x=id%3D{id}%26v%3D0.0.0.0%26uc")
        );
        let file = "/filestreamingservice/files/e7b68c5f?P1=1796583651&P2=404&P4=SFZf%2bmWg%3d%3d";
        assert_eq!(stores.secure.requests()[0].path, file);
        assert_eq!(stores.plain.requests()[0].path, file);
        assert!(stores.chrome.requests().is_empty());
    }

    #[tokio::test]
    async fn over_https_the_plain_address_is_not_asked() {
        let developer = Signer::rsa();
        let id = developer.id();
        let package = signed(MANIFEST, &developer);
        let stores = Stores::start().await;
        stores
            .check
            .set_behavior(bytes(200, answer(&id, &package).as_bytes()));
        stores.secure.set_behavior(bytes(200, &package));
        let fetched = fetch(&stores.fetcher, &edge_ref(&id), None).await.unwrap();
        assert!(!fetched.plain);
        assert!(proven(&fetched, &id));
        assert!(stores.plain.requests().is_empty());
    }

    #[tokio::test]
    async fn an_older_package_signed_all_the_same_is_refused_by_its_checksum() {
        let developer = Signer::rsa();
        let id = developer.id();
        let current = signed(MANIFEST, &developer);
        let older = signed(&MANIFEST.replace("1.2.3", "1.0.0"), &developer);
        let stores = Stores::start().await;
        stores
            .check
            .set_behavior(bytes(200, answer(&id, &current).as_bytes()));
        // Somebody on the way hands out the older version: on the secure
        // host too, it would be refused.
        stores.secure.set_behavior(bytes(200, &older));
        stores.plain.set_behavior(bytes(200, &older));
        let failure = fetch(&stores.fetcher, &edge_ref(&id), None)
            .await
            .unwrap_err();
        assert_eq!(failure, FetchError::Download(DownloadError::Mismatch));
        assert_eq!(failure.code(), "download_mismatch");
        // It is genuinely signed: only the checksum told.
        assert!(proven(
            &Fetched {
                bytes: older,
                store: Store::EdgeAddons,
                plain: true
            },
            &id
        ));
    }

    #[tokio::test]
    async fn what_edge_says_it_does_not_have_is_said_so() {
        let id = Signer::rsa().id();
        let stores = Stores::start().await;
        // No answer at all for it.
        let failure = fetch(&stores.fetcher, &edge_ref(&id), None)
            .await
            .unwrap_err();
        assert_eq!(failure, FetchError::NotInStore(Store::EdgeAddons));
        assert_eq!(failure.code(), "extension_not_in_edge_addons");
        // An answer about another extension, or one that is not an answer.
        stores
            .check
            .set_behavior(bytes(200, answer(EDGE_ID, b"x").as_bytes()));
        let failure = fetch(&stores.fetcher, &edge_ref(&id), None)
            .await
            .unwrap_err();
        assert!(matches!(failure, FetchError::BadAnswer(_)));
        assert_eq!(failure.code(), "extension_store_answer");
        // The store's own error.
        stores.check.set_behavior(bytes(500, b""));
        let failure = fetch(&stores.fetcher, &edge_ref(&id), None)
            .await
            .unwrap_err();
        assert_eq!(failure.code(), "download_status");
        assert!(stores.secure.requests().is_empty() && stores.plain.requests().is_empty());
    }

    #[tokio::test]
    async fn an_identifier_alone_is_asked_of_the_chrome_web_store_first() {
        let developer = Signer::rsa();
        let id = developer.id();
        let package = signed(MANIFEST, &developer);
        let alone = Reference {
            id: id.clone(),
            store: None,
        };
        let stores = Stores::start().await;
        // Neither has it.
        assert_eq!(
            fetch(&stores.fetcher, &alone, None).await,
            Err(FetchError::NotInAnyStore)
        );
        assert_eq!(FetchError::NotInAnyStore.code(), "extension_not_in_stores");
        assert_eq!(stores.chrome.requests().len(), 1);
        assert_eq!(stores.check.requests().len(), 1);
        // Edge Add-ons has it.
        stores
            .check
            .set_behavior(bytes(200, answer(&id, &package).as_bytes()));
        stores.plain.set_behavior(bytes(200, &package));
        let fetched = fetch(&stores.fetcher, &alone, None).await.unwrap();
        assert_eq!(fetched.store, Store::EdgeAddons);
        assert!(proven(&fetched, &id));
        // The Chrome Web Store has it: Edge Add-ons is not asked.
        stores.chrome.set_behavior(bytes(200, &package));
        let asked = stores.check.requests().len();
        let fetched = fetch(&stores.fetcher, &alone, None).await.unwrap();
        assert_eq!(
            (fetched.store, fetched.plain),
            (Store::ChromeWebStore, false)
        );
        assert!(proven(&fetched, &id));
        assert_eq!(stores.check.requests().len(), asked);
        assert!(stores.chrome.requests()[0]
            .path
            .starts_with("/service/update2/crx?response=redirect"));
        // A failure other than "not there" is said as it is, and the other
        // store is not asked.
        stores.chrome.set_behavior(bytes(503, b""));
        assert_eq!(
            fetch(&stores.fetcher, &alone, None)
                .await
                .unwrap_err()
                .code(),
            "download_status"
        );
        assert_eq!(stores.check.requests().len(), asked);
        // A link to a store asks that store only.
        let chrome_only = Reference {
            id: id.clone(),
            store: Some(Store::ChromeWebStore),
        };
        stores.chrome.set_behavior(bytes(204, b""));
        assert_eq!(
            fetch(&stores.fetcher, &chrome_only, None).await,
            Err(FetchError::NotInStore(Store::ChromeWebStore))
        );
        assert_eq!(stores.check.requests().len(), asked);
    }

    #[test]
    fn unescape_rejects_signed_numeric_entities_and_bad_hex_sha256() {
        assert_eq!(unescape("&#65;&#x42;").as_deref(), Ok("AB"));
        assert!(unescape("&#+65;").is_err());
        assert!(unescape("&#x+41;").is_err());
        assert!(unescape("&#;").is_err());
        assert!(unescape("&#x;").is_err());

        let valid = "aB".repeat(32);
        assert!(hex_sha256(&valid).is_some());
        assert!(hex_sha256(&"+a".repeat(32)).is_none());
        assert!(hex_sha256(&"-1".repeat(32)).is_none());
        assert!(hex_sha256("ab").is_none());
    }

    #[test]
    fn parse_extension_version_and_is_newer_version_boundaries() {
        assert_eq!(parse_extension_version("1.2.3.4"), Some([1, 2, 3, 4]));
        assert_eq!(parse_extension_version("2"), Some([2, 0, 0, 0]));
        assert_eq!(
            parse_extension_version("1234567890"),
            Some([1_234_567_890, 0, 0, 0])
        );
        for bad in ["", ".1", "1.", "1..2", "1.2.3.4.5", "1.+2", "12345678901"] {
            assert_eq!(parse_extension_version(bad), None, "{bad:?}");
        }
        assert!(is_newer_version("1.2.0.1", "1.2"));
        assert!(!is_newer_version("1.2.0.0", "1.2"));
        assert!(!is_newer_version("1.2", "1.3"));
        assert!(!is_newer_version("1.+2", "1.1"));
    }

    #[test]
    fn is_edge_detail_path_handles_mixed_case_and_rejects_invalid_locales() {
        assert!(is_edge_detail_path("/ADDONS/DETAIL/foo/id"));
        assert!(is_edge_detail_path("/ru-RU/Addons/Detail/foo/id"));
        assert!(is_edge_detail_path("/en/addons/detail/id"));
        assert!(!is_edge_detail_path("/12/addons/detail/id"));
        assert!(!is_edge_detail_path("/a/addons/detail/id"));
        assert!(!is_edge_detail_path(
            "/too-long-locale-name/addons/detail/id"
        ));
        assert!(!is_edge_detail_path("/ru-ru/addons/search/id"));
    }

    #[test]
    fn pages_of_requires_https_update_url() {
        let id = "nngceckbapebfimnlniiiahkandclblb";
        let insecure = serde_json::json!({
            "update_url": "http://clients2.google.com/service/update2/crx"
        });
        assert_eq!(pages_of(id, "", true, Some(&insecure)).1, None);
        let secure_edge = serde_json::json!({
            "update_url": "https://edge.microsoft.com/extensionwebstorebase/v1/crx"
        });
        assert_eq!(
            pages_of(id, "", true, Some(&secure_edge)).1,
            Some(format!(
                "https://microsoftedge.microsoft.com/addons/detail/{id}"
            ))
        );
    }

    #[test]
    fn store_package_handles_unicode_filename_ending_in_crx_case_insensitively() {
        let page = format!("https://chromewebstore.google.com/detail/test/{ID}");
        let pkg = store_package("https://example.org/download/пакет.CRX", "пакет.CRX", &page)
            .expect("unicode .CRX download from store page");
        assert_eq!(pkg.store, Store::ChromeWebStore);
        assert_eq!(pkg.id.as_deref(), Some(ID));
        assert!(
            store_package("https://example.org/download/пакет.zip", "пакет.zip", &page).is_none()
        );
    }

    #[test]
    fn parse_chrome_update_check_rejects_http_userinfo_and_duplicate_app() {
        let http = format!(
            r#"<gupdate><app appid="{ID}" status="ok"><updatecheck status="ok" codebase="http://clients2.googleusercontent.com/crx/a.crx" version="1.2.3"/></app></gupdate>"#
        );
        assert!(matches!(
            parse_chrome_update_check(http.as_bytes(), ID),
            Err(UpdateCheckError::BadAnswer(_))
        ));
        let userinfo = format!(
            r#"<gupdate><app appid="{ID}" status="ok"><updatecheck status="ok" codebase="https://u:p@clients2.googleusercontent.com/crx/a.crx" version="1.2.3"/></app></gupdate>"#
        );
        assert!(matches!(
            parse_chrome_update_check(userinfo.as_bytes(), ID),
            Err(UpdateCheckError::BadAnswer(_))
        ));
        let dup = format!(
            r#"<gupdate><app appid="{ID}" status="ok"><updatecheck status="noupdate"/></app><app appid="{ID}" status="ok"><updatecheck status="noupdate"/></app></gupdate>"#
        );
        assert!(matches!(
            parse_chrome_update_check(dup.as_bytes(), ID),
            Err(UpdateCheckError::BadAnswer(_))
        ));
        let noupdate = format!(
            r#"<gupdate><app appid="{ID}" status="ok"><updatecheck status="noupdate"/></app></gupdate>"#
        );
        assert_eq!(
            parse_chrome_update_check(noupdate.as_bytes(), ID),
            Ok(ChromeUpdate::UpToDate)
        );
    }
}
