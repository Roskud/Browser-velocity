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
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(CmdError::invalid("no text"));
    }
    if trimmed.len() == text.len() && text.len() <= MAX_TEXT_CHARS {
        return Ok(text);
    }
    let end = trimmed
        .char_indices()
        .nth(MAX_TEXT_CHARS)
        .map_or(trimmed.len(), |(idx, _)| idx);
    Ok(trimmed[..end].to_string())
}

fn convert_amount(amount: f64, rate: f64) -> Option<f64> {
    let value = amount * rate;
    value.is_finite().then_some(value)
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
            let end = text
                .char_indices()
                .nth(500)
                .map_or(text.len(), |(idx, _)| idx);
            let query = &text[..end];
            let url = core.search_engine().search_url(query);
            let opener = win.strip.active_id();
            win.close_overlay(core, "the selection is searched for");
            win.open_url(core, &url, Disposition::Foreground, opener);
            done()
        }
        "selection.translate" | "selection.translate_menu" => {
            let active = win.strip.active();
            let text = if command == "selection.translate_menu" {
                let data = win.overlay_data().filter(|data| {
                    win.overlay_kind() == Some("selection_translation")
                        && raw["generation"].as_u64() == Some(win.overlay_history().0)
                        && active.is_some_and(|tab| data["tab"].as_u64() == Some(tab.id))
                });
                let Some(text) = data.and_then(|data| data["text"].as_str()) else {
                    return Some(Err(CmdError::invalid(
                        "the original selection is no longer active",
                    )));
                };
                text.to_owned()
            } else {
                match args::<Text>(raw).and_then(clean) {
                    Ok(text) => text,
                    Err(err) => return Some(Err(err)),
                }
            };
            // Out by the route of the tab the text is in: a tab bound to a
            // proxy sends it through that proxy.
            let Some(tab) = active else {
                return Some(Err(CmdError::invalid(
                    "the original selection is no longer active",
                )));
            };
            let (prefix, truncated) = crate::translate::selection_prefix(&text);
            let target = crate::app::shell::state::translate_target(&core.settings, &core.language);
            let Some(address) =
                crate::translate::translate_batch_url(&[prefix.to_owned()], None, &target)
            else {
                return Some(Err(CmdError::invalid("nothing to translate")));
            };
            let mut context = std::borrow::Cow::Borrowed(tab.context.as_str());
            if tab.proxy_id().is_none() {
                use crate::proxy::router::{Scope, Via};
                let host = crate::proxy::rules::normalize_destination(&crate::navigation::host_of(
                    &tab.url,
                ));
                if !host.is_empty() {
                    match core.proxy.router().peek(Scope::Default, &host).via() {
                        Some(Via::Proxy(id)) => {
                            context = std::borrow::Cow::Owned(format!("proxy:{id}"));
                        }
                        Some(Via::Direct) => {}
                        None => {
                            return Some(Err(CmdError::new(
                                "unreachable",
                                "the page route is blocked",
                            )))
                        }
                    }
                }
            }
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
                                Ok(json!({ "text": texts.remove(0), "language": target, "truncated": truncated }))
                            }
                            _ => Err(CmdError::new(
                                "translate_failed",
                                "the translator's answer could not be read",
                            )),
                        },
                        Err(_) => {
                            // The request URL contains the selected text.
                            tracing::warn!("the translator could not be reached");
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
            if !money.amount.is_finite() || money.currency.eq_ignore_ascii_case(&target) {
                return Some(Err(CmdError::invalid("nothing to convert")));
            }
            let from = money.currency.to_ascii_uppercase();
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
                    let rate = match answer {
                        Ok(bytes) => crate::widgets::parse_rate(&from, &target, &bytes),
                        Err(err) => {
                            tracing::debug!(error = %err, "the exchange rates could not be reached");
                            None
                        }
                    };
                    responder.send(match rate {
                        Some(rate) => match convert_amount(money.amount, rate) {
                            Some(value) => Ok(json!({
                                "value": value,
                                "currency": target,
                                "rate": rate,
                            })),
                            None => Err(CmdError::invalid("amount out of range")),
                        },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_trims_reuses_and_cuts_on_char_boundaries() {
        assert!(clean(Text {
            text: "   \n\t ".into(),
        })
        .is_err());
        assert_eq!(
            clean(Text {
                text: "hello".into(),
            })
            .unwrap(),
            "hello"
        );
        let long = "ф".repeat(MAX_TEXT_CHARS + 5);
        let cleaned = clean(Text {
            text: format!("  {long}  "),
        })
        .unwrap();
        assert_eq!(cleaned.chars().count(), MAX_TEXT_CHARS);
        assert!(cleaned.chars().all(|c| c == 'ф'));
    }

    #[test]
    fn convert_amount_rejects_overflow_to_infinity() {
        assert_eq!(convert_amount(10.0, 1.25), Some(12.5));
        assert_eq!(convert_amount(0.0, 90.0), Some(0.0));
        assert_eq!(convert_amount(-10.0, 1.5), Some(-15.0));
        assert_eq!(convert_amount(1e308, 2.0), None);
        assert_eq!(convert_amount(f64::NAN, 1.0), None);
        assert_eq!(convert_amount(10.0, f64::INFINITY), None);
    }

    #[test]
    fn clean_exact_limit_and_multibyte_within_char_limit() {
        let exact_ascii = "a".repeat(MAX_TEXT_CHARS);
        let ptr = exact_ascii.as_ptr();
        let out = clean(Text { text: exact_ascii }).unwrap();
        assert_eq!(out.as_ptr(), ptr, "already-clean input should be reused");
        let cyr_ok = "я".repeat(MAX_TEXT_CHARS);
        assert_eq!(
            clean(Text {
                text: cyr_ok.clone()
            })
            .unwrap()
            .chars()
            .count(),
            MAX_TEXT_CHARS
        );
    }
}
