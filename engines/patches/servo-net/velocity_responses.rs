/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Velocity: changes to the headers of a response.
//!
//! An extension's network rule (`declarativeNetRequest` `modifyHeaders` on
//! `responseHeaders`) is weighed by the browser when the request is made;
//! the browser tells the network layer then (`request_interceptor`), and
//! the changes wait here, by view and address, until the response to that
//! request comes: they are made to its headers before anything reads them
//! (cookies, the page's security policies, the cache). A request the cache
//! answers has no network response and no change is made to it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use http::{HeaderMap, HeaderName, HeaderValue};
use servo_base::id::WebViewId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Set,
    Append,
    Remove,
}

/// One change of a response header.
#[derive(Debug, Clone)]
pub struct Edit {
    pub name: HeaderName,
    pub change: Change,
    pub value: HeaderValue,
}

/// The headers of a response that no change reaches: the message's framing
/// and its coding, which the body is read by.
pub const FIXED_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "content-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
];

struct Plan {
    webview: Option<WebViewId>,
    url: String,
    edits: Vec<Edit>,
    until: Instant,
}

static PLANS: Mutex<Vec<Plan>> = Mutex::new(Vec::new());

/// How long a plan waits for its response.
const FOR: Duration = Duration::from_secs(120);

/// The changes to make to the response to the request of `webview` for
/// `url`.
pub fn plan(webview: Option<WebViewId>, url: &str, edits: Vec<Edit>) {
    let edits: Vec<Edit> = edits
        .into_iter()
        .filter(|edit| !FIXED_HEADERS.contains(&edit.name.as_str()))
        .collect();
    if edits.is_empty() {
        return;
    }
    let Ok(mut plans) = PLANS.lock() else {
        return;
    };
    let now = Instant::now();
    plans.retain(|plan| plan.until > now);
    plans.push(Plan {
        webview,
        url: url.to_string(),
        edits,
        until: now + FOR,
    });
}

/// Makes the planned changes (if any are, for this request) to `headers`.
pub(crate) fn apply(webview: Option<WebViewId>, url: &str, headers: &mut HeaderMap) {
    let Ok(mut plans) = PLANS.lock() else {
        return;
    };
    let now = Instant::now();
    plans.retain(|plan| plan.until > now);
    let Some(at) = plans
        .iter()
        .position(|plan| plan.webview == webview && plan.url == url)
    else {
        return;
    };
    let plan = plans.remove(at);
    drop(plans);
    for edit in plan.edits.iter().filter(|edit| edit.change == Change::Remove) {
        headers.remove(&edit.name);
    }
    for edit in plan.edits.iter().filter(|edit| edit.change == Change::Set) {
        headers.insert(edit.name.clone(), edit.value.clone());
    }
    for edit in plan.edits.iter().filter(|edit| edit.change == Change::Append) {
        headers.append(edit.name.clone(), edit.value.clone());
    }
}
