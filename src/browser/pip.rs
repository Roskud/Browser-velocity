//! Picture in picture: a tab's video in a floating window (`pip.js`).

/// What the page answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Opened,
    Closed,
    NoVideo,
    Refused,
    Failed,
}

pub const SCRIPT: &str = include_str!("pip.js");

/// The parameters of DevTools' `Runtime.evaluate` that run the script as a
/// user's action and wait for its answer.
pub fn evaluate_params() -> String {
    serde_json::json!({
        "expression": SCRIPT,
        "userGesture": true,
        "awaitPromise": true,
        "returnByValue": true,
    })
    .to_string()
}

/// Reads DevTools' answer (`{"result":{"type":"string","value":...}}`).
pub fn outcome(answer: &str) -> Outcome {
    let value: serde_json::Value = serde_json::from_str(answer).unwrap_or_default();
    match value["result"]["value"].as_str().unwrap_or("") {
        "opened" => Outcome::Opened,
        "closed" => Outcome::Closed,
        "none" => Outcome::NoVideo,
        "refused" => Outcome::Refused,
        _ => Outcome::Failed,
    }
}

/// The notice for an outcome, if one is due.
pub fn toast_key(outcome: Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::Opened | Outcome::Closed => None,
        Outcome::NoVideo => Some("toast.pip_no_video"),
        Outcome::Refused => Some("toast.pip_refused"),
        Outcome::Failed => Some("toast.pip_failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_runs_as_a_users_action_and_its_answer_is_awaited() {
        let params: serde_json::Value = serde_json::from_str(&evaluate_params()).unwrap();
        assert_eq!(params["userGesture"], true);
        assert_eq!(params["awaitPromise"], true);
        assert!(params["expression"]
            .as_str()
            .unwrap()
            .contains("requestPictureInPicture"));
        assert!(SCRIPT.contains("node.shadowRoot"));
        assert!(SCRIPT.contains("contentDocument"));
    }

    #[test]
    fn the_answer_is_read_and_told() {
        let answer = |word: &str| format!(r#"{{"result":{{"type":"string","value":"{word}"}}}}"#);
        assert_eq!(outcome(&answer("opened")), Outcome::Opened);
        assert_eq!(outcome(&answer("closed")), Outcome::Closed);
        assert_eq!(outcome(&answer("none")), Outcome::NoVideo);
        assert_eq!(outcome(&answer("refused")), Outcome::Refused);
        assert_eq!(outcome(""), Outcome::Failed);
        assert_eq!(toast_key(Outcome::Opened), None);
        assert_eq!(toast_key(Outcome::NoVideo), Some("toast.pip_no_video"));
    }
}
