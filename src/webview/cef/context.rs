//! Request contexts: where a group of pages keeps cookies, cache and site
//! data, and how it reaches the network.
//!
//! A profile has one on disk; a private window has one in memory only (no
//! cache path: nothing of it is written, and it is gone with its last
//! page). Each context is given the browser's proxy - the gateway, a PAC
//! script, the system's or none - and its WebRTC policy; with a fixed proxy
//! Chromium never falls back to a direct connection.

use std::path::PathBuf;

use cef::*;

use crate::webview::args::NetworkMode;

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

/// A request context of CEF's.
pub struct Context {
    pub(super) inner: RequestContext,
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
    /// Makes a context (on CEF's UI thread: the browser's main thread).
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
        let inner =
            request_context_create_context(Some(&settings), None).ok_or(ContextError::NotMade)?;
        let context = Context {
            inner,
            private: spec.data_dir.is_none(),
        };
        super::scheme::serve_on(&context.inner);
        context.set_network(&spec.network)?;
        if let Some(policy) = spec.webrtc_policy {
            context.set_string("webrtc.ip_handling_policy", policy)?;
        }
        Ok(context)
    }

    /// Changes how the context reaches the network; connections still open
    /// are closed so that none goes on the old way.
    pub fn set_network(&self, network: &NetworkMode) -> Result<(), ContextError> {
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
        value.set_dictionary(Some(&mut dict));
        self.set("proxy", &mut value)?;
        self.inner.close_all_connections(None);
        Ok(())
    }

    fn set_string(&self, name: &'static str, text: &str) -> Result<(), ContextError> {
        let mut value = value_create().ok_or(ContextError::NotMade)?;
        value.set_string(Some(&CefString::from(text)));
        self.set(name, &mut value)
    }

    fn set(&self, name: &'static str, value: &mut Value) -> Result<(), ContextError> {
        let mut error = CefString::default();
        if self
            .inner
            .set_preference(Some(&CefString::from(name)), Some(value), Some(&mut error))
            == 1
        {
            Ok(())
        } else {
            Err(ContextError::Preference {
                name,
                error: error.to_string(),
            })
        }
    }
}
