//! Windows of an extension's own.
//!
//! An extension opens windows of its pages with `chrome.windows` - a
//! password manager its window to choose or save a passkey, for one - and
//! the web engine gives extensions none: WebView2 has no `chrome.windows`.
//! Velocity opens such windows itself. What the extension needs to ask for
//! them is put into the browser's copy of it when it is installed
//! ([`equip`]):
//!
//! * `velocity/windows.js` gives its background and its pages
//!   `chrome.windows`, and the pages of its windows in `chrome.tabs.query`;
//!   its background service worker is started through it, by a script of
//!   Velocity's beside it (`velocity-background.js`). The engine has a
//!   `chrome.windows` of its own, but its `create` opens no window: the
//!   shim takes its place, and answers with the engine's where there is no
//!   bridge;
//! * `velocity/bridge.html` is a page Velocity keeps open, unseen, while the
//!   extension runs: it takes the calls of the extension's own pages and
//!   background - not of its content scripts, which run in web pages - to
//!   Velocity, and Velocity's answers and news of the windows back.
//!
//! What Velocity does with a call is decided here: [`Request::parse`] reads
//! it, [`target_of`] says where its address may go - a page of the same
//! extension opens in a window of its own; a website, in a tab like any
//! other; nothing else at all - and [`window_json`], [`tab_json`] and
//! [`tab_matches`] give the extension the windows as Chrome describes them.
//! The extension gains nothing it does not have in Chrome.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

/// Velocity's own files in an extension's copy.
pub const DIR: &str = "velocity";
/// The script that gives the extension `chrome.windows`.
pub const SHIM_FILE: &str = "velocity/windows.js";
/// The page Velocity keeps open for the extension.
pub const BRIDGE_PAGE: &str = "velocity/bridge.html";
const BRIDGE_SCRIPT_FILE: &str = "velocity/bridge.js";

pub const SHIM: &str = include_str!("windows_shim.js");

/// [`SHIM`] for an engine that runs a page's first scripts before the page
/// has `chrome` (CEF, as a document's script context is made): `chrome` is
/// set on the page a moment later, and its APIs put into it after that, but
/// before any script of the page runs. The shim runs then - in a microtask
/// queued as `chrome` is set, which runs once its APIs are in - so that what
/// it gives takes the place of the engine's for the page's own scripts.
pub fn shim_when_chrome_is_there() -> String {
    format!(
        "(() => {{ const run = () => {{ {SHIM} }}; \
         if (globalThis.chrome && globalThis.chrome.runtime && globalThis.chrome.runtime.id) {{ run(); return; }} \
         if (Object.getOwnPropertyDescriptor(globalThis, \"chrome\")) return; \
         Object.defineProperty(globalThis, \"chrome\", {{ configurable: true, enumerable: true, \
           get() {{ return undefined; }}, \
           set(value) {{ Object.defineProperty(globalThis, \"chrome\", {{ value, writable: true, configurable: true, enumerable: true }}); \
             queueMicrotask(run); }} }}); }})();"
    )
}
const BRIDGE_HTML: &str = include_str!("windows_bridge.html");
const BRIDGE_SCRIPT: &str = include_str!("windows_bridge.js");

/// Window identifiers Velocity gives, far from the engine's own (small
/// numbers), so that the two never meet.
pub const FIRST_WINDOW_ID: i64 = 1_000_000_001;
/// The same for the tabs of those windows.
pub const FIRST_TAB_ID: i64 = 2_000_000_001;
/// `chrome.windows.WINDOW_ID_NONE`: no window of the browser's has the
/// focus.
pub const WINDOW_ID_NONE: i64 = -1;
/// `chrome.windows.WINDOW_ID_CURRENT`: the window of the caller.
pub const WINDOW_ID_CURRENT: i64 = -2;
/// The window an extension is told about when it asks for the browser's:
/// its bounds and focus are the browser window's of the moment.
pub const BROWSER_WINDOW_ID: i64 = 1;

/// The JavaScript files an extension's code is looked through, at most.
const MAX_SCANNED_FILES: usize = 2_000;
const MAX_SCANNED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 32;

/// Returns normalized relative file paths referenced as JS/HTML entrypoints
/// in `manifest.json` so large extensions detect window APIs even when the
/// directory walk hits its budget before visiting them.
fn manifest_entrypoints(dir: &Path) -> Vec<PathBuf> {
    let manifest_path = dir.join("manifest.json");
    let Ok(bytes) =
        super::package::read_limited(&manifest_path, super::manifest::MAX_MANIFEST_BYTES as u64)
    else {
        return Vec::new();
    };
    let Some(manifest) = super::manifest::parse_json(&bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_rel = |raw: Option<&str>| {
        let Some(raw) = raw else { return };
        let trimmed = raw.trim().trim_start_matches('/').replace('\\', "/");
        if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains(':') {
            return;
        }
        let path = dir.join(trimmed);
        if path.is_file() {
            out.push(path);
        }
    };
    if let Some(bg) = manifest.get("background").and_then(Value::as_object) {
        push_rel(bg.get("service_worker").and_then(Value::as_str));
        if let Some(scripts) = bg.get("scripts").and_then(Value::as_array) {
            for script in scripts {
                push_rel(script.as_str());
            }
        }
    }
    for key in ["action", "browser_action"] {
        if let Some(action) = manifest.get(key).and_then(Value::as_object) {
            push_rel(action.get("default_popup").and_then(Value::as_str));
        }
    }
    if let Some(opts) = manifest.get("options_ui").and_then(Value::as_object) {
        push_rel(opts.get("page").and_then(Value::as_str));
    }
    push_rel(manifest.get("options_page").and_then(Value::as_str));
    out
}

fn file_wants_windows(path: &Path) -> bool {
    let Ok(text) = fs::read(path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&text);
    // Windows of its own; or its pages ask which tab is the
    // active one of the current window, which the shim answers
    // in the extension's toolbar window as Chrome does.
    text.contains("chrome.windows")
        || text.contains("browser.windows")
        || (text.contains("tabs.query") && text.contains("currentWindow"))
}

/// Does the extension's code use windows of its own, or ask from its pages
/// for the active tab of the current window? Only then is the bridge kept
/// open for it: a page costs memory, and most extensions do neither.
pub fn wants_windows(dir: &Path) -> bool {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut visited = std::collections::HashSet::new();
    for entry in manifest_entrypoints(dir) {
        if !visited.insert(entry.clone()) {
            continue;
        }
        files += 1;
        let size = fs::metadata(&entry).map(|meta| meta.len()).unwrap_or(0);
        if files > MAX_SCANNED_FILES || size > MAX_SCANNED_BYTES.saturating_sub(bytes) {
            break;
        }
        bytes = bytes.saturating_add(size);
        if file_wants_windows(&entry) {
            return true;
        }
    }
    let mut pending = vec![(dir.to_path_buf(), 0usize)];
    while let Some((folder, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Velocity's own files say nothing about the extension.
            if path.file_name().is_some_and(|name| name == DIR) && folder == dir {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < MAX_SCAN_DEPTH {
                    pending.push((path, depth + 1));
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("js") || ext.eq_ignore_ascii_case("mjs")
                })
            {
                continue;
            }
            if !visited.insert(path.clone()) {
                continue;
            }
            files += 1;
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            if files > MAX_SCANNED_FILES || size > MAX_SCANNED_BYTES.saturating_sub(bytes) {
                return false;
            }
            bytes = bytes.saturating_add(size);
            if file_wants_windows(&path) {
                return true;
            }
        }
    }
    false
}

/// What [`equip`] made of an extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Equipped {
    /// Its background starts through the shim, and the bridge page is there.
    Yes,
    /// Its code has no use for windows: nothing was changed.
    NotWanted,
    /// It has no background Velocity can start through the shim (a
    /// background page of Manifest V2, or none at all).
    NoBackground,
    /// It has a folder of the name of Velocity's own: left as it is.
    NameTaken,
}

/// Gives the extension at `dir` windows: Velocity's files, and a manifest
/// that starts its background through the shim. Done again it changes
/// nothing but Velocity's files, which it brings up to date.
pub fn equip(dir: &Path) -> io::Result<Equipped> {
    let manifest_path = dir.join("manifest.json");
    let bytes =
        super::package::read_limited(&manifest_path, super::manifest::MAX_MANIFEST_BYTES as u64)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let mut manifest = super::manifest::parse_json(&bytes)
        .map(Value::Object)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "manifest is not JSON"))?;
    if is_wrapped(dir, &manifest) {
        write_own_files(dir)?;
        return Ok(Equipped::Yes);
    }
    if !wants_windows(dir) {
        return Ok(Equipped::NotWanted);
    }
    if dir.join(DIR).symlink_metadata().is_ok() {
        return Ok(Equipped::NameTaken);
    }
    let Some(background) = manifest.get_mut("background") else {
        return Ok(Equipped::NoBackground);
    };
    let mut wrapper = None;
    if let Some(original) = background["service_worker"].as_str().map(str::to_string) {
        if !is_plain_path(&original) {
            return Ok(Equipped::NoBackground);
        }
        let path = wrapper_path(dir, &original);
        let module = background["type"] == "module";
        background["service_worker"] = json!(path);
        wrapper = Some((path, worker_script(&original, module)));
    } else if let Some(scripts) = background.get_mut("scripts").and_then(Value::as_array_mut) {
        // Manifest V2: the shim is the first of the background scripts.
        if scripts.is_empty() {
            return Ok(Equipped::NoBackground);
        }
        scripts.insert(0, json!(SHIM_FILE));
    } else {
        return Ok(Equipped::NoBackground);
    }
    write_own_files(dir)?;
    if let Some((path, script)) = wrapper {
        fs::write(dir.join(&path), script)?;
    }
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    // Whole or not at all: a manifest cut short would break the extension.
    let fresh = dir.join("manifest.json.velocity");
    let written = (|| -> io::Result<()> {
        use io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&fresh)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&fresh, &manifest_path)
    })();
    if let Err(err) = written {
        let _ = fs::remove_file(&fresh);
        return Err(err);
    }
    Ok(Equipped::Yes)
}

/// Velocity's own files, in its folder of the extension.
fn write_own_files(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir.join(DIR))?;
    write_if_changed(&dir.join(SHIM_FILE), SHIM.as_bytes())?;
    write_if_changed(&dir.join(BRIDGE_PAGE), BRIDGE_HTML.as_bytes())?;
    write_if_changed(&dir.join(BRIDGE_SCRIPT_FILE), BRIDGE_SCRIPT.as_bytes())
}

/// Is the extension at `dir` given windows: Velocity's bridge page there,
/// and its background started through the shim?
pub fn is_equipped(dir: &Path) -> bool {
    let Ok(bytes) = super::package::read_limited(
        &dir.join("manifest.json"),
        super::manifest::MAX_MANIFEST_BYTES as u64,
    ) else {
        return false;
    };
    let Some(manifest) = super::manifest::parse_json(&bytes).map(Value::Object) else {
        return false;
    };
    fs::symlink_metadata(dir.join(BRIDGE_PAGE)).is_ok_and(|meta| meta.file_type().is_file())
        && is_wrapped(dir, &manifest)
}

/// Does the extension's background start through the shim already?
fn is_wrapped(dir: &Path, manifest: &Value) -> bool {
    let background = &manifest["background"];
    if let Some(worker) = background["service_worker"].as_str() {
        if !is_plain_path(worker) {
            return false;
        }
        let path = dir.join(strip_leading_root(worker));
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
            return false;
        }
        // Only inspect the header bytes rather than loading a multi-MB worker bundle.
        use io::Read;
        let Ok(file) = fs::File::open(&path) else {
            return false;
        };
        let mut head = Vec::with_capacity(WRAPPER_HEADER.len());
        return file
            .take(WRAPPER_HEADER.len() as u64)
            .read_to_end(&mut head)
            .is_ok()
            && head == WRAPPER_HEADER.as_bytes();
    }
    background["scripts"].get(0).and_then(Value::as_str) == Some(SHIM_FILE)
}

fn strip_leading_root(mut path: &str) -> &str {
    path = path.strip_prefix('/').unwrap_or(path);
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path
}

/// A path of a file of the extension, under its folder: no part of it
/// leads out of it or anywhere else.
fn is_plain_path(path: &str) -> bool {
    let path = strip_leading_root(path);
    !path.is_empty()
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.contains(['\\', ':', '\0'])
                && !part.chars().any(char::is_control)
        })
}

/// The first line of the script that starts an extension's background
/// through the shim: how Velocity knows it for its own.
const WRAPPER_HEADER: &str =
    "// Velocity Browser: windows for the extension (velocity/windows.js), then the extension.";
/// The name of that script. It goes beside the extension's own background
/// script, in the same folder: what that script reaches by a relative
/// address - `importScripts("x.js")`, a `fetch`, the parts of a bundle -
/// is reached from the folder of the worker that runs it.
const WRAPPER_NAME: &str = "velocity-background";

/// Where the script that starts the background `original` through the
/// shim goes: beside it, under a name of Velocity's no file of the
/// extension has.
fn wrapper_path(dir: &Path, original: &str) -> String {
    let original = strip_leading_root(original);
    let folder = original.rfind('/').map_or("", |at| &original[..=at]);
    (0..1000)
        .map(|n| match n {
            0 => format!("{folder}{WRAPPER_NAME}.js"),
            n => format!("{folder}{WRAPPER_NAME}-{n}.js"),
        })
        .find(|name| dir.join(name).symlink_metadata().is_err())
        .unwrap_or_else(|| format!("{folder}{WRAPPER_NAME}-velocity.js"))
}

/// The script that starts the extension's background after the shim.
fn worker_script(original: &str, module: bool) -> String {
    let original = format!("/{}", strip_leading_root(original));
    let original = serde_json::to_string(&original).unwrap_or_default();
    if module {
        format!("{WRAPPER_HEADER}\nimport \"/{SHIM_FILE}\";\nimport {original};\n")
    } else {
        format!("{WRAPPER_HEADER}\nimportScripts(\"/{SHIM_FILE}\", {original});\n")
    }
}

fn write_if_changed(path: &Path, content: &[u8]) -> io::Result<()> {
    use io::Write;
    if fs::read(path).is_ok_and(|old| old == content) {
        return Ok(());
    }
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".velocity.tmp");
    let tmp = PathBuf::from(tmp_name);
    let written = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(content)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Where an address an extension asks a window for may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A page of the same extension: a window of Velocity's of its own.
    OwnPage(String),
    /// A website: a tab, as any other site opens.
    Site(String),
    /// Anything else (another extension, a file, a script, the browser's own
    /// pages): nowhere.
    Refused,
}

/// Where `url`, which the extension `extension` asked a window for, may go.
/// A relative address is a page of the extension, as in Chrome.
pub fn target_of(url: &str, extension: &str) -> Target {
    if url.chars().any(char::is_control) {
        return Target::Refused;
    }
    let base = format!("chrome-extension://{extension}/");
    let Ok(base_url) = url::Url::parse(&base) else {
        return Target::Refused;
    };
    let Ok(resolved) = base_url.join(url.trim()) else {
        return Target::Refused;
    };
    match resolved.scheme() {
        "chrome-extension" if resolved.host_str() == Some(extension) => {
            Target::OwnPage(resolved.to_string())
        }
        "http" | "https" => Target::Site(resolved.to_string()),
        _ => Target::Refused,
    }
}

/// The kind of window asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Normal,
    Popup,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Normal => "normal",
            Kind::Popup => "popup",
        }
    }
}

/// Where a window is and how large, in the logical pixels of the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// The least and the most a window of an extension may be.
pub const MIN_SIZE: f64 = 200.0;
pub const MAX_SIZE: f64 = 4096.0;

/// Size and place the extension asked for, each part optional.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Placement {
    pub left: Option<f64>,
    pub top: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

impl Placement {
    fn read(value: &Value) -> Placement {
        let number = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite())
        };
        Placement {
            left: number("left"),
            top: number("top"),
            width: number("width").map(|n| n.clamp(MIN_SIZE, MAX_SIZE)),
            height: number("height").map(|n| n.clamp(MIN_SIZE, MAX_SIZE)),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Placement::default()
    }
}

/// A call of the extension, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Create {
        url: Option<String>,
        kind: Kind,
        focused: bool,
        placement: Placement,
        state: Option<String>,
    },
    Get {
        id: i64,
        populate: bool,
    },
    GetAll {
        populate: bool,
        /// Only windows of these types (`windowTypes`), if named.
        types: Option<Vec<String>>,
    },
    /// `getCurrent` and `getLastFocused`; `from` is the address of the page
    /// that asked - in one of Velocity's windows, that window is its own.
    GetCurrent {
        populate: bool,
        from: String,
    },
    Update {
        id: i64,
        focused: Option<bool>,
        placement: Placement,
        state: Option<String>,
    },
    Remove {
        id: i64,
    },
    /// `chrome.tabs.query`, for the tabs of Velocity's windows.
    Tabs {
        query: Value,
    },
    /// The active tab of the browser's window, for a page of the
    /// extension's shown over it (its toolbar window): the engine counts
    /// that page as the active tab of a window of its own, where in Chrome
    /// the page's "current window" is the browser's. `from` is the page
    /// asking: in one of Velocity's windows that window is its current one,
    /// and its active tab the page itself, as in Chrome.
    ActiveTab {
        from: String,
    },
    /// `chrome.tabs.get` of the tab of one of Velocity's windows.
    GetTab {
        id: i64,
    },
    /// `chrome.tabs.update` of such a tab: only made active (its window
    /// brought forward), nothing else of a tab is changed.
    UpdateTab {
        id: i64,
        active: bool,
    },
    /// `chrome.tabs.remove` of such a tab: its window closes.
    RemoveTab {
        id: i64,
    },
}

/// Is `id` the identifier of the tab of one of Velocity's windows? The
/// script given to the extension sends Velocity the calls about those
/// tabs only; the engine's own go to the engine.
pub fn is_velocity_tab(id: i64) -> bool {
    id >= FIRST_TAB_ID
}

impl Request {
    /// Reads a call: the name of the method and its arguments, as the
    /// extension passed them.
    pub fn parse(method: &str, args: &[Value], from: &str) -> Result<Request, String> {
        let first = args.first().cloned().unwrap_or(Value::Null);
        let populate = |value: &Value| value.get("populate").and_then(Value::as_bool) == Some(true);
        let id_of = |value: &Value| -> Result<i64, String> {
            value
                .as_i64()
                .ok_or_else(|| "a window is named by its number".to_string())
        };
        let state = |value: &Value| {
            value
                .get("state")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        Ok(match method {
            "create" => {
                let options = if first.is_object() { first } else { json!({}) };
                // A list of addresses opens as many tabs in Chrome; a window
                // of an extension's page has one.
                let url = match &options["url"] {
                    Value::String(url) => Some(url.clone()),
                    Value::Array(urls) => urls.first().and_then(Value::as_str).map(str::to_string),
                    _ => None,
                };
                let kind = match options["type"].as_str() {
                    Some("normal") | None => Kind::Normal,
                    Some("popup") | Some("panel") | Some("detached_panel") => Kind::Popup,
                    Some(other) => {
                        return Err(format!("windows of the type {other:?} are not made"))
                    }
                };
                Request::Create {
                    url,
                    kind,
                    focused: options["focused"].as_bool().unwrap_or(true),
                    placement: Placement::read(&options),
                    state: state(&options),
                }
            }
            // The current window by its alias is the current window.
            "get" if first.as_i64() == Some(WINDOW_ID_CURRENT) => Request::GetCurrent {
                populate: args.get(1).is_some_and(populate),
                from: from.to_string(),
            },
            "get" => Request::Get {
                id: id_of(&first)?,
                populate: args.get(1).is_some_and(populate),
            },
            "getAll" => Request::GetAll {
                populate: populate(&first),
                types: first
                    .get("windowTypes")
                    .and_then(Value::as_array)
                    .map(|types| {
                        types
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    }),
            },
            "getCurrent" | "getLastFocused" => Request::GetCurrent {
                populate: populate(&first),
                from: from.to_string(),
            },
            "update" => {
                let info = args.get(1).cloned().unwrap_or(Value::Null);
                Request::Update {
                    id: id_of(&first)?,
                    focused: info.get("focused").and_then(Value::as_bool),
                    placement: Placement::read(&info),
                    state: state(&info),
                }
            }
            "remove" => Request::Remove { id: id_of(&first)? },
            "tabs" => Request::Tabs { query: first },
            "activeTab" => Request::ActiveTab {
                from: from.to_string(),
            },
            "tabs.get" | "tabs.update" | "tabs.remove" => {
                let id = first
                    .as_i64()
                    .filter(|id| is_velocity_tab(*id))
                    .ok_or_else(|| format!("No tab with id: {first}."))?;
                match method {
                    "tabs.get" => Request::GetTab { id },
                    "tabs.remove" => Request::RemoveTab { id },
                    _ => {
                        let info = args.get(1).cloned().unwrap_or(Value::Null);
                        let truthy =
                            |name: &str| info.get(name).and_then(Value::as_bool) == Some(true);
                        Request::UpdateTab {
                            id,
                            active: truthy("active") || truthy("highlighted"),
                        }
                    }
                }
            }
            other => return Err(format!("chrome.windows.{other} is not offered")),
        })
    }
}

/// What the extension is told of one window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowFacts {
    pub id: i64,
    pub kind: Kind,
    pub focused: bool,
    pub bounds: Bounds,
    pub state: &'static str,
    /// Its one tab, for a window of Velocity's; none for the browser's.
    pub tab: Option<TabFacts>,
}

/// What the extension is told of the tab of one of Velocity's windows.
#[derive(Debug, Clone, PartialEq)]
pub struct TabFacts {
    pub id: i64,
    pub window_id: i64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub width: f64,
    pub height: f64,
}

/// A window as `chrome.windows.Window`.
pub fn window_json(window: &WindowFacts, populate: bool) -> Value {
    let mut value = json!({
        "id": window.id,
        "focused": window.focused,
        "top": window.bounds.top.round() as i64,
        "left": window.bounds.left.round() as i64,
        "width": window.bounds.width.round() as i64,
        "height": window.bounds.height.round() as i64,
        "incognito": false,
        "type": window.kind.as_str(),
        "state": window.state,
        "alwaysOnTop": false,
    });
    if populate {
        value["tabs"] = Value::Array(window.tab.iter().map(tab_json).collect());
    }
    value
}

/// A tab as `chrome.tabs.Tab`.
pub fn tab_json(tab: &TabFacts) -> Value {
    json!({
        "id": tab.id,
        "index": 0,
        "windowId": tab.window_id,
        "openerTabId": Value::Null,
        "highlighted": true,
        "active": true,
        "selected": true,
        "pinned": false,
        "audible": false,
        "discarded": false,
        "autoDiscardable": true,
        "mutedInfo": { "muted": false },
        "url": tab.url,
        "pendingUrl": Value::Null,
        "title": tab.title,
        "status": if tab.loading { "loading" } else { "complete" },
        "incognito": false,
        "width": tab.width.round() as i64,
        "height": tab.height.round() as i64,
        "groupId": -1,
    })
}

/// Does the tab of one of Velocity's windows answer `chrome.tabs.query`
/// with `query`? What the query asks of a tab that such a tab always is
/// (active, alone in its window, not pinned...) is answered so; what the
/// browser keeps no record of for it (an opener, a group) keeps it out.
pub fn tab_matches(query: &Value, tab: &TabFacts, kind: Kind) -> bool {
    let Some(query) = query.as_object() else {
        return true;
    };
    for (key, wanted) in query {
        let holds = match key.as_str() {
            "url" => match wanted {
                Value::String(pattern) => url_matches(pattern, &tab.url),
                Value::Array(patterns) => patterns
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|pattern| url_matches(pattern, &tab.url)),
                _ => false,
            },
            "title" => wanted
                .as_str()
                .is_some_and(|pattern| glob_matches(pattern, &tab.title)),
            "windowId" => wanted.as_i64() == Some(tab.window_id),
            "windowType" => wanted.as_str() == Some(kind.as_str()),
            "active" | "highlighted" => wanted.as_bool() == Some(true),
            "pinned" | "audible" | "muted" | "discarded" => wanted.as_bool() == Some(false),
            "autoDiscardable" => wanted.as_bool() == Some(true),
            "status" => wanted.as_str() == Some(if tab.loading { "loading" } else { "complete" }),
            "index" => wanted.as_i64() == Some(0),
            // Queries about the window of the caller: the engine answers them.
            "currentWindow" | "lastFocusedWindow" => wanted.as_bool() == Some(false),
            _ => false,
        };
        if !holds {
            return false;
        }
    }
    true
}

/// A match pattern of `chrome.tabs.query`: `<all_urls>`, or an address with
/// `*` standing for any run of characters. The fragment is never compared.
fn url_matches(pattern: &str, url: &str) -> bool {
    if pattern == "<all_urls>" {
        return true;
    }
    let url = url.split('#').next().unwrap_or(url);
    glob_matches(pattern, url)
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// The size of a window whose extension names none.
pub const DEFAULT_WIDTH: f64 = 420.0;
pub const DEFAULT_HEIGHT: f64 = 600.0;
/// What a window's frame adds below its top edge, at most: kept on the
/// screen with the rest of it.
const FRAME_ALLOWANCE: f64 = 40.0;

/// Where a window of an extension goes, in the logical pixels of the
/// screens: where the extension asked, or else over the middle of `around`
/// (the browser's window) - and on a screen, the one it was asked on or
/// the browser's, as far as it fits. `width` and `height` are the page's.
pub fn place(asked: Placement, around: Option<Bounds>, screens: &[Bounds]) -> Bounds {
    let width = asked.width.unwrap_or(DEFAULT_WIDTH);
    let height = asked.height.unwrap_or(DEFAULT_HEIGHT);
    let middle_of = |b: &Bounds| {
        (
            b.left + (b.width - width) / 2.0,
            b.top + (b.height - height) / 2.0,
        )
    };
    let fallback = around.as_ref().or(screens.first()).map(middle_of);
    let left = asked.left.or(fallback.map(|(left, _)| left)).unwrap_or(0.0);
    let top = asked.top.or(fallback.map(|(_, top)| top)).unwrap_or(0.0);
    let holds = |screen: &&Bounds, x: f64, y: f64| {
        x >= screen.left
            && x < screen.left + screen.width
            && y >= screen.top
            && y < screen.top + screen.height
    };
    let screen = screens
        .iter()
        .find(|screen| holds(screen, left + width / 2.0, top))
        .or_else(|| screens.iter().find(|screen| holds(screen, left, top)))
        .or_else(|| {
            let browser = around?;
            let (x, y) = (
                browser.left + browser.width / 2.0,
                browser.top + browser.height / 2.0,
            );
            screens.iter().find(|screen| holds(screen, x, y))
        })
        .or(screens.first());
    let Some(screen) = screen else {
        return Bounds {
            left,
            top,
            width,
            height,
        };
    };
    let width = width.min(screen.width);
    let height = height.min((screen.height - FRAME_ALLOWANCE).max(MIN_SIZE));
    Bounds {
        left: left.clamp(
            screen.left,
            (screen.left + screen.width - width).max(screen.left),
        ),
        top: top.clamp(
            screen.top,
            (screen.top + screen.height - height - FRAME_ALLOWANCE).max(screen.top),
        ),
        width,
        height,
    }
}

/// The address of `page` of the extension (for the bridge page).
pub fn page_url(extension: &str, page: &str) -> String {
    format!("chrome-extension://{extension}/{page}")
}

/// The folder of an equipped extension's files that holds Velocity's.
pub fn own_dir(dir: &Path) -> PathBuf {
    dir.join(DIR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shim_waits_for_chrome_and_runs_once_it_is_there() {
        let script = shim_when_chrome_is_there();
        assert!(script.contains(SHIM));
        assert!(script.contains("queueMicrotask(run)"));
        // A page that has `chrome` already is given the shim at once.
        assert!(script.contains("globalThis.chrome.runtime.id) { run(); return; }"));
    }

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    fn extension(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        dir
    }

    #[test]
    fn a_worker_that_opens_windows_starts_through_the_shim() {
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "background.js"}}"#,
            ),
            (
                "background.js",
                "chrome.windows.create({ url: 'popup.html', type: 'popup' });",
            ),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        let manifest: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("manifest.json")).unwrap())
                .unwrap();
        // Beside the extension's own background script.
        assert_eq!(
            manifest["background"]["service_worker"],
            "velocity-background.js"
        );
        assert_eq!(manifest["name"], "x");
        assert!(is_equipped(dir.path()));
        let worker = fs::read_to_string(dir.path().join("velocity-background.js")).unwrap();
        assert!(worker.starts_with(WRAPPER_HEADER), "{worker}");
        assert!(
            worker.contains("importScripts(\"/velocity/windows.js\", \"/background.js\")"),
            "{worker}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(SHIM_FILE)).unwrap(),
            SHIM
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(BRIDGE_PAGE)).unwrap(),
            BRIDGE_HTML
        );
        // Done again: nothing changes, and the files stay up to date.
        fs::write(dir.path().join(SHIM_FILE), "old").unwrap();
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        assert_eq!(
            fs::read_to_string(dir.path().join(SHIM_FILE)).unwrap(),
            SHIM
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("velocity-background.js")).unwrap(),
            worker
        );
        let manifest_again: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest_again, manifest);
    }

    #[test]
    fn the_starting_script_goes_beside_the_extensions_own_under_a_free_name() {
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "/dist/sw.js"}}"#,
            ),
            (
                "dist/sw.js",
                "importScripts('chunk.js'); chrome.windows.create({});",
            ),
            ("dist/velocity-background.js", "the extension's own"),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        let manifest: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(
            manifest["background"]["service_worker"],
            "dist/velocity-background-1.js"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("dist/velocity-background.js")).unwrap(),
            "the extension's own"
        );
        let worker = fs::read_to_string(dir.path().join("dist/velocity-background-1.js")).unwrap();
        assert!(worker.contains("\"/dist/sw.js\""), "{worker}");
        // A background named out of the extension's folder is left alone.
        for strange in [
            "../sw.js",
            "a/../../sw.js",
            "C:/sw.js",
            "a\\sw.js",
            "a//sw.js",
        ] {
            let manifest = format!(
                r#"{{"manifest_version": 3, "name": "x", "version": "1", "background": {{"service_worker": {}}}}}"#,
                json!(strange)
            );
            let dir = extension(&[
                ("manifest.json", manifest.as_str()),
                ("w.js", "chrome.windows.create({});"),
            ]);
            assert_eq!(
                equip(dir.path()).unwrap(),
                Equipped::NoBackground,
                "{strange}"
            );
            assert_eq!(
                fs::read_to_string(dir.path().join("manifest.json")).unwrap(),
                manifest
            );
            assert!(!dir.path().join(DIR).exists());
        }
    }

    #[test]
    fn a_module_worker_imports_the_shim_first() {
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "js/main.js", "type": "module"}}"#,
            ),
            ("js/main.js", "await chrome.windows.getCurrent();"),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        let worker = fs::read_to_string(dir.path().join("js/velocity-background.js")).unwrap();
        let shim = worker.find("import \"/velocity/windows.js\";").unwrap();
        let own = worker.find("import \"/js/main.js\";").unwrap();
        assert!(shim < own, "{worker}");
    }

    #[test]
    fn a_popup_asking_for_the_current_window_s_tab_gets_the_shim() {
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "w.js"}, "action": {"default_popup": "popup.html"}}"#,
            ),
            ("w.js", "chrome.storage.onChanged.addListener(() => {});"),
            (
                "popup.js",
                "const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });",
            ),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        assert!(is_equipped(dir.path()));
    }

    #[test]
    fn extensions_without_windows_are_left_as_they_are() {
        let manifest = r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "w.js"}}"#;
        let dir = extension(&[
            ("manifest.json", manifest),
            ("w.js", "chrome.tabs.query({});"),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::NotWanted);
        assert_eq!(
            fs::read_to_string(dir.path().join("manifest.json")).unwrap(),
            manifest
        );
        assert!(!dir.path().join(DIR).exists());
        // A Manifest V2 background page: nothing Velocity can start.
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 2, "name": "x", "version": "1", "background": {"page": "b.html"}}"#,
            ),
            ("b.js", "chrome.windows.create({});"),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::NoBackground);
        // Background scripts of Manifest V2: the shim goes first.
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 2, "name": "x", "version": "1", "background": {"scripts": ["a.js", "b.js"]}}"#,
            ),
            ("a.js", "browser.windows.create({});"),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        let manifest: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(
            manifest["background"]["scripts"],
            json!([SHIM_FILE, "a.js", "b.js"])
        );
        // Done again: still equipped, nothing added twice.
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        let again: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(again, manifest);
        // A folder of Velocity's name of its own: nothing is changed.
        let manifest = r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "w.js"}}"#;
        let dir = extension(&[
            ("manifest.json", manifest),
            ("w.js", "chrome.windows.create({});"),
            ("velocity/windows.js", "its own"),
        ]);
        assert_eq!(equip(dir.path()).unwrap(), Equipped::NameTaken);
        assert_eq!(
            fs::read_to_string(dir.path().join("manifest.json")).unwrap(),
            manifest
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(SHIM_FILE)).unwrap(),
            "its own"
        );
    }

    #[test]
    fn an_address_goes_to_a_window_a_tab_or_nowhere() {
        let own = |path: &str| Target::OwnPage(format!("chrome-extension://{ID}/{path}"));
        assert_eq!(
            target_of("popup/index.html#/fido2?sessionId=1", ID),
            own("popup/index.html#/fido2?sessionId=1")
        );
        assert_eq!(
            target_of(&format!("chrome-extension://{ID}/p.html"), ID),
            own("p.html")
        );
        assert_eq!(target_of("/p.html", ID), own("p.html"));
        assert_eq!(
            target_of("https://example.com/a", ID),
            Target::Site("https://example.com/a".into())
        );
        for refused in [
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/p.html",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:text/html,hi",
            "velocity://settings",
            "chrome://settings",
        ] {
            assert_eq!(target_of(refused, ID), Target::Refused, "{refused}");
        }
    }

    #[test]
    fn calls_are_read_as_chrome_takes_them() {
        let create = Request::parse(
            "create",
            &[json!({"url": "popup/index.html", "type": "popup", "focused": true, "width": 380, "height": 570, "left": 900, "top": 90})],
            "",
        )
        .unwrap();
        assert_eq!(
            create,
            Request::Create {
                url: Some("popup/index.html".into()),
                kind: Kind::Popup,
                focused: true,
                placement: Placement {
                    left: Some(900.0),
                    top: Some(90.0),
                    width: Some(380.0),
                    height: Some(570.0)
                },
                state: None,
            }
        );
        // Sizes are kept within bounds.
        let Request::Create { placement, .. } =
            Request::parse("create", &[json!({"width": 5, "height": 99999})], "").unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (placement.width, placement.height),
            (Some(MIN_SIZE), Some(MAX_SIZE))
        );
        assert_eq!(
            Request::parse("get", &[json!(7), json!({"populate": true})], "").unwrap(),
            Request::Get {
                id: 7,
                populate: true
            }
        );
        assert_eq!(
            Request::parse("getLastFocused", &[], "chrome-extension://x/p.html").unwrap(),
            Request::GetCurrent {
                populate: false,
                from: "chrome-extension://x/p.html".into()
            }
        );
        assert!(matches!(
            Request::parse("update", &[json!(3), json!({"focused": true})], "").unwrap(),
            Request::Update {
                id: 3,
                focused: Some(true),
                ..
            }
        ));
        assert_eq!(
            Request::parse(
                "get",
                &[json!(WINDOW_ID_CURRENT), json!({"populate": true})],
                "p"
            )
            .unwrap(),
            Request::GetCurrent {
                populate: true,
                from: "p".into()
            }
        );
        assert_eq!(
            Request::parse("getAll", &[json!({"windowTypes": ["normal", 7]})], "").unwrap(),
            Request::GetAll {
                populate: false,
                types: Some(vec!["normal".into()])
            }
        );
        assert_eq!(
            Request::parse("getAll", &[], "").unwrap(),
            Request::GetAll {
                populate: false,
                types: None
            }
        );
        assert_eq!(
            Request::parse("tabs.remove", &[json!(FIRST_TAB_ID)], "").unwrap(),
            Request::RemoveTab { id: FIRST_TAB_ID }
        );
        assert_eq!(
            Request::parse(
                "tabs.update",
                &[json!(FIRST_TAB_ID), json!({"highlighted": true})],
                ""
            )
            .unwrap(),
            Request::UpdateTab {
                id: FIRST_TAB_ID,
                active: true
            }
        );
        assert_eq!(
            Request::parse("tabs.get", &[json!(FIRST_TAB_ID + 1)], "").unwrap(),
            Request::GetTab {
                id: FIRST_TAB_ID + 1
            }
        );
        // The engine's own tabs are not Velocity's to touch.
        assert!(Request::parse("tabs.remove", &[json!(5)], "").is_err());
        assert!(!is_velocity_tab(5) && is_velocity_tab(FIRST_TAB_ID));
        assert!(Request::parse("remove", &[json!("x")], "").is_err());
        assert!(Request::parse("create", &[json!({"type": "devtools"})], "").is_err());
        assert!(Request::parse("removeAll", &[], "").is_err());
    }

    #[test]
    fn the_tab_of_a_window_answers_queries_as_chrome_would() {
        let tab = TabFacts {
            id: FIRST_TAB_ID,
            window_id: FIRST_WINDOW_ID,
            url: format!("chrome-extension://{ID}/popup/index.html?uilocation=popout&singleActionPopout=fido2_1#/fido2"),
            title: "Bitwarden".into(),
            loading: false,
            width: 380.0,
            height: 540.0,
        };
        let matches = |query: Value| tab_matches(&query, &tab, Kind::Popup);
        assert!(matches(json!({})));
        assert!(matches(
            json!({ "url": format!("chrome-extension://{ID}/popup/index.html*") })
        ));
        assert!(matches(
            json!({ "url": [ "https://*/*", format!("chrome-extension://{ID}/*") ] })
        ));
        assert!(matches(json!({ "url": "<all_urls>" })));
        assert!(!matches(
            json!({ "url": format!("chrome-extension://{ID}/options.html*") })
        ));
        // The fragment is not compared.
        assert!(!matches(
            json!({ "url": format!("chrome-extension://{ID}/popup/index.html*fido2") })
        ));
        assert!(matches(
            json!({ "windowId": FIRST_WINDOW_ID, "active": true })
        ));
        assert!(!matches(json!({ "windowId": 5 })));
        assert!(matches(json!({ "windowType": "popup" })));
        assert!(!matches(json!({ "windowType": "normal" })));
        assert!(!matches(json!({ "currentWindow": true })));
        assert!(!matches(json!({ "pinned": true })));
        assert!(matches(json!({ "title": "Bit*" })));
        assert!(!matches(json!({ "openerTabId": 1 })));
    }

    #[test]
    fn a_window_is_described_as_chrome_describes_it() {
        let window = WindowFacts {
            id: FIRST_WINDOW_ID,
            kind: Kind::Popup,
            focused: true,
            bounds: Bounds {
                left: 900.4,
                top: 90.0,
                width: 380.0,
                height: 570.0,
            },
            state: "normal",
            tab: Some(TabFacts {
                id: FIRST_TAB_ID,
                window_id: FIRST_WINDOW_ID,
                url: "chrome-extension://x/p.html".into(),
                title: "P".into(),
                loading: true,
                width: 380.0,
                height: 540.0,
            }),
        };
        let bare = window_json(&window, false);
        assert_eq!(bare["id"], FIRST_WINDOW_ID);
        assert_eq!(bare["left"], 900);
        assert_eq!(bare["type"], "popup");
        assert!(bare.get("tabs").is_none());
        let full = window_json(&window, true);
        assert_eq!(full["tabs"][0]["windowId"], FIRST_WINDOW_ID);
        assert_eq!(full["tabs"][0]["status"], "loading");
        assert_eq!(full["tabs"][0]["active"], true);
    }

    #[test]
    fn a_window_goes_where_it_was_asked_as_far_as_the_screen_allows() {
        let screen = Bounds {
            left: 0.0,
            top: 0.0,
            width: 1920.0,
            height: 1040.0,
        };
        let second = Bounds {
            left: 1920.0,
            top: 0.0,
            width: 1280.0,
            height: 1024.0,
        };
        let browser = Bounds {
            left: 100.0,
            top: 50.0,
            width: 1600.0,
            height: 900.0,
        };
        let asked = |left, top, width, height| Placement {
            left,
            top,
            width,
            height,
        };
        // As asked: the right of the browser's window, under its toolbar.
        assert_eq!(
            place(
                asked(Some(1280.0), Some(140.0), Some(380.0), Some(570.0)),
                Some(browser),
                &[screen]
            ),
            Bounds {
                left: 1280.0,
                top: 140.0,
                width: 380.0,
                height: 570.0
            }
        );
        // Nothing asked: the default size over the middle of the browser.
        assert_eq!(
            place(Placement::default(), Some(browser), &[screen]),
            Bounds {
                left: 690.0,
                top: 200.0,
                width: DEFAULT_WIDTH,
                height: DEFAULT_HEIGHT
            }
        );
        // Off the screen: brought back onto it, whole.
        assert_eq!(
            place(
                asked(Some(1800.0), Some(-300.0), Some(380.0), Some(570.0)),
                Some(browser),
                &[screen]
            ),
            Bounds {
                left: 1540.0,
                top: 0.0,
                width: 380.0,
                height: 570.0
            }
        );
        assert_eq!(
            place(
                asked(Some(-5000.0), Some(5000.0), Some(380.0), Some(570.0)),
                Some(browser),
                &[screen]
            ),
            Bounds {
                left: 0.0,
                top: 430.0,
                width: 380.0,
                height: 570.0
            }
        );
        // On the second screen, kept there.
        assert_eq!(
            place(
                asked(Some(2900.0), Some(100.0), Some(380.0), Some(570.0)),
                Some(browser),
                &[screen, second]
            ),
            Bounds {
                left: 2820.0,
                top: 100.0,
                width: 380.0,
                height: 570.0
            }
        );
        // Larger than the screen: as large as it.
        let huge = place(
            asked(None, None, Some(4000.0), Some(4000.0)),
            Some(browser),
            &[screen],
        );
        assert_eq!((huge.left, huge.top, huge.width), (0.0, 0.0, 1920.0));
        assert_eq!(huge.height, 1000.0);
        // No browser window and no screen known: as asked, or the default.
        assert_eq!(
            place(Placement::default(), None, &[]),
            Bounds {
                left: 0.0,
                top: 0.0,
                width: DEFAULT_WIDTH,
                height: DEFAULT_HEIGHT
            }
        );
    }

    #[test]
    fn globs_match_like_chrome_patterns() {
        assert!(glob_matches("a*c", "abc"));
        assert!(glob_matches("a*c", "ac"));
        assert!(glob_matches("*", ""));
        assert!(glob_matches("a*b*c", "a-b-b-c"));
        assert!(!glob_matches("a*c", "ab"));
        assert!(!glob_matches("abc", "abcd"));
        assert!(glob_matches("abc", "abc"));
        assert!(!glob_matches("a*bc", "abc*"));
        assert!(!glob_matches("a*a", "a"));
        assert!(glob_matches("a**c", "abdc"));
        assert!(glob_matches("prefix*", "prefix/anything"));
        assert!(glob_matches("*suffix", "anything/suffix"));
    }

    #[test]
    fn mjs_workers_are_detected_and_control_chars_in_worker_paths_refused() {
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "sw.mjs", "type": "module"}}"#,
            ),
            ("sw.mjs", "chrome.windows.create({});"),
        ]);
        assert!(wants_windows(dir.path()));
        assert_eq!(equip(dir.path()).unwrap(), Equipped::Yes);
        assert!(!dir.path().join("manifest.json.velocity").exists());
        assert!(!dir
            .path()
            .join(format!("{SHIM_FILE}.velocity.tmp"))
            .exists());
        assert!(!is_plain_path("sw\n.js"));
        assert!(!is_plain_path("dir/sw\t.js"));
        assert!(is_plain_path("dir/sw.mjs"));
        assert!(is_plain_path("./sw.js"));
        assert!(is_plain_path("././dir/sw.js"));
        assert!(!is_plain_path("dir/./sw.js"));
        assert!(!is_plain_path("./../sw.js"));
        assert!(worker_script("./dir/sw.js", true).contains("import \"/dir/sw.js\";"));
    }

    #[test]
    fn uppercase_js_and_protocol_relative_targets_are_handled_safely() {
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version": 3, "name": "x", "version": "1", "background": {"service_worker": "BG.JS"}}"#,
            ),
            ("BG.JS", "chrome.windows.getAll({});"),
        ]);
        assert!(wants_windows(dir.path()));
        assert_eq!(target_of("//evil.example/popup.html", ID), Target::Refused);
        assert_eq!(
            target_of("https://example.com/ok?a=1", ID),
            Target::Site("https://example.com/ok?a=1".into())
        );
    }

    #[test]
    fn wants_windows_ignores_velocity_dir_and_detects_browser_and_tabs_query() {
        let own_only = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version":3,"name":"x","version":"1","background":{"service_worker":"bg.js"}}"#,
            ),
            ("bg.js", "console.log('quiet');"),
            ("velocity/windows.js", "chrome.windows.create({});"),
        ]);
        assert!(!wants_windows(own_only.path()));

        let browser_api = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version":3,"name":"x","version":"1","background":{"service_worker":"bg.js"}}"#,
            ),
            ("bg.js", "browser.windows.getLastFocused();"),
        ]);
        assert!(wants_windows(browser_api.path()));

        let query_only = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version":3,"name":"x","version":"1","background":{"service_worker":"bg.js"}}"#,
            ),
            ("bg.js", "chrome.tabs.query({ currentWindow: true });"),
        ]);
        assert!(wants_windows(query_only.path()));
    }

    #[cfg(unix)]
    #[test]
    fn wants_windows_skips_symlinked_scripts() {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("leak.js");
        fs::write(&secret, "chrome.windows.create({});").unwrap();
        let dir = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version":3,"name":"x","version":"1","background":{"service_worker":"bg.js"}}"#,
            ),
            ("bg.js", "console.log('ok');"),
        ]);
        std::os::unix::fs::symlink(&secret, dir.path().join("linked.js")).unwrap();
        assert!(!wants_windows(dir.path()));
    }

    #[test]
    fn equip_handles_bad_manifest_missing_background_and_empty_mv2_scripts() {
        let bad_json = extension(&[("manifest.json", "{not json")]);
        assert_eq!(
            equip(bad_json.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let no_bg = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version":3,"name":"x","version":"1"}"#,
            ),
            ("popup.js", "chrome.windows.create({});"),
        ]);
        assert_eq!(equip(no_bg.path()).unwrap(), Equipped::NoBackground);

        let empty_scripts = extension(&[
            (
                "manifest.json",
                r#"{"manifest_version":2,"name":"x","version":"1","background":{"scripts":[]}}"#,
            ),
            ("popup.js", "chrome.windows.create({});"),
        ]);
        assert_eq!(equip(empty_scripts.path()).unwrap(), Equipped::NoBackground);
    }

    #[test]
    fn target_of_refuses_control_chars_and_other_extensions() {
        assert_eq!(target_of("https://example.com/\nok", ID), Target::Refused);
        assert_eq!(target_of("https://example.com/\tok", ID), Target::Refused);
        assert_eq!(target_of("https://example.com/\0ok", ID), Target::Refused);
        assert_eq!(
            target_of(
                "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/p.html",
                ID
            ),
            Target::Refused
        );
        assert_eq!(
            target_of("popup.html", ID),
            Target::OwnPage(format!("chrome-extension://{ID}/popup.html"))
        );
    }

    #[test]
    fn request_parse_covers_create_variants_errors_and_tab_updates() {
        let non_obj = Request::parse("create", &[json!("ignored")], "").unwrap();
        assert!(matches!(
            non_obj,
            Request::Create {
                url: None,
                kind: Kind::Normal,
                focused: true,
                ..
            }
        ));

        let panel = Request::parse(
            "create",
            &[json!({
                "url": ["popup.html", "second.html"],
                "type": "detached_panel",
                "focused": false,
                "width": f64::NAN,
                "height": 99_999.0
            })],
            "",
        )
        .unwrap();
        assert_eq!(
            panel,
            Request::Create {
                url: Some("popup.html".into()),
                kind: Kind::Popup,
                focused: false,
                placement: Placement {
                    left: None,
                    top: None,
                    width: None,
                    height: Some(MAX_SIZE),
                },
                state: None,
            }
        );

        assert!(Request::parse("create", &[json!({"type": "devtools"})], "").is_err());
        assert!(Request::parse("get", &[json!("not-a-num")], "").is_err());
        assert!(Request::parse("update", &[json!("bad"), json!({})], "").is_err());
        assert!(Request::parse("remove", &[json!(null)], "").is_err());
        assert!(Request::parse("tabs.get", &[json!(1)], "").is_err());
        assert!(Request::parse("unknown", &[], "").is_err());

        assert_eq!(
            Request::parse(
                "tabs.update",
                &[json!(FIRST_TAB_ID), json!({"highlighted": true})],
                ""
            )
            .unwrap(),
            Request::UpdateTab {
                id: FIRST_TAB_ID,
                active: true,
            }
        );
        assert_eq!(
            Request::parse("tabs.update", &[json!(FIRST_TAB_ID), json!({})], "").unwrap(),
            Request::UpdateTab {
                id: FIRST_TAB_ID,
                active: false,
            }
        );
    }

    #[test]
    fn tab_matches_and_placement_cover_remaining_fields_and_tiny_screens() {
        let tab = TabFacts {
            id: FIRST_TAB_ID,
            window_id: FIRST_WINDOW_ID,
            url: "https://example.com/a#frag".into(),
            title: "Popup".into(),
            loading: true,
            width: 400.0,
            height: 600.0,
        };
        assert!(tab_matches(
            &json!({
                "url": ["https://other.test/*", "https://example.com/*"],
                "status": "loading",
                "index": 0,
                "autoDiscardable": true,
                "muted": false,
                "discarded": false,
                "audible": false,
                "currentWindow": false,
            }),
            &tab,
            Kind::Popup
        ));
        assert!(!tab_matches(
            &json!({"status": "complete"}),
            &tab,
            Kind::Popup
        ));
        assert!(!tab_matches(&json!({"index": 1}), &tab, Kind::Popup));
        assert!(!tab_matches(&json!({"muted": true}), &tab, Kind::Popup));
        assert!(!tab_matches(
            &json!({"unknownKey": true}),
            &tab,
            Kind::Popup
        ));

        let tiny = Bounds {
            left: 10.0,
            top: 20.0,
            width: 300.0,
            height: 200.0,
        };
        let placed = place(Placement::default(), None, &[tiny]);
        assert_eq!(placed.left, 10.0);
        assert_eq!(placed.top, 20.0);
        assert_eq!(placed.width, 300.0);
        assert_eq!(placed.height, 200.0);
    }

    #[test]
    fn wants_windows_stops_at_max_scan_depth_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let mut deep = dir.path().to_path_buf();
        for i in 0..=(MAX_SCAN_DEPTH + 2) {
            deep = deep.join(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("bg.js"), b"chrome.windows.create({})").unwrap();
        assert!(!wants_windows(dir.path()));
    }
}
