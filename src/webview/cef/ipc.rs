//! Messages between pages and the browser, as WebView2's `window.ipc`.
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

use cef::*;

/// A page's message for the browser: `[body]`.
pub const IPC: &str = "velocity.ipc";
/// The browser asks for a script's result: `[id, script]`.
pub const EVAL: &str = "velocity.eval";
/// The answer: `[id, json]`.
pub const EVAL_RESULT: &str = "velocity.eval_result";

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
            json = CefString::from(&text.string_value()).to_string();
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
                .map(|arg| CefString::from(&arg.string_value()).to_string());
            let Some(body) = body else {
                if let Some(exception) = exception {
                    *exception = cef("ipc.postMessage takes a string");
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

wrap_render_process_handler! {
    pub(super) struct Renderer;

    impl RenderProcessHandler {
        fn on_context_created(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            let Some(global) = context.and_then(|context| context.global()) else {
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
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            let (Some(frame), Some(message)) = (frame, message) else {
                return 0;
            };
            if CefString::from(&message.name()).to_string() != EVAL {
                return 0;
            }
            let Some(args) = message.argument_list() else {
                return 1;
            };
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

/// Reads `[id, text]` or `[text]`.
pub(super) fn read(message: &ProcessMessage, with_id: bool) -> Option<(i32, String)> {
    let args = message.argument_list()?;
    if with_id {
        Some((args.int(0), CefString::from(&args.string(1)).to_string()))
    } else {
        Some((0, CefString::from(&args.string(0)).to_string()))
    }
}
