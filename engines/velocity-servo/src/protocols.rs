//! The browser's own documents, served to Servo: the interface at
//! `https://velocity-ui.localhost/` and the internal pages at
//! `https://velocity-internal.localhost/` (`UrlFlavor::HttpsLocalhost`),
//! from the files built into the program - the same files, headers and
//! refusals as the WebView2 browser serves (`velocity_browser::ui::serve`).
//!
//! Why not schemes of their own, as with WebView2: Servo gives a scheme it
//! does not know an opaque origin, on which a document's own scripts and
//! styles are not its own ('self' matches nothing) and no storage works.
//! These addresses are answered here, from Servo's request interception,
//! and never reach the network; a tab cannot be sent to them
//! (`navigation::internal::targets_reserved_origin`).

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use servo::{WebResourceLoad, WebResourceResponse};
use velocity_browser::{navigation::internal::UrlFlavor, ui::Bundle};

/// The bundle an address is in, if it is one of the browser's documents.
fn bundle_of(url: &url::Url) -> Option<Bundle> {
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?;
    [Bundle::Ui, Bundle::Internal]
        .into_iter()
        .find(|bundle| host.eq_ignore_ascii_case(&format!("{}.localhost", bundle.protocol())))
}

/// Answers `load` if it asks for one of the browser's documents; otherwise
/// gives it back, for the network.
pub fn serve(load: WebResourceLoad) -> Option<WebResourceLoad> {
    let url = load.request().url.clone().into_url();
    let Some(bundle) = bundle_of(&url) else {
        return Some(load);
    };
    // `ui::serve` reads the address as `<scheme>://localhost/...`.
    let origin = UrlFlavor::HttpsLocalhost.origin(bundle.protocol());
    let address = format!(
        "{}{}",
        UrlFlavor::CustomScheme.origin(bundle.protocol()),
        &url.as_str()[origin.len().min(url.as_str().len())..]
    );
    let request = load.request();
    // What the request is for, as `Sec-Fetch-Dest` says it: the
    // browser's documents are refused to frames.
    let destination = format!("{:?}", request.destination).to_ascii_lowercase();
    let fetch_dest = request
        .headers
        .get("sec-fetch-dest")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .or_else(|| (destination != "none").then_some(destination));
    let asset = velocity_browser::ui::serve(
        bundle,
        &address,
        request.method.as_str(),
        fetch_dest.as_deref(),
    );

    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(asset.content_type) {
        headers.insert(http::header::CONTENT_TYPE, value);
    }
    for (name, value) in &asset.headers {
        match (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            (Ok(name), Ok(value)) => {
                headers.insert(name, value);
            }
            _ => {
                // A header that cannot be sent is a broken promise (a
                // security policy, say): no document rather than one
                // without it.
                tracing::error!(
                    header = name,
                    "a header of the browser's document cannot be sent"
                );
                let mut refused = load.intercept(
                    WebResourceResponse::new(url).status_code(StatusCode::INTERNAL_SERVER_ERROR),
                );
                refused.send_body_data(Vec::new());
                refused.finish();
                return None;
            }
        }
    }
    let status = StatusCode::from_u16(asset.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut answer = load.intercept(
        WebResourceResponse::new(url)
            .status_code(status)
            .headers(headers),
    );
    answer.send_body_data(asset.body.into_owned());
    answer.finish();
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_reserved_hosts_over_https_are_the_browsers() {
        let bundle = |url: &str| bundle_of(&url::Url::parse(url).unwrap());
        assert_eq!(
            bundle("https://velocity-ui.localhost/chrome.html"),
            Some(Bundle::Ui)
        );
        assert_eq!(
            bundle("https://velocity-internal.localhost/pages/settings.html"),
            Some(Bundle::Internal)
        );
        assert_eq!(bundle("http://velocity-ui.localhost/chrome.html"), None);
        assert_eq!(
            bundle("https://velocity-ui.localhost:444/chrome.html"),
            None
        );
        assert_eq!(bundle("https://velocity-ui.localhost.example.com/"), None);
        assert_eq!(bundle("https://example.com/"), None);
    }
}
