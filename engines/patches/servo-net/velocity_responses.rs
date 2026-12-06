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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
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

/// A response as it came from the network (after the changes asked for), told
/// to the browser: what `webRequest.onHeadersReceived` and its kin speak of.
#[derive(Debug, Clone)]
pub struct Seen {
    pub webview: Option<WebViewId>,
    pub url: String,
    pub method: String,
    pub status: u16,
    pub headers: HeaderMap,
}

type Observer = Box<dyn Fn(Seen) + Send + Sync>;

static OBSERVER: OnceLock<Observer> = OnceLock::new();

/// Does the browser want to be told (it has an extension to tell)? Until it
/// says so, a response costs nothing.
static WANTED: AtomicBool = AtomicBool::new(false);

pub fn set_wanted(wanted: bool) {
    WANTED.store(wanted, Ordering::Relaxed);
}

/// The browser's observer of responses; set once. False if one was set.
pub fn set_observer(observer: impl Fn(Seen) + Send + Sync + 'static) -> bool {
    OBSERVER.set(Box::new(observer)).is_ok()
}

pub(crate) fn observe(
    webview: Option<WebViewId>,
    url: &str,
    method: &str,
    status: u16,
    headers: &HeaderMap,
) {
    if !WANTED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(observer) = OBSERVER.get() {
        observer(Seen {
            webview,
            url: url.to_string(),
            method: method.to_string(),
            status,
            headers: headers.clone(),
        });
    }
}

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
