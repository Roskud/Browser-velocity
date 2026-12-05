/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Velocity: downloads.
//!
//! Servo shows every response to a navigation (an attachment as a page,
//! an archive as "Unknown content type") and has no downloads. Here a
//! navigation's response that is to be saved rather than shown goes to the
//! browser, over the same connection (the same proxy, the same cookies):
//! the browser's handler gets its headers and then its body, and the
//! navigation gets an empty 204, after which the page stays as it was.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use http::HeaderMap;
use http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use servo_base::id::WebViewId;
use servo_url::ServoUrl;

/// A download about to start: where from, and what the server said of it.
#[derive(Debug, Clone)]
pub struct DownloadStart {
    pub url: ServoUrl,
    pub status: u16,
    pub headers: HeaderMap,
    /// The view whose navigation it was.
    pub webview: Option<WebViewId>,
    /// The name a link's `download` attribute gave, when the browser said
    /// this navigation is one ([`expect_download`]). The server's
    /// `Content-Disposition` name, if it gives one, comes first.
    pub suggested_name: Option<String>,
}

/// Where the browser takes a download's body.
pub trait DownloadSink: Send {
    /// The next part of the body, decoded. False: stop (the user cancelled).
    fn chunk(&mut self, bytes: &[u8]) -> bool;
    /// The user paused the download: the body is not read on until this
    /// says false again, and the server is held back by the connection
    /// itself (it may give up on it after a while: the download then ends
    /// with an error, as any whose connection broke).
    fn paused(&self) -> bool {
        false
    }
    /// The body ended: whole, or with what went wrong.
    fn finished(self: Box<Self>, result: Result<(), String>);
}

type Handler = Box<dyn Fn(DownloadStart) -> Option<Box<dyn DownloadSink>> + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// The browser's handler: given a download, it answers with where its body
/// goes, or None to leave the response to Servo. Set once, before the
/// first navigation; false if one was already set.
pub fn set_handler(
    handler: impl Fn(DownloadStart) -> Option<Box<dyn DownloadSink>> + Send + Sync + 'static,
) -> bool {
    HANDLER.set(Box::new(handler)).is_ok()
}

pub(crate) fn handler() -> Option<&'static Handler> {
    HANDLER.get()
}

/// A navigation the browser said is a download, whatever its response.
struct Expected {
    url: ServoUrl,
    webview: WebViewId,
    name: Option<String>,
    until: Instant,
}

static EXPECTED: Mutex<Vec<Expected>> = Mutex::new(Vec::new());

/// How long the browser's word holds: the navigation follows at once.
const EXPECTED_FOR: Duration = Duration::from_secs(30);

/// The browser says the next navigation of `webview` to `url` is a
/// download (a link with `download`, which Servo does not mark), to be
/// saved as `name` unless the server names it.
pub fn expect_download(url: ServoUrl, webview: WebViewId, name: Option<String>) {
    let Ok(mut expected) = EXPECTED.lock() else {
        return;
    };
    let now = Instant::now();
    expected.retain(|entry| entry.until > now);
    expected.push(Expected {
        url,
        webview,
        name,
        until: now + EXPECTED_FOR,
    });
}

/// Is this navigation one the browser said is a download? Then the
/// browser's word is used up, and the name it gave is returned.
pub(crate) fn take_expected(url: &ServoUrl, webview: Option<WebViewId>) -> Option<Option<String>> {
    let webview = webview?;
    let mut expected = EXPECTED.lock().ok()?;
    let now = Instant::now();
    expected.retain(|entry| entry.until > now);
    let at = expected
        .iter()
        .position(|entry| entry.webview == webview && entry.url == *url)?;
    Some(expected.remove(at).name)
}

/// Is a navigation's response one to save rather than show? An attachment,
/// or a type Servo cannot show; never an error page, nor a response with
/// no type (Servo sniffs those).
pub fn is_download(status: u16, headers: &HeaderMap) -> bool {
    if !(200..300).contains(&status) || status == 204 || status == 205 {
        return false;
    }
    let disposition = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_ascii_lowercase());
    if disposition.is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim() == "attachment")
    }) {
        return true;
    }
    let Some(content_type) = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let Some((kind, sub)) = essence.split_once('/') else {
        // Not a type at all: Servo sniffs what it is.
        return false;
    };
    let shown = match kind {
        "text" | "image" | "audio" | "video" => true,
        "application" => {
            matches!(
                sub,
                "xhtml+xml" | "xml" | "json" | "javascript" | "ecmascript" | "x-javascript"
            ) || sub.ends_with("+xml")
                || sub.ends_with("+json")
        }
        _ => false,
    };
    !shown
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                http::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn attachments_and_types_servo_cannot_show_are_downloads() {
        let download = |pairs: &[(&str, &str)]| is_download(200, &headers(pairs));
        assert!(download(&[
            ("content-disposition", "attachment; filename=\"a.html\""),
            ("content-type", "text/html")
        ]));
        assert!(download(&[("content-disposition", "Attachment")]));
        assert!(download(&[("content-type", "application/zip")]));
        assert!(download(&[("content-type", "application/octet-stream")]));
        assert!(download(&[("content-type", "application/x-msdownload")]));
        assert!(download(&[("content-type", "application/pdf")]));
        assert!(download(&[("content-type", "font/woff2")]));

        assert!(!download(&[("content-type", "text/html; charset=utf-8")]));
        assert!(!download(&[
            ("content-disposition", "inline"),
            ("content-type", "text/plain")
        ]));
        assert!(!download(&[("content-type", "image/png")]));
        assert!(!download(&[("content-type", "video/mp4")]));
        assert!(!download(&[("content-type", "application/json")]));
        assert!(!download(&[("content-type", "application/atom+xml")]));
        assert!(!download(&[]), "no type: Servo sniffs it");
        assert!(!download(&[("content-type", "nonsense")]));
    }

    #[test]
    fn error_pages_and_empty_answers_are_shown() {
        let zip = headers(&[("content-type", "application/zip")]);
        assert!(!is_download(404, &zip));
        assert!(!is_download(204, &zip));
        assert!(!is_download(302, &zip));
        assert!(is_download(206, &zip));
    }
}
