//! Request contexts: where a group of pages keeps cookies, cache and site
//! data, and how it reaches the network.
//!
//! A profile has one on disk; a private window has one in memory only (no
//! cache path: nothing of it is written, and it is gone with its last
//! page). Each context is given the browser's proxy - the gateway, a PAC
//! script, the system's or none - and its WebRTC policy; with a fixed proxy
//! Chromium never falls back to a direct connection.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use cef::*;

use crate::{
    migration::{Cookie, SameSite},
    webview::args::NetworkMode,
};

/// How a context is made.
#[derive(Debug, Clone)]
pub struct ContextSpec {
    /// The context's folder; `None` for a private context, kept in memory.
    pub data_dir: Option<PathBuf>,
    pub network: NetworkMode,
    /// Chromium's `webrtc.ip_handling_policy`, if one is set.
    pub webrtc_policy: Option<&'static str>,
    /// `Accept-Language`, e.g. `ru-RU,ru,en`.
    pub languages: String,
}

/// Why a context could not be set up as asked.
#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("CEF made no request context")]
    NotMade,
    #[error("preference {name}: {error}")]
    Preference { name: &'static str, error: String },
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
        spec: ContextSpec,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            let outcome = match request_context {
                Some(context) => configure(context, &self.spec).map_err(|err| err.to_string()),
                None => Err("CEF gave no context".into()),
            };
            if let Err(err) = &outcome {
                tracing::error!("a request context could not be set up: {err}");
            }
            self.state.settle(outcome);
        }
    }
}

/// The browser's settings on a context CEF has readied.
fn configure(context: &RequestContext, spec: &ContextSpec) -> Result<(), ContextError> {
    super::scheme::serve_on(context);
    if let Some(policy) = spec.webrtc_policy {
        set_string(context, "webrtc.ip_handling_policy", policy)?;
    }
    set_network(context, &spec.network)?;
    Ok(())
}

/// A request context of CEF's.
pub struct Context {
    pub(super) inner: RequestContext,
    state: Rc<State>,
    pub private: bool,
}

/// The `proxy` preference for a network mode, as Chromium's proxy
/// configuration dictionary: `(mode, server or PAC URL)`.
pub fn proxy_preference(network: &NetworkMode) -> (&'static str, Option<String>) {
    match network {
        NetworkMode::Direct => ("direct", None),
        NetworkMode::System => ("system", None),
        NetworkMode::Gateway { port } => {
            ("fixed_servers", Some(format!("http://127.0.0.1:{port}")))
        }
        NetworkMode::PacUrl(url) => ("pac_script", Some(url.clone())),
    }
}

impl Context {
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
        let state = Rc::new(State::default());
        let mut handler = Readiness::new(state.clone(), spec.clone());
        let inner = request_context_create_context(Some(&settings), Some(&mut handler))
            .ok_or(ContextError::NotMade)?;
        Ok(Context {
            inner,
            state,
            private: spec.data_dir.is_none(),
        })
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

    /// Changes how the context reaches the network; connections still open
    /// are closed so that none goes on the old way.
    pub fn set_network(&self, network: &NetworkMode) -> Result<(), ContextError> {
        set_network(&self.inner, network)
    }
}

fn set_network(context: &RequestContext, network: &NetworkMode) -> Result<(), ContextError> {
    let (mode, target) = proxy_preference(network);
    let dict = dictionary_value_create().ok_or(ContextError::NotMade)?;
    dict.set_string(Some(&CefString::from("mode")), Some(&CefString::from(mode)));
    match (network, target) {
        (NetworkMode::PacUrl(_), Some(url)) => {
            dict.set_string(
                Some(&CefString::from("pac_url")),
                Some(&CefString::from(url.as_str())),
            );
        }
        (_, Some(server)) => {
            dict.set_string(
                Some(&CefString::from("server")),
                Some(&CefString::from(server.as_str())),
            );
        }
        _ => {}
    }
    let mut value = value_create().ok_or(ContextError::NotMade)?;
    let mut dict = dict;
    if value.set_dictionary(Some(&mut dict)) != 1 {
        return Err(ContextError::Preference {
            name: "proxy",
            error: "the value took no dictionary".into(),
        });
    }
    set(context, "proxy", &mut value).map_err(|err| match err {
        ContextError::Preference { name, error } => ContextError::Preference {
            name,
            error: format!("{error}; value type {:?}", value.get_type()),
        },
        other => other,
    })?;
    context.close_all_connections(None);
    Ok(())
}

fn set_string(
    context: &RequestContext,
    name: &'static str,
    text: &str,
) -> Result<(), ContextError> {
    let mut value = value_create().ok_or(ContextError::NotMade)?;
    value.set_string(Some(&CefString::from(text)));
    set(context, name, &mut value)
}

fn set(
    context: &RequestContext,
    name: &'static str,
    value: &mut Value,
) -> Result<(), ContextError> {
    let key = CefString::from(name);
    let mut error = CefString::default();
    if context.set_preference(Some(&key), Some(value), Some(&mut error)) == 1 {
        Ok(())
    } else {
        Err(ContextError::Preference {
            name,
            error: format!(
                "{} (can be set: {}, known: {}, on CEF's UI thread: {}, readable: {}, global context takes it: {})",
                error,
                context.can_set_preference(Some(&key)) == 1,
                context.has_preference(Some(&key)) == 1,
                currently_on(ThreadId::UI) == 1,
                context.preference(Some(&key)).is_some(),
                request_context_get_global_context().is_some_and(|global| {
                    let mut copy = value.copy();
                    global.set_preference(Some(&key), copy.as_mut(), None) == 1
                }),
            ),
        })
    }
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
    let host = cookie.host.trim_start_matches('.');
    let scheme = if cookie.secure { "https" } else { "http" };
    format!(
        "{scheme}://{host}{}",
        if cookie.path.is_empty() {
            "/"
        } else {
            &cookie.path
        }
    )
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
                let record = cef::Cookie {
                    name: CefString::from(cookie.name.as_str()),
                    value: CefString::from(cookie.value.as_str()),
                    domain: CefString::from(cookie.host.as_str()),
                    path: CefString::from(cookie.path.as_str()),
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
    }

    #[test]
    fn a_cookie_is_set_for_its_own_address() {
        let cookie = Cookie {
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
    }
}
