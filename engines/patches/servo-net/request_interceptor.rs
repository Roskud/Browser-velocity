/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use content_security_policy::Destination;
use embedder_traits::{GenericEmbedderProxy, WebResourceRequest, WebResourceResponseMsg};
use log::error;
use net_traits::http_status::HttpStatus;
use net_traits::request::Request;
use net_traits::response::{Response, ResponseBody};
use net_traits::{NetworkError, ResourceFetchTimingContainer};

use crate::embedder::NetToEmbedderMsg;

#[derive(Clone)]
pub struct RequestInterceptor {
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
}

impl RequestInterceptor {
    pub fn new(embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>) -> RequestInterceptor {
        RequestInterceptor { embedder_proxy }
    }

    pub(crate) async fn intercept_request(
        &self,
        request: &mut Request,
        response: &mut Option<Response>,
        timing_info: &ResourceFetchTimingContainer,
    ) {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let is_for_main_frame = matches!(request.destination, Destination::Document);
        let web_resource_request = WebResourceRequest {
            method: request.method.clone(),
            // Velocity: the address being fetched now - after a redirect,
            // where it leads, not the first address of the request.
            url: request.current_url(),
            headers: request.headers.clone(),
            destination: request.destination,
            referrer_url: request.referrer.to_url().cloned(),
            is_for_main_frame,
            is_redirect: request.redirect_count > 0,
        };

        self.embedder_proxy
            .send(NetToEmbedderMsg::WebResourceRequested(
                request.target_webview_id,
                web_resource_request,
                sender,
            ));

        // TODO: use done_chan and run in CoreResourceThreadPool.
        let mut accumulated_body = Vec::new();
        while let Some(message) = receiver.recv().await {
            match message {
                WebResourceResponseMsg::Start(webresource_response) => {
                    let timing = timing_info.inner().clone();
                    let mut response_override =
                        Response::new(webresource_response.url.into(), timing);
                    response_override.headers = webresource_response.headers;
                    response_override.status = HttpStatus::new(
                        webresource_response.status_code,
                        webresource_response.status_message,
                    );
                    *response = Some(response_override);
                },
                WebResourceResponseMsg::SendBodyData(data) => {
                    accumulated_body.push(data);
                },
                WebResourceResponseMsg::FinishLoad => {
                    if accumulated_body.is_empty() {
                        break;
                    }
                    let Some(response) = response.as_mut() else {
                        error!("Received unexpected FinishLoad message");
                        break;
                    };
                    *response.body.lock() =
                        ResponseBody::Done(accumulated_body.into_iter().flatten().collect());
                    break;
                },
                WebResourceResponseMsg::CancelLoad => {
                    *response = Some(Response::network_error(NetworkError::LoadCancelled));
                    break;
                },
                WebResourceResponseMsg::DoNotIntercept => break,
            }
        }

        // Velocity: header changes. The embedder answered with the header
        // `x-velocity-modify-request` and, in `x-velocity-req-set`,
        // `-append` and `-remove` (each as many times as there are changes,
        // `name: value`), what an extension's network rule changes in the
        // request's headers: they are changed here and the request goes on
        // to the network as itself, the answer is not its response. The
        // headers only the browser may set are never changed.
        let changes = response
            .as_ref()
            .filter(|answer| answer.headers.contains_key(VELOCITY_MODIFY_REQUEST))
            .map(|answer| answer.headers.clone());
        if let Some(changes) = changes {
            let editable = |name: &http::HeaderName| {
                !VELOCITY_FIXED_HEADERS.contains(&name.as_str())
            };
            let parse = |text: &str| -> Option<(http::HeaderName, http::HeaderValue)> {
                let (name, value) = text.split_once(": ").unwrap_or((text, ""));
                let name = http::HeaderName::from_bytes(name.as_bytes()).ok()?;
                let value = http::HeaderValue::from_str(value).ok()?;
                editable(&name).then_some((name, value))
            };
            for text in changes
                .get_all(VELOCITY_REQUEST_REMOVE)
                .iter()
                .filter_map(|value| value.to_str().ok())
            {
                if let Some((name, _)) = parse(text) {
                    request.headers.remove(name);
                }
            }
            for text in changes
                .get_all(VELOCITY_REQUEST_SET)
                .iter()
                .filter_map(|value| value.to_str().ok())
            {
                if let Some((name, value)) = parse(text) {
                    request.headers.insert(name, value);
                }
            }
            for text in changes
                .get_all(VELOCITY_REQUEST_APPEND)
                .iter()
                .filter_map(|value| value.to_str().ok())
            {
                if let Some((name, value)) = parse(text) {
                    request.headers.append(name, value);
                }
            }
            // What the response to this request is to be changed by.
            let mut later = Vec::new();
            for (key, change) in [
                (VELOCITY_RESPONSE_SET, crate::velocity_responses::Change::Set),
                (VELOCITY_RESPONSE_APPEND, crate::velocity_responses::Change::Append),
                (VELOCITY_RESPONSE_REMOVE, crate::velocity_responses::Change::Remove),
            ] {
                for text in changes
                    .get_all(key)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                {
                    let (name, value) = text.split_once(": ").unwrap_or((text, ""));
                    if let (Ok(name), Ok(value)) = (
                        http::HeaderName::from_bytes(name.as_bytes()),
                        http::HeaderValue::from_str(value),
                    ) {
                        later.push(crate::velocity_responses::Edit {
                            name,
                            change,
                            value,
                        });
                    }
                }
            }
            crate::velocity_responses::plan(
                request.target_webview_id,
                request.current_url().as_str(),
                later,
            );
            *response = None;
            return;
        }

        // Velocity: an internal redirect. The embedder answered with a 307,
        // its `Location` and the header `x-velocity-internal-redirect` (an
        // extension's network rule sends the request elsewhere, as Chrome
        // does it): the request goes on to that address, instead of the
        // 307 being its response - Servo follows no redirect of an answer
        // it is given.
        let location = response
            .as_ref()
            .filter(|answer| {
                answer.status.raw_code() == 307 &&
                    answer.headers.contains_key(VELOCITY_INTERNAL_REDIRECT)
            })
            .and_then(|answer| answer.headers.get(http::header::LOCATION))
            .and_then(|value| value.to_str().ok())
            .and_then(|location| servo_url::ServoUrl::parse(location).ok())
            .filter(|location| location.scheme() != "javascript");
        if let Some(location) = location {
            request
                .url_list
                .push(net_traits::blob_url_store::UrlWithBlobClaim::from_url_without_having_claimed_blob(location));
            request.redirect_count += 1;
            *response = None;
        }
    }
}

/// Velocity: the header of an embedder's answer that makes it an internal
/// redirect (see `intercept_request`).
pub const VELOCITY_INTERNAL_REDIRECT: &str = "x-velocity-internal-redirect";

/// Velocity: the header of an embedder's answer that makes it a change of
/// the request's headers, and the ones that carry the changes (see
/// `intercept_request`).
pub const VELOCITY_MODIFY_REQUEST: &str = "x-velocity-modify-request";
pub const VELOCITY_REQUEST_SET: &str = "x-velocity-req-set";
pub const VELOCITY_REQUEST_APPEND: &str = "x-velocity-req-append";
pub const VELOCITY_REQUEST_REMOVE: &str = "x-velocity-req-remove";
/// The same, for the headers of the response to come.
pub const VELOCITY_RESPONSE_SET: &str = "x-velocity-res-set";
pub const VELOCITY_RESPONSE_APPEND: &str = "x-velocity-res-append";
pub const VELOCITY_RESPONSE_REMOVE: &str = "x-velocity-res-remove";

/// Velocity: the headers of a request only the browser sets; no change
/// reaches them (the same list as the extensions' runtime keeps).
const VELOCITY_FIXED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "proxy-authorization",
    "proxy-connection",
];
