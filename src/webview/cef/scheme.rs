//! The browser's own documents (`crate::ui`) on its own schemes.
//!
//! The schemes of [`Bundle`] are registered in every process of CEF's as
//! standard, secure and CORS-enabled (a secure origin of its own, like
//! `https`, not a website). [`crate::ui::serve`] supplies the response
//! body and headers, including Content-Security-Policy.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use cef::*;

use crate::ui::Bundle;

const BUNDLES: [Bundle; 2] = [Bundle::Ui, Bundle::Internal];

/// Registers the schemes; called in every process (`on_register_custom_schemes`).
pub(super) fn register(registrar: Option<&mut SchemeRegistrar>) {
    let Some(registrar) = registrar else {
        return;
    };
    let options = sys::cef_scheme_options_t::CEF_SCHEME_OPTION_STANDARD as i32
        | sys::cef_scheme_options_t::CEF_SCHEME_OPTION_SECURE as i32
        | sys::cef_scheme_options_t::CEF_SCHEME_OPTION_CORS_ENABLED as i32
        | sys::cef_scheme_options_t::CEF_SCHEME_OPTION_FETCH_ENABLED as i32;
    for bundle in BUNDLES {
        registrar.add_custom_scheme(Some(&CefString::from(bundle.protocol())), options);
    }
}

/// Serves the schemes; called once in the browser process after start.
pub(super) fn serve_all() {
    for bundle in BUNDLES {
        let mut factory = Factory::new(bundle);
        register_scheme_handler_factory(
            Some(&CefString::from(bundle.protocol())),
            Some(&CefString::from("localhost")),
            Some(&mut factory),
        );
    }
}

/// Serves the schemes in a request context of the browser's own making.
pub(super) fn serve_on(context: &RequestContext) {
    for bundle in BUNDLES {
        let mut factory = Factory::new(bundle);
        context.register_scheme_handler_factory(
            Some(&CefString::from(bundle.protocol())),
            Some(&CefString::from("localhost")),
            Some(&mut factory),
        );
    }
}

wrap_scheme_handler_factory! {
    struct Factory {
        bundle: Bundle,
    }

    impl SchemeHandlerFactory {
        fn create(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            let request = request?;
            let url = CefString::from(&request.url()).to_string();
            let method = CefString::from(&request.method()).to_string();
            let dest = CefString::from(&request.header_by_name(Some(&CefString::from(
                "Sec-Fetch-Dest",
            ))))
            .to_string();
            let asset = crate::ui::serve(
                self.bundle,
                &url,
                &method,
                (!dest.is_empty()).then_some(dest.as_str()),
            );
            Some(Asset::new(
                asset.status,
                asset.content_type,
                asset
                    .headers
                    .into_iter()
                    .map(|(name, value)| (name.to_string(), value))
                    .collect(),
                Arc::from(asset.body.into_owned()),
                Arc::new(AtomicUsize::new(0)),
            ))
        }
    }
}

/// `text/html; charset=utf-8` -> (`text/html`, `utf-8`).
fn split_content_type(value: &str) -> (&str, Option<&str>) {
    let mut parts = value.split(';');
    let mime = parts.next().unwrap_or_default().trim();
    let charset = parts
        .filter_map(|part| {
            let (name, val) = part.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| val.trim().trim_matches('"').trim())
                .filter(|charset| !charset.is_empty())
        })
        .next();
    (mime, charset)
}

/// Atomically reserves the next slice `(start, len)` from `body` of at most
/// `max_bytes`, returning `None` at EOF or when no bytes are requested.
fn next_chunk(body_len: usize, offset: &AtomicUsize, max_bytes: usize) -> Option<(usize, usize)> {
    if max_bytes == 0 {
        return None;
    }
    // try_update requires Rust 1.95. Keep the same reservation semantics
    // on the project's MSRV, including retries after a competing read.
    let mut at = offset.load(Ordering::SeqCst);
    loop {
        let n = body_len.saturating_sub(at).min(max_bytes);
        if n == 0 {
            return None;
        }
        match offset.compare_exchange_weak(at, at + n, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return Some((at, n)),
            Err(current) => at = current,
        }
    }
}

/// A script answered from memory (a blocked tracker's harmless stand-in).
pub(super) fn script_response(body: &'static str) -> ResourceHandler {
    Asset::new(
        200,
        "text/javascript; charset=utf-8",
        vec![
            ("Cache-Control".into(), "no-store".into()),
            ("Access-Control-Allow-Origin".into(), "*".into()),
            ("Cross-Origin-Resource-Policy".into(), "cross-origin".into()),
        ],
        Arc::from(body.as_bytes()),
        Arc::new(AtomicUsize::new(0)),
    )
}

wrap_resource_handler! {
    struct Asset {
        status: u16,
        mime_type: &'static str,
        headers: Vec<(String, String)>,
        body: Arc<[u8]>,
        offset: Arc<AtomicUsize>,
    }

    impl ResourceHandler {
        fn open(
            &self,
            _request: Option<&mut Request>,
            handle_request: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            // Everything is in memory: answered at once.
            if let Some(handle_request) = handle_request {
                *handle_request = 1;
            }
            1
        }

        fn response_headers(
            &self,
            response: Option<&mut Response>,
            response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            let Some(response) = response else {
                return;
            };
            response.set_status(i32::from(self.status));
            // CEF takes the type alone: `text/html; charset=utf-8` would be
            // an unknown type, and the page shown as text.
            let (mime, charset) = split_content_type(self.mime_type);
            response.set_mime_type(Some(&CefString::from(mime)));
            if let Some(charset) = charset {
                response.set_charset(Some(&CefString::from(charset)));
            }
            for (name, value) in &self.headers {
                response.set_header_by_name(
                    Some(&CefString::from(name.as_str())),
                    Some(&CefString::from(value.as_str())),
                    1,
                );
            }
            if let Some(length) = response_length {
                *length = self.body.len() as i64;
            }
        }

        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        fn read(
            &self,
            data_out: *mut u8,
            bytes_to_read: ::std::os::raw::c_int,
            bytes_read: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(bytes_read) = bytes_read else {
                return 0;
            };
            if data_out.is_null() {
                *bytes_read = 0;
                return 0;
            }
            let max_bytes = bytes_to_read.max(0) as usize;
            let Some((at, n)) = next_chunk(self.body.len(), &self.offset, max_bytes) else {
                *bytes_read = 0;
                return 0;
            };
            *bytes_read = n as i32;
            // SAFETY: CEF hands a buffer of `bytes_to_read` bytes, and `n` is
            // no more than that.
            unsafe { std::ptr::copy_nonoverlapping(self.body[at..].as_ptr(), data_out, n) };
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{next_chunk, split_content_type};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn the_type_and_its_charset_are_given_apart() {
        assert_eq!(
            split_content_type("text/html; charset=utf-8"),
            ("text/html", Some("utf-8"))
        );
        assert_eq!(
            split_content_type(r#"text/html; CHARSET = "UTF-8""#),
            ("text/html", Some("UTF-8"))
        );
        assert_eq!(
            split_content_type(r#"text/html; charset="""#),
            ("text/html", None)
        );
        assert_eq!(split_content_type("image/png"), ("image/png", None));
        assert_eq!(
            split_content_type(" text/javascript ; version=1.0 ; charset=iso-8859-1 ; "),
            ("text/javascript", Some("iso-8859-1"))
        );
        assert_eq!(
            split_content_type("text/html; charset=\"utf-8"),
            ("text/html", Some("utf-8"))
        );
    }

    #[test]
    fn next_chunk_streams_exact_slices_and_stops_at_eof() {
        let body = b"hello world";
        let offset = AtomicUsize::new(0);
        assert_eq!(next_chunk(body.len(), &offset, 0), None);
        assert_eq!(offset.load(Ordering::SeqCst), 0);
        assert_eq!(next_chunk(body.len(), &offset, 4), Some((0, 4)));
        assert_eq!(next_chunk(body.len(), &offset, 4), Some((4, 4)));
        assert_eq!(next_chunk(body.len(), &offset, 10), Some((8, 3)));
        assert_eq!(next_chunk(body.len(), &offset, 4), None);
        assert_eq!(offset.load(Ordering::SeqCst), body.len());
    }
}
