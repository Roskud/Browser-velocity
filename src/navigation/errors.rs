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

/// Error-page code for a refusal of the Velocity gateway, given the code
/// under which the gateway recorded what went wrong.
///
/// To the engine every refusal of the gateway looks the same ("the proxy
/// would not connect"), and to a page the gateway says nothing at all. What
/// really happened is recorded on the browser's side, and this turns it into
/// the error the user is shown. `None` for codes that say nothing useful.
pub fn code_for_gateway_problem(code: &str) -> Option<&'static str> {
    Some(match code {
        // The proxy wants credentials, or rejected the stored ones.
        "auth_required" | "auth_failed" => NavErrorKind::ProxyAuth.code(),
        // Nothing may be sent the way it would have to go: the kill switch,
        // a rule, a tab whose proxy is gone - or the proxy itself is down,
        // and the request was not sent around it.
        "kill_switch"
        | "blocked_by_rule"
        | "rule_proxy_unavailable"
        | "tab_proxy_unavailable"
        | "proxy_error"
        | "refused"
        | "unreachable"
        | "protocol_error"
        | "tls_error"
        | "dns_failure"
        | "target_blocked" => NavErrorKind::ProxyBlocked.code(),
        // The route worked; the site did not.
        "dns" => NavErrorKind::Dns.code(),
        "target_unreachable" => NavErrorKind::Unreachable.code(),
        "timeout" => NavErrorKind::Timeout.code(),
        _ => return None,
    })
}

/// A failed main-frame navigation.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct NavError {
    pub kind: NavErrorKind,
    /// Raw WebView2 status, kept for diagnostics.
    pub status: i32,
    pub url: String,
}

/// Error-page code for an answer that came with an error status and without
/// any document to show.
pub const HTTP_ERROR_CODE: &str = "http_error";

/// Did the site itself answer this "failed" navigation?
///
/// WebView2 reports a navigation as failed whenever the answer carries an
/// HTTP error status - "not found", "too many requests" - although the site
/// usually sends a document with it, and that document is on screen: its own
/// "not found" page, or a check that the visitor is not a robot. That is the
/// site's answer, not a failure to reach the site, and it is not replaced by
/// the browser's error page. The engine marks these with no error of its own
/// (`UNKNOWN`), or with "credentials required" when the site asked for a
/// sign-in that was not given.
pub fn answered_by_the_site(error_status: i32, http_status: i32) -> bool {
    use web_error_status as s;
    (400..600).contains(&http_status)
        && matches!(
            error_status,
            s::UNKNOWN | s::VALID_AUTHENTICATION_CREDENTIALS_REQUIRED
        )
}

/// The `COREWEBVIEW2_WEB_ERROR_STATUS` of a Chromium network error code
/// (`net::Error`, as CEF reports a failed load), so that the browser reads
/// both engines' failures alike.
pub fn web_error_status_of_net_error(code: i32) -> i32 {
    use web_error_status as s;
    match code {
        // ERR_ABORTED: cancelled, a download in the tab's place among them.
        -3 => s::OPERATION_CANCELED,
        -7 | -118 => s::TIMEOUT,
        -100 | -106 => s::DISCONNECTED,
        -101 => s::CONNECTION_RESET,
        -102 | -104 | -130 => s::CANNOT_CONNECT,
        -103 => s::CONNECTION_ABORTED,
        -105 | -137 => s::HOST_NAME_NOT_RESOLVED,
        -109 => s::SERVER_UNREACHABLE,
        -110 => s::CLIENT_CERTIFICATE_CONTAINS_ERRORS,
        -115 | -127 => s::VALID_PROXY_AUTHENTICATION_REQUIRED,
        -200 => s::CERTIFICATE_COMMON_NAME_IS_INCORRECT,
        -201 => s::CERTIFICATE_EXPIRED,
        -206 => s::CERTIFICATE_REVOKED,
        -213..=-199 => s::CERTIFICATE_IS_INVALID,
        -310 => s::REDIRECT_FAILED,
        -320 | -324 => s::ERROR_HTTP_INVALID_SERVER_RESPONSE,
        // ERR_HTTP_RESPONSE_CODE_FAILURE: the site answered, with an error
        // and no document; its HTTP status tells what.
        -379 => s::UNKNOWN,
        _ => s::UNEXPECTED_ERROR,
    }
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
mod net_error_tests {
    use super::*;

    #[test]
    fn chromiums_errors_read_as_webview2s() {
        assert_eq!(
            classify_web_error(web_error_status_of_net_error(-105)),
            NavErrorKind::Dns
        );
        assert_eq!(
            classify_web_error(web_error_status_of_net_error(-202)),
            NavErrorKind::Certificate
        );
        assert_eq!(
            classify_web_error(web_error_status_of_net_error(-3)),
            NavErrorKind::Cancelled
        );
        for cert_err in -213..=-199 {
            assert_eq!(
                classify_web_error(web_error_status_of_net_error(cert_err)),
                NavErrorKind::Certificate,
                "{cert_err}"
            );
        }
        for proxy_auth in [-115, -127] {
            assert_eq!(
                classify_web_error(web_error_status_of_net_error(proxy_auth)),
                NavErrorKind::ProxyAuth,
                "{proxy_auth}"
            );
        }
        assert_eq!(
            classify_web_error(web_error_status_of_net_error(-310)),
            NavErrorKind::RedirectLoop
        );
        assert!(answered_by_the_site(
            web_error_status_of_net_error(-379),
            404
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_with_an_error_status_is_the_sites_answer() {
        use web_error_status as s;
        // What Google's "unusual traffic" check, or any "not found" page,
        // looks like to the engine.
        assert!(answered_by_the_site(s::UNKNOWN, 429));
        assert!(answered_by_the_site(s::UNKNOWN, 404));
        assert!(answered_by_the_site(s::UNKNOWN, 503));
        assert!(answered_by_the_site(
            s::VALID_AUTHENTICATION_CREDENTIALS_REQUIRED,
            401
        ));
        // No answer at all: the status of a response that never came is 0.
        assert!(!answered_by_the_site(s::UNKNOWN, 0));
        assert!(!answered_by_the_site(s::HOST_NAME_NOT_RESOLVED, 0));
        // An answer, but the connection or the proxy is what failed.
        assert!(!answered_by_the_site(s::CONNECTION_RESET, 502));
        assert!(!answered_by_the_site(
            s::VALID_PROXY_AUTHENTICATION_REQUIRED,
            407
        ));
        assert!(!answered_by_the_site(s::CERTIFICATE_EXPIRED, 403));
        // Not error statuses.
        assert!(!answered_by_the_site(s::UNKNOWN, 200));
        assert!(!answered_by_the_site(s::UNKNOWN, 304));
        assert!(!answered_by_the_site(s::UNKNOWN, 999));
        assert!(!answered_by_the_site(s::UNKNOWN, -1));
    }

    #[test]
    fn gateway_problems_become_the_error_the_user_sees() {
        assert_eq!(code_for_gateway_problem("auth_failed"), Some("proxy_auth"));
        assert_eq!(
            code_for_gateway_problem("auth_required"),
            Some("proxy_auth")
        );
        for blocked in [
            "kill_switch",
            "blocked_by_rule",
            "rule_proxy_unavailable",
            "tab_proxy_unavailable",
            "refused",
            "protocol_error",
        ] {
            assert_eq!(
                code_for_gateway_problem(blocked),
                Some("proxy_blocked"),
                "{blocked}"
            );
        }
        assert_eq!(code_for_gateway_problem("dns"), Some("dns"));
        assert_eq!(
            code_for_gateway_problem("target_unreachable"),
            Some("unreachable")
        );
        assert_eq!(code_for_gateway_problem("timeout"), Some("timeout"));
        assert_eq!(code_for_gateway_problem("ok"), None);
        assert_eq!(code_for_gateway_problem(""), None);
        // Every code the proxy machinery can record is covered or
        // deliberately left out.
        use crate::proxy::{model::CheckStatus, router::BlockWhy};
        for why in [
            BlockWhy::Rule(1),
            BlockWhy::KillSwitch,
            BlockWhy::RuleProxyUnavailable(1),
            BlockWhy::PinnedProxyUnavailable,
        ] {
            assert!(code_for_gateway_problem(why.code()).is_some(), "{why:?}");
        }
        // Everything a failed connection can be filed under.
        for status in [
            CheckStatus::DnsFailure,
            CheckStatus::Refused,
            CheckStatus::Unreachable,
            CheckStatus::Timeout,
            CheckStatus::AuthRequired,
            CheckStatus::AuthFailed,
            CheckStatus::ProtocolError,
            CheckStatus::TlsError,
            CheckStatus::TargetUnreachable,
            CheckStatus::TargetBlocked,
        ] {
            assert!(
                code_for_gateway_problem(status.as_str()).is_some(),
                "{status:?}"
            );
        }
        assert_eq!(code_for_gateway_problem(CheckStatus::Ok.as_str()), None);
    }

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

    #[test]
    fn net_error_table_and_gateway_codes_are_complete() {
        for (net_err, expected) in [
            (-7, NavErrorKind::Timeout),
            (-118, NavErrorKind::Timeout),
            (-100, NavErrorKind::Offline),
            (-106, NavErrorKind::Offline),
            (-101, NavErrorKind::ConnectionLost),
            (-103, NavErrorKind::ConnectionLost),
            (-102, NavErrorKind::Unreachable),
            (-104, NavErrorKind::Unreachable),
            (-130, NavErrorKind::Unreachable),
            (-109, NavErrorKind::Unreachable),
            (-110, NavErrorKind::Certificate),
            (-137, NavErrorKind::Dns),
            (-200, NavErrorKind::Certificate),
            (-201, NavErrorKind::Certificate),
            (-206, NavErrorKind::Certificate),
            (-320, NavErrorKind::BadResponse),
            (-324, NavErrorKind::BadResponse),
            (-999, NavErrorKind::Unknown),
        ] {
            assert_eq!(
                classify_web_error(web_error_status_of_net_error(net_err)),
                expected,
                "{net_err}"
            );
        }
        for code in [
            "proxy_error",
            "unreachable",
            "tls_error",
            "dns_failure",
            "target_blocked",
        ] {
            assert_eq!(
                code_for_gateway_problem(code),
                Some("proxy_blocked"),
                "{code}"
            );
        }
        for kind in [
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
            NavErrorKind::Unknown,
        ] {
            assert!(kind.shows_error_page(), "{kind:?}");
        }
    }
}
