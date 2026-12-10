//! Commands of the link preview's header and of a selection's bar (both
//! popups of the popup document), and of the notes kept from selections.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

use super::{done, unknown, Caller, Handled};
use crate::{
    app::shell::{state::Responder, Core},
    browser::window::{BrowserWindow, Disposition},
    tabs::DEFAULT_CONTEXT,
    ui::ipc::{args, CmdError},
};

/// The most text of a selection a command takes.
const MAX_TEXT_CHARS: usize = 10_000;
const TRANSLATE_TIMEOUT: Duration = Duration::from_secs(15);
const TRANSLATE_MAX_ANSWER_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
struct Text {
    text: String,
}

/// The text of a command, trimmed and cut; an error when there is none.
fn clean(Text { text }: Text) -> Result<String, CmdError> {
    let text: String = text.trim().chars().take(MAX_TEXT_CHARS).collect();
    if text.is_empty() {
        return Err(CmdError::invalid("no text"));
    }
    Ok(text)
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    _caller: &Caller,
    command: &str,
    raw: &serde_json::Value,
    responder: Responder,
) -> Handled {
    match command {
        // ---- link preview ------------------------------------------------
        "peek.open_tab" => match win.peek_to_tab(core) {
            Some(_) => done(),
            None => Some(Err(CmdError::new("no_preview", "no preview is open"))),
        },
        "peek.toggle_size" => {
            win.toggle_peek_size();
            done()
        }
        "peek.close" => {
            win.close_peek(core, "closed from its header");
            done()
        }

        // ---- the bar of a selection --------------------------------------
        "selection.copy" => {
            let text = match args::<Text>(raw).and_then(clean) {
                Ok(text) => text,
                Err(err) => return Some(Err(err)),
            };
            crate::webview::host::copy_text(&text);
            done()
        }
        "selection.search" => {
            let text = match args::<Text>(raw).and_then(clean) {
                Ok(text) => text,
                Err(err) => return Some(Err(err)),
            };
            let query: String = text.chars().take(500).collect();
            let url = core.search_engine().search_url(&query);
            let opener = win.strip.active_id();
            win.close_overlay(core, "the selection is searched for");
            win.open_url(core, &url, Disposition::Foreground, opener);
            done()
        }
        "selection.translate" => {
            let text = match args::<Text>(raw).and_then(clean) {
                Ok(text) => text,
                Err(err) => return Some(Err(err)),
            };
            // The text goes in the address of one request: no more than one
            // batch of a page's translation holds, cut between characters.
            let mut text = text;
            if text.len() > crate::translate::MAX_BATCH_BYTES {
                let mut end = crate::translate::MAX_BATCH_BYTES;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            let target = crate::app::shell::state::translate_target(&core.settings, &core.language);
            let Some(address) =
                crate::translate::translate_batch_url(std::slice::from_ref(&text), None, &target)
            else {
                return Some(Err(CmdError::invalid("nothing to translate")));
            };
            // Out by the route of the tab the text is in: a tab bound to a
            // proxy sends it through that proxy.
            let context = win
                .strip
                .active()
                .map_or_else(|| DEFAULT_CONTEXT.to_string(), |tab| tab.context.clone());
            core.proxy.download_in(
                &context,
                address,
                "Velocity-Browser",
                TRANSLATE_MAX_ANSWER_BYTES,
                TRANSLATE_TIMEOUT,
                move |result| {
                    let reply = match result {
                        Ok(bytes) => match crate::translate::split_translated_batch(&bytes, 1) {
                            Some(mut texts) if !texts.is_empty() => {
                                Ok(json!({ "text": texts.remove(0), "language": target }))
                            }
                            _ => Err(CmdError::new(
                                "translate_failed",
                                "the translator's answer could not be read",
                            )),
                        },
                        Err(err) => {
                            tracing::warn!(error = %err, "the translator could not be reached");
                            Err(CmdError::new(
                                "unreachable",
                                "the translator could not be reached",
                            ))
                        }
                    };
                    responder.send(reply);
                },
            );
            None
        }
        "selection.note" => {
            let text = match args::<Text>(raw).and_then(clean) {
                Ok(text) => text,
                Err(err) => return Some(Err(err)),
            };
            // A private window leaves no trace of where it went: the text
            // is kept, the page it came from is not.
            let (url, title) = if win.private {
                Default::default()
            } else {
                win.strip
                    .active()
                    .map(|tab| (tab.url.clone(), tab.title.clone()))
                    .unwrap_or_default()
            };
            core.db.spawn(
                move |conn| crate::notes::add(conn, &text, &url, &title, crate::storage::now_ms()),
                move |result| {
                    let reply = match result {
                        Ok(Some(id)) => Ok(json!({ "id": id })),
                        Ok(None) => Err(CmdError::invalid("no text")),
                        Err(err) => Err(CmdError::internal(err)),
                    };
                    responder.send(reply);
                },
            );
            None
        }

        "selection.currency" => {
            #[derive(Deserialize)]
            struct Money {
                amount: f64,
                currency: String,
            }
            let money: Money = match args(raw) {
                Ok(value) => value,
                Err(err) => return Some(Err(err)),
            };
            let target = super::data::rates_base(core);
            let from = money.currency.to_ascii_uppercase();
            if !money.amount.is_finite() || from == target {
                return Some(Err(CmdError::invalid("nothing to convert")));
            }
            let Some(address) = crate::widgets::rates_url(&from) else {
                return Some(Err(CmdError::invalid("no such currency")));
            };
            // Asked only when the user clicks, by the route of ordinary
            // tabs, as the rates of the new tab page are.
            core.proxy.download_in(
                DEFAULT_CONTEXT,
                address,
                "Velocity-Browser",
                crate::widgets::WEATHER_MAX_ANSWER_BYTES,
                crate::widgets::WEATHER_TIMEOUT,
                move |answer| {
                    let rate = answer
                        .ok()
                        .and_then(|bytes| crate::widgets::parse_rate(&from, &target, &bytes));
                    responder.send(match rate {
                        Some(rate) => Ok(json!({
                            "value": money.amount * rate,
                            "currency": target,
                            "rate": rate,
                        })),
                        None => Err(CmdError::new(
                            "unreachable",
                            "the exchange rates could not be had",
                        )),
                    });
                },
            );
            None
        }

        // ---- notes ----------------------------------------------------------
        "notes.list" => {
            core.db.spawn(
                |conn| crate::notes::list(conn),
                move |result| {
                    responder.send(match result {
                        Ok(notes) => Ok(json!(notes)),
                        Err(err) => Err(CmdError::internal(err)),
                    });
                },
            );
            None
        }
        "notes.delete" => {
            #[derive(Deserialize)]
            struct Delete {
                id: i64,
            }
            let delete: Delete = match args(raw) {
                Ok(value) => value,
                Err(err) => return Some(Err(err)),
            };
            core.db.spawn(
                move |conn| crate::notes::delete(conn, delete.id),
                move |result| {
                    responder.send(match result {
                        Ok(found) => Ok(json!({ "deleted": found })),
                        Err(err) => Err(CmdError::internal(err)),
                    });
                },
            );
            None
        }
        _ => unknown(command),
    }
}
