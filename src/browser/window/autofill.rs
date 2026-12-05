//! Form filling in the tabs of a window, on an engine without its own
//! (Servo): offering what is kept to a page's contact or address form,
//! filling the entry the user picks, and offering to keep what a form was
//! sent with. Both offers are bars of the tab; nothing is put into a page,
//! and nothing kept, without a click on them. What the page script reports
//! is in `crate::autofill`.

use serde_json::{json, Value};

use super::BrowserWindow;
use crate::{
    app::shell::Core,
    autofill::{self, AutofillMessage, Remembered, Store, Values},
    browser::infobars::InfobarAction,
    navigation::display_site,
    tabs::TabId,
    webview::engine::Engine,
};

/// The most entries a bar offers by name.
const ENTRIES_SHOWN: usize = 3;

/// Entries offered to the document now in a tab.
pub struct FillOffer {
    /// The site of the page they were offered to.
    site: String,
    /// The document they were offered to (`NavMeta::document`).
    document: u64,
}

/// What a form of a tab was sent with, until the user says whether to keep
/// it.
pub struct PendingForm {
    values: Values,
}

fn fill_tag(tab: TabId) -> String {
    format!("autofill-fill:{tab}")
}

fn save_tag(tab: TabId) -> String {
    format!("autofill-save:{tab}")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

impl Core {
    /// The profile's entries, read when first needed. A file that cannot
    /// be read counts as none (and is told of in the log).
    fn autofill_store(&mut self) -> &mut Store {
        let path = Store::path(self.profile_paths.dir());
        let vault = self.vault.clone();
        self.autofill.get_or_insert_with(|| {
            Store::load(&path, vault.as_ref()).unwrap_or_else(|err| {
                tracing::warn!(%err, "the form-filling entries could not be read");
                Store::default()
            })
        })
    }

    fn save_autofill(&mut self) -> Result<(), String> {
        let path = Store::path(self.profile_paths.dir());
        let vault = self.vault.clone();
        self.autofill_store().save(&path, vault.as_ref())
    }
}

impl BrowserWindow {
    /// The form-filling page script of the document in `tab` reported
    /// something. Only where the engine has no form filling of its own
    /// (another engine's page could send such a message, and is ignored).
    pub(crate) fn on_autofill_message(
        &mut self,
        core: &mut Core,
        tab: TabId,
        source_url: &str,
        message: AutofillMessage,
    ) {
        if Engine::current() != Engine::Servo || !core.settings.general_autofill {
            return;
        }
        let Some(site) = crate::passwords::assist::site_of(source_url) else {
            return;
        };
        match message {
            AutofillMessage::Form(fields) => self.offer_entries(core, tab, site, &fields),
            AutofillMessage::Submitted(values) => self.offer_keeping(core, tab, site, values),
        }
    }

    fn offer_entries(
        &mut self,
        core: &mut Core,
        tab: TabId,
        site: String,
        fields: &[autofill::Field],
    ) {
        if self.autofill_declined.contains(&site) || self.autofill_offers.contains_key(&tab) {
            return;
        }
        let store = core.autofill_store();
        let found = store.for_form(fields);
        if found.is_empty() {
            return;
        }
        let mut params = json!({ "site": display_site(&site) });
        let mut actions = Vec::new();
        for (shown, index) in found.iter().take(ENTRIES_SHOWN).enumerate() {
            let key = format!("entry_{shown}");
            params[&key] = Value::String(store.entries[*index].label());
            actions.push(InfobarAction {
                id: format!("fill:{index}"),
                label_key: format!("@{key}"),
                primary: shown == 0,
            });
        }
        actions.push(InfobarAction {
            id: "not_here".into(),
            label_key: "infobar.autofill_not_here".into(),
            primary: false,
        });
        let document = self.nav.get(&tab).map_or(0, |meta| meta.document);
        let tag = fill_tag(tab);
        self.remove_infobars_tagged(&tag);
        self.autofill_offers
            .insert(tab, FillOffer { site, document });
        self.add_tab_infobar(tab, "info", &tag, "infobar.autofill_fill", params, actions);
    }

    /// A form was sent in `tab`: what it was sent with is offered for
    /// keeping, unless it is kept already. Never in a private window.
    fn offer_keeping(&mut self, core: &mut Core, tab: TabId, site: String, values: Values) {
        if self.private {
            return;
        }
        let outcome = core.autofill_store().compare(&values);
        let tag = save_tag(tab);
        if outcome == Remembered::Known {
            if self.autofill_pending.remove(&tab).is_some() {
                self.remove_infobars_tagged(&tag);
            }
            return;
        }
        let label = autofill::Entry {
            values: values.clone(),
            used_ms: 0,
        }
        .label();
        let text = if matches!(outcome, Remembered::Updates(_)) {
            "infobar.autofill_update"
        } else {
            "infobar.autofill_save"
        };
        self.autofill_pending.insert(tab, PendingForm { values });
        self.remove_infobars_tagged(&tag);
        self.add_tab_infobar(
            tab,
            "info",
            &tag,
            text,
            json!({ "site": display_site(&site), "entry": label }),
            vec![
                InfobarAction {
                    id: "save".into(),
                    label_key: "infobar.autofill_save_do".into(),
                    primary: true,
                },
                InfobarAction {
                    id: "dismiss".into(),
                    label_key: "infobar.autofill_not_now".into(),
                    primary: false,
                },
            ],
        );
    }

    /// The user answered a bar of form filling: whether `tag` was one.
    pub(crate) fn autofill_bar_action(&mut self, core: &mut Core, tag: &str, action: &str) -> bool {
        if let Some(tab) = tag
            .strip_prefix("autofill-save:")
            .and_then(|tab| tab.parse::<TabId>().ok())
        {
            if let (Some(pending), "save") = (self.autofill_pending.remove(&tab), action) {
                core.autofill_store().remember(pending.values, now_ms());
                match core.save_autofill() {
                    Ok(()) => self.toast("ok", "toast.autofill_saved", json!({})),
                    Err(err) => {
                        tracing::warn!(%err, "the form-filling entries could not be written");
                        self.toast("error", "toast.autofill_save_failed", json!({}));
                    }
                }
            }
            return true;
        }
        if let Some(tab) = tag
            .strip_prefix("autofill-fill:")
            .and_then(|tab| tab.parse::<TabId>().ok())
        {
            let Some(offer) = self.autofill_offers.remove(&tab) else {
                return true;
            };
            if action == "not_here" {
                self.autofill_declined.insert(offer.site);
                return true;
            }
            let Some(index) = action
                .strip_prefix("fill:")
                .and_then(|index| index.parse::<usize>().ok())
            else {
                return true;
            };
            self.fill_entry(core, tab, offer, index);
            return true;
        }
        false
    }

    fn fill_entry(&mut self, core: &mut Core, tab: TabId, offer: FillOffer, index: usize) {
        if self.nav.get(&tab).map_or(0, |meta| meta.document) != offer.document {
            return;
        }
        let store = core.autofill_store();
        let Some(entry) = store.entries.get(index) else {
            return;
        };
        let script = autofill::fill_script(&offer.site, &entry.values);
        store.used(index, now_ms());
        if let Err(err) = core.save_autofill() {
            tracing::warn!(%err, "the form-filling entries could not be written");
        }
        if let Some(view) = self.views.get(&tab) {
            view.eval(&script);
        }
    }

    /// The tab is gone: so is what it was offered.
    pub(crate) fn forget_tab_forms(&mut self, tab: TabId) {
        self.autofill_offers.remove(&tab);
        self.autofill_pending.remove(&tab);
    }
}
