//! Messages between pages and the browser through `window.ipc`.
//!
//! In each renderer, every new script context of a frame gets
//! `window.ipc.postMessage(string)`; a message goes to the browser process
//! as [`IPC`]. The browser takes the sender's address from its own frame
//! object, never from anything the page says, and decides there whether the
//! sender may talk to it at all.
//!
//! The browser runs a script and gets its result back as JSON with
//! [`EVAL`] / [`EVAL_RESULT`]: the renderer evaluates it in the frame's
//! context and answers with `JSON.stringify` of the value (an empty string
//! when the script threw).

use std::rc::Rc;

use cef::*;

/// A page's message for the browser: `[body]`.
pub const IPC: &str = "velocity.ipc";
/// The browser asks for a script's result: `[id, script]`.
pub const EVAL: &str = "velocity.eval";
/// The answer: `[id, json]`.
pub const EVAL_RESULT: &str = "velocity.eval_result";

// Bound both the UTF-16 input and UTF-8 output. Eval may carry a larger
// document than a page command, but must still settle the waiting callback.
const MAX_EVAL_BYTES: usize = 16 * 1024 * 1024;

fn bounded_utf16(units: &[u16], limit: usize) -> Option<String> {
    if units.len() > limit {
        return None;
    }
    String::from_utf16(units).ok().filter(|s| s.len() <= limit)
}

fn bounded(value: CefString, limit: usize) -> Option<String> {
    // `CefString::as_slice()` returns `None` for empty strings (length == 0
    // or null pointer); treat those as empty rather than oversized.
    bounded_utf16(value.as_slice().unwrap_or(&[]), limit)
}

fn cef(text: &str) -> CefString {
    CefString::from(text)
}

/// A message with string and integer arguments.
pub(super) fn message(name: &str, id: Option<i32>, text: &str) -> Option<ProcessMessage> {
    let message = process_message_create(Some(&cef(name)))?;
    let args = message.argument_list()?;
    let mut index = 0;
    if let Some(id) = id {
        args.set_int(index, id);
        index += 1;
    }
    args.set_string(index, Some(&cef(text)));
    Some(message)
}

/// Runs the browser's script in a frame's context and gives its value as
/// JSON (`null` for what JSON has no word for; empty when it threw). V8
/// compiles the script itself: no `eval` of the page's, which the
/// Content-Security-Policy of the browser's own pages forbids.
fn evaluate(context: &V8Context, script: &str) -> String {
    if context.enter() != 1 {
        return String::new();
    }
    let mut json = String::new();
    let mut value = None;
    let mut thrown = None;
    if context.eval(
        Some(&cef(script)),
        None,
        0,
        Some(&mut value),
        Some(&mut thrown),
    ) == 1
    {
        json = "null".into();
        let stringify = context
            .global()
            .and_then(|global| global.value_bykey(Some(&cef("JSON"))))
            .and_then(|mut json_object| {
                let function = json_object.value_bykey(Some(&cef("stringify")))?;
                function.execute_function(Some(&mut json_object), Some(&[value]))
            });
        if let Some(text) = stringify.filter(|text| text.is_string() == 1) {
            json =
                bounded(CefString::from(&text.string_value()), MAX_EVAL_BYTES).unwrap_or_default();
        }
    }
    context.exit();
    json
}

wrap_v8_handler! {
    struct PostMessage;

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let body = arguments
                .and_then(|args| args.first())
                .and_then(|arg| arg.as_ref())
                .filter(|arg| arg.is_string() == 1)
                .map(|arg| CefString::from(&arg.string_value()));
            let Some(body) = body else {
                if let Some(exception) = exception {
                    *exception = cef("ipc.postMessage takes a string");
                }
                return 1;
            };
            let Some(body) = bounded(body, crate::security::ipc::MAX_MESSAGE_BYTES) else {
                if let Some(exception) = exception {
                    *exception = cef("ipc.postMessage payload too large");
                }
                return 1;
            };
            let frame = v8_context_get_current_context().and_then(|context| context.frame());
            if let (Some(frame), Some(mut message)) = (frame, message(IPC, None, &body)) {
                frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
            }
            1
        }
    }
}

fn readonly() -> V8Propertyattribute {
    V8Propertyattribute::from(sys::cef_v8_propertyattribute_t::V8_PROPERTY_ATTRIBUTE_READONLY)
}

/// The key of the scripts a page runs at the start of each document, in
/// the browser's `extra_info` for it.
pub(super) const DOCUMENT_SCRIPTS: &str = "velocity.document_scripts";

pub(super) const PLAYER_EXCEPTIONS: &str = "velocity.player_exceptions";

struct Scripts {
    common: Vec<String>,
    players: Option<Vec<String>>,
}

thread_local! {
    /// The scripts each page of this renderer runs at the start of every
    /// document, before the document's own (by browser id).
    static SCRIPTS: std::cell::RefCell<std::collections::HashMap<i32, Rc<Scripts>>> =
        std::cell::RefCell::default();
}

wrap_render_process_handler! {
    pub(super) struct Renderer;

    impl RenderProcessHandler {
        fn on_browser_created(
            &self,
            browser: Option<&mut Browser>,
            extra_info: Option<&mut DictionaryValue>,
        ) {
            let (Some(browser), Some(extra_info)) = (browser, extra_info) else {
                return;
            };
            let scripts: Vec<String> = extra_info
                .list(Some(&cef(DOCUMENT_SCRIPTS)))
                .map(|list| {
                    (0..list.size())
                        .map(|index| CefString::from(&list.string(index)).to_string())
                        .filter(|script| !script.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let players = extra_info.list(Some(&cef(PLAYER_EXCEPTIONS))).map(|sites| {
                (0..sites.size())
                    .map(|i| CefString::from(&sites.string(i)).to_string())
                    .filter(|site| !site.is_empty())
                    .collect()
            });
            if !scripts.is_empty() || players.is_some() {
                let scripts = Rc::new(Scripts { common: scripts, players });
                SCRIPTS.with_borrow_mut(|all| all.insert(browser.identifier(), scripts));
            }
        }

        fn on_browser_destroyed(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                SCRIPTS.with_borrow_mut(|all| all.remove(&browser.identifier()));
            }
        }

        fn on_context_created(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let Some(context) = context else {
                return;
            };
            // Share the immutable list across frames. Release the registry
            // borrow before evaluating script, which can re-enter CEF.
            if let Some(scripts) = browser.as_ref().and_then(|browser| {
                let id = browser.identifier();
                SCRIPTS.with_borrow(|all| all.get(&id).cloned())
            }) {
                let player = scripts.players.as_ref().and_then(|sites| {
                    let frame = frame?;
                    let top = if frame.is_main() == 1 { None } else {
                        Some(CefString::from(&browser?.main_frame()?.url()).to_string())
                    };
                    crate::privacy::player_script(&CefString::from(&frame.url()).to_string(), top.as_deref(), sites)
                });
                for script in scripts.common.iter().map(String::as_str).chain(player) {
                    let mut value = None;
                    let mut thrown = None;
                    context.eval(Some(&cef(script)), None, 0, Some(&mut value), Some(&mut thrown));
                }
            }
            let Some(global) = context.global() else {
                return;
            };
            let mut handler = PostMessage::new();
            let (Some(mut ipc), Some(mut post)) = (
                v8_value_create_object(None, None),
                v8_value_create_function(Some(&cef("postMessage")), Some(&mut handler)),
            ) else {
                return;
            };
            ipc.set_value_bykey(Some(&cef("postMessage")), Some(&mut post), readonly());
            global.set_value_bykey(Some(&cef("ipc")), Some(&mut ipc), readonly());
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::BROWSER {
                return 0;
            }
            let (Some(frame), Some(message)) = (frame, message) else {
                return 0;
            };
            if CefString::from(&message.name()).to_string() != EVAL {
                return 0;
            }
            let Some(args) = message.argument_list() else {
                return 1;
            };
            if args.size() != 2
                || args.get_type(0) != ValueType::INT
                || args.get_type(1) != ValueType::STRING
            {
                return 1;
            }
            let id = args.int(0);
            let script = CefString::from(&args.string(1)).to_string();
            let json = frame
                .v8_context()
                .map(|context| evaluate(&context, &script))
                .unwrap_or_default();
            if let Some(mut answer) = message_with_id(EVAL_RESULT, id, &json) {
                frame.send_process_message(ProcessId::BROWSER, Some(&mut answer));
            }
            1
        }
    }
}

fn message_with_id(name: &str, id: i32, text: &str) -> Option<ProcessMessage> {
    message(name, Some(id), text)
}

/// Reads `[id, text]` or `[text]`, validating argument count and types.
pub(super) fn read(message: &ProcessMessage, with_id: bool) -> Option<(i32, String)> {
    let args = message.argument_list()?;
    if with_id {
        if args.size() != 2
            || args.get_type(0) != ValueType::INT
            || args.get_type(1) != ValueType::STRING
        {
            return None;
        }
        Some((
            args.int(0),
            bounded(CefString::from(&args.string(1)), MAX_EVAL_BYTES).unwrap_or_default(),
        ))
    } else {
        if args.size() != 1 || args.get_type(0) != ValueType::STRING {
            return None;
        }
        Some((
            0,
            bounded(
                CefString::from(&args.string(0)),
                crate::security::ipc::MAX_MESSAGE_BYTES,
            )?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::bounded_utf16;

    #[test]
    fn bounded_utf16_accepts_empty_and_enforces_utf8_and_utf16_limits() {
        assert_eq!(bounded_utf16(&[], 16), Some(String::new()));
        let hello: Vec<u16> = "hello".encode_utf16().collect();
        assert_eq!(bounded_utf16(&hello, 5), Some("hello".into()));
        assert_eq!(bounded_utf16(&hello, 4), None);
        // Cyrillic takes 2 UTF-8 bytes per UTF-16 code unit.
        let cyrillic: Vec<u16> = "привет".encode_utf16().collect();
        assert_eq!(cyrillic.len(), 6);
        assert_eq!(bounded_utf16(&cyrillic, 6), None);
        assert_eq!(bounded_utf16(&cyrillic, 12), Some("привет".into()));
        // Lone surrogate is rejected.
        assert_eq!(bounded_utf16(&[0xd800], 16), None);
    }
}
