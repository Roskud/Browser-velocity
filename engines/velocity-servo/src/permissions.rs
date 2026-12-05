//! Site permissions on Servo (agent B; docs/SERVO-NETWORK.md): a page's
//! request (camera, location, notifications...) becomes the browser's
//! `ViewEvent::Permission`, under the same names as WebView2's, and waits
//! here until the browser answers it with `resolve` - from its own store of
//! the user's choices, or by asking.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use servo::{PermissionFeature, PermissionRequest};
use velocity_browser::webview::{events::ViewEvent, host::ViewSink};

/// The browser's name of a feature (`privacy::permissions::KINDS`).
pub fn kind_of(feature: PermissionFeature) -> &'static str {
    match feature {
        PermissionFeature::Geolocation => "geolocation",
        // Push messages are shown as notifications.
        PermissionFeature::Notifications | PermissionFeature::Push => "notifications",
        PermissionFeature::Midi => "midi",
        PermissionFeature::Camera => "camera",
        PermissionFeature::Microphone => "microphone",
        _ => "other",
    }
}

/// The site a page's request is from: the origin of `page_url`.
pub fn origin_of(page_url: &str) -> String {
    url::Url::parse(page_url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default()
}

/// One view's requests waiting for the browser's answer.
#[derive(Default)]
pub struct Pending {
    requests: RefCell<HashMap<u64, PermissionRequest>>,
}

/// Request numbers are unique across the views of the process, as with
/// WebView2: a notice that outlived its view must never answer another
/// view's request of the same number.
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

impl Pending {
    /// A page of `page_url` asks: the browser is told, and the request
    /// waits. Notifications are refused at once where the browser does not
    /// offer them (`deny_notifications`, as for WebView2's views).
    pub fn ask(
        &self,
        sink: &ViewSink,
        page_url: &str,
        request: PermissionRequest,
        deny_notifications: bool,
    ) {
        let kind = kind_of(request.feature());
        let origin = origin_of(page_url);
        if (deny_notifications && kind == "notifications") || origin == "null" || origin.is_empty()
        {
            // A page with no site to remember a choice for is refused, as
            // anything that cannot be asked about.
            request.deny();
            return;
        }
        let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        self.requests.borrow_mut().insert(id, request);
        sink.send(ViewEvent::Permission {
            request: id,
            origin,
            kind: kind.to_string(),
            // Servo does not say whether a gesture was behind it: the
            // cautious answer.
            user_initiated: false,
        });
    }

    /// The browser's answer to request `id`: allow, deny, or (None) leave
    /// it to the default, which for a site is no.
    pub fn resolve(&self, id: u64, allow: Option<bool>) {
        let Some(request) = self.requests.borrow_mut().remove(&id) else {
            return;
        };
        if allow == Some(true) {
            request.allow();
        } else {
            request.deny();
        }
    }

    /// The view's page went elsewhere or closed: what it asked is refused.
    pub fn deny_all(&self) {
        for (_, request) in self.requests.borrow_mut().drain() {
            request.deny();
        }
    }
}
