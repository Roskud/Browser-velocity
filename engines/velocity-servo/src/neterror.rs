//! A load that failed, as Servo shows it and as the browser takes it.
//!
//! For a network or certificate error Servo shows a page of its resources
//! (`neterror.html`, `badcert.html`) in place of the document. The browser
//! gives Servo its own (`resources.rs`): an empty page whose title says,
//! behind a mark and a secret of this run, which error it was. A view that
//! sees such a title reports a failed navigation, as WebView2 does, and the
//! browser shows its own error page. A site cannot pass its page for one:
//! it does not know the secret.

use std::sync::LazyLock;

use velocity_browser::navigation::errors::web_error_status as status;

/// What a failure page's title starts with.
const MARK: &str = "\u{1}velocity-load-failed:";

static SECRET: LazyLock<String> = LazyLock::new(crate::bridge::new_secret);

/// The page Servo shows for a failed load of `kind` ("net" or "cert"); its
/// `${reason}` is filled in by Servo.
pub fn page(kind: &str) -> Vec<u8> {
    format!(
        "<!doctype html><html><head><meta charset=utf-8>\
         <meta name=color-scheme content=\"light dark\">\
         <title>{MARK}{secret}:{kind}:${{reason}}</title></head><body></body></html>",
        secret = SECRET.as_str()
    )
    .into_bytes()
}

/// A failed load, read from a page's title.
#[derive(Debug, PartialEq)]
pub struct Failure {
    /// `COREWEBVIEW2_WEB_ERROR_STATUS`, as the browser classifies errors.
    pub error_status: i32,
    pub certificate: bool,
}

/// The failure a title stands for, if it is one of the browser's failure
/// pages of this run.
pub fn read(title: &str) -> Option<Failure> {
    let rest = title.strip_prefix(MARK)?;
    let (secret, rest) = rest.split_once(':')?;
    if SECRET.is_empty() || secret != SECRET.as_str() {
        return None;
    }
    let (kind, reason) = rest.split_once(':').unwrap_or((rest, ""));
    tracing::debug!(kind, reason, "a load failed");
    let certificate = kind == "cert";
    Some(Failure {
        error_status: if certificate {
            status::CERTIFICATE_IS_INVALID
        } else {
            classify(reason)
        },
        certificate,
    })
}

/// A network error's reason as Servo words it, as the browser's error
/// status.
fn classify(reason: &str) -> i32 {
    let reason = reason.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| reason.contains(word));
    if has(&[
        "dns error",
        "failed to lookup",
        "name or service not known",
        "no such host",
        "nodename nor servname",
    ]) {
        status::HOST_NAME_NOT_RESOLVED
    } else if has(&["timed out", "timeout"]) {
        status::TIMEOUT
    } else if has(&["certificate", "invalidcertificate", "unknownissuer", "tls"]) {
        status::CERTIFICATE_IS_INVALID
    } else if has(&["reset"]) {
        status::CONNECTION_RESET
    } else if has(&["redirect"]) {
        status::REDIRECT_FAILED
    } else if has(&["refused", "connect", "connectionfailure", "unreachable"]) {
        status::CANNOT_CONNECT
    } else if has(&["closed", "aborted", "incomplete"]) {
        status::CONNECTION_ABORTED
    } else {
        status::UNEXPECTED_ERROR
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(kind: &str, reason: &str) -> String {
        let page = String::from_utf8(page(kind)).unwrap();
        let start = page.find("<title>").unwrap() + 7;
        let end = page.find("</title>").unwrap();
        page[start..end].replace("${reason}", reason)
    }

    #[test]
    fn a_failure_page_says_what_failed() {
        let dns = title(
            "net",
            "client error (Connect): dns error: failed to lookup address information",
        );
        assert_eq!(
            read(&dns).unwrap().error_status,
            status::HOST_NAME_NOT_RESOLVED
        );
        let refused = title(
            "net",
            "client error (Connect): tcp connect error: Connection refused (os error 111)",
        );
        assert_eq!(read(&refused).unwrap().error_status, status::CANNOT_CONNECT);
        let timeout = title("net", "client error (Connect): operation timed out");
        assert_eq!(read(&timeout).unwrap().error_status, status::TIMEOUT);
        let cert = read(&title("cert", "invalid peer certificate: UnknownIssuer")).unwrap();
        assert!(cert.certificate);
        assert_eq!(cert.error_status, status::CERTIFICATE_IS_INVALID);
    }

    #[test]
    fn a_page_without_the_secret_is_no_failure() {
        assert_eq!(read("\u{1}velocity-load-failed:guess:net:x"), None);
        assert_eq!(read("Error loading page"), None);
        assert_eq!(read(""), None);
    }
}
