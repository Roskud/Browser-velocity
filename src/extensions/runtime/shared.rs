//! The runtime's host as the browser and the engine's layer share it, on
//! the browser's thread: the engine's layer gives it what the parts of the
//! extensions say and do, the browser what its tabs and windows are, and
//! what the host leaves for the browser (open a tab, ask for a permission,
//! draw a button again) waits here until the browser takes it.
//!
//! Re-entry is refused rather than allowed: what the host asks of the
//! engine (`PartIo`) must not call back into it - the engine's layer keeps
//! that for its next turn - and [`with`] answers `None` while the host is
//! busy.

use std::cell::RefCell;
use std::path::Path;

use serde_json::{json, Value};

use super::calls::Extension;
use super::host::{ForBrowser, Host};
use super::i18n::Messages;

/// `api.js`: the `chrome` object of an extension's parts.
pub const API_SCRIPT: &str = include_str!("api.js");

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    static FOR_BROWSER: RefCell<Vec<ForBrowser>> = const { RefCell::new(Vec::new()) };
    static WAKE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    static UI_LANGUAGE: RefCell<String> = RefCell::new("en".into());
    static COMMANDS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

/// The host from now on (an engine that runs no extensions of its own).
pub fn install(host: Host) {
    HOST.with(|slot| *slot.borrow_mut() = Some(host));
}

/// Is there a host (does the browser run the extensions itself)?
pub fn installed() -> bool {
    HOST.with(|slot| slot.try_borrow().map(|host| host.is_some()).unwrap_or(true))
}

/// Does `f` with the host: `None` when there is none, or while it is busy.
pub fn with<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    HOST.with(|slot| {
        let mut host = slot.try_borrow_mut().ok()?;
        host.as_mut().map(f)
    })
}

/// What the browser is to wake for when the host leaves it something.
pub fn set_wake(wake: impl Fn() + 'static) {
    WAKE.with(|slot| *slot.borrow_mut() = Some(Box::new(wake)));
}

/// Leaves the browser what it has to do; nothing is left for nothing.
pub fn for_browser(out: ForBrowser) {
    if out.requests.is_empty() && out.buttons_changed.is_empty() {
        return;
    }
    FOR_BROWSER.with(|queue| queue.borrow_mut().push(out));
    wake();
}

/// A key stroke the browser does not take for itself: if a running
/// extension's keyboard command is bound to it, the command is left for the
/// browser to run, and the stroke is taken (true).
pub fn key_command(stroke: crate::browser::shortcuts::KeyStroke) -> bool {
    let Some(Some(command)) = with(|host| host.command_for(stroke)) else {
        return false;
    };
    COMMANDS.with(|queue| queue.borrow_mut().push(command));
    wake();
    true
}

/// The extensions' keyboard commands to run: (extension, command).
pub fn take_key_commands() -> Vec<(String, String)> {
    COMMANDS.with(|queue| std::mem::take(&mut *queue.borrow_mut()))
}

fn wake() {
    WAKE.with(|wake| {
        if let Ok(wake) = wake.try_borrow() {
            if let Some(wake) = wake.as_ref() {
                wake();
            }
        }
    });
}

/// What the host left for the browser since it last looked.
pub fn take_for_browser() -> Vec<ForBrowser> {
    FOR_BROWSER.with(|queue| std::mem::take(&mut *queue.borrow_mut()))
}

/// The language of the browser's interface, for extensions' messages.
pub fn set_ui_language(language: &str) {
    UI_LANGUAGE.with(|slot| *slot.borrow_mut() = language.to_string());
}

pub fn ui_language() -> String {
    UI_LANGUAGE.with(|slot| slot.borrow().clone())
}

/// What a part of `extension` is given before `api.js`: its id, its
/// manifest, its messages in the browser's language, that language, and
/// the API permissions it has now (`api.js`'s `__velocityExtension*`).
pub fn part_data(extension: &Extension, ui_language: &str) -> Value {
    let messages = Messages::load(
        &extension.files_dir,
        ui_language,
        extension.manifest.default_locale.as_deref(),
    );
    json!({
        "id": extension.id,
        "manifest": manifest_document(&extension.files_dir),
        "messages": messages.for_page(&extension.id),
        "ui": ui_language,
        "permissions": extension.access.all().apis,
        // A content script in a private tab says so; the extension's own
        // pages are never in a private window.
        "incognito": false,
    })
}

/// The manifest as its file has it (comments aside), for `getManifest`.
fn manifest_document(files: &Path) -> Value {
    std::fs::read(files.join("manifest.json"))
        .ok()
        .and_then(|bytes| crate::extensions::manifest::Manifest::parse(&bytes).ok())
        .map(|manifest| Value::Object(manifest.document().clone()))
        .unwrap_or(Value::Null)
}

/// The script that puts a part's data where `api.js` reads it, on the
/// object `scope` names (`globalThis` for a page of the extension; an
/// object of its own for the content scripts of one extension).
pub fn globals_script(scope: &str, data: &Value) -> String {
    let field = |name: &str| data.get(name).cloned().unwrap_or(Value::Null);
    format!(
        "{scope}.__velocityExtensionId = {id};\n\
         {scope}.__velocityExtensionManifest = {manifest};\n\
         {scope}.__velocityExtensionMessages = {messages};\n\
         {scope}.__velocityUiLanguage = {ui};\n\
         {scope}.__velocityExtensionPermissions = {permissions};\n\
         {scope}.__velocityIncognito = {incognito};\n",
        id = field("id"),
        manifest = field("manifest"),
        messages = field("messages"),
        ui = field("ui"),
        permissions = field("permissions"),
        incognito = data
            .get("incognito")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_s_globals_are_set_on_its_scope() {
        let data = json!({"id": "x", "manifest": {"name": "N"}, "messages": {}, "ui": "ru", "permissions": ["storage"]});
        let script = globals_script("scope", &data);
        assert!(script.contains("scope.__velocityExtensionId = \"x\";"));
        assert!(script.contains("scope.__velocityExtensionPermissions = [\"storage\"];"));
    }

    #[test]
    fn without_a_host_nothing_is_done() {
        assert!(with(|_| ()).is_none());
        for_browser(ForBrowser::default());
        assert!(take_for_browser().is_empty());
    }
}
