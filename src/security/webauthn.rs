//! WebAuthn (passkeys, security keys) for an engine that has none (Servo
//! 0.8 answers `navigator.credentials.create/get` with `NotSupported`):
//! what the browser checks and builds before it hands a request to the
//! system's authenticator API, whatever the engine.
//!
//! The page's request comes through the bridge from the top document,
//! whose address the bridge recorded before the page's own scripts ran: the
//! origin here is that address, never one the page names. From it the
//! relying party a page may ask for is decided ([`rp_id_allowed`]), and the
//! client data the authenticator signs is written by the browser
//! ([`client_data_json`]) - the two things that keep one site from using
//! another's credentials.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::Serialize;
use serde_json::Value;

/// The page's side (`webauthn.js`): `navigator.credentials` and its
/// objects over the engine layer's `__velocityWebAuthnTransport`.
pub const PAGE_SCRIPT: &str = include_str!("webauthn.js");

/// Which ceremony.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ceremony {
    /// `navigator.credentials.create`: a new credential.
    Create,
    /// `navigator.credentials.get`: sign in with one.
    Get,
}

/// Why a request is refused, as the page's promise rejects (the DOM
/// exception's name, and a message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub name: &'static str,
    pub message: String,
}

fn refuse(name: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        name,
        message: message.into(),
    }
}

fn security(message: impl Into<String>) -> Refusal {
    refuse("SecurityError", message)
}

fn type_error(message: impl Into<String>) -> Refusal {
    refuse("TypeError", message)
}

/// May a page of `origin` act for relying party `rp_id`? Only a secure
/// origin with a domain (https, or http on localhost), and only its own
/// domain or a parent of it that is not a public suffix
/// (`is_public_suffix`: the engine's list, `co.uk`, `github.io`...).
pub fn rp_id_allowed(
    origin: &url::Url,
    rp_id: &str,
    is_public_suffix: &dyn Fn(&str) -> bool,
) -> bool {
    let Some(url::Host::Domain(host)) = origin.host() else {
        // No host, or an IP address: not a valid domain.
        return false;
    };
    let host = host.to_ascii_lowercase();
    let localhost = host == "localhost" || host.ends_with(".localhost");
    let secure = origin.scheme() == "https" || (origin.scheme() == "http" && localhost);
    if !secure {
        return false;
    }
    let rp_id = rp_id.to_ascii_lowercase();
    if rp_id.is_empty() || rp_id.ends_with('.') || rp_id.starts_with('.') {
        return false;
    }
    let suffix = host == rp_id || host.ends_with(&format!(".{rp_id}"));
    suffix && !is_public_suffix(&rp_id)
}

/// The client data the authenticator signs over (its hash), written by the
/// browser, in the order the specification gives.
pub fn client_data_json(ceremony: Ceremony, challenge: &[u8], origin: &url::Url) -> String {
    #[derive(Serialize)]
    struct ClientData<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        challenge: String,
        origin: String,
        #[serde(rename = "crossOrigin")]
        cross_origin: bool,
    }
    serde_json::to_string(&ClientData {
        kind: match ceremony {
            Ceremony::Create => "webauthn.create",
            Ceremony::Get => "webauthn.get",
        },
        challenge: URL_SAFE_NO_PAD.encode(challenge),
        origin: origin.origin().ascii_serialization(),
        // Only top documents get the bridge, so never from a frame.
        cross_origin: false,
    })
    .expect("plain fields serialize")
}

fn bytes(value: &Value, what: &str, min: usize, max: usize) -> Result<Vec<u8>, Refusal> {
    let text = value
        .as_str()
        .ok_or_else(|| type_error(format!("{what} is missing")))?;
    let decoded = URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .map_err(|_| type_error(format!("{what} is not base64url")))?;
    if decoded.len() < min || decoded.len() > max {
        return Err(type_error(format!("{what} has a wrong length")));
    }
    Ok(decoded)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A credential to leave out (create) or allow (get).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialRef {
    pub id: Vec<u8>,
    pub transports: Vec<String>,
}

fn credential_list(value: Option<&Value>, what: &str) -> Result<Vec<CredentialRef>, Refusal> {
    let Some(list) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let list = list
        .as_array()
        .ok_or_else(|| type_error(format!("{what} is not a list")))?;
    if list.len() > 64 {
        return Err(type_error(format!("{what} is too long")));
    }
    list.iter()
        .filter(|entry| text(entry, "type").is_none_or(|kind| kind == "public-key"))
        .map(|entry| {
            Ok(CredentialRef {
                id: bytes(
                    entry.get("id").unwrap_or(&Value::Null),
                    "a credential id",
                    1,
                    1023,
                )?,
                transports: entry
                    .get("transports")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .filter(|t| matches!(*t, "usb" | "nfc" | "ble" | "hybrid" | "internal"))
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// User verification asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    Required,
    Preferred,
    Discouraged,
}

fn verification(value: Option<&str>) -> Verification {
    match value {
        Some("required") => Verification::Required,
        Some("discouraged") => Verification::Discouraged,
        _ => Verification::Preferred,
    }
}

/// The longest a ceremony may wait for the user, and what it gets when
/// the page names nothing (milliseconds).
const MAX_TIMEOUT: u64 = 10 * 60 * 1000;
const DEFAULT_TIMEOUT: u64 = 5 * 60 * 1000;

fn timeout(value: Option<&Value>) -> u64 {
    value
        .and_then(Value::as_u64)
        .map(|ms| ms.clamp(15_000, MAX_TIMEOUT))
        .unwrap_or(DEFAULT_TIMEOUT)
}

/// A checked `navigator.credentials.create({publicKey})`.
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    pub rp_id: String,
    pub rp_name: String,
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub user_display_name: String,
    /// COSE algorithms, the page's order (its preference).
    pub algorithms: Vec<i64>,
    pub exclude: Vec<CredentialRef>,
    /// "platform", "cross-platform", or any.
    pub attachment: Option<String>,
    pub resident_key: bool,
    pub resident_key_required: bool,
    pub verification: Verification,
    /// "none", "indirect", "direct" or "enterprise" (asked; the browser
    /// may give less).
    pub attestation: String,
    pub timeout_ms: u64,
    pub client_data_json: String,
}

/// A checked `navigator.credentials.get({publicKey})`.
#[derive(Debug, Clone, PartialEq)]
pub struct Assertion {
    pub rp_id: String,
    pub allow: Vec<CredentialRef>,
    pub verification: Verification,
    pub timeout_ms: u64,
    pub client_data_json: String,
}

/// The relying party of a request: the one it names, if `origin` may act
/// for it, or the origin's own host.
fn relying_party(
    named: Option<&str>,
    origin: &url::Url,
    is_public_suffix: &dyn Fn(&str) -> bool,
) -> Result<String, Refusal> {
    let rp_id = match named {
        Some(rp_id) => rp_id.to_ascii_lowercase(),
        None => origin.host_str().unwrap_or_default().to_ascii_lowercase(),
    };
    if !rp_id_allowed(origin, &rp_id, is_public_suffix) {
        return Err(security(format!(
            "The relying party ID '{rp_id}' is not a registrable domain suffix of, nor equal to, the current domain."
        )));
    }
    Ok(rp_id)
}

/// Checks the `publicKey` options of a create call (byte fields as
/// base64url, as the page's side of the bridge sends them).
pub fn registration(
    options: &Value,
    origin: &url::Url,
    is_public_suffix: &dyn Fn(&str) -> bool,
) -> Result<Registration, Refusal> {
    let rp = options
        .get("rp")
        .ok_or_else(|| type_error("rp is missing"))?;
    let rp_id = relying_party(text(rp, "id"), origin, is_public_suffix)?;
    let user = options
        .get("user")
        .ok_or_else(|| type_error("user is missing"))?;
    let challenge = bytes(
        options.get("challenge").unwrap_or(&Value::Null),
        "challenge",
        16,
        1024,
    )?;
    let algorithms: Vec<i64> = match options.get("pubKeyCredParams").and_then(Value::as_array) {
        Some(list) => list
            .iter()
            .filter(|p| text(p, "type") == Some("public-key"))
            .filter_map(|p| p.get("alg").and_then(Value::as_i64))
            .collect(),
        None => return Err(type_error("pubKeyCredParams is missing")),
    };
    // An empty list means the defaults: ES256 and RS256.
    let algorithms = if options["pubKeyCredParams"]
        .as_array()
        .is_some_and(|l| l.is_empty())
    {
        vec![-7, -257]
    } else if algorithms.is_empty() {
        return Err(refuse(
            "NotSupportedError",
            "None of the algorithms is supported.",
        ));
    } else {
        algorithms
    };
    let selection = options.get("authenticatorSelection");
    let resident = selection.and_then(|s| text(s, "residentKey"));
    let require_resident = selection
        .and_then(|s| s.get("requireResidentKey"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(Registration {
        rp_name: text(rp, "name")
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect(),
        user_id: bytes(user.get("id").unwrap_or(&Value::Null), "user.id", 1, 64)?,
        user_name: text(user, "name")
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect(),
        user_display_name: text(user, "displayName")
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect(),
        algorithms,
        exclude: credential_list(options.get("excludeCredentials"), "excludeCredentials")?,
        attachment: selection
            .and_then(|s| text(s, "authenticatorAttachment"))
            .filter(|a| matches!(*a, "platform" | "cross-platform"))
            .map(str::to_string),
        resident_key: resident.map_or(require_resident, |r| r == "required" || r == "preferred"),
        resident_key_required: resident.map_or(require_resident, |r| r == "required"),
        verification: verification(selection.and_then(|s| text(s, "userVerification"))),
        attestation: match text(options, "attestation") {
            Some(kind @ ("indirect" | "direct" | "enterprise")) => kind.to_string(),
            _ => "none".into(),
        },
        timeout_ms: timeout(options.get("timeout")),
        client_data_json: client_data_json(Ceremony::Create, &challenge, origin),
        rp_id,
    })
}

/// Checks the `publicKey` options of a get call.
pub fn assertion(
    options: &Value,
    origin: &url::Url,
    is_public_suffix: &dyn Fn(&str) -> bool,
) -> Result<Assertion, Refusal> {
    let rp_id = relying_party(text(options, "rpId"), origin, is_public_suffix)?;
    let challenge = bytes(
        options.get("challenge").unwrap_or(&Value::Null),
        "challenge",
        16,
        1024,
    )?;
    Ok(Assertion {
        allow: credential_list(options.get("allowCredentials"), "allowCredentials")?,
        verification: verification(text(options, "userVerification")),
        timeout_ms: timeout(options.get("timeout")),
        client_data_json: client_data_json(Ceremony::Get, &challenge, origin),
        rp_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A few public suffixes, as the engine's list would say.
    fn public(name: &str) -> bool {
        matches!(
            name,
            "com" | "io" | "github.io" | "co.uk" | "uk" | "localhost"
        )
    }

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    #[test]
    fn a_site_acts_for_itself_or_a_parent_that_is_not_public() {
        let login = url("https://login.example.com/");
        assert!(rp_id_allowed(&login, "login.example.com", &public));
        assert!(rp_id_allowed(&login, "example.com", &public));
        assert!(rp_id_allowed(&login, "EXAMPLE.com", &public));
        assert!(!rp_id_allowed(&login, "com", &public));
        assert!(!rp_id_allowed(&login, "other.com", &public));
        assert!(
            !rp_id_allowed(&login, "ample.com", &public),
            "not a label boundary"
        );
        assert!(
            !rp_id_allowed(&login, "sub.login.example.com", &public),
            "a child is not allowed"
        );
        assert!(!rp_id_allowed(&login, "example.com.", &public));
        // One github.io site cannot speak for all of them.
        assert!(!rp_id_allowed(
            &url("https://evil.github.io/"),
            "github.io",
            &public
        ));
        assert!(rp_id_allowed(
            &url("https://me.github.io/"),
            "me.github.io",
            &public
        ));
        // Not secure, or no domain.
        assert!(!rp_id_allowed(
            &url("http://example.com/"),
            "example.com",
            &public
        ));
        assert!(rp_id_allowed(
            &url("http://localhost:8080/"),
            "localhost",
            &|_| false
        ));
        assert!(!rp_id_allowed(
            &url("https://192.168.1.1/"),
            "192.168.1.1",
            &public
        ));
        assert!(!rp_id_allowed(&url("file:///C:/x.html"), "", &public));
    }

    #[test]
    fn the_client_data_is_the_browser_s_own() {
        let data = client_data_json(
            Ceremony::Get,
            &[1, 2, 3, 250],
            &url("https://example.com:8443/login?x=1"),
        );
        assert_eq!(
            data,
            r#"{"type":"webauthn.get","challenge":"AQID-g","origin":"https://example.com:8443","crossOrigin":false}"#
        );
    }

    fn challenge() -> String {
        URL_SAFE_NO_PAD.encode([7u8; 32])
    }

    #[test]
    fn a_registration_is_checked_and_filled_in() {
        let options = json!({
            "rp": {"name": "GitHub", "id": "github.com"},
            "user": {"id": URL_SAFE_NO_PAD.encode(b"user-1"), "name": "octo", "displayName": "Octo Cat"},
            "challenge": challenge(),
            "pubKeyCredParams": [{"type": "public-key", "alg": -7}, {"type": "public-key", "alg": -257}],
            "excludeCredentials": [{"type": "public-key", "id": URL_SAFE_NO_PAD.encode([9u8; 16]), "transports": ["usb", "bogus"]}],
            "authenticatorSelection": {"residentKey": "required", "userVerification": "required"},
            "attestation": "direct",
            "timeout": 60000
        });
        let origin = url("https://github.com/settings/security");
        let made = registration(&options, &origin, &public).unwrap();
        assert_eq!(made.rp_id, "github.com");
        assert_eq!(made.user_id, b"user-1");
        assert_eq!(made.algorithms, [-7, -257]);
        assert_eq!(made.exclude[0].transports, ["usb"]);
        assert!(made.resident_key && made.resident_key_required);
        assert_eq!(made.verification, Verification::Required);
        assert_eq!(made.attestation, "direct");
        assert_eq!(made.timeout_ms, 60_000);
        assert!(made
            .client_data_json
            .contains(r#""origin":"https://github.com""#));
        assert!(made
            .client_data_json
            .contains(r#""type":"webauthn.create""#));

        // Another site's relying party.
        let mut stolen = options.clone();
        stolen["rp"]["id"] = json!("github.com");
        assert_eq!(
            registration(&stolen, &url("https://evil.example/"), &public)
                .unwrap_err()
                .name,
            "SecurityError"
        );
        // Without an id, the origin's host.
        let mut plain = options.clone();
        plain["rp"] = json!({"name": "x"});
        assert_eq!(
            registration(&plain, &origin, &public).unwrap().rp_id,
            "github.com"
        );
        // A short challenge, a missing user id, unknown algorithms.
        let mut short = options.clone();
        short["challenge"] = json!(URL_SAFE_NO_PAD.encode([1u8; 8]));
        assert_eq!(
            registration(&short, &origin, &public).unwrap_err().name,
            "TypeError"
        );
        let mut nobody = options.clone();
        nobody["user"]["id"] = json!("");
        assert!(registration(&nobody, &origin, &public).is_err());
        let mut odd = options.clone();
        odd["pubKeyCredParams"] = json!([{"type": "public-key", "alg": "x"}]);
        assert_eq!(
            registration(&odd, &origin, &public).unwrap_err().name,
            "NotSupportedError"
        );
        let mut empty = options;
        empty["pubKeyCredParams"] = json!([]);
        assert_eq!(
            registration(&empty, &origin, &public).unwrap().algorithms,
            [-7, -257]
        );
    }

    #[test]
    fn a_sign_in_is_checked() {
        let origin = url("https://www.example.com/login");
        let options = json!({
            "challenge": challenge(),
            "rpId": "example.com",
            "allowCredentials": [{"type": "public-key", "id": URL_SAFE_NO_PAD.encode([5u8; 20])}],
            "userVerification": "discouraged",
            "timeout": 999_999_999u64
        });
        let asked = assertion(&options, &origin, &public).unwrap();
        assert_eq!(asked.rp_id, "example.com");
        assert_eq!(asked.allow.len(), 1);
        assert_eq!(asked.verification, Verification::Discouraged);
        assert_eq!(asked.timeout_ms, MAX_TIMEOUT);
        assert!(asked.client_data_json.contains("webauthn.get"));
        let mut foreign = options;
        foreign["rpId"] = json!("example.org");
        assert_eq!(
            assertion(&foreign, &origin, &public).unwrap_err().name,
            "SecurityError"
        );
        assert!(assertion(&json!({"challenge": "!!!"}), &origin, &public).is_err());
    }
}
