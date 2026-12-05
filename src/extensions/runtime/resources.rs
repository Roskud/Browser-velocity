//! What the browser serves at `chrome-extension://<id>/<path>`: the
//! extension's files to its own pages, only those it lists in
//! `web_accessible_resources` to web pages and other extensions, with the
//! type and the content security policy each needs - and the page its
//! background runs in on an engine that runs no extension workers.
//!
//! The engine's layer calls [`serve`] from its handler of the scheme and
//! answers with the file, or with the refusal.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::content_scripts::inner_path;
use super::patterns::MatchPattern;

/// Who asks for a resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Initiator {
    /// One of the extension's own pages, its background, or the browser
    /// opening one of them.
    Itself,
    /// A web page (the address of the document that asks).
    Web(String),
    /// Another extension, by id.
    Extension(String),
}

/// What to answer with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    pub body: Body,
    pub mime: &'static str,
    /// Headers beside `Content-Type`.
    pub headers: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    File(PathBuf),
    /// Made by the browser: the background page and its helper.
    Generated(String),
}

/// Why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    NotFound,
    /// It is there, but not for this one to load.
    Forbidden,
}

/// Where the browser's own files for an extension are: a name Chrome
/// keeps from extensions (it starts with `_`).
const OWN: &str = "_velocity/";
const BACKGROUND_PAGE: &str = "_velocity/background.html";
const WORKER_SHIM: &str = "_velocity/worker-environment.js";

/// The type of a file, by its extension.
pub fn mime_of(path: &str) -> &'static str {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

/// The policy of the extension's pages. Version 3 allows its pages only
/// their own scripts (and WebAssembly), as Chrome does: an extension whose
/// policy asks for more is refused (Err, the words why). Version 2 gets the
/// policy it gives.
pub fn pages_policy(document: &Map<String, Value>) -> Result<String, String> {
    let version = document
        .get("manifest_version")
        .and_then(Value::as_u64)
        .unwrap_or(2);
    let given = document.get("content_security_policy");
    if version < 3 {
        return Ok(given
            .and_then(Value::as_str)
            .unwrap_or("script-src 'self'; object-src 'self';")
            .to_string());
    }
    let Some(policy) = given
        .and_then(|policy| policy.get("extension_pages"))
        .and_then(Value::as_str)
    else {
        return Ok("script-src 'self' 'wasm-unsafe-eval'; object-src 'self';".into());
    };
    for directive in policy.split(';') {
        let mut words = directive.split_whitespace();
        let Some(name) = words.next() else {
            continue;
        };
        if !matches!(
            name.to_ascii_lowercase().as_str(),
            "script-src" | "script-src-elem" | "object-src" | "worker-src" | "default-src"
        ) {
            continue;
        }
        for source in words {
            let allowed = matches!(
                source.to_ascii_lowercase().as_str(),
                "'self'" | "'none'" | "'wasm-unsafe-eval'"
            ) || is_local(source);
            if !allowed {
                return Err(format!(
                    "Insecure CSP value \"{source}\" in directive '{name}'."
                ));
            }
        }
    }
    Ok(policy.to_string())
}

/// `http://localhost:port` and `http://127.0.0.1:port`, which Chrome
/// allows an unpacked extension's pages.
fn is_local(source: &str) -> bool {
    ["http://localhost", "http://127.0.0.1"].iter().any(|host| {
        source
            .strip_prefix(host)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
    })
}

/// `*` any run of characters, `/` included.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((at, from)) = star {
            pi = at + 1;
            ti = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Is `path` one the extension lets `initiator` (not itself) load?
pub fn web_accessible(document: &Map<String, Value>, path: &str, initiator: &Initiator) -> bool {
    let Some(entries) = document
        .get("web_accessible_resources")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let listed = |resources: &Value| {
        resources.as_array().is_some_and(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .any(|pattern| glob(pattern.trim_start_matches('/'), path))
        })
    };
    // Version 2: a list of paths, for anyone.
    if entries.iter().all(Value::is_string) {
        return listed(&Value::Array(entries.clone()));
    }
    entries.iter().any(|entry| {
        if !entry.get("resources").is_some_and(listed) {
            return false;
        }
        match initiator {
            Initiator::Itself => true,
            Initiator::Web(address) => {
                let Ok(address) = url::Url::parse(address) else {
                    return false;
                };
                entry
                    .get("matches")
                    .and_then(Value::as_array)
                    .is_some_and(|patterns| {
                        patterns.iter().filter_map(Value::as_str).any(|pattern| {
                            MatchPattern::parse(pattern).is_some_and(|p| p.matches(&address))
                        })
                    })
            }
            Initiator::Extension(id) => entry
                .get("extension_ids")
                .and_then(Value::as_array)
                .is_some_and(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .any(|allowed| allowed == "*" || allowed == id)
                }),
        }
    })
}

/// Where the background runs on an engine without extension workers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Background {
    /// Version 2 `background.page`: the extension's own page.
    Page(String),
    /// A page the browser makes for `background.scripts` (version 2) or
    /// `background.service_worker` (version 3).
    Made,
}

/// The extension's background, if it has one.
pub fn background(document: &Map<String, Value>) -> Option<Background> {
    let background = document.get("background")?;
    if let Some(page) = background.get("page").and_then(Value::as_str) {
        return inner_path(page).map(Background::Page);
    }
    let has_scripts = background
        .get("scripts")
        .and_then(Value::as_array)
        .is_some_and(|list| !list.is_empty());
    let has_worker = background
        .get("service_worker")
        .and_then(Value::as_str)
        .is_some();
    (has_scripts || has_worker).then_some(Background::Made)
}

/// The address of the background's page, a path in the extension.
pub fn background_path(document: &Map<String, Value>) -> Option<String> {
    match background(document)? {
        Background::Page(page) => Some(page),
        Background::Made => Some(BACKGROUND_PAGE.into()),
    }
}

/// The page the browser makes for the background: its scripts in order,
/// each by its own address (extension pages allow no inline script). A
/// service worker runs here as a page script, after a few stand-ins of a
/// worker's environment.
fn made_background_page(document: &Map<String, Value>, files_dir: &Path) -> Option<String> {
    let background = document.get("background")?;
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
    };
    let mut html = String::from("<!DOCTYPE html>\n<meta charset=\"utf-8\">\n");
    if let Some(worker) = background.get("service_worker").and_then(Value::as_str) {
        let worker = inner_path(worker)?;
        // A copy given windows for WebView2 starts its worker through
        // Velocity's shim there; the runtime has chrome.windows itself, and
        // starts the extension's own.
        let worker = crate::extensions::windows::original_worker(files_dir, &worker)
            .and_then(|original| inner_path(&original))
            .unwrap_or(worker);
        let module = background.get("type").and_then(Value::as_str) == Some("module");
        html.push_str(&format!("<script src=\"/{WORKER_SHIM}\"></script>\n"));
        html.push_str(&format!(
            "<script src=\"/{}\"{}></script>\n",
            escape(&worker),
            if module { " type=\"module\"" } else { "" }
        ));
    } else {
        for script in background.get("scripts")?.as_array()? {
            let script = inner_path(script.as_str()?)?;
            html.push_str(&format!("<script src=\"/{}\"></script>\n", escape(&script)));
        }
    }
    Some(html)
}

/// What a worker's code may look for that a page does not have. Nothing
/// more: what is not here is not pretended. `importScripts` is refused in
/// words rather than done another way, because doing it would need the
/// page's policy to allow `eval`.
const WORKER_ENVIRONMENT: &str = r#"(function () {
  "use strict";
  const resolved = () => Promise.resolve();
  if (!self.skipWaiting) self.skipWaiting = resolved;
  if (!self.clients) self.clients = { claim: resolved, matchAll: () => Promise.resolve([]) };
  if (!self.importScripts) {
    self.importScripts = function () {
      throw new Error("importScripts is not supported in Velocity yet");
    };
  }
})();
"#;

/// Serve `path` (as in the address, without the leading `/`; query and
/// fragment left out) of the extension whose manifest is `document` and
/// whose files are in `files_dir`.
pub fn serve(
    document: &Map<String, Value>,
    files_dir: &Path,
    path: &str,
    initiator: &Initiator,
) -> Result<Served, Refused> {
    let decoded = percent_decode(path).ok_or(Refused::NotFound)?;
    let path = inner_path(&decoded).ok_or(Refused::NotFound)?;
    if path.contains('\\') || path.split('/').any(|part| part.is_empty() || part == ".") {
        return Err(Refused::NotFound);
    }
    let own = *initiator == Initiator::Itself;
    let policy = pages_policy(document).map_err(|_| Refused::Forbidden)?;
    let page_headers = |mime: &str| {
        let mut headers = vec![("X-Content-Type-Options", "nosniff".to_string())];
        if mime.starts_with("text/html") {
            headers.push(("Content-Security-Policy", policy.clone()));
        }
        headers
    };

    if let Some(own_file) = path.strip_prefix(OWN) {
        if !own {
            return Err(Refused::Forbidden);
        }
        let (body, mime) = match own_file {
            "background.html" if background(document) == Some(Background::Made) => (
                made_background_page(document, files_dir).ok_or(Refused::NotFound)?,
                mime_of("x.html"),
            ),
            "worker-environment.js" => (WORKER_ENVIRONMENT.to_string(), mime_of("x.js")),
            _ => return Err(Refused::NotFound),
        };
        return Ok(Served {
            body: Body::Generated(body),
            mime,
            headers: page_headers(mime),
        });
    }
    // What the store and the browser keep with it is not its to serve.
    if path.starts_with("_metadata/") || path == "_metadata" {
        return Err(Refused::NotFound);
    }

    let file = files_dir.join(&path);
    // A link may not lead out of the extension's folder.
    let (Ok(real), Ok(root)) = (file.canonicalize(), files_dir.canonicalize()) else {
        return Err(Refused::NotFound);
    };
    if !real.starts_with(&root) || !real.is_file() {
        return Err(Refused::NotFound);
    }
    if !own && !web_accessible(document, &path, initiator) {
        return Err(Refused::Forbidden);
    }
    let mime = mime_of(&path);
    let mut headers = page_headers(mime);
    if !own {
        // Listed for others to load: as Chrome does, from any origin.
        headers.push(("Access-Control-Allow-Origin", "*".into()));
    }
    Ok(Served {
        body: Body::File(real),
        mime,
        headers,
    })
}

/// [`serve`] for the extension `id`, with its pages' policy naming its own
/// origin beside `'self'`: an engine that does not match `'self'` with an
/// address of a scheme it does not know (Servo: its policy check reads such
/// an origin as opaque) would otherwise refuse the extension its own
/// scripts. `chrome-extension://<id>` is that same origin - the policy
/// allows nothing more.
pub fn serve_as(
    id: &str,
    document: &Map<String, Value>,
    files_dir: &Path,
    path: &str,
    initiator: &Initiator,
) -> Result<Served, Refused> {
    let mut served = serve(document, files_dir, path, initiator)?;
    let own = format!("'self' chrome-extension://{id}");
    for (name, value) in served.headers.iter_mut() {
        if *name == "Content-Security-Policy" {
            *value = value.replace("'self'", &own);
        }
    }
    Ok(served)
}

/// `%xx` decoded; None if that is not UTF-8 or decodes to a separator.
fn percent_decode(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            if byte == b'/' || byte == b'\\' || byte == 0 {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str, files: &[&str]) -> Folder {
        let dir = std::env::temp_dir().join(format!("velocity-res-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for file in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        Folder(dir)
    }

    const PAGE: &str = "https://www.youtube.com/watch?v=1";

    #[test]
    fn its_own_pages_get_every_file_with_its_type_and_policy() {
        let manifest = document(json!({"manifest_version": 3, "name": "S", "version": "1"}));
        let dir = folder(
            "own",
            &[
                "popup.html",
                "chunks/a.js",
                "icon/16.png",
                "_metadata/verified_contents.json",
            ],
        );
        let page = serve(&manifest, &dir.0, "popup.html", &Initiator::Itself).unwrap();
        assert_eq!(page.mime, "text/html; charset=utf-8");
        assert!(page.headers.contains(&(
            "Content-Security-Policy",
            "script-src 'self' 'wasm-unsafe-eval'; object-src 'self';".into()
        )));
        let script = serve(&manifest, &dir.0, "chunks/a.js", &Initiator::Itself).unwrap();
        assert_eq!(script.mime, "text/javascript; charset=utf-8");
        assert!(!script
            .headers
            .iter()
            .any(|(name, _)| *name == "Content-Security-Policy"));
        assert_eq!(
            serve(&manifest, &dir.0, "icon/16.png", &Initiator::Itself)
                .unwrap()
                .mime,
            "image/png"
        );
        for bad in [
            "../outside",
            "chunks/../../x",
            "chunks%2fa.js",
            "nothing.js",
            "chunks",
            "_metadata/verified_contents.json",
            "C:/x",
        ] {
            assert_eq!(
                serve(&manifest, &dir.0, bad, &Initiator::Itself),
                Err(Refused::NotFound),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_policy_names_the_extension_s_own_origin_beside_self() {
        let manifest = document(json!({"manifest_version": 3, "name": "S", "version": "1"}));
        let dir = folder("as", &["popup.html", "a.js"]);
        let page = serve_as("abc", &manifest, &dir.0, "popup.html", &Initiator::Itself).unwrap();
        assert!(page.headers.contains(&(
            "Content-Security-Policy",
            "script-src 'self' chrome-extension://abc 'wasm-unsafe-eval'; object-src 'self' chrome-extension://abc;".into()
        )));
        let script = serve_as("abc", &manifest, &dir.0, "a.js", &Initiator::Itself).unwrap();
        assert_eq!(
            script,
            serve(&manifest, &dir.0, "a.js", &Initiator::Itself).unwrap()
        );
    }

    #[test]
    fn web_pages_get_only_what_is_listed_for_them() {
        let manifest = document(json!({"manifest_version": 3, "name": "S", "version": "1",
        "web_accessible_resources": [
            {"resources": ["inject/*", "/logo.svg"], "matches": ["*://*.youtube.com/*"]},
            {"resources": ["shared.js"], "matches": [], "extension_ids": ["friend"]}
        ]}));
        let dir = folder(
            "web",
            &["inject/page.js", "logo.svg", "popup.html", "shared.js"],
        );
        let web = Initiator::Web(PAGE.into());
        let served = serve(&manifest, &dir.0, "inject/page.js", &web).unwrap();
        assert!(served
            .headers
            .contains(&("Access-Control-Allow-Origin", "*".into())));
        assert!(serve(&manifest, &dir.0, "logo.svg", &web).is_ok());
        assert_eq!(
            serve(&manifest, &dir.0, "popup.html", &web),
            Err(Refused::Forbidden)
        );
        assert_eq!(
            serve(
                &manifest,
                &dir.0,
                "inject/page.js",
                &Initiator::Web("https://example.com/".into())
            ),
            Err(Refused::Forbidden)
        );
        assert_eq!(
            serve(&manifest, &dir.0, "shared.js", &web),
            Err(Refused::Forbidden)
        );
        assert!(serve(
            &manifest,
            &dir.0,
            "shared.js",
            &Initiator::Extension("friend".into())
        )
        .is_ok());
        assert_eq!(
            serve(
                &manifest,
                &dir.0,
                "shared.js",
                &Initiator::Extension("stranger".into())
            ),
            Err(Refused::Forbidden)
        );
        // Not even the browser's own background page.
        assert_eq!(
            serve(&manifest, &dir.0, "_velocity/worker-environment.js", &web),
            Err(Refused::Forbidden)
        );

        let old = document(json!({"manifest_version": 2, "name": "O", "version": "1",
            "web_accessible_resources": ["images/*.png"]}));
        let dir = folder("web2", &["images/a.png", "images/b.gif"]);
        assert!(serve(&old, &dir.0, "images/a.png", &web).is_ok());
        assert_eq!(
            serve(&old, &dir.0, "images/b.gif", &web),
            Err(Refused::Forbidden)
        );
    }

    #[test]
    fn version_3_pages_run_only_their_own_scripts() {
        let with = |policy: &str| {
            document(json!({"manifest_version": 3, "name": "P", "version": "1",
                "content_security_policy": {"extension_pages": policy}}))
        };
        assert!(pages_policy(&with("script-src 'self'; object-src 'self'")).is_ok());
        assert!(pages_policy(&with(
            "script-src 'self' http://localhost:8080; object-src 'none'"
        ))
        .is_ok());
        assert!(pages_policy(&with("script-src 'self' 'unsafe-eval'")).is_err());
        assert!(pages_policy(&with("script-src 'self' https://cdn.example")).is_err());
        assert!(pages_policy(&with("default-src *")).is_err());
        assert!(pages_policy(&with("script-src 'self'; img-src *")).is_ok());
        let dir = folder("csp", &["popup.html"]);
        assert_eq!(
            serve(
                &with("script-src 'unsafe-inline'"),
                &dir.0,
                "popup.html",
                &Initiator::Itself
            ),
            Err(Refused::Forbidden)
        );
        let old = document(json!({"manifest_version": 2, "name": "O", "version": "1",
            "content_security_policy": "script-src 'self' 'unsafe-eval'; object-src 'self'"}));
        assert_eq!(
            pages_policy(&old).unwrap(),
            "script-src 'self' 'unsafe-eval'; object-src 'self'"
        );
    }

    #[test]
    fn the_background_runs_in_a_page_of_the_browser_s_making() {
        let worker = document(json!({"manifest_version": 3, "name": "W", "version": "1",
            "background": {"service_worker": "background.js"}}));
        let dir = folder("bg", &["background.js"]);
        assert_eq!(
            background_path(&worker).as_deref(),
            Some("_velocity/background.html")
        );
        let Body::Generated(html) = serve(
            &worker,
            &dir.0,
            "_velocity/background.html",
            &Initiator::Itself,
        )
        .unwrap()
        .body
        else {
            panic!("a page of the browser's making");
        };
        let shim = html.find("/_velocity/worker-environment.js").unwrap();
        let script = html
            .find("<script src=\"/background.js\"></script>")
            .unwrap();
        assert!(shim < script, "the stand-ins come first");
        assert!(
            !html.contains("<script>"),
            "no inline script: the policy forbids it"
        );
        let Body::Generated(environment) = serve(
            &worker,
            &dir.0,
            "_velocity/worker-environment.js",
            &Initiator::Itself,
        )
        .unwrap()
        .body
        else {
            panic!("generated");
        };
        assert!(environment.contains("importScripts is not supported"));

        let module = document(json!({"manifest_version": 3, "name": "M", "version": "1",
            "background": {"service_worker": "bg/main.js", "type": "module"}}));
        let Body::Generated(html) = serve(
            &module,
            &dir.0,
            "_velocity/background.html",
            &Initiator::Itself,
        )
        .unwrap()
        .body
        else {
            panic!("generated");
        };
        assert!(html.contains("<script src=\"/bg/main.js\" type=\"module\"></script>"));

        let scripts = document(json!({"manifest_version": 2, "name": "S", "version": "1",
            "background": {"scripts": ["a.js", "lib/b.js"]}}));
        let Body::Generated(html) = serve(
            &scripts,
            &dir.0,
            "_velocity/background.html",
            &Initiator::Itself,
        )
        .unwrap()
        .body
        else {
            panic!("generated");
        };
        assert!(html.find("/a.js").unwrap() < html.find("/lib/b.js").unwrap());
        assert!(!html.contains("worker-environment"));

        let page = document(json!({"manifest_version": 2, "name": "P", "version": "1",
            "background": {"page": "bg.html"}}));
        assert_eq!(background_path(&page).as_deref(), Some("bg.html"));
        assert_eq!(
            serve(
                &page,
                &dir.0,
                "_velocity/background.html",
                &Initiator::Itself
            ),
            Err(Refused::NotFound)
        );
        let none = document(json!({"manifest_version": 3, "name": "N", "version": "1"}));
        assert_eq!(background_path(&none), None);
    }

    #[test]
    fn types_by_extension() {
        assert_eq!(mime_of("a.MJS"), "text/javascript; charset=utf-8");
        assert_eq!(mime_of("f.woff2"), "font/woff2");
        assert_eq!(mime_of("noextension"), "application/octet-stream");
    }
}
