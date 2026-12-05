//! Content blocking on Servo (agent B; docs/SERVO-NETWORK.md): each web
//! request a tab's page makes is weighed by the browser's filter, the same
//! decision as with WebView2 (`velocity_browser::privacy::verdict`), from
//! Servo's request interception.

use http::{HeaderMap, HeaderValue, StatusCode};
use servo::{WebResourceLoad, WebResourceResponse};
use velocity_browser::{
    privacy::verdict::{Purpose, Verdict, verdict},
    webview::{
        events::ViewEvent,
        host::{ContentShared, ViewSink},
    },
};

/// What the request is for: Servo says whether it is the tab's page, and
/// its destination (`script`, `image`, ...).
fn purpose(load: &WebResourceLoad) -> Purpose {
    let request = load.request();
    if request.is_for_main_frame {
        Purpose::Page
    } else if format!("{:?}", request.destination).eq_ignore_ascii_case("script") {
        Purpose::Script
    } else {
        Purpose::Other
    }
}

/// The filter's answer for `load` in a tab.
pub fn decide(shared: &ContentShared, load: &WebResourceLoad) -> Verdict {
    let url = load.request().url.as_str().to_string();
    let page = {
        let current = shared.current_url.borrow();
        // Before the first page is shown, the page is the one being loaded.
        if current.is_empty() || current.starts_with("about:") {
            shared.pending_url.borrow().clone()
        } else {
            current.clone()
        }
    };
    verdict(&shared.filter, &url, &page, purpose(load))
}

/// Answers `load` if the filter refuses it (an empty 403) or stands in for
/// it (a harmless script), and tells the tab; gives it back otherwise.
pub fn apply(
    shared: &ContentShared,
    sink: &ViewSink,
    load: WebResourceLoad,
) -> Option<WebResourceLoad> {
    let answer = match decide(shared, &load) {
        Verdict::Allow => return Some(load),
        Verdict::Block => None,
        Verdict::StandIn(script) => Some(script),
    };
    let url = load.request().url.clone().into_url();
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    let (status, body) = match answer {
        Some(script) => {
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            );
            (StatusCode::OK, script.as_bytes().to_vec())
        }
        None => (StatusCode::FORBIDDEN, Vec::new()),
    };
    let mut response = load.intercept(
        WebResourceResponse::new(url.clone())
            .status_code(status)
            .headers(headers),
    );
    response.send_body_data(body);
    response.finish();
    sink.send(ViewEvent::Blocked { url: url.into() });
    None
}
