/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Velocity: each view's own route to the network.
//!
//! Servo has one network for the whole program: one proxy, from the
//! preferences. Velocity gives tabs different routes - a tab bound to a
//! proxy goes through its own gateway, others through the default one or
//! directly - and a tab bound to a proxy must never reach a site any other
//! way (the kill switch). So the browser tells, for each view, its route
//! ([`set_route`]); every HTTP request and WebSocket of that view takes
//! that route, over connections of its own (a pool per route, never shared
//! with another route). Once the browser has set any route, a request of a
//! view it gave none, or of no view at all, is refused - never sent
//! directly.

use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use servo_base::id::WebViewId;

/// How a view reaches the network.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    /// Straight to the site.
    Direct,
    /// Through this HTTP proxy (`http://127.0.0.1:PORT`), tunnelling every
    /// connection with `CONNECT`.
    Proxy(String),
}

/// What a request does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    /// No routes are set: the preferences' proxy, as Servo has it.
    Default,
    /// The view's route.
    Route(Route),
    /// Routes are set, and this request has none: it is not sent.
    Refused,
}

static ROUTES: RwLock<Option<HashMap<WebViewId, Route>>> = RwLock::new(None);
/// Set once the browser gives any route, and never cleared: from then on a
/// request without one is refused.
static ROUTING: AtomicBool = AtomicBool::new(false);

/// `webview` reaches the network through `proxy` (None: directly). Set
/// before its first load, and again when it changes.
pub fn set_route(webview: WebViewId, proxy: Option<String>) {
    ROUTING.store(true, Ordering::SeqCst);
    let route = match proxy {
        Some(proxy) => Route::Proxy(proxy),
        None => Route::Direct,
    };
    if let Ok(mut routes) = ROUTES.write() {
        routes
            .get_or_insert_with(HashMap::new)
            .insert(webview, route);
    }
}

/// `webview` must not reach the network at all: every request of it is
/// refused (its route is one the browser cannot give, such as the system's
/// proxy). The same as a view given no route, without first giving it one.
pub fn refuse_route(webview: WebViewId) {
    ROUTING.store(true, Ordering::SeqCst);
    clear_route(webview);
}

/// `webview` closed.
pub fn clear_route(webview: WebViewId) {
    if let Ok(mut routes) = ROUTES.write()
        && let Some(routes) = routes.as_mut()
    {
        routes.remove(&webview);
    }
}

/// The way a request of `webview` goes.
pub fn way_for(webview: Option<WebViewId>) -> Way {
    if !ROUTING.load(Ordering::SeqCst) {
        return Way::Default;
    }
    let Some(webview) = webview else {
        return Way::Refused;
    };
    let Ok(routes) = ROUTES.read() else {
        return Way::Refused;
    };
    match routes.as_ref().and_then(|routes| routes.get(&webview)) {
        Some(route) => Way::Route(route.clone()),
        None => Way::Refused,
    }
}
