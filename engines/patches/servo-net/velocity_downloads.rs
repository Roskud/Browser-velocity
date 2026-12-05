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

use std::sync::OnceLock;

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
}

/// Where the browser takes a download's body.
pub trait DownloadSink: Send {
    /// The next part of the body, decoded. False: stop (the user cancelled).
    fn chunk(&mut self, bytes: &[u8]) -> bool;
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
