//! Content blocking on Servo (agent B; docs/SERVO-NETWORK.md): each web
//! request a tab's page makes is weighed by the browser's filter, the same
//! decision as with WebView2 (`velocity_browser::privacy::verdict`), from
//! Servo's request interception.

use http::{HeaderMap, HeaderValue, StatusCode};
use servo::{WebResourceLoad, WebResourceResponse};
use velocity_browser::{
    extensions::runtime::{
        calls::NetAction,
        dnr::{HeaderChange, HeaderEdit, RequestInfo, ResourceType},
    },
    privacy::verdict::{Purpose, Verdict, verdict},
    webview::host::ContentShared,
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
/// it (a harmless script), and tells `blocked` its address; gives it back
/// otherwise.
pub fn apply(
    shared: &ContentShared,
    load: WebResourceLoad,
    blocked: impl FnOnce(String),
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
    blocked(url.into());
    None
}

/// The extensions' network rules (`declarativeNetRequest`, the runtime's
/// `Host::net_request`) on a request of tab `tab`: blocked (an empty 403),
/// sent elsewhere (an internal redirect, engines/patches/servo-net item 9),
/// or given back to go on. `page`: the address of the tab's page, the
/// request's initiator (none for the page itself).
pub fn by_extensions(
    load: WebResourceLoad,
    tab: u64,
    page: Option<&str>,
    rules: impl FnOnce(&RequestInfo) -> Option<NetAction>,
) -> Option<(WebResourceLoad, Vec<HeaderEdit>)> {
    let request = load.request();
    let url = request.url.clone().into_url();
    let page = page.and_then(|page| servo_url::ServoUrl::parse(page).ok());
    let initiator = (!request.is_for_main_frame)
        .then(|| {
            page.as_ref()
                .and_then(|page| page.host_str().map(str::to_string))
        })
        .flatten();
    let headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
        })
        .collect();
    let info = RequestInfo {
        url: &url,
        method: request.method.as_str(),
        resource_type: resource_type(request),
        initiator: initiator.as_deref(),
        third_party: !request.is_for_main_frame
            && page
                .as_ref()
                .is_some_and(|page| third_party(&request.url, page)),
        tab: Some(tab),
        headers: &headers,
    };
    // Nothing of the rules' to do: the request goes on - to the browser's
    // own filter too.
    let Some(action) = rules(&info) else {
        return Some((load, Vec::new()));
    };
    let (status, headers) = match action {
        NetAction::Block => (StatusCode::FORBIDDEN, HeaderMap::new()),
        NetAction::ModifyHeaders(edits) => return Some((load, edits)),
        NetAction::Redirect(to) => {
            let mut headers = HeaderMap::new();
            let Ok(location) = HeaderValue::from_str(&to) else {
                return Some((load, Vec::new()));
            };
            headers.insert(http::header::LOCATION, location);
            headers.insert(
                net::request_interceptor::VELOCITY_INTERNAL_REDIRECT,
                HeaderValue::from_static("1"),
            );
            (StatusCode::TEMPORARY_REDIRECT, headers)
        }
    };
    let response = load.intercept(
        WebResourceResponse::new(url)
            .status_code(status)
            .headers(headers),
    );
    response.finish();
    None
}

/// Lets `load` go on with its headers changed (what an extension's network
/// rule asks): the network layer reads this answer for the changes and sends
/// the request itself (engines/patches/servo-net item 13). Called with what
/// [`by_extensions`] gave back once the browser's own filter let it through.
pub fn modify_headers(load: WebResourceLoad, edits: &[HeaderEdit]) {
    let url = load.request().url.clone().into_url();
    let mut headers = HeaderMap::new();
    headers.insert(
        net::request_interceptor::VELOCITY_MODIFY_REQUEST,
        HeaderValue::from_static("1"),
    );
    for edit in edits {
        let Ok(value) = HeaderValue::from_str(&format!("{}: {}", edit.name, edit.value)) else {
            continue;
        };
        use net::request_interceptor as words;
        let key = match (edit.response, edit.change) {
            (false, HeaderChange::Set) => words::VELOCITY_REQUEST_SET,
            (false, HeaderChange::Append) => words::VELOCITY_REQUEST_APPEND,
            (false, HeaderChange::Remove) => words::VELOCITY_REQUEST_REMOVE,
            (true, HeaderChange::Set) => words::VELOCITY_RESPONSE_SET,
            (true, HeaderChange::Append) => words::VELOCITY_RESPONSE_APPEND,
            (true, HeaderChange::Remove) => words::VELOCITY_RESPONSE_REMOVE,
        };
        headers.append(key, value);
    }
    let response = load.intercept(
        WebResourceResponse::new(url)
            .status_code(StatusCode::OK)
            .headers(headers),
    );
    response.finish();
}

/// Is a request to `url` from a page at `page` to another site (its
/// registrable domain, by the public suffix list)?
fn third_party(url: &servo_url::ServoUrl, page: &servo_url::ServoUrl) -> bool {
    use net_traits::pub_domains::registered_domain_name;
    match (registered_domain_name(url), registered_domain_name(page)) {
        (Some(request), Some(page)) => request != page,
        _ => url.host_str() != page.host_str(),
    }
}

/// The rules' type of a request, from what Servo says of it.
fn resource_type(request: &servo::WebResourceRequest) -> ResourceType {
    if request.is_for_main_frame {
        return ResourceType::MainFrame;
    }
    match format!("{:?}", request.destination)
        .to_ascii_lowercase()
        .as_str()
    {
        "document" | "iframe" | "frame" => ResourceType::SubFrame,
        "script" | "worker" | "sharedworker" | "serviceworker" | "audioworklet"
        | "paintworklet" => ResourceType::Script,
        "style" | "xslt" => ResourceType::Stylesheet,
        "image" => ResourceType::Image,
        "font" => ResourceType::Font,
        "audio" | "video" | "track" => ResourceType::Media,
        "object" | "embed" => ResourceType::Object,
        "report" => ResourceType::CspReport,
        "none" | "" => match request.url.scheme() {
            "ws" | "wss" => ResourceType::WebSocket,
            _ => ResourceType::XmlHttpRequest,
        },
        _ => ResourceType::Other,
    }
}
