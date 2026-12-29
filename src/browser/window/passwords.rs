//! Saved passwords in the tabs of a window: offering a site's saved
//! accounts on its sign-in page, filling the one the user picks, and
//! offering to save the password the user signs in with.
//!
//! What the page script reports is in `passwords::assist`. Both offers are
//! bars of the tab; nothing is put into a page, and nothing is saved,
//! without a click on them.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::BrowserWindow;
use crate::{
    app::shell::Core,
    browser::infobars::InfobarAction,
    navigation::display_site,
    passwords::{
        self,
        assist::{self, LoginMessage},
        SaveOutcome,
    },
    security::Secret,
    tabs::TabId,
};

/// The most accounts a bar offers by name.
const ACCOUNTS_SHOWN: usize = 5;
const USER_KEYS: [&str; ACCOUNTS_SHOWN] = ["user_0", "user_1", "user_2", "user_3", "user_4"];
const USER_LABEL_KEYS: [&str; ACCOUNTS_SHOWN] =
    ["@user_0", "@user_1", "@user_2", "@user_3", "@user_4"];
/// A page that reports sign-ins faster than this is not listened to.
const SUBMIT_INTERVAL: Duration = Duration::from_millis(800);

/// A sign-in the user may want saved.
pub struct PendingLogin {
    site: String,
    username: String,
    password: Secret,
    at: Instant,
}

/// The accounts offered to the document now in a tab.
pub struct FillOffer {
    /// The site of the page they were offered to.
    site: String,
    /// The document they were offered to (`NavMeta::document`).
    document: u64,
    accounts: Vec<(i64, String)>,
}

fn new_tag(tab: TabId) -> String {
    format!("password-new:{tab}")
}

fn fill_tag(tab: TabId) -> String {
    format!("password-fill:{tab}")
}

fn save_tag(tab: TabId) -> String {
    crate::browser::infobars::password_save_tag(tab)
}

fn storage_error(err: passwords::Error) -> crate::storage::Error {
    crate::storage::Error::Invalid(err.to_string())
}

fn build_fill_offer_payload(site: &str, accounts: &[(i64, String)]) -> (Value, Vec<InfobarAction>) {
    let mut params = json!({ "site": display_site(site), "count": accounts.len() });
    let mut actions = Vec::with_capacity(accounts.len().min(ACCOUNTS_SHOWN) + 1);
    for (index, (id, username)) in accounts.iter().take(ACCOUNTS_SHOWN).enumerate() {
        params[USER_KEYS[index]] = Value::String(username.clone());
        actions.push(InfobarAction {
            id: format!("fill:{id}"),
            label_key: if username.is_empty() {
                "infobar.password_no_user".into()
            } else {
                USER_LABEL_KEYS[index].into()
            },
            primary: index == 0,
        });
    }
    actions.push(InfobarAction {
        id: "not_here".into(),
        label_key: "infobar.password_not_here".into(),
        primary: false,
    });
    (params, actions)
}

impl BrowserWindow {
    fn document_of(&self, tab: TabId) -> u64 {
        self.nav.get(&tab).map_or(0, |meta| meta.document)
    }

    /// The page script of the document in `tab` reported something.
    pub(crate) fn on_login_message(
        &mut self,
        core: &mut Core,
        tab: TabId,
        source_url: &str,
        message: LoginMessage,
    ) {
        let Some(site) = assist::site_of(source_url) else {
            return;
        };
        match message {
            LoginMessage::Form => self.offer_accounts(core, tab, site),
            LoginMessage::Signup => self.offer_new_password(core, tab, site),
            LoginMessage::Submitted { username, password } => {
                self.offer_save(core, tab, site, username, password)
            }
        }
    }

    /// The page in `tab` has a password field: the saved accounts of its
    /// site are offered, if it has any.
    fn offer_accounts(&mut self, core: &mut Core, tab: TabId, site: String) {
        if !core.settings.password_autofill
            || self.password_fill_declined.contains(&site)
            || self.fill_offers.contains_key(&tab)
        {
            return;
        }
        let document = self.document_of(tab);
        let window = self.id();
        let sites = assist::candidate_sites(&site);
        core.db_then(
            move |conn| passwords::for_sites(conn, &sites).map_err(storage_error),
            move |app, found| {
                let accounts = match found {
                    Ok(accounts) => accounts,
                    Err(err) => {
                        tracing::warn!(%err, "cannot look up saved passwords");
                        return;
                    }
                };
                if accounts.is_empty() {
                    return;
                }
                let Some(win) = app.windows.get_mut(&window) else {
                    return;
                };
                if win.document_of(tab) != document || win.strip.get(tab).is_none() {
                    return;
                }
                win.show_fill_offer(
                    tab,
                    FillOffer {
                        site,
                        document,
                        accounts: accounts
                            .into_iter()
                            .map(|saved| (saved.id, saved.username))
                            .collect(),
                    },
                );
            },
        );
    }

    fn show_fill_offer(&mut self, tab: TabId, offer: FillOffer) {
        let (params, actions) = build_fill_offer_payload(&offer.site, &offer.accounts);
        let tag = fill_tag(tab);
        self.remove_infobars_tagged(&tag);
        self.fill_offers.insert(tab, offer);
        self.add_tab_infobar(tab, "info", &tag, "infobar.password_fill", params, actions);
    }

    /// A sign-in was submitted in `tab`: its password is offered for saving,
    /// unless it is saved already.
    fn offer_save(
        &mut self,
        core: &mut Core,
        tab: TabId,
        site: String,
        username: String,
        password: Secret,
    ) {
        if self.private
            || !core.settings.password_offer_save
            || core.settings.password_never_save.contains(&site)
        {
            return;
        }
        if self
            .pending_logins
            .get(&tab)
            .is_some_and(|pending| pending.at.elapsed() < SUBMIT_INTERVAL)
        {
            return;
        }
        let vault = core.vault.clone();
        let window = self.id();
        let looked_up = site.clone();
        let user = username.clone();
        core.db_then(
            move |conn| {
                let outcome =
                    passwords::compare(conn, vault.as_ref(), &looked_up, &user, &password)
                        .map_err(storage_error)?;
                Ok((outcome, password))
            },
            move |app, compared| {
                let (outcome, password) = match compared {
                    Ok(compared) => compared,
                    Err(err) => {
                        tracing::warn!(%err, "cannot compare a sign-in with the saved passwords");
                        return;
                    }
                };
                let Some(win) = app.windows.get_mut(&window) else {
                    return;
                };
                if win.strip.get(tab).is_none() {
                    return;
                }
                let tag = save_tag(tab);
                if outcome == SaveOutcome::Known {
                    // What was offered before was not this: it is moot now.
                    if win.pending_logins.remove(&tab).is_some() {
                        win.remove_infobars_tagged(&tag);
                    }
                    return;
                }
                let text = if outcome == SaveOutcome::Changed {
                    "infobar.password_update"
                } else {
                    "infobar.password_save"
                };
                let params = json!({ "site": display_site(&site), "user": username });
                win.pending_logins.insert(
                    tab,
                    PendingLogin {
                        site,
                        username,
                        password,
                        at: Instant::now(),
                    },
                );
                win.remove_infobars_tagged(&tag);
                win.add_tab_infobar(
                    tab,
                    "info",
                    &tag,
                    text,
                    params,
                    vec![
                        InfobarAction {
                            id: "save".into(),
                            label_key: if outcome == SaveOutcome::Changed {
                                "infobar.password_update_do".into()
                            } else {
                                "infobar.password_save_do".into()
                            },
                            primary: true,
                        },
                        InfobarAction {
                            id: "never".into(),
                            label_key: "infobar.password_never".into(),
                            primary: false,
                        },
                    ],
                );
            },
        );
    }

    /// The user went into a field for a new password: a strong one is
    /// offered. In a private window too - only saving it is not offered
    /// there.
    fn offer_new_password(&mut self, core: &mut Core, tab: TabId, site: String) {
        if !core.settings.password_suggest {
            return;
        }
        let document = self.document_of(tab);
        let tag = new_tag(tab);
        self.remove_infobars_tagged(&tag);
        self.new_password_offers
            .insert(tab, (site.clone(), document));
        self.add_tab_infobar(
            tab,
            "info",
            &tag,
            "infobar.password_suggest",
            json!({ "site": display_site(&site) }),
            vec![InfobarAction {
                id: "use".into(),
                label_key: "infobar.password_suggest_do".into(),
                primary: true,
            }],
        );
    }

    fn use_new_password(&mut self, core: &mut Core, tab: TabId, site: &str, document: u64) {
        if self.document_of(tab) != document {
            return;
        }
        let Some(view) = self.views.get(&tab) else {
            return;
        };
        let Some(password) = assist::suggest_password() else {
            self.toast("error", "toast.password_save_failed", json!({}));
            return;
        };
        let mut script = assist::fill_new_password_script(site, &password);
        drop(password);
        let window = self.id();
        let events = core.events.clone();
        view.eval_with_result(&script, move |answer| {
            let key = if answer.contains("filled") {
                "toast.password_suggested"
            } else {
                "toast.password_no_field"
            };
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get(&window) {
                    win.toast(
                        if key == "toast.password_suggested" {
                            "ok"
                        } else {
                            "warn"
                        },
                        key,
                        json!({}),
                    );
                }
            })));
        });
        zeroize::Zeroize::zeroize(&mut script);
    }

    /// The answer to a bar of saved passwords, if `tag` is one. Returns
    /// whether it was.
    pub(crate) fn password_bar_action(&mut self, core: &mut Core, tag: &str, action: &str) -> bool {
        if let Some(tab) = tag
            .strip_prefix("password-new:")
            .and_then(|tab| tab.parse::<TabId>().ok())
        {
            if let Some((site, document)) = self.new_password_offers.remove(&tab) {
                if action == "use" {
                    self.use_new_password(core, tab, &site, document);
                }
            }
            return true;
        }
        if let Some(tab) = tag
            .strip_prefix("password-fill:")
            .and_then(|tab| tab.parse::<TabId>().ok())
        {
            let Some(offer) = self.fill_offers.remove(&tab) else {
                return true;
            };
            if action == "not_here" {
                self.password_fill_declined.insert(offer.site);
                return true;
            }
            let Some(id) = action
                .strip_prefix("fill:")
                .and_then(|id| id.parse::<i64>().ok())
            else {
                // Dismissed: offered again on the next page of the site.
                return true;
            };
            let Some(username) = offer
                .accounts
                .into_iter()
                .find(|(known, _)| *known == id)
                .map(|(_, username)| username)
            else {
                return true;
            };
            self.fill_account(core, tab, offer.site, offer.document, id, username);
            return true;
        }
        if let Some(tab) = tag
            .strip_prefix("password-save:")
            .and_then(|tab| tab.parse::<TabId>().ok())
        {
            let Some(pending) = self.pending_logins.remove(&tab) else {
                return true;
            };
            match action {
                "save" => self.save_login(core, pending),
                "never" => {
                    if !core.settings.password_never_save.contains(&pending.site) {
                        let mut never = core.settings.password_never_save.clone();
                        never.push(pending.site);
                        if let Err(err) = crate::browser::handlers::set_setting(
                            self,
                            core,
                            "password_never_save",
                            json!(never),
                        ) {
                            tracing::warn!(
                                ?err,
                                "cannot remember a site not to save passwords for"
                            );
                        }
                    }
                }
                _ => {}
            }
            return true;
        }
        false
    }

    fn save_login(&mut self, core: &mut Core, pending: PendingLogin) {
        let vault = core.vault.clone();
        let window = self.id();
        let site = pending.site.clone();
        core.db_then(
            move |conn| {
                passwords::save(
                    conn,
                    vault.as_ref(),
                    &pending.site,
                    &pending.username,
                    &pending.password,
                )
                .map_err(storage_error)
            },
            move |app, saved| {
                let Some(win) = app.windows.get(&window) else {
                    return;
                };
                match saved {
                    Ok(_) => win.toast(
                        "ok",
                        "toast.password_saved",
                        json!({ "site": display_site(&site) }),
                    ),
                    Err(err) => {
                        tracing::warn!(%err, "cannot save a password");
                        win.toast("error", "toast.password_save_failed", json!({}));
                    }
                }
            },
        );
    }

    /// Fills the page in `tab` with saved account `id`, if the document the
    /// account was offered to is still there.
    fn fill_account(
        &mut self,
        core: &mut Core,
        tab: TabId,
        site: String,
        document: u64,
        id: i64,
        username: String,
    ) {
        let vault = core.vault.clone();
        let window = self.id();
        core.db_then(
            move |conn| passwords::reveal(conn, vault.as_ref(), id).map_err(storage_error),
            move |app, revealed| {
                let Some(win) = app.windows.get(&window) else {
                    return;
                };
                let password = match revealed {
                    Ok(password) => password,
                    Err(err) => {
                        tracing::warn!(%err, "cannot read a saved password to fill");
                        win.toast("error", "toast.password_unreadable", json!({}));
                        return;
                    }
                };
                if win.document_of(tab) != document {
                    return;
                }
                let Some(view) = win.views.get(&tab) else {
                    return;
                };
                let mut script = assist::fill_script(&site, &username, &password);
                drop(password);
                let events = app.core.events.clone();
                view.eval_with_result(&script, move |answer| {
                    if answer.contains("no-field") {
                        let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(
                            move |app| {
                                if let Some(win) = app.windows.get(&window) {
                                    win.toast("warn", "toast.password_no_field", json!({}));
                                }
                            },
                        )));
                    }
                });
                zeroize::Zeroize::zeroize(&mut script);
            },
        );
    }

    /// The tab is gone: so is what it was offered.
    pub(crate) fn forget_tab_logins(&mut self, tab: TabId) {
        self.pending_logins.remove(&tab);
        self.fill_offers.remove(&tab);
        self.new_password_offers.remove(&tab);
    }

    /// The tab shows another document: its accounts are offered again if
    /// that one asks for them.
    pub(crate) fn forget_fill_offer(&mut self, tab: TabId) {
        self.fill_offers.remove(&tab);
        self.new_password_offers.remove(&tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_bar_tags_are_distinct_and_match_infobar_save_tag() {
        let tab: TabId = 42;
        assert_eq!(new_tag(tab), "password-new:42");
        assert_eq!(fill_tag(tab), "password-fill:42");
        assert_eq!(
            save_tag(tab),
            crate::browser::infobars::password_save_tag(tab)
        );
        assert_ne!(new_tag(tab), fill_tag(tab));
        assert_ne!(fill_tag(tab), save_tag(tab));
        assert_ne!(new_tag(tab), save_tag(tab));
    }

    #[test]
    fn fill_offer_payload_caps_at_five_accounts_and_marks_empty_usernames() {
        let accounts: Vec<(i64, String)> = (0..7)
            .map(|i| {
                let name = if i == 1 {
                    String::new()
                } else {
                    format!("user{i}")
                };
                (100 + i, name)
            })
            .collect();
        let (params, actions) = build_fill_offer_payload("https://auth.example", &accounts);
        assert_eq!(params["count"], 7);
        assert_eq!(params["site"], "auth.example");
        assert_eq!(params["user_0"], "user0");
        assert_eq!(params["user_1"], "");
        assert_eq!(params["user_4"], "user4");
        assert!(params.get("user_5").is_none());
        assert_eq!(actions.len(), ACCOUNTS_SHOWN + 1);
        assert!(actions[0].primary);
        assert_eq!(actions[0].label_key, "@user_0");
        assert_eq!(actions[1].label_key, "infobar.password_no_user");
        assert!(!actions[1].primary);
        assert_eq!(actions[5].id, "not_here");
    }

    #[test]
    fn storage_error_and_offer_constants_stay_bounded() {
        let err = storage_error(passwords::Error::Unreadable);
        assert!(matches!(err, crate::storage::Error::Invalid(_)));
        let accounts_shown = std::hint::black_box(ACCOUNTS_SHOWN);
        let submit_interval = std::hint::black_box(SUBMIT_INTERVAL);
        assert!((1..=10).contains(&accounts_shown));
        assert!(submit_interval >= Duration::from_millis(100));
    }

    #[test]
    fn user_param_and_label_keys_match_accounts_shown() {
        for (i, (key, label)) in USER_KEYS.iter().zip(USER_LABEL_KEYS.iter()).enumerate() {
            assert_eq!(*key, format!("user_{i}"));
            assert_eq!(*label, format!("@user_{i}"));
        }
    }
}
