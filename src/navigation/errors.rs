//! Navigation error classification.
//!
//! WebView2 reports failed navigations as a `COREWEBVIEW2_WEB_ERROR_STATUS`
//! value. This module maps those values to a small set of user-meaningful
//! kinds that the error page explains (and offers remedies for).

use serde::Serialize;

/// `COREWEBVIEW2_WEB_ERROR_STATUS` numeric values (stable public API).
/// The Windows layer asserts at compile time that these match the bindings.
pub mod web_error_status {
    pub const UNKNOWN: i32 = 0;
    pub const CERTIFICATE_COMMON_NAME_IS_INCORRECT: i32 = 1;
    pub const CERTIFICATE_EXPIRED: i32 = 2;
    pub const CLIENT_CERTIFICATE_CONTAINS_ERRORS: i32 = 3;
    pub const CERTIFICATE_REVOKED: i32 = 4;
    pub const CERTIFICATE_IS_INVALID: i32 = 5;
    pub const SERVER_UNREACHABLE: i32 = 6;
    pub const TIMEOUT: i32 = 7;
    pub const ERROR_HTTP_INVALID_SERVER_RESPONSE: i32 = 8;
    pub const CONNECTION_ABORTED: i32 = 9;
    pub const CONNECTION_RESET: i32 = 10;
    pub const DISCONNECTED: i32 = 11;
    pub const CANNOT_CONNECT: i32 = 12;
    pub const HOST_NAME_NOT_RESOLVED: i32 = 13;
    pub const OPERATION_CANCELED: i32 = 14;
    pub const REDIRECT_FAILED: i32 = 15;
    pub const UNEXPECTED_ERROR: i32 = 16;
    pub const VALID_AUTHENTICATION_CREDENTIALS_REQUIRED: i32 = 17;
    pub const VALID_PROXY_AUTHENTICATION_REQUIRED: i32 = 18;
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NavErrorKind {
    /// The host name could not be resolved.
    Dns,
    /// The server (or proxy) refused or could not be reached.
    Unreachable,
    /// The connection was reset or closed mid-way.
    ConnectionLost,
    Timeout,
    /// The machine appears to be offline.
    Offline,
    /// The certificate was rejected.
    Certificate,
    /// The proxy demanded credentials that were missing or wrong.
    ProxyAuth,
    /// The site itself demanded credentials.
    AuthRequired,
    /// The server answered with something that is not valid HTTP.
    BadResponse,
    RedirectLoop,
    /// Blocked by the Velocity gateway (kill switch, rule or dead proxy).
    ProxyBlocked,
    /// The navigation was cancelled (by the user or by a newer navigation).
    /// Not shown as an error.
    Cancelled,
    Unknown,
}

impl NavErrorKind {
    /// Stable identifier used in the error page URL and by the UI strings.
    pub const fn code(self) -> &'static str {
        match self {
            NavErrorKind::Dns => "dns",
            NavErrorKind::Unreachable => "unreachable",
            NavErrorKind::ConnectionLost => "connection_lost",
            NavErrorKind::Timeout => "timeout",
            NavErrorKind::Offline => "offline",
            NavErrorKind::Certificate => "certificate",
            NavErrorKind::ProxyAuth => "proxy_auth",
            NavErrorKind::AuthRequired => "auth_required",
            NavErrorKind::BadResponse => "bad_response",
            NavErrorKind::RedirectLoop => "redirect_loop",
            NavErrorKind::ProxyBlocked => "proxy_blocked",
            NavErrorKind::Cancelled => "cancelled",
            NavErrorKind::Unknown => "unknown",
        }
    }

    /// Should the browser replace the page with its error page?
    pub const fn shows_error_page(self) -> bool {
        !matches!(self, NavErrorKind::Cancelled)
    }

    /// Failures after which retrying an upgraded `https://` navigation over
    /// plain HTTP is reasonable. Certificate problems are never downgraded:
    /// that would hide an active attack.
    pub const fn allows_http_fallback(self) -> bool {
        matches!(
            self,
            NavErrorKind::Unreachable
                | NavErrorKind::ConnectionLost
                | NavErrorKind::Timeout
                | NavErrorKind::BadResponse
        )
    }
}

/// A failed main-frame navigation.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct NavError {
    pub kind: NavErrorKind,
    /// Raw WebView2 status, kept for diagnostics.
    pub status: i32,
    pub url: String,
}

/// Maps a `COREWEBVIEW2_WEB_ERROR_STATUS` value to a [`NavErrorKind`].
pub fn classify_web_error(status: i32) -> NavErrorKind {
    use web_error_status as s;
    match status {
        s::CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | s::CERTIFICATE_EXPIRED
        | s::CLIENT_CERTIFICATE_CONTAINS_ERRORS
        | s::CERTIFICATE_REVOKED
        | s::CERTIFICATE_IS_INVALID => NavErrorKind::Certificate,
        s::SERVER_UNREACHABLE | s::CANNOT_CONNECT => NavErrorKind::Unreachable,
        s::TIMEOUT => NavErrorKind::Timeout,
        s::ERROR_HTTP_INVALID_SERVER_RESPONSE => NavErrorKind::BadResponse,
        s::CONNECTION_ABORTED | s::CONNECTION_RESET => NavErrorKind::ConnectionLost,
        s::DISCONNECTED => NavErrorKind::Offline,
        s::HOST_NAME_NOT_RESOLVED => NavErrorKind::Dns,
        s::OPERATION_CANCELED => NavErrorKind::Cancelled,
        s::REDIRECT_FAILED => NavErrorKind::RedirectLoop,
        s::VALID_AUTHENTICATION_CREDENTIALS_REQUIRED => NavErrorKind::AuthRequired,
        s::VALID_PROXY_AUTHENTICATION_REQUIRED => NavErrorKind::ProxyAuth,
        _ => NavErrorKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert_eq!(classify_web_error(13), NavErrorKind::Dns);
        assert_eq!(classify_web_error(12), NavErrorKind::Unreachable);
        assert_eq!(classify_web_error(6), NavErrorKind::Unreachable);
        assert_eq!(classify_web_error(7), NavErrorKind::Timeout);
        assert_eq!(classify_web_error(10), NavErrorKind::ConnectionLost);
        assert_eq!(classify_web_error(11), NavErrorKind::Offline);
        assert_eq!(classify_web_error(14), NavErrorKind::Cancelled);
        assert_eq!(classify_web_error(18), NavErrorKind::ProxyAuth);
        for status in 1..=5 {
            assert_eq!(classify_web_error(status), NavErrorKind::Certificate);
        }
        assert_eq!(classify_web_error(0), NavErrorKind::Unknown);
        assert_eq!(classify_web_error(9999), NavErrorKind::Unknown);
        assert_eq!(classify_web_error(-1), NavErrorKind::Unknown);
    }

    #[test]
    fn certificate_errors_never_downgrade_to_http() {
        assert!(!NavErrorKind::Certificate.allows_http_fallback());
        assert!(!NavErrorKind::Dns.allows_http_fallback());
        assert!(NavErrorKind::Unreachable.allows_http_fallback());
        assert!(NavErrorKind::BadResponse.allows_http_fallback());
    }

    #[test]
    fn cancelled_is_not_an_error_page() {
        assert!(!NavErrorKind::Cancelled.shows_error_page());
        assert!(NavErrorKind::Dns.shows_error_page());
    }

    #[test]
    fn codes_are_unique() {
        let kinds = [
            NavErrorKind::Dns,
            NavErrorKind::Unreachable,
            NavErrorKind::ConnectionLost,
            NavErrorKind::Timeout,
            NavErrorKind::Offline,
            NavErrorKind::Certificate,
            NavErrorKind::ProxyAuth,
            NavErrorKind::AuthRequired,
            NavErrorKind::BadResponse,
            NavErrorKind::RedirectLoop,
            NavErrorKind::ProxyBlocked,
            NavErrorKind::Cancelled,
            NavErrorKind::Unknown,
        ];
        let mut codes: Vec<_> = kinds.iter().map(|k| k.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), kinds.len());
    }
}
