//! Main-frame responses observed on CEF's IO thread and consumed by the UI.
//! A request handler has its own identity, even on a reload of the same URL.
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
pub struct RequestId(Arc<()>);

#[derive(Default)]
struct Response {
    id: RequestId,
    url: String,
    status: i32,
    empty_error: bool,
}

#[derive(Default)]
pub struct MainResponse(Mutex<Response>);

impl MainResponse {
    pub fn begin(&self, url: String) -> RequestId {
        let next = Response {
            url,
            ..Default::default()
        };
        let id = next.id.clone();
        if let Ok(mut active) = self.0.lock() {
            *active = next;
        }
        id
    }

    fn update(&self, id: &RequestId, change: impl FnOnce(&mut Response)) {
        if let Ok(mut active) = self.0.lock() {
            if Arc::ptr_eq(&active.id.0, &id.0) {
                change(&mut active);
            }
        }
    }

    pub fn received(&self, id: &RequestId, status: i32) {
        self.update(id, |active| {
            active.status = status;
            active.empty_error = false;
        });
    }

    pub fn complete(&self, id: &RequestId, url: String, status: i32, bytes: i64) {
        self.update(id, |active| {
            active.url = url;
            active.status = status;
            active.empty_error = status >= 400 && bytes == 0;
        });
    }

    pub fn url(&self) -> String {
        self.0
            .lock()
            .map(|active| active.url.clone())
            .unwrap_or_default()
    }

    pub fn status(&self) -> i32 {
        self.0
            .lock()
            .map(|active| active.status)
            .unwrap_or_default()
    }

    pub fn empty_error_url(&self, status: i32) -> Option<String> {
        if status < 400 {
            return None;
        }
        let active = self.0.lock().ok()?;
        (active.empty_error && active.status == status).then(|| active.url.clone())
    }

    pub fn failure_status(&self, url: &str) -> i32 {
        let Ok(active) = self.0.lock() else { return 0 };
        // Fragments are not sent in the network request.
        if active.url.split('#').next() == url.split('#').next() {
            active.status
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "https://shop.example/login";
    const B: &str = "https://shop.example/cart";

    #[test]
    fn new_request_does_not_inherit_rate_limit_or_blank_error() {
        let page = MainResponse::default();
        let old = page.begin(A.into());
        page.received(&old, 429);
        page.complete(&old, A.into(), 429, 0);
        assert_eq!(page.empty_error_url(429).as_deref(), Some(A));
        let _new = page.begin(B.into());
        assert_eq!(page.status(), 0);
        assert_eq!(page.empty_error_url(429), None);
    }

    #[test]
    fn late_callbacks_cannot_replace_the_next_page_or_reload() {
        for next in [A, B] {
            let page = MainResponse::default();
            let old = page.begin(A.into());
            let current = page.begin(next.into());
            page.received(&current, 200);
            page.complete(&current, next.into(), 200, 1024);
            page.received(&old, 403);
            page.complete(&old, A.into(), 403, 0);
            assert_eq!(page.url(), next);
            assert_eq!(page.status(), 200);
            assert_eq!(page.empty_error_url(403), None);
        }
    }

    #[test]
    fn keeps_site_supplied_error_pages_and_redirect_target() {
        let page = MainResponse::default();
        let req = page.begin(A.into());
        page.received(&req, 429);
        page.complete(&req, B.into(), 429, 150);
        assert_eq!(page.empty_error_url(429), None);
        assert_eq!(page.failure_status(B), 429);
        assert_eq!(page.failure_status(&format!("{B}#step")), 429);
        assert_eq!(page.failure_status(A), 0);
    }

    #[test]
    fn empty_error_must_match_the_status_reported_by_the_view() {
        let page = MainResponse::default();
        let req = page.begin(A.into());
        page.received(&req, 404);
        page.complete(&req, A.into(), 404, 0);
        assert_eq!(page.empty_error_url(200), None);
        assert_eq!(page.empty_error_url(404).as_deref(), Some(A));
    }

    #[test]
    fn unknown_length_and_query_mismatch_are_handled_strictly() {
        let page = MainResponse::default();
        let req = page.begin(format!("{A}?v=1"));
        page.received(&req, 502);
        page.complete(&req, format!("{A}?v=1"), 502, -1);
        assert_eq!(page.empty_error_url(502), None);
        assert_eq!(page.failure_status(&format!("{A}?v=1#top")), 502);
        assert_eq!(page.failure_status(&format!("{A}?v=2")), 0);
        assert_eq!(page.failure_status(A), 0);
    }
}
