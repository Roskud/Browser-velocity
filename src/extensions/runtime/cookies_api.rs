//! `chrome.cookies`: what an extension asks of the browser's cookies, and
//! how a cookie is worded for it. The runtime reads the call and checks the
//! extension may (the `cookies` permission and access to the cookie's site);
//! the browser reads and changes the store the engine keeps, and the answer
//! is made here.
//!
//! One store, "0": the ordinary profile's. A private window's cookies are
//! never read or written, whatever the extension is allowed in private
//! windows.

use serde_json::{json, Map, Value};

/// The only cookie store.
pub const STORE_ID: &str = "0";

/// A cookie as the engine keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    pub name: String,
    pub value: String,
    /// With a leading dot for a cookie of the domain and its subdomains.
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// "unspecified", "no_restriction", "lax" or "strict".
    pub same_site: &'static str,
    /// Seconds since the Unix epoch; none for a session cookie.
    pub expires: Option<f64>,
}

impl Rec {
    pub fn host_only(&self) -> bool {
        !self.domain.starts_with('.')
    }

    /// An address the cookie belongs to (to check an extension's access).
    pub fn address(&self) -> String {
        format!(
            "{}://{}{}",
            if self.secure { "https" } else { "http" },
            self.domain.trim_start_matches('.'),
            if self.path.starts_with('/') {
                &self.path
            } else {
                "/"
            }
        )
    }

    /// `cookies.Cookie`.
    pub fn to_json(&self) -> Value {
        let mut cookie = Map::new();
        cookie.insert("name".into(), json!(self.name));
        cookie.insert("value".into(), json!(self.value));
        cookie.insert("domain".into(), json!(self.domain));
        cookie.insert("hostOnly".into(), json!(self.host_only()));
        cookie.insert("path".into(), json!(self.path));
        cookie.insert("secure".into(), json!(self.secure));
        cookie.insert("httpOnly".into(), json!(self.http_only));
        cookie.insert("sameSite".into(), json!(self.same_site));
        cookie.insert("session".into(), json!(self.expires.is_none()));
        if let Some(expires) = self.expires {
            cookie.insert("expirationDate".into(), json!(expires));
        }
        cookie.insert("storeId".into(), json!(STORE_ID));
        Value::Object(cookie)
    }
}

/// What `getAll` is asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub url: Option<String>,
    pub name: Option<String>,
    pub domain: Option<String>,
    pub path: Option<String>,
    pub secure: Option<bool>,
    pub session: Option<bool>,
}

/// What `set` is asked to make.
#[derive(Debug, Clone, PartialEq)]
pub struct Set {
    pub url: String,
    pub name: String,
    pub value: String,
    pub domain: Option<String>,
    pub path: Option<String>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: &'static str,
    pub expires: Option<f64>,
}

/// A call to the cookies, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Get { url: String, name: String },
    GetAll(Filter),
    Set(Set),
    Remove { url: String, name: String },
}

fn text(details: &Value, key: &str) -> Option<String> {
    details.get(key).and_then(Value::as_str).map(str::to_string)
}

fn http_address(address: &str) -> Result<url::Url, String> {
    url::Url::parse(address)
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some())
        .ok_or_else(|| format!("Invalid url: \"{address}\"."))
}

/// Reads `method` (`get`, `getAll`, `set`, `remove`) with its details.
pub fn parse(method: &str, details: &Value) -> Result<Call, String> {
    match method {
        "get" | "remove" => {
            let url = text(details, "url").ok_or("The url is needed.")?;
            http_address(&url)?;
            let name = text(details, "name").ok_or("The name is needed.")?;
            Ok(if method == "get" {
                Call::Get { url, name }
            } else {
                Call::Remove { url, name }
            })
        }
        "getAll" => {
            let url = text(details, "url");
            if let Some(url) = &url {
                http_address(url)?;
            }
            Ok(Call::GetAll(Filter {
                url,
                name: text(details, "name"),
                domain: text(details, "domain").map(|domain| domain.to_ascii_lowercase()),
                path: text(details, "path"),
                secure: details.get("secure").and_then(Value::as_bool),
                session: details.get("session").and_then(Value::as_bool),
            }))
        }
        "set" => {
            let url = text(details, "url").ok_or("The url is needed.")?;
            let address = http_address(&url)?;
            let name = text(details, "name").unwrap_or_default();
            let value = text(details, "value").unwrap_or_default();
            if name.contains(['=', ';', '\n', '\r', '\0'])
                || value.contains([';', '\n', '\r', '\0'])
            {
                return Err("Cookie name or value has characters it cannot have.".into());
            }
            if name.len() + value.len() > 4096 {
                return Err("The cookie is too big.".into());
            }
            let domain = text(details, "domain").map(|domain| domain.to_ascii_lowercase());
            if let Some(domain) = &domain {
                let host = address.host_str().unwrap_or_default();
                let bare = domain.trim_start_matches('.');
                if bare.is_empty() || !(host == bare || host.ends_with(&format!(".{bare}"))) {
                    return Err("Failed to parse or set cookie named \"".to_string()
                        + &name
                        + "\": the domain does not match the url.");
                }
            }
            let secure = details
                .get("secure")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if address.scheme() == "http" && secure {
                return Err("Cannot set a secure cookie for an insecure url.".into());
            }
            let same_site = match details.get("sameSite").and_then(Value::as_str) {
                None | Some("unspecified") => "unspecified",
                Some("no_restriction") => "no_restriction",
                Some("lax") => "lax",
                Some("strict") => "strict",
                Some(_) => return Err("Invalid sameSite.".into()),
            };
            if same_site == "no_restriction" && !secure {
                return Err("A cookie with SameSite=None must be Secure.".into());
            }
            Ok(Call::Set(Set {
                url,
                name,
                value,
                domain,
                path: text(details, "path"),
                secure,
                http_only: details
                    .get("httpOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                same_site,
                expires: details.get("expirationDate").and_then(Value::as_f64),
            }))
        }
        _ => Err(format!(
            "chrome.cookies.{method} is not supported in Velocity yet"
        )),
    }
}

/// Is `domain` `under` or a subdomain of it?
fn is_under(domain: &str, under: &str) -> bool {
    let (domain, under) = (
        domain.trim_start_matches('.'),
        under.trim_start_matches('.'),
    );
    domain == under || domain.ends_with(&format!(".{under}"))
}

impl Filter {
    /// Does the cookie fit (the url's part is the engine's: it gave the
    /// cookies that go to it)?
    pub fn matches(&self, cookie: &Rec) -> bool {
        self.name.as_ref().is_none_or(|name| *name == cookie.name)
            && self
                .domain
                .as_ref()
                .is_none_or(|domain| is_under(&cookie.domain, domain))
            && self.path.as_ref().is_none_or(|path| *path == cookie.path)
            && self.secure.is_none_or(|secure| secure == cookie.secure)
            && self
                .session
                .is_none_or(|session| session == cookie.expires.is_none())
    }
}

/// Which of the cookies a `get` finds: the one of this name with the longest
/// path, then the earliest made (the engine lists those in that order).
pub fn pick<'a>(name: &str, cookies: &'a [Rec]) -> Option<&'a Rec> {
    cookies
        .iter()
        .filter(|cookie| cookie.name == name)
        .max_by_key(|cookie| cookie.path.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, domain: &str, path: &str, expires: Option<f64>) -> Rec {
        Rec {
            name: name.into(),
            value: "v".into(),
            domain: domain.into(),
            path: path.into(),
            secure: true,
            http_only: false,
            same_site: "lax",
            expires,
        }
    }

    #[test]
    fn a_cookie_is_worded_as_chrome_words_it() {
        let session = cookie("a", ".example.com", "/", None).to_json();
        assert_eq!(session["hostOnly"], false);
        assert_eq!(session["session"], true);
        assert!(session.get("expirationDate").is_none());
        assert_eq!(session["storeId"], "0");
        let kept = cookie("b", "example.com", "/x", Some(1.8e9)).to_json();
        assert_eq!(kept["hostOnly"], true);
        assert_eq!(kept["expirationDate"], 1.8e9);
        assert_eq!(
            cookie("a", ".example.com", "/p", None).address(),
            "https://example.com/p"
        );
    }

    #[test]
    fn calls_are_read_and_wrong_ones_refused() {
        assert_eq!(
            parse("get", &json!({"url": "https://a.example/", "name": "n"})),
            Ok(Call::Get {
                url: "https://a.example/".into(),
                name: "n".into()
            })
        );
        assert!(parse("get", &json!({"url": "ftp://a.example/", "name": "n"})).is_err());
        assert!(parse("remove", &json!({"url": "https://a.example/"})).is_err());
        let Ok(Call::Set(set)) = parse(
            "set",
            &json!({"url": "https://www.a.example/p", "name": "n", "value": "v", "domain": ".a.example",
                    "secure": true, "sameSite": "lax", "expirationDate": 1.9e9}),
        ) else {
            panic!("a set");
        };
        assert_eq!(set.domain.as_deref(), Some(".a.example"));
        assert_eq!(set.expires, Some(1.9e9));
        // A domain of another site, characters a cookie cannot have, a secure
        // cookie for plain http, SameSite=None without Secure.
        for bad in [
            json!({"url": "https://a.example/", "name": "n", "domain": "b.example"}),
            json!({"url": "https://a.example/", "name": "n;x", "value": "v"}),
            json!({"url": "http://a.example/", "name": "n", "secure": true}),
            json!({"url": "https://a.example/", "name": "n", "sameSite": "no_restriction"}),
        ] {
            assert!(parse("set", &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_filter_and_a_pick_choose_among_cookies() {
        let all = [
            cookie("a", ".example.com", "/", None),
            cookie("a", "www.example.com", "/deep/path", Some(2.0e9)),
            cookie("b", ".other.org", "/", None),
        ];
        let Ok(Call::GetAll(under)) = parse("getAll", &json!({"domain": "example.com"})) else {
            panic!("a getAll");
        };
        assert_eq!(all.iter().filter(|cookie| under.matches(cookie)).count(), 2);
        let Ok(Call::GetAll(sessions)) = parse("getAll", &json!({"session": true, "name": "a"}))
        else {
            panic!("a getAll");
        };
        assert_eq!(
            all.iter().filter(|cookie| sessions.matches(cookie)).count(),
            1
        );
        assert_eq!(pick("a", &all).unwrap().path, "/deep/path");
        assert!(pick("none", &all).is_none());
    }
}
