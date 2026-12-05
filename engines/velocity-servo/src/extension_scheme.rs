//! `chrome-extension://<id>/<path>` on Servo (agent B;
//! docs/SERVO-EXTENSIONS.md): the extension's files, served as
//! `velocity_browser::extensions::runtime::resources::serve` decides - to
//! the extension's own pages all of them, to web pages and other extensions
//! only what it lists for them - with their type and its pages' policy.
//!
//! Such an address has the origin (scheme, host) only with the patched
//! servo-url (engines/patches/servo-url): without it every page of an
//! extension would be an opaque origin, a stranger to its own files.

use std::collections::HashMap;
use std::future::{Future, ready};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use http::{HeaderName, HeaderValue};
use net_traits::request::{Destination, Origin};
use serde_json::{Map, Value};
use servo::protocol_handler::{
    DoneChannel, FetchContext, HttpStatus, NetworkError, ProtocolHandler, Request,
    ResourceFetchTiming, Response, ResponseBody,
};
use servo_url::ImmutableOrigin;
use velocity_browser::extensions::runtime::resources::{Body, Initiator, Refused, serve_as};

pub const SCHEME: &str = "chrome-extension";

/// What the scheme serves: each enabled extension's manifest (its JSON)
/// and the folder of its files, by id. The browser keeps it current as
/// extensions are added, removed, switched on and off.
/// One extension as the scheme serves it: its manifest and its folder.
pub type Served = (Map<String, Value>, PathBuf);

#[derive(Clone, Default)]
pub struct Installed(Arc<RwLock<HashMap<String, Served>>>);

impl Installed {
    pub fn set(&self, id: &str, extension: Option<Served>) {
        if let Ok(mut all) = self.0.write() {
            match extension {
                Some(extension) => all.insert(id.to_string(), extension),
                None => all.remove(id),
            };
        }
    }
}

pub struct ExtensionScheme(pub Installed);

/// Who asks: the extension itself (a page of its own, or the browser
/// opening one), another extension, or a web page.
///
/// A tab's own page (a top-level document) with no site behind it is the
/// browser's load (a popup, the options page): which tab may be sent to an
/// extension's page is the navigation policy's to say, not this.
fn initiator(request: &Request, id: &str) -> Initiator {
    let top_level = request.destination == Destination::Document;
    let origin = match &request.origin {
        Origin::Origin(ImmutableOrigin::Opaque(_)) if top_level => None,
        Origin::Origin(origin) => Some(origin.clone()),
        // A load the browser itself started.
        Origin::Client => None,
    };
    match origin {
        None => Initiator::Itself,
        Some(ImmutableOrigin::Tuple(scheme, host, _)) if scheme == SCHEME => {
            if host.to_string() == id {
                Initiator::Itself
            } else {
                Initiator::Extension(host.to_string())
            }
        }
        Some(origin) => Initiator::Web(format!("{}/", origin.ascii_serialization())),
    }
}

fn refused(how: Refused) -> Response {
    Response::network_error(NetworkError::ResourceLoadError(
        match how {
            Refused::NotFound => "no such file in the extension",
            Refused::Forbidden => "not for this page to load",
        }
        .into(),
    ))
}

impl ProtocolHandler for ExtensionScheme {
    fn load<'a>(
        &'a self,
        request: &'a mut Request,
        _done_chan: &mut DoneChannel,
        _context: &FetchContext,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        let url = request.current_url();
        let id = url.host_str().unwrap_or_default().to_string();
        let found = self.0.0.read().ok().and_then(|all| all.get(&id).cloned());
        let Some((manifest, files)) = found else {
            return Box::pin(ready(refused(Refused::NotFound)));
        };
        let path = url.path().trim_start_matches('/').to_string();
        let served = match serve_as(&id, &manifest, &files, &path, &initiator(request, &id)) {
            Ok(served) => served,
            Err(how) => return Box::pin(ready(refused(how))),
        };
        let bytes = match served.body {
            Body::Generated(text) => text.into_bytes(),
            // Extensions' files are small; read here, as Servo's own file
            // scheme does.
            Body::File(path) => match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(_) => return Box::pin(ready(refused(Refused::NotFound))),
            },
        };
        let mut response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
        *response.body.lock() = ResponseBody::Done(bytes);
        response.headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static(served.mime),
        );
        for (name, value) in served.headers {
            match (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(&value),
            ) {
                (Ok(name), Ok(value)) => {
                    response.headers.insert(name, value);
                }
                // A policy that cannot be sent: no page rather than one
                // without it.
                _ => return Box::pin(ready(refused(Refused::Forbidden))),
            }
        }
        response.status = HttpStatus::default();
        Box::pin(ready(response))
    }

    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}
