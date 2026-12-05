//! `chrome.webNavigation`: what happens to the documents of the browser's
//! tabs, told to the extensions that asked for it (the `webNavigation`
//! permission) as Chrome tells it - before a navigation, when its document
//! is committed, when its DOM is ready and when it completed, and when the
//! page changes its address itself (`history.pushState`, a fragment).
//!
//! The engine's layer reports the steps of a tab's top document (frames
//! are not reported: Servo's layer has no frame of its own to tell them
//! by); the runtime words them per extension, and answers `getFrame` and
//! `getAllFrames` for the top frame it knows.

use serde_json::{json, Value};

/// One step of a document's life, as the engine's layer saw it.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// A navigation is about to start.
    BeforeNavigate,
    /// Its document is the tab's now.
    Committed,
    DomContentLoaded,
    Completed,
    /// The page changed its address through `history`.
    HistoryStateUpdated,
    /// Only the fragment changed.
    ReferenceFragmentUpdated,
    /// The navigation failed, with the engine's words for it.
    ErrorOccurred(String),
}

impl Step {
    /// The event's name in `chrome.webNavigation`.
    pub fn event(&self) -> &'static str {
        match self {
            Step::BeforeNavigate => "webNavigation.onBeforeNavigate",
            Step::Committed => "webNavigation.onCommitted",
            Step::DomContentLoaded => "webNavigation.onDOMContentLoaded",
            Step::Completed => "webNavigation.onCompleted",
            Step::HistoryStateUpdated => "webNavigation.onHistoryStateUpdated",
            Step::ReferenceFragmentUpdated => "webNavigation.onReferenceFragmentUpdated",
            Step::ErrorOccurred(_) => "webNavigation.onErrorOccurred",
        }
    }

    /// The event's details for tab `tab`'s top frame at `url`, at `time`
    /// (milliseconds since the epoch).
    pub fn details(&self, tab: u64, url: &str, time: f64) -> Value {
        let mut details = json!({
            "tabId": tab,
            "frameId": 0,
            "parentFrameId": -1,
            "url": url,
            "processId": -1,
            "timeStamp": time,
            "frameType": "outermost_frame",
            "documentLifecycle": "active",
        });
        match self {
            Step::Committed | Step::HistoryStateUpdated | Step::ReferenceFragmentUpdated => {
                // What made it is not known here: a link, as Chrome says
                // when it cannot tell.
                details["transitionType"] = json!("link");
                details["transitionQualifiers"] = json!([]);
            }
            Step::ErrorOccurred(error) => details["error"] = json!(error),
            Step::BeforeNavigate => details["documentLifecycle"] = json!("prerender"),
            _ => {}
        }
        details
    }
}

/// `getFrame`'s and `getAllFrames`' description of a tab's top frame.
pub fn frame(url: &str, error: bool) -> Value {
    json!({
        "errorOccurred": error,
        "url": url,
        "frameId": 0,
        "parentFrameId": -1,
        "processId": -1,
        "frameType": "outermost_frame",
        "documentLifecycle": "active",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_worded_as_chrome_words_it() {
        let committed = Step::Committed.details(3, "https://a.example/", 5.0);
        assert_eq!(Step::Committed.event(), "webNavigation.onCommitted");
        assert_eq!(committed["tabId"], 3);
        assert_eq!(committed["frameId"], 0);
        assert_eq!(committed["parentFrameId"], -1);
        assert_eq!(committed["transitionType"], "link");
        let failed =
            Step::ErrorOccurred("net::ERR_FAILED".into()).details(3, "https://a.example/", 5.0);
        assert_eq!(failed["error"], "net::ERR_FAILED");
        assert!(Step::Completed
            .details(3, "x", 1.0)
            .get("transitionType")
            .is_none());
    }
}
