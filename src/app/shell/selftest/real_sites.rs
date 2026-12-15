//! Network-dependent checks, kept separate from deterministic local fixtures.
use super::{main_window_id, App, Arc, Duration, Instant, Poll, SelfTest, TabId, TabState};
use crate::app::shell::watchdog;

/// The sites of `step_real_sites`: heavy pages of the kinds most used.
pub(super) const REAL_SITES: &[&str] = &[
    "https://en.wikipedia.org/wiki/Web_browser",
    "https://www.youtube.com/",
    "https://github.com/",
    "https://www.reddit.com/",
    "https://developer.mozilla.org/en-US/docs/Web/HTML",
    "https://news.ycombinator.com/",
];
/// Set (to anything) where the web can be reached: `step_real_sites` runs.
pub(super) const REAL_SITES_ENV: &str = "VELOCITY_SELFTEST_REAL_SITES";

pub(super) struct RealSitesCheck {
    index: usize,
    tab: Option<TabId>,
    front: TabId,
    since: Instant,
    stalls_before: usize,
    done: Vec<String>,
    blocked: Vec<String>,
    failures: Vec<String>,
    probe: Option<Arc<std::sync::Mutex<Option<String>>>>,
    last_probe: Option<Instant>,
}

/// Real, heavy sites open one after another in the tab in front, as a user
/// opens them: each loads, no page's renderer goes down, and the browser
/// keeps responding all along.
pub(super) fn step_real_sites(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if std::env::var_os(REAL_SITES_ENV).is_none() {
        return Poll::Skip(format!(
            "{REAL_SITES_ENV} is not set: the web is not to be reached"
        ));
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        test.real_sites = Some(RealSitesCheck {
            index: 0,
            tab: None,
            front,
            since: Instant::now(),
            stalls_before: watchdog::stalls().len(),
            done: Vec::new(),
            blocked: Vec::new(),
            failures: Vec::new(),
            probe: None,
            last_probe: None,
        });
        return Poll::Pending;
    }
    let Some(check) = test.real_sites.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(tab) = check.tab else {
        if check.index >= REAL_SITES.len() {
            win.activate_tab(core, check.front);
            let stalls = watchdog::stalls();
            let new_stalls = &stalls[check.stalls_before.min(stalls.len())..];
            let line = check.done.join("; ");
            if !new_stalls.is_empty() {
                return Poll::Fail(format!(
                    "the browser stopped responding: {}; {line}",
                    new_stalls.join("; ")
                ));
            }
            if !check.failures.is_empty() {
                return Poll::Fail(format!("{}; {line}", check.failures.join("; ")));
            }
            if !check.blocked.is_empty() {
                return Poll::Skip(format!(
                    "content not verified: {}; {line}",
                    check.blocked.join("; ")
                ));
            }
            return Poll::Pass(line);
        }
        check.tab = Some(win.open_tab(
            core,
            REAL_SITES[check.index],
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        check.since = Instant::now();
        return Poll::Pending;
    };
    let site = REAL_SITES[check.index];
    let Some(shown) = win
        .strip
        .get(tab)
        .map(|tab| (tab.loading, tab.state, tab.title.clone(), tab.error.clone()))
    else {
        return Poll::Fail(format!("the tab of {site} went"));
    };
    if shown.1 == TabState::Crashed {
        return Poll::Fail(format!("the page's renderer went down on {site}"));
    }
    let elapsed = check.since.elapsed();
    if shown.0 && elapsed < Duration::from_secs(30) {
        return Poll::Pending;
    }
    let host = site.split('/').nth(2).unwrap_or(site);
    if shown.0 {
        check
            .failures
            .push(format!("{host} still loading after 30 s"));
    } else if let Some(error) = shown.3 {
        check
            .failures
            .push(format!("{host} navigation failed: {error}"));
    } else if challenge(&shown.2) {
        check
            .blocked
            .push(format!("{host} requested human verification"));
    } else if let Some(slot) = &check.probe {
        let reply = slot.lock().ok().and_then(|mut slot| slot.take());
        match reply.as_deref().map(probe_result) {
            Some(Probe::Loaded) => {}
            Some(Probe::Blocked) => check
                .blocked
                .push(format!("{host} requested human verification")),
            Some(Probe::Missing) if elapsed < Duration::from_secs(8) => {
                check.probe = None;
                return Poll::Pending;
            }
            None if elapsed < Duration::from_secs(30) => return Poll::Pending,
            _ => check
                .failures
                .push(format!("{host} expected page content missing")),
        }
    } else if check
        .last_probe
        .is_some_and(|at| at.elapsed() < Duration::from_millis(250))
    {
        return Poll::Pending;
    } else if let Some(view) = win.view(tab) {
        let slot = Arc::new(std::sync::Mutex::new(None));
        check.probe = Some(slot.clone());
        check.last_probe = Some(Instant::now());
        view.eval_with_result(CONTENT, move |result| {
            if let Ok(mut reply) = slot.lock() {
                *reply = Some(result);
            }
        });
        return Poll::Pending;
    } else {
        check.failures.push(format!("{host} has no view"));
    }
    check.probe = None;
    check.last_probe = None;
    check.done.push(format!(
        "{host} in {} ms ({:?})",
        elapsed.as_millis(),
        shown.2
    ));
    win.close_tab(core, tab);
    check.tab = None;
    check.index += 1;
    Poll::Pending
}

// Inspect only the public page's structure. No account data leaves the view.
const CONTENT: &str = r##"(() => {
  const text = ((document.body && document.body.innerText) || "").slice(0, 2000);
  if (!text.trim()) return false;
  if (/whoa there, pardner|you've been blocked|network security|prove your humanity|verify you are human|confirm you.?re not a bot|before you continue to youtube/i.test(text)) {
    return "blocked";
  }
  const selector = {
    "en.wikipedia.org": "#mw-content-text p, .mw-parser-output p",
    "www.youtube.com": "ytd-app, ytd-masthead, #masthead-container",
    "github.com": "main h1, main [data-hpc]",
    "www.reddit.com": "shreddit-post, article, reddit-feed",
    "developer.mozilla.org": "main h1, article h1",
    "news.ycombinator.com": "#hnmain .athing .titleline a"
  }[location.hostname];
  return !!selector && !!document.querySelector(selector);
})()"##;

#[derive(Debug, PartialEq)]
enum Probe {
    Loaded,
    Blocked,
    Missing,
    Invalid,
}

// CEF returns JSON.stringify of the script result, including string quotes.
fn probe_result(reply: &str) -> Probe {
    match serde_json::from_str::<serde_json::Value>(reply) {
        Ok(serde_json::Value::Bool(true)) => Probe::Loaded,
        Ok(serde_json::Value::Bool(false)) => Probe::Missing,
        Ok(serde_json::Value::String(reason)) if reason == "blocked" => Probe::Blocked,
        _ => Probe::Invalid,
    }
}

fn challenge(title: &str) -> bool {
    let title = title.trim().to_ascii_lowercase();
    title.ends_with("prove your humanity")
        || title == "just a moment..."
        || title == "verify you are human"
}

#[cfg(test)]
mod tests {
    #[test]
    fn cef_probe_preserves_json_types() {
        use super::{probe_result, Probe};
        assert_eq!(probe_result(r#""blocked""#), Probe::Blocked);
        assert_eq!(probe_result("true"), Probe::Loaded);
        assert_eq!(probe_result("false"), Probe::Missing);
        for invalid in ["", "blocked", "null", r#""true""#, r#""blocked"#] {
            assert_eq!(probe_result(invalid), Probe::Invalid);
        }
    }

    #[test]
    fn challenge_pages_do_not_count_as_loaded_content() {
        assert!(super::challenge("Reddit - Prove your humanity"));
        assert!(super::challenge("Just a moment..."));
        assert!(!super::challenge("Reddit - Dive into anything"));
        assert!(!super::challenge("Web browser - Wikipedia"));
    }
}
