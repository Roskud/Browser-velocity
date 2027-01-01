//! Request contexts: where a group of pages keeps cookies, cache and site
//! data, and how it reaches the network.
//!
//! A profile has one on disk; a private window has one in memory only (no
//! cache path: nothing of it is written, and it is gone with its last
//! page). The proxy is the browser process's own switch. WebRTC policy is
//! also applied natively per context, before any page is created. Context
//! preferences are available on the UI thread after initialization; writing
//! them requires a non-null CEF error buffer.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use cef::*;

use crate::migration::{Cookie, SameSite};

/// How a context is made.
#[derive(Debug, Clone)]
pub struct ContextSpec {
    /// The context's folder; `None` for a private context, kept in memory.
    pub data_dir: Option<PathBuf>,
    /// `Accept-Language`, e.g. `ru-RU,ru,en`.
    pub languages: String,
    /// Native Chromium WebRTC policy, applied before creating any page.
    pub webrtc_policy: String,
}

/// Why a context could not be set up as asked.
#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("CEF made no request context")]
    NotMade,
    #[error("CEF could not apply the context's policy: {0}")]
    Preference(String),
}

/// What happens once the context is ready (or failed).
type Ready = Box<dyn FnOnce(Result<(), String>)>;

/// Where a context stands: CEF readies it in a moment, and the browser's
/// settings - the proxy above all - are put in place then, before any page
/// of it is made.
#[derive(Default)]
struct State {
    /// `None` while CEF readies the context.
    outcome: RefCell<Option<Result<(), String>>>,
    waiting: RefCell<Vec<Ready>>,
    webrtc_policy: RefCell<String>,
}

impl State {
    fn settle(&self, outcome: Result<(), String>) {
        *self.outcome.borrow_mut() = Some(outcome.clone());
        let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        for ready in waiting {
            ready(outcome.clone());
        }
    }
}

wrap_request_context_handler! {
    struct Readiness {
        state: Rc<State>,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            let outcome = match request_context {
                Some(context) => configure(context, &self.state.webrtc_policy.borrow()).map_err(|err| err.to_string()),
                None => Err("CEF gave no context".into()),
            };
            match &outcome {
                Ok(()) => tracing::debug!("a request context of CEF's is ready"),
                Err(err) => tracing::error!("a request context could not be set up: {err}"),
            }
            self.state.settle(outcome);
        }
    }
}

/// The browser's settings on a context CEF has readied.
fn configure(context: &RequestContext, policy: &str) -> Result<(), ContextError> {
    validate_webrtc_policy(policy).map_err(ContextError::Preference)?;
    set_preference(
        context,
        "webrtc.ip_handling_policy",
        &serde_json::json!(policy),
    )
    .map_err(ContextError::Preference)?;
    // Chrome's own download panel is never to show itself: downloads are
    // shown by Velocity. (A preference of Chrome's: an engine without it
    // has no such panel either.)
    if let Err(err) = set_preference(
        context,
        "download_bubble.partial_view_enabled",
        &serde_json::json!(false),
    ) {
        tracing::debug!(%err, "Chrome's download panel could not be turned off");
    }
    super::scheme::serve_on(context);
    Ok(())
}

/// A request context of CEF's.
pub struct Context {
    pub(super) inner: RequestContext,
    state: Rc<State>,
    pub private: bool,
}

impl Context {
    /// Only invalidate an exact site's cached notification decision.
    /// Empty URLs here would change the entire browser's default policy.
    pub fn reset_notification(&self, origin: &str) {
        if self.private || !crate::privacy::permissions::is_valid_origin(origin) {
            return;
        }
        let url = CefString::from(origin);
        self.inner.set_content_setting(
            Some(&url),
            Some(&url),
            ContentSettingTypes::NOTIFICATIONS,
            ContentSettingValues::DEFAULT,
        );
    }

    /// Mirrors a persisted top-level microphone or camera decision into
    /// Chromium's HostContentSettingsMap so `enumerateDevices()` exposes real
    /// device IDs and labels after the user explicitly grants access, and
    /// revocations immediately take effect.
    pub fn set_media_permission(&self, origin: &str, kind: &str, decision: Option<bool>) {
        if self.private || !crate::privacy::permissions::is_valid_origin(origin) {
            return;
        }
        let setting = match kind {
            "microphone" => ContentSettingTypes::MEDIASTREAM_MIC,
            "camera" => ContentSettingTypes::MEDIASTREAM_CAMERA,
            _ => return,
        };
        let value = match decision {
            Some(true) => ContentSettingValues::ALLOW,
            Some(false) => ContentSettingValues::BLOCK,
            None => ContentSettingValues::DEFAULT,
        };
        let url = CefString::from(origin);
        self.inner
            .set_content_setting(Some(&url), Some(&url), setting, value);
    }

    /// Whether `other` is this context, or one sharing its storage.
    pub fn is(&self, other: &RequestContext) -> bool {
        let mut other = other.clone();
        self.inner.is_same(Some(&mut other)) == 1
            || self.inner.is_sharing_with(Some(&mut other)) == 1
    }

    /// Makes a context (on CEF's UI thread: the browser's main thread). It
    /// is ready a moment later: see [`Context::when_ready`].
    pub fn new(spec: &ContextSpec) -> Result<Context, ContextError> {
        let settings = RequestContextSettings {
            cache_path: spec
                .data_dir
                .as_ref()
                .map(|dir| CefString::from(dir.to_string_lossy().as_ref()))
                .unwrap_or_default(),
            persist_session_cookies: i32::from(spec.data_dir.is_some()),
            accept_language_list: CefString::from(spec.languages.as_str()),
            ..Default::default()
        };
        let state = Rc::new(State {
            webrtc_policy: RefCell::new(spec.webrtc_policy.clone()),
            ..Default::default()
        });
        let mut handler = Readiness::new(state.clone());
        let inner = request_context_create_context(Some(&settings), Some(&mut handler))
            .ok_or(ContextError::NotMade)?;
        Ok(Context {
            inner,
            state,
            private: spec.data_dir.is_none(),
        })
    }

    /// The context a made page lives in (it is set up already).
    pub(super) fn from_request_context(inner: RequestContext) -> Context {
        let state = Rc::new(State::default());
        state.settle(Ok(()));
        Context {
            inner,
            state,
            private: false,
        }
    }

    /// Runs `ready` once the context is set up (at once if it is), with the
    /// error if it could not be: then nothing may be loaded in it.
    pub fn when_ready(&self, ready: impl FnOnce(Result<(), String>) + 'static) {
        let outcome = self.state.outcome.borrow().clone();
        match outcome {
            Some(outcome) => ready(outcome),
            None => self.state.waiting.borrow_mut().push(Box::new(ready)),
        }
    }

    /// Reapply the context's policy before making another page. If the
    /// profile is not ready yet, its initializer uses this latest value.
    /// A rejected preference prevents subsequent pages from being made.
    pub fn prepare_webrtc_policy(&self, policy: &str) -> Result<(), String> {
        validate_webrtc_policy(policy)?;
        let ready = self.state.outcome.borrow().clone();
        if let Some(outcome) = ready {
            outcome?;
            if let Err(error) = set_preference(
                &self.inner,
                "webrtc.ip_handling_policy",
                &serde_json::json!(policy),
            ) {
                self.state.settle(Err(error.clone()));
                return Err(error);
            }
        }
        *self.state.webrtc_policy.borrow_mut() = policy.into();
        Ok(())
    }

    /// Reads a registered preference of this profile, on CEF's UI thread.
    pub fn preference(&self, name: &str) -> Option<serde_json::Value> {
        read_preference(&self.inner, name)
    }

    /// Changes a typed preference and verifies its effective value. A
    /// managed or unknown setting is an error, never a successful no-op.
    pub fn set_preference(&self, name: &str, value: &serde_json::Value) -> Result<(), String> {
        set_preference(&self.inner, name, value)
    }
}

fn validate_webrtc_policy(policy: &str) -> Result<(), String> {
    if matches!(
        policy,
        "default"
            | "default_public_and_private_interfaces"
            | "default_public_interface_only"
            | "disable_non_proxied_udp"
    ) {
        Ok(())
    } else {
        Err(format!("unsupported WebRTC policy: {policy}"))
    }
}

fn read_preference(context: &RequestContext, name: &str) -> Option<serde_json::Value> {
    let mut value = context.preference(Some(&CefString::from(name)))?;
    let text =
        CefString::from(&write_json(Some(&mut value), JsonWriterOptions::DEFAULT)).to_string();
    serde_json::from_str(&text).ok()
}

pub(super) fn set_preference(
    context: &RequestContext,
    name: &str,
    wanted: &serde_json::Value,
) -> Result<(), String> {
    let key = CefString::from(name);
    let mut value = parse_json(
        Some(&CefString::from(wanted.to_string().as_str())),
        JsonParserOptions::RFC,
    )
    .ok_or_else(|| "CEF could not create the preference value".to_string())?;
    // Default CEF strings are null pointers. SetPreference's mandatory
    // output parameter must instead point to an allocated string structure.
    let mut error = CefString::from("");
    if context.set_preference(Some(&key), Some(&mut value), Some(&mut error)) != 1 {
        let error = error.to_string();
        return Err(if error.is_empty() {
            "CEF did not accept the preference".into()
        } else {
            error
        });
    }
    if read_preference(context, name).as_ref() != Some(wanted) {
        return Err("CEF's effective preference differs from the requested value".into());
    }
    Ok(())
}

/// Microseconds from 1601-01-01 (CEF's time) to the Unix epoch.
const UNIX_EPOCH_US: i64 = 11_644_473_600 * 1_000_000;

/// CEF's time of a Unix time in seconds.
pub fn cef_time(unix_s: i64) -> i64 {
    unix_s
        .saturating_mul(1_000_000)
        .saturating_add(UNIX_EPOCH_US)
}

/// The Unix time in seconds of a CEF time.
pub fn unix_time(cef_us: i64) -> i64 {
    cef_us.saturating_sub(UNIX_EPOCH_US).div_euclid(1_000_000)
}

/// The address a cookie belongs to, as CEF's `set_cookie` wants it.
pub fn cookie_url(cookie: &Cookie) -> String {
    let raw_host = cookie.host.trim_start_matches('.');
    let needs_brackets =
        !raw_host.starts_with('[') && raw_host.parse::<std::net::Ipv6Addr>().is_ok();
    let scheme = if cookie.secure { "https" } else { "http" };
    let (prefix, path) = if cookie.path.is_empty() {
        ("", "/")
    } else if cookie.path.starts_with('/') {
        ("", cookie.path.as_str())
    } else {
        ("/", cookie.path.as_str())
    };
    if needs_brackets {
        format!("{scheme}://[{raw_host}]{prefix}{path}")
    } else {
        format!("{scheme}://{raw_host}{prefix}{path}")
    }
}

fn same_site(value: SameSite) -> sys::cef_cookie_same_site_t {
    match value {
        SameSite::Unspecified => sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_UNSPECIFIED,
        SameSite::None => sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_NO_RESTRICTION,
        SameSite::Lax => sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_LAX_MODE,
        SameSite::Strict => sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_STRICT_MODE,
    }
}

fn from_same_site(value: CookieSameSite) -> SameSite {
    let raw: sys::cef_cookie_same_site_t = value.into();
    match raw {
        sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_NO_RESTRICTION => SameSite::None,
        sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_LAX_MODE => SameSite::Lax,
        sys::cef_cookie_same_site_t::CEF_COOKIE_SAME_SITE_STRICT_MODE => SameSite::Strict,
        _ => SameSite::Unspecified,
    }
}

/// What is done with the cookies read: called once, when CEF lets the
/// reader go (also when there was none).
type CookiesDone = Box<dyn FnOnce(Vec<Cookie>) + Send>;

/// Collects cookies; hands them over when the last copy goes.
struct Collected {
    cookies: std::sync::Mutex<Vec<Cookie>>,
    done: std::sync::Mutex<Option<CookiesDone>>,
}

impl Drop for Collected {
    fn drop(&mut self) {
        let done = self.done.get_mut().ok().and_then(Option::take);
        let cookies = self
            .cookies
            .get_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        if let Some(done) = done {
            done(cookies);
        }
    }
}

wrap_cookie_visitor! {
    struct Reader {
        collected: std::sync::Arc<Collected>,
    }

    impl CookieVisitor {
        fn visit(
            &self,
            cookie: Option<&cef::Cookie>,
            _count: ::std::os::raw::c_int,
            _total: ::std::os::raw::c_int,
            _delete_cookie: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if let Some(cookie) = cookie {
                let record = Cookie {
                    host: cookie.domain.to_string(),
                    name: cookie.name.to_string(),
                    value: cookie.value.to_string(),
                    path: cookie.path.to_string(),
                    expires_unix_s: (cookie.has_expires == 1).then(|| unix_time(cookie.expires.val)),
                    secure: cookie.secure == 1,
                    http_only: cookie.httponly == 1,
                    same_site: from_same_site(cookie.same_site),
                };
                if let Ok(mut cookies) = self.collected.cookies.lock() {
                    cookies.push(record);
                }
            }
            1
        }
    }
}

impl Context {
    fn cookies_manager(&self) -> Option<CookieManager> {
        self.inner.cookie_manager(None)
    }

    /// Reads every cookie of the context; `done` gets them (from CEF's
    /// thread of the store, which with the browser's pump is the main one).
    pub fn read_cookies(&self, done: impl FnOnce(Vec<Cookie>) + Send + 'static) {
        let collected = std::sync::Arc::new(Collected {
            cookies: std::sync::Mutex::new(Vec::new()),
            done: std::sync::Mutex::new(Some(Box::new(done))),
        });
        if let Some(manager) = self.cookies_manager() {
            let mut reader = Reader::new(collected);
            manager.visit_all_cookies(Some(&mut reader));
        }
        // Without a store `collected` goes here, and `done` gets nothing.
    }

    /// Puts cookies into the store; returns how many CEF took.
    pub fn add_cookies(&self, cookies: &[Cookie]) -> usize {
        let Some(manager) = self.cookies_manager() else {
            return 0;
        };
        cookies
            .iter()
            .filter(|cookie| {
                if cookie.host.trim_start_matches('.').is_empty() {
                    return false;
                }
                let path = if cookie.path.is_empty() {
                    "/"
                } else {
                    cookie.path.as_str()
                };
                let record = cef::Cookie {
                    name: CefString::from(cookie.name.as_str()),
                    value: CefString::from(cookie.value.as_str()),
                    // A cookie of its host alone has no domain: given one it
                    // would reach the subdomains too.
                    domain: if cookie.host.starts_with('.') {
                        CefString::from(cookie.host.as_str())
                    } else {
                        CefString::default()
                    },
                    path: CefString::from(path),
                    secure: i32::from(cookie.secure),
                    httponly: i32::from(cookie.http_only),
                    has_expires: i32::from(cookie.expires_unix_s.is_some()),
                    expires: Basetime {
                        val: cookie.expires_unix_s.map(cef_time).unwrap_or_default(),
                    },
                    same_site: same_site(cookie.same_site).into(),
                    ..Default::default()
                };
                let url = cookie_url(cookie);
                manager.set_cookie(Some(&CefString::from(url.as_str())), Some(&record), None) == 1
            })
            .count()
    }

    /// Deletes cookies: all of them, or those of `url` (and `name`).
    pub fn delete_cookies(&self, url: Option<&str>, name: Option<&str>) {
        if let Some(manager) = self.cookies_manager() {
            let url = url.map(CefString::from);
            let name = name.map(CefString::from);
            manager.delete_cookies(url.as_ref(), name.as_ref(), None);
        }
    }

    /// Writes the cookies to disk now (a profile's context).
    pub fn flush_cookies(&self) {
        if let Some(manager) = self.cookies_manager() {
            manager.flush_store(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_go_both_ways() {
        assert_eq!(unix_time(cef_time(1_700_000_000)), 1_700_000_000);
        assert_eq!(unix_time(cef_time(0)), 0);
        assert!(cef_time(i64::MAX) == i64::MAX);
        assert!(unix_time(0) < 0);
    }

    #[test]
    fn a_cookie_is_set_for_its_own_address() {
        let mut cookie = Cookie {
            host: ".example.com".into(),
            name: "a".into(),
            value: "b".into(),
            path: String::new(),
            expires_unix_s: None,
            secure: true,
            http_only: false,
            same_site: SameSite::Lax,
        };
        assert_eq!(cookie_url(&cookie), "https://example.com/");
        cookie.path = "app".into();
        cookie.secure = false;
        assert_eq!(cookie_url(&cookie), "http://example.com/app");
        cookie.host = "::1".into();
        cookie.path = "/api".into();
        cookie.secure = true;
        assert_eq!(cookie_url(&cookie), "https://[::1]/api");
        cookie.host = "[2001:db8::1]".into();
        assert_eq!(cookie_url(&cookie), "https://[2001:db8::1]/api");
        cookie.host = "example.com:8080".into();
        cookie.secure = false;
        assert_eq!(cookie_url(&cookie), "http://example.com:8080/api");
        cookie.host = ".[2001:db8::2]".into();
        cookie.path = "v1".into();
        cookie.secure = true;
        assert_eq!(cookie_url(&cookie), "https://[2001:db8::2]/v1");
    }

    #[test]
    fn validate_webrtc_policy_accepts_only_supported_values() {
        for valid in [
            "default",
            "default_public_and_private_interfaces",
            "default_public_interface_only",
            "disable_non_proxied_udp",
        ] {
            assert!(validate_webrtc_policy(valid).is_ok(), "{valid}");
        }
        for invalid in ["", "DEFAULT", "block", "default "] {
            assert!(validate_webrtc_policy(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn cef_time_and_unix_time_handle_extremes_and_pre_epoch() {
        assert_eq!(cef_time(0), UNIX_EPOCH_US);
        assert_eq!(unix_time(UNIX_EPOCH_US), 0);
        // One microsecond before the Unix epoch floors to -1 (not 0).
        assert_eq!(unix_time(UNIX_EPOCH_US - 1), -1);
        assert_eq!(unix_time(cef_time(-86_400)), -86_400);
        assert_eq!(cef_time(i64::MAX), i64::MAX);
        assert_eq!(unix_time(i64::MIN), i64::MIN.div_euclid(1_000_000));
    }

    #[test]
    fn state_settle_notifies_waiters_without_holding_borrow() {
        let state = Rc::new(State::default());
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s1 = seen.clone();
        let st1 = state.clone();
        state.waiting.borrow_mut().push(Box::new(move |res| {
            // Confirm `outcome` borrow is released while callbacks run.
            assert!(st1.outcome.borrow().is_some());
            s1.borrow_mut().push(res);
        }));
        state.settle(Err("policy rejected".into()));
        assert_eq!(*seen.borrow(), vec![Err("policy rejected".to_string())]);
        assert!(state.waiting.borrow().is_empty());
        assert_eq!(
            *state.outcome.borrow(),
            Some(Err("policy rejected".to_string()))
        );
    }

    #[test]
    fn same_site_roundtrips_all_variants() {
        for variant in [
            SameSite::Unspecified,
            SameSite::None,
            SameSite::Lax,
            SameSite::Strict,
        ] {
            assert_eq!(from_same_site(same_site(variant).into()), variant);
        }
    }
}
