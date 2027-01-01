//! The notice bars of a window, under the toolbar.
//!
//! A bar is about the window (a restart is due, the proxy is down) or about
//! one tab. What a page asks the user - may it use the camera, may the
//! pop-up it was refused be opened after all - is about its tab: the bar is
//! shown while that tab is in front and at no other time, so that a click on
//! "Allow" always answers the site on screen, never a page in a background
//! tab. A page that asked from the background waits for its answer (the
//! engine holds the request) until the user comes to its tab. When the page
//! goes first - its tab closes, or loads another document - its questions go
//! with it, answered "no" and remembered nowhere.
//!
//! A bar names the site as the address bar does ("пример.рф", not
//! "https://xn--e1afmkfd.xn--p1ai"); an answer is remembered for the site's
//! origin.

use serde::Serialize;
use serde_json::{json, Value};

use crate::{navigation::display_site, tabs::TabId};

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct InfobarAction {
    pub id: String,
    pub label_key: String,
    pub primary: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct InfobarCheckbox {
    pub id: String,
    pub label_key: String,
    pub checked: bool,
}

/// A text the user types into a bar (a page's `prompt`, a site's login).
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct InfobarInput {
    /// What the field is called in the answer.
    pub id: String,
    pub value: String,
    /// Its label in the dictionary.
    pub label_key: String,
    /// A password: typed out of sight.
    pub secret: bool,
}

fn field(id: &str, value: &str, label_key: &str, secret: bool) -> InfobarInput {
    InfobarInput {
        id: id.to_string(),
        value: value.to_string(),
        label_key: label_key.to_string(),
        secret,
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Infobar {
    pub id: u64,
    /// "info", "warn" or "danger".
    pub kind: String,
    pub text_key: String,
    pub params: Value,
    pub actions: Vec<InfobarAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkbox: Option<InfobarCheckbox>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<InfobarInput>,
    /// What the bar is about, so the same notice is not shown twice.
    #[serde(skip)]
    pub tag: String,
    /// The tab the bar is about, if it is shown only with that tab.
    #[serde(skip)]
    pub tab: Option<TabId>,
}

impl Infobar {
    /// Is the bar shown while `active` is the tab in front?
    pub fn shown_with(&self, active: Option<TabId>) -> bool {
        self.tab.is_none() || self.tab == active
    }
}

fn action(id: &str, label_key: &str, primary: bool) -> InfobarAction {
    InfobarAction {
        id: id.to_string(),
        label_key: label_key.to_string(),
        primary,
    }
}

/// The tag of the bar that asks about permission request `request` of the
/// page in `tab`.
fn permission_tag(tab: TabId, request: u64) -> String {
    format!("permission:{tab}:{request}")
}

/// The tag of the bar that asks whether the page in `tab` may open the
/// application of `scheme`. One bar per tab and scheme: a page that tries
/// again (many sign-in pages do, every second or so) updates the bar's
/// address instead of stacking another bar.
fn external_tag(tab: TabId, scheme: &str) -> String {
    format!("external:{tab}:{scheme}")
}

/// The tag of the bar that offers to save the password just used to sign
/// in in `tab`.
pub fn password_save_tag(tab: TabId) -> String {
    format!("password-save:{tab}")
}

/// The tag of the bar that says the page in `tab` was refused a pop-up.
pub fn popup_tag(tab: TabId) -> String {
    format!("popup-blocked:{tab}")
}

/// What the user's choice on a permission bar decides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionAnswer {
    pub tab: TabId,
    pub request: u64,
    /// Is the permission granted this time?
    pub allow: bool,
    /// The origin and permission kind(s) to remember the answer for: only an
    /// explicit "allow" or "block", not a dismissed bar. Combined
    /// `camera_and_microphone` expands to both `"camera"` and `"microphone"`;
    /// screen sharing stays one-time.
    pub remember: Vec<(String, String)>,
}

/// Reads what pressing `action` on `bar` answers, if `bar` is a permission
/// bar. Anything but "allow" refuses the request; only "allow" and "block"
/// are decisions to remember.
pub fn permission_answer(bar: &Infobar, action: &str) -> Option<PermissionAnswer> {
    let (tab, request) = bar.tag.strip_prefix("permission:")?.split_once(':')?;
    let decided = match action {
        "allow" => Some(true),
        "block" => Some(false),
        _ => None,
    };
    let param = |name: &str| bar.params.get(name).and_then(Value::as_str).unwrap_or("");
    let (origin, kind) = (param("origin"), param("kind"));
    let remember = if bar.params.get("embedded").is_none()
        && decided.is_some()
        && !origin.is_empty()
        && !kind.is_empty()
    {
        crate::privacy::permissions::remember_kinds_for(kind)
            .into_iter()
            .map(|entry| (origin.to_string(), entry.to_string()))
            .collect()
    } else {
        Vec::new()
    };
    Some(PermissionAnswer {
        tab: tab.parse().ok()?,
        request: request.parse().ok()?,
        allow: decided == Some(true),
        remember,
    })
}

/// The tag of the bar that holds the page's question `request` in `tab`.
fn dialog_tag(tab: TabId, request: u64) -> String {
    format!("dialog:{tab}:{request}")
}

/// The longest message of a page a bar shows.
const MAX_DIALOG_TEXT: usize = 1000;

/// Returns `text` borrowed when it fits within `max_chars`, or truncated on a
/// UTF-8 character boundary (optionally with a trailing ellipsis).
fn truncate_chars(text: &str, max_chars: usize, ellipsis: bool) -> std::borrow::Cow<'_, str> {
    match text.char_indices().nth(max_chars) {
        None => std::borrow::Cow::Borrowed(text),
        Some((cut, _)) => {
            let mut out = String::with_capacity(cut + if ellipsis { '…'.len_utf8() } else { 0 });
            out.push_str(&text[..cut]);
            if ellipsis {
                out.push('…');
            }
            std::borrow::Cow::Owned(out)
        }
    }
}

/// What the user's answer on a page's dialog bar is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogAnswer {
    pub tab: TabId,
    pub request: u64,
    /// "OK" (or "leave the page"); anything else, dismissing too, is "no".
    pub ok: bool,
    /// What the user typed, for a `prompt` answered "OK".
    pub text: Option<String>,
}

/// Reads what pressing `action` (with `text` typed) on `bar` answers, if
/// `bar` holds a page's dialog.
pub fn dialog_answer(bar: &Infobar, action: &str, text: Option<&str>) -> Option<DialogAnswer> {
    let (tab, request) = bar.tag.strip_prefix("dialog:")?.split_once(':')?;
    let ok = action == "ok";
    Some(DialogAnswer {
        tab: tab.parse().ok()?,
        request: request.parse().ok()?,
        ok,
        text: (ok && !bar.inputs.is_empty()).then(|| text.unwrap_or_default().to_string()),
    })
}

/// The tag of the bar that asks for a site's login `request` in `tab`.
fn login_tag(tab: TabId, request: u64) -> String {
    format!("login:{tab}:{request}")
}

/// The user's answer to a site's request for a login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginAnswer {
    pub tab: TabId,
    pub request: u64,
    /// `(user, password)` when the user signed in; `None` cancels.
    pub login: Option<(String, String)>,
}

/// Reads what pressing `action` (with the fields' `values`) on `bar`
/// answers, if `bar` asks for a site's login.
pub fn login_answer(
    bar: &Infobar,
    action: &str,
    values: &std::collections::HashMap<String, String>,
) -> Option<LoginAnswer> {
    let (tab, request) = bar.tag.strip_prefix("login:")?.split_once(':')?;
    let value = |id: &str| values.get(id).cloned().unwrap_or_default();
    Some(LoginAnswer {
        tab: tab.parse().ok()?,
        request: request.parse().ok()?,
        login: (action == "sign_in").then(|| (value("user"), value("password"))),
    })
}

/// What the user's choice on an external-protocol bar decides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalAnswer {
    pub tab: TabId,
    /// The address to hand to the application.
    pub url: String,
    pub allow: bool,
    /// `(origin, permission_kind)` when the user checked "always allow for
    /// this site" and clicked "open".
    pub remember: Option<(String, String)>,
}

/// Reads what pressing `action` (with `checked` state of the "always allow"
/// checkbox) on `bar` answers, if `bar` is an external-protocol bar.
pub fn external_answer(bar: &Infobar, action: &str, checked: bool) -> Option<ExternalAnswer> {
    let (tab, _) = bar.tag.strip_prefix("external:")?.split_once(':')?;
    let param = |name: &str| bar.params.get(name).and_then(Value::as_str).unwrap_or("");
    let (origin, scheme, url) = (param("origin"), param("scheme"), param("url"));
    let allow = action == "open" && !url.is_empty();
    Some(ExternalAnswer {
        tab: tab.parse().ok()?,
        url: url.to_string(),
        allow,
        remember: (allow && checked && !origin.is_empty() && !scheme.is_empty())
            .then(|| (origin.to_string(), format!("external:{scheme}"))),
    })
}

/// The bars of a window, in the order they came.
#[derive(Debug, Default)]
pub struct Infobars {
    bars: Vec<Infobar>,
    /// The id of the latest bar (ids start at 1).
    last_id: u64,
}

impl Infobars {
    /// Adds a bar - the window's (`tab` is `None`) or a tab's - unless one
    /// with the same tag is there already. Returns the id of the bar with
    /// that tag, and whether it was added now.
    pub fn add(
        &mut self,
        tab: Option<TabId>,
        kind: &str,
        tag: &str,
        text_key: &str,
        params: Value,
        actions: Vec<InfobarAction>,
    ) -> (u64, bool) {
        if let Some(existing) = self.bars.iter().find(|bar| bar.tag == tag) {
            return (existing.id, false);
        }
        self.last_id = self.last_id.wrapping_add(1).max(1);
        self.bars.push(Infobar {
            id: self.last_id,
            kind: kind.to_string(),
            text_key: text_key.to_string(),
            params,
            actions,
            checkbox: None,
            inputs: Vec::new(),
            tag: tag.to_string(),
            tab,
        });
        (self.last_id, true)
    }

    /// A frame in another site must never change a top-level grant.
    pub fn ask_embedded_permission(
        &mut self,
        tab: TabId,
        request: u64,
        origin: &str,
        kind: &str,
        top: &str,
    ) -> bool {
        if !self.ask_permission(tab, request, origin, kind) {
            return false;
        }
        if let Some(bar) = self.bars.last_mut() {
            bar.params["site"] = json!(format!("{} ⟵ {}", origin, top));
            bar.params["embedded"] = json!(true);
        }
        true
    }

    /// Asks whether the page in `tab`, of `origin`, may open an external
    /// application (`app_name`) for `scheme` with `url`. Returns whether
    /// anything shown changed.
    pub fn ask_external(
        &mut self,
        tab: TabId,
        origin: &str,
        scheme: &str,
        app_name: &str,
        url: &str,
    ) -> bool {
        let site = display_site(origin);
        let has_site = !site.is_empty() && !origin.is_empty();
        let tag = external_tag(tab, scheme);
        if let Some(bar) = self.bars.iter_mut().find(|bar| bar.tag == tag) {
            // The page asked again: update only the changing params without
            // allocating actions or cloning the whole params map.
            bar.params = json!({
                "site": site,
                "origin": origin,
                "scheme": scheme,
                "app": app_name,
                "tab": tab,
                "url": url,
            });
            return false;
        }
        let params = json!({
            "site": site,
            "origin": origin,
            "scheme": scheme,
            "app": app_name,
            "tab": tab,
            "url": url,
        });
        let actions = vec![
            action("open", "infobar.external_btn_open", true),
            action("cancel", "infobar.external_btn_cancel", false),
        ];
        let text_key = if has_site {
            "infobar.external_open"
        } else {
            "infobar.external_open_unknown"
        };
        let (id, added) = self.add(Some(tab), "info", &tag, text_key, params, actions);
        if added && has_site {
            if let Some(bar) = self.bars.iter_mut().find(|b| b.id == id) {
                bar.checkbox = Some(InfobarCheckbox {
                    id: "always".to_string(),
                    label_key: "infobar.external_always".to_string(),
                    checked: false,
                });
            }
        }
        added
    }

    /// Gives bar `id` a box to tick, whose state comes with the answer.
    pub fn set_checkbox(&mut self, id: u64, checkbox: InfobarCheckbox) {
        if let Some(bar) = self.bars.iter_mut().find(|b| b.id == id) {
            bar.checkbox = Some(checkbox);
        }
    }

    /// Asks whether the page in `tab`, of `origin`, may have the permission
    /// `kind` - request `request` of its view - in a bar of that tab. The
    /// bar says the site's name; the answer is remembered for `origin`.
    /// Returns whether the bar is new.
    pub fn ask_permission(&mut self, tab: TabId, request: u64, origin: &str, kind: &str) -> bool {
        let params = json!({
            "site": display_site(origin),
            "origin": origin,
            "tab": tab,
            "request": request,
            "kind": kind,
        });
        let actions = vec![
            action("allow", "permission.allow", true),
            action("block", "permission.block", false),
        ];
        let text_key = format!("permission.ask.{kind}");
        let tag = permission_tag(tab, request);
        self.add(Some(tab), "info", &tag, &text_key, params, actions)
            .1
    }

    /// Puts the page's question - `kind` is "alert", "confirm", "prompt" or
    /// "beforeunload" - in a bar of `tab`: the site named as the address bar
    /// names it, its message as plain text, cut short when long. Returns
    /// whether the bar is new.
    pub fn ask_dialog(
        &mut self,
        tab: TabId,
        request: u64,
        origin: &str,
        kind: &str,
        message: &str,
        default_text: &str,
    ) -> bool {
        let text = truncate_chars(message, MAX_DIALOG_TEXT, true);
        let site = if origin.is_empty() {
            String::new()
        } else {
            display_site(origin)
        };
        let (text_key, actions) = match kind {
            "confirm" | "prompt" => (
                format!("dialog.{kind}"),
                vec![
                    action("ok", "dialog.ok", true),
                    action("cancel", "dialog.cancel", false),
                ],
            ),
            "beforeunload" => (
                "dialog.beforeunload".to_string(),
                vec![
                    action("ok", "dialog.leave", true),
                    action("cancel", "dialog.stay", false),
                ],
            ),
            _ => (
                "dialog.alert".to_string(),
                vec![action("ok", "dialog.ok", true)],
            ),
        };
        let tag = dialog_tag(tab, request);
        let (id, added) = self.add(
            Some(tab),
            "info",
            &tag,
            &text_key,
            json!({ "site": site, "message": text }),
            actions,
        );
        if added && kind == "prompt" {
            if let Some(bar) = self.bars.iter_mut().find(|bar| bar.id == id) {
                let value = truncate_chars(default_text, MAX_DIALOG_TEXT, false);
                bar.inputs = vec![field("text", &value, "dialog.answer", false)];
            }
        }
        added
    }

    /// Takes away the bar of a page's dialog the engine took back. Returns
    /// whether there was one.
    pub fn dialog_gone(&mut self, tab: TabId, request: u64) -> bool {
        if self.bars.is_empty() {
            return false;
        }
        self.remove_tagged(&dialog_tag(tab, request))
    }

    /// Takes away the bar of a site's login its page no longer waits for.
    /// Returns whether there was one.
    pub fn login_gone(&mut self, tab: TabId, request: u64) -> bool {
        if self.bars.is_empty() {
            return false;
        }
        self.remove_tagged(&login_tag(tab, request))
    }

    /// Asks, in a bar of `tab`, for the user name and password the site at
    /// `origin` wants (HTTP authentication; `realm` is the site's own name
    /// for what is protected, shown as it says it). Returns whether the bar
    /// is new.
    pub fn ask_login(&mut self, tab: TabId, request: u64, origin: &str, realm: &str) -> bool {
        let realm = truncate_chars(realm, 200, false);
        let tag = login_tag(tab, request);
        let (id, added) = self.add(
            Some(tab),
            "info",
            &tag,
            if realm.is_empty() {
                "login.ask"
            } else {
                "login.ask_realm"
            },
            json!({ "site": display_site(origin), "realm": realm }),
            vec![
                action("sign_in", "login.sign_in", true),
                action("cancel", "dialog.cancel", false),
            ],
        );
        if added {
            if let Some(bar) = self.bars.iter_mut().find(|bar| bar.id == id) {
                bar.inputs = vec![
                    field("user", "", "login.user", false),
                    field("password", "", "login.password", true),
                ];
            }
        }
        added
    }

    /// Says, in a bar of `tab`, that its page (at `page_url`) was refused
    /// pop-ups, `count` of them so far, and offers to open the latest.
    pub fn note_blocked_popup(&mut self, tab: TabId, page_url: &str, count: u32) {
        let tag = popup_tag(tab);
        // The count changed: the bar is made again.
        self.remove_tagged(&tag);
        self.add(
            Some(tab),
            "info",
            &tag,
            "infobar.popup_blocked",
            json!({ "site": display_site(page_url), "count": count }),
            vec![action("open", "infobar.popup_open", false)],
        );
    }

    /// Withdraw prompts superseded by a settings edit in another window.
    pub fn withdraw_permissions(
        &mut self,
        change: &crate::privacy::permissions::Change,
    ) -> Vec<(TabId, u64)> {
        let mut pending = Vec::new();
        self.bars.retain(|bar| {
            if !bar.tag.starts_with("permission:") {
                return true;
            }
            let Some(origin) = bar.params["origin"].as_str() else {
                return true;
            };
            let Some(kind) = bar.params["kind"].as_str() else {
                return true;
            };
            if !crate::privacy::permissions::remember_kinds_for(kind)
                .iter()
                .any(|k| change.affects(origin, k))
            {
                return true;
            }
            if let Some(answer) = permission_answer(bar, "dismiss") {
                pending.push((answer.tab, answer.request));
                return false;
            }
            true
        });
        pending
    }

    #[cfg(any(windows, test))]
    pub fn permission_gone(&mut self, tab: TabId, request: u64) -> bool {
        if self.bars.is_empty() {
            return false;
        }
        self.remove_tagged(&permission_tag(tab, request))
    }

    /// Takes the bar `id` away.
    pub fn remove(&mut self, id: u64) -> Option<Infobar> {
        let index = self.bars.iter().position(|bar| bar.id == id)?;
        Some(self.bars.remove(index))
    }

    /// Takes the bar tagged `tag` away; says whether there was one.
    pub fn remove_tagged(&mut self, tag: &str) -> bool {
        let before = self.bars.len();
        self.bars.retain(|bar| bar.tag != tag);
        self.bars.len() != before
    }

    /// The bars shown while `active` is the tab in front: the window's own,
    /// and those of that tab.
    pub fn shown(&self, active: Option<TabId>) -> impl Iterator<Item = &Infobar> {
        self.bars.iter().filter(move |bar| bar.shown_with(active))
    }

    /// Takes away what the page of `tab` was asking: the document that asked
    /// is gone, and an answer given now would be an answer to nobody - or to
    /// somebody else. Returns the permission requests that were waiting, to
    /// be refused, and whether any bar went.
    pub fn forget_tab(&mut self, tab: TabId) -> (Vec<u64>, bool) {
        self.forget_tab_keeping(tab, false)
    }

    /// Like [`Infobars::forget_tab`], but for a tab that only loaded another
    /// document: with `keep_external`, a question about opening an
    /// application stays. Such a question holds nothing in the engine (the
    /// launch is cancelled there), and a sign-in page often moves on to a
    /// "you can close this tab" page right after asking.
    pub fn forget_tab_keeping(&mut self, tab: TabId, keep_external: bool) -> (Vec<u64>, bool) {
        if self.bars.is_empty() {
            return (Vec::new(), false);
        }
        let asking = format!("permission:{tab}:");
        let ext_asking = format!("external:{tab}:");
        let save_offer = password_save_tag(tab);
        let popup = popup_tag(tab);
        let permissions = self
            .bars
            .iter()
            .filter_map(|bar| bar.tag.strip_prefix(&asking))
            .filter_map(|request| request.parse().ok())
            .collect();
        let before = self.bars.len();
        self.bars.retain(|bar| {
            // An offer to save a password stays too: the page that took it
            // has usually moved on to the signed-in one.
            let external = bar.tag.starts_with(&ext_asking) || bar.tag == save_offer;
            if external {
                return keep_external;
            }
            bar.tab != Some(tab) && !bar.tag.starts_with(&asking) && bar.tag != popup
        });
        (permissions, self.bars.len() != before)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Infobar> {
        self.bars.iter()
    }

    pub fn len(&self) -> usize {
        self.bars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bars.is_empty()
    }
}

#[cfg(test)]
mod dialog_tests {
    use super::*;

    #[test]
    fn withdrawn_permission_only_removes_the_matching_tab_and_request() {
        let mut bars = Infobars::default();
        for (tab, request) in [(3, 9), (3, 10), (4, 9)] {
            assert!(bars.ask_permission(tab, request, "https://example.com", "clipboard_read"));
        }
        assert!(bars.permission_gone(3, 9));
        assert!(!bars.permission_gone(3, 9));
        assert_eq!(bars.shown(Some(3)).count(), 1);
        assert!(bars.permission_gone(3, 10));
        assert!(bars.permission_gone(4, 9));
        assert!(bars.is_empty());
    }

    #[test]
    fn a_dialog_the_engine_took_back_leaves_its_tab() {
        let mut bars = Infobars::default();
        bars.ask_dialog(3, 9, "https://example.com", "alert", "Hi", "");
        bars.ask_dialog(3, 10, "https://example.com", "confirm", "Sure?", "");
        assert!(bars.dialog_gone(3, 9));
        assert!(!bars.dialog_gone(3, 9));
        // Only that question: the other one, and one of another tab, stay.
        assert!(!bars.dialog_gone(4, 10));
        let left: Vec<_> = bars.shown(Some(3)).map(|bar| bar.tag.clone()).collect();
        assert_eq!(left, vec![dialog_tag(3, 10)]);
    }

    #[test]
    fn a_login_the_page_no_longer_waits_for_leaves_its_tab() {
        let mut bars = Infobars::default();
        bars.ask_login(3, 5, "https://example.com", "Area");
        bars.ask_dialog(3, 5, "https://example.com", "alert", "Hi", "");
        assert!(bars.login_gone(3, 5));
        assert!(!bars.login_gone(3, 5));
        let left: Vec<_> = bars.shown(Some(3)).map(|bar| bar.tag.clone()).collect();
        assert_eq!(left, vec![dialog_tag(3, 5)]);
    }

    #[test]
    fn a_page_asks_in_a_bar_of_its_tab_and_is_answered() {
        let mut bars = Infobars::default();
        assert!(bars.ask_dialog(3, 9, "https://example.com", "prompt", "Your name?", "Ann"));
        let bar = bars.shown(Some(3)).next().unwrap().clone();
        assert_eq!(bars.shown(Some(4)).count(), 0);
        assert_eq!(bar.inputs[0].value, "Ann");
        assert_eq!(bar.params["site"], "example.com");
        assert_eq!(
            dialog_answer(&bar, "ok", Some("Bob")),
            Some(DialogAnswer {
                tab: 3,
                request: 9,
                ok: true,
                text: Some("Bob".into())
            })
        );
        assert_eq!(
            dialog_answer(&bar, "dismiss", Some("Bob")),
            Some(DialogAnswer {
                tab: 3,
                request: 9,
                ok: false,
                text: None
            })
        );
    }

    #[test]
    fn a_site_login_is_asked_with_a_hidden_password_and_answered() {
        let mut bars = Infobars::default();
        assert!(bars.ask_login(2, 5, "https://intranet.example", "Staff"));
        let bar = bars.shown(Some(2)).next().unwrap().clone();
        assert!(bar
            .inputs
            .iter()
            .any(|input| input.id == "password" && input.secret));
        let values = std::collections::HashMap::from([
            ("user".to_string(), "ann".to_string()),
            ("password".to_string(), "pw".to_string()),
        ]);
        assert_eq!(
            login_answer(&bar, "sign_in", &values).unwrap().login,
            Some(("ann".into(), "pw".into()))
        );
        assert_eq!(login_answer(&bar, "dismiss", &values).unwrap().login, None);
    }

    #[test]
    fn a_long_message_is_cut_and_an_alert_has_one_button() {
        let mut bars = Infobars::default();
        bars.ask_dialog(1, 1, "https://a.test", "alert", &"x".repeat(5000), "");
        let bar = bars.shown(Some(1)).next().unwrap();
        assert_eq!(bar.actions.len(), 1);
        assert!(bar.inputs.is_empty());
        assert_eq!(
            bar.params["message"].as_str().unwrap().chars().count(),
            1001
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window with a notice of its own; tab 3 (maps.example) asked for the
    /// location and was refused a pop-up; tab 12 (meet.example) asked for
    /// the camera.
    fn window() -> Infobars {
        let mut bars = Infobars::default();
        bars.add(
            None,
            "warn",
            "restart-required",
            "infobar.restart_required",
            json!({}),
            Vec::new(),
        );
        assert!(bars.ask_permission(3, 7, "https://maps.example", "geolocation"));
        bars.note_blocked_popup(3, "https://maps.example/route", 1);
        assert!(bars.ask_permission(12, 5, "https://meet.example", "camera"));
        bars
    }

    fn tags<'a>(bars: impl Iterator<Item = &'a Infobar>) -> Vec<&'a str> {
        bars.map(|bar| bar.tag.as_str()).collect()
    }

    #[test]
    fn a_pages_question_is_shown_only_with_its_tab() {
        let bars = window();
        // Over another site, only the window's own notice: an "Allow" there
        // would answer maps.example while meet.example is on screen.
        assert_eq!(tags(bars.shown(Some(2))), ["restart-required"]);
        assert_eq!(
            tags(bars.shown(Some(3))),
            ["restart-required", "permission:3:7", "popup-blocked:3"]
        );
        assert_eq!(
            tags(bars.shown(Some(12))),
            ["restart-required", "permission:12:5"]
        );
        assert_eq!(tags(bars.shown(None)), ["restart-required"]);
        // Shown or not, every bar is still there, waiting for its tab.
        assert_eq!(bars.len(), 4);
    }

    #[test]
    fn a_closed_tab_takes_its_questions_with_it() {
        let mut bars = window();
        // Tab 1 asked nothing: the question of tab 12, whose id begins with
        // the same digit, stays.
        assert_eq!(bars.forget_tab(1), (Vec::new(), false));
        // Tab 3 closes: its request is to be refused, and its bars go.
        assert_eq!(bars.forget_tab(3), (vec![7], true));
        assert_eq!(tags(bars.iter()), ["restart-required", "permission:12:5"]);
        assert_eq!(bars.forget_tab(12), (vec![5], true));
        assert_eq!(tags(bars.iter()), ["restart-required"]);
        assert_eq!(bars.forget_tab(12), (Vec::new(), false));
    }

    #[test]
    fn a_notice_is_not_shown_twice() {
        let mut bars = window();
        // The same request again: the bar that asks it already.
        assert!(!bars.ask_permission(3, 7, "https://maps.example", "geolocation"));
        // Another pop-up refused: one bar, which counts both.
        bars.note_blocked_popup(3, "https://maps.example/route", 2);
        assert_eq!(bars.len(), 4);
        let popup = bars.iter().find(|bar| bar.tag == popup_tag(3)).unwrap();
        assert_eq!(popup.params["count"], 2);
        assert_eq!(popup.tab, Some(3));
        let id = popup.id;
        assert!(bars.remove(id).is_some());
        assert_eq!(bars.remove(id), None);
        assert!(!bars.remove_tagged(&popup_tag(3)));
    }

    #[test]
    fn a_bar_names_the_site_as_the_address_bar_does_and_remembers_its_origin() {
        let mut bars = Infobars::default();
        bars.ask_permission(4, 9, "https://xn--e1afmkfd.xn--p1ai", "geolocation");
        bars.note_blocked_popup(4, "https://xn--e1afmkfd.xn--p1ai/news", 1);
        bars.note_blocked_popup(5, "http://127.0.0.1:8080/page", 3);
        let asked = bars.iter().next().unwrap().clone();
        assert_eq!(asked.text_key, "permission.ask.geolocation");
        assert_eq!(asked.params["site"], "пример.рф");
        assert_eq!(asked.params["origin"], "https://xn--e1afmkfd.xn--p1ai");
        let popups: Vec<&Value> = bars.iter().skip(1).map(|bar| &bar.params["site"]).collect();
        assert_eq!(popups, ["пример.рф", "127.0.0.1:8080"]);

        let remembered = vec![(
            "https://xn--e1afmkfd.xn--p1ai".to_string(),
            "geolocation".to_string(),
        )];
        assert_eq!(
            permission_answer(&asked, "allow"),
            Some(PermissionAnswer {
                tab: 4,
                request: 9,
                allow: true,
                remember: remembered.clone(),
            })
        );
        assert_eq!(
            permission_answer(&asked, "block"),
            Some(PermissionAnswer {
                tab: 4,
                request: 9,
                allow: false,
                remember: remembered,
            })
        );
        // Closing the bar refuses this time and decides nothing.
        assert_eq!(
            permission_answer(&asked, "dismiss"),
            Some(PermissionAnswer {
                tab: 4,
                request: 9,
                allow: false,
                remember: Vec::new(),
            })
        );
        // Other bars are not permission bars.
        let popup = bars.iter().nth(1).unwrap();
        assert_eq!(permission_answer(popup, "allow"), None);
        let broken = Infobar {
            tag: "permission:4".into(),
            ..asked
        };
        assert_eq!(permission_answer(&broken, "allow"), None);
    }

    /// A site whose name imitates another's ("faceƅook.com", with U+0185 for
    /// the b) is named in the form the address bar shows it in: punycode.
    /// The bar is the only question asked before the camera is given.
    #[test]
    fn a_name_that_imitates_another_site_is_shown_in_punycode() {
        let mut bars = Infobars::default();
        for (tab, origin) in [
            (1, "https://xn--faceook-1yb.com"),
            (2, "https://xn--inkedin-fdc.com"),
            (3, "https://xn--lnkedin-rfb.com"),
            (4, "https://xn--paypa-9tb.com"),
        ] {
            assert!(bars.ask_permission(tab, 1, origin, "camera"));
            bars.note_blocked_popup(tab, &format!("{origin}/watch"), 1);
            let host = origin.trim_start_matches("https://");
            let named: Vec<&Value> = bars
                .iter()
                .filter(|bar| bar.tab == Some(tab))
                .map(|bar| &bar.params["site"])
                .collect();
            assert_eq!(named, [host, host], "{origin}");
            let address_bar = crate::navigation::display_url(&format!("{origin}/watch")).short;
            assert_eq!(address_bar, format!("{host}/watch"));
        }
    }

    #[test]
    fn external_protocol_bar_asks_remembers_and_cleans_up() {
        let mut bars = Infobars::default();
        assert!(bars.ask_external(
            2,
            "https://accounts.example",
            "antigravity",
            "Antigravity",
            "antigravity://auth?code=1"
        ));
        let bar = bars.iter().next().unwrap().clone();
        assert_eq!(bar.text_key, "infobar.external_open");
        assert_eq!(bar.params["site"], "accounts.example");
        assert_eq!(bar.params["app"], "Antigravity");
        assert!(bar.checkbox.is_some());

        // Clicking Open without checking "always allow" does not remember.
        assert_eq!(
            external_answer(&bar, "open", false),
            Some(ExternalAnswer {
                tab: 2,
                url: "antigravity://auth?code=1".into(),
                allow: true,
                remember: None,
            })
        );
        // Clicking Open with checkbox checked remembers external:<scheme>.
        assert_eq!(
            external_answer(&bar, "open", true).unwrap().remember,
            Some((
                "https://accounts.example".into(),
                "external:antigravity".into()
            ))
        );
        // Clicking Cancel or dismissing refuses and never remembers.
        let cancel = external_answer(&bar, "cancel", true).unwrap();
        assert!(!cancel.allow);
        assert_eq!(cancel.remember, None);

        // The page asks again: one bar, with the newest address.
        assert!(!bars.ask_external(
            2,
            "https://accounts.example",
            "antigravity",
            "Antigravity",
            "antigravity://auth?code=2"
        ));
        assert_eq!(bars.len(), 1);
        let bar = bars.iter().next().unwrap();
        assert_eq!(bar.params["url"], "antigravity://auth?code=2");

        // Another document in the tab keeps the question; closing the tab
        // takes it away.
        assert_eq!(bars.forget_tab_keeping(2, true), (vec![], false));
        assert_eq!(bars.len(), 1);
        assert_eq!(bars.forget_tab(2), (vec![], true));
        assert_eq!(bars.len(), 0);

        // Missing origin omits the checkbox and uses unknown-site copy.
        assert!(bars.ask_external(3, "", "opengate", "OpenGate", "opengate://key"));
        let unknown = bars.iter().next().unwrap();
        assert_eq!(unknown.text_key, "infobar.external_open_unknown");
        assert!(unknown.checkbox.is_none());
    }

    #[test]
    fn empty_bars_short_circuit_and_sibling_tab_ids_do_not_collide() {
        let mut bars = Infobars::default();
        assert!(!bars.dialog_gone(1, 1));
        assert!(!bars.login_gone(1, 1));
        assert!(!bars.permission_gone(1, 1));
        assert_eq!(bars.forget_tab_keeping(1, false), (Vec::new(), false));

        assert!(bars.ask_permission(10, 55, "https://ten.example", "camera"));
        assert!(bars.ask_external(1, "https://one.example", "tg", "TG", "tg://a"));
        assert!(bars.ask_external(10, "https://ten.example", "tg", "TG", "tg://b"));
        // Closing tab 1 must not touch tab 10's permission or external bars.
        assert_eq!(bars.forget_tab_keeping(1, false), (Vec::new(), true));
        assert_eq!(bars.len(), 2);
        assert_eq!(bars.forget_tab_keeping(10, true), (vec![55], true));
        assert_eq!(bars.len(), 1);
        assert_eq!(bars.iter().next().unwrap().tab, Some(10));
    }

    #[test]
    fn revoke_withdraws_only_matching_prompts_including_composites() {
        let mut bars = Infobars::default();
        bars.ask_permission(1, 2, "https://a.example", "camera_and_microphone");
        bars.ask_permission(1, 3, "https://a.example", "notifications");
        bars.ask_permission(2, 4, "https://b.example", "camera");
        let change = crate::privacy::permissions::Change::Forget(
            "https://a.example".into(),
            Some("camera".into()),
        );
        assert_eq!(bars.withdraw_permissions(&change), vec![(1, 2)]);
        assert_eq!(bars.len(), 2);
    }

    #[test]
    fn embedded_media_does_not_change_top_level_grants() {
        let mut bars = Infobars::default();
        assert!(bars.ask_embedded_permission(
            1,
            2,
            "https://b.example",
            "microphone",
            "https://a.example"
        ));
        let bar = bars.iter().next().unwrap();
        for action in ["allow", "block"] {
            assert!(permission_answer(bar, action).unwrap().remember.is_empty());
        }
    }

    #[test]
    fn camera_and_microphone_persists_both_while_screen_stays_one_time() {
        let mut bars = Infobars::default();
        bars.ask_permission(10, 10, "https://discord.com", "camera_and_microphone");
        let combo = bars.iter().last().unwrap();
        let allow = permission_answer(combo, "allow").unwrap();
        assert!(allow.allow);
        assert_eq!(
            allow.remember,
            vec![
                ("https://discord.com".to_string(), "camera".to_string()),
                ("https://discord.com".to_string(), "microphone".to_string()),
            ]
        );
        let block = permission_answer(combo, "block").unwrap();
        assert!(!block.allow);
        assert_eq!(block.remember.len(), 2);

        for (req, kind) in [
            (1, "screen"),
            (3, "screen_and_microphone"),
            (4, "not_a_real_kind"),
        ] {
            bars.ask_permission(10, req, "https://meet.example", kind);
            let bar = bars.iter().last().unwrap();
            let answer = permission_answer(bar, "allow").unwrap();
            assert!(answer.allow);
            assert!(answer.remember.is_empty(), "{kind} must not be persisted");
        }
    }

    #[test]
    fn ask_dialog_truncates_long_multibyte_messages_in_one_pass() {
        let mut bars = Infobars::default();
        let exact = "я".repeat(MAX_DIALOG_TEXT);
        assert!(bars.ask_dialog(1, 1, "https://a.example", "alert", &exact, ""));
        assert_eq!(
            bars.iter().last().unwrap().params["message"],
            exact.as_str()
        );
        let over = "я".repeat(MAX_DIALOG_TEXT + 5);
        assert!(bars.ask_dialog(1, 2, "https://a.example", "prompt", &over, &over));
        let msg = bars.iter().last().unwrap().params["message"]
            .as_str()
            .unwrap();
        assert_eq!(msg.chars().count(), MAX_DIALOG_TEXT + 1);
        assert!(msg.ends_with('…'));
        assert_eq!(
            bars.iter().last().unwrap().inputs[0].value.chars().count(),
            MAX_DIALOG_TEXT
        );
    }

    #[test]
    fn dialog_variants_login_realm_truncation_and_forget_tab_keeping() {
        let mut bars = Infobars::default();
        assert!(bars.ask_dialog(5, 1, "", "beforeunload", "Unsaved", ""));
        let unload = bars.iter().last().unwrap();
        assert_eq!(unload.text_key, "dialog.beforeunload");
        assert_eq!(unload.params["site"], "");
        assert_eq!(unload.actions[0].label_key, "dialog.leave");
        assert_eq!(unload.actions[1].label_key, "dialog.stay");

        assert!(bars.ask_dialog(5, 2, "https://a.example", "weird", "Hello", ""));
        assert_eq!(bars.iter().last().unwrap().text_key, "dialog.alert");

        assert!(bars.ask_login(5, 3, "https://a.example", ""));
        assert_eq!(bars.iter().last().unwrap().text_key, "login.ask");
        let long_realm = "ж".repeat(250);
        assert!(bars.ask_login(5, 4, "https://a.example", &long_realm));
        let login = bars.iter().last().unwrap();
        assert_eq!(login.text_key, "login.ask_realm");
        assert_eq!(login.params["realm"].as_str().unwrap().chars().count(), 200);

        bars.ask_permission(5, 7, "https://a.example", "geolocation");
        bars.note_blocked_popup(5, "https://a.example", 1);
        bars.ask_external(5, "https://a.example", "mailto", "Mail", "mailto:x@y");
        bars.add(
            Some(5),
            "info",
            &password_save_tag(5),
            "password.save",
            json!({}),
            Vec::new(),
        );
        let (perms, changed) = bars.forget_tab_keeping(5, true);
        assert!(changed);
        assert_eq!(perms, vec![7]);
        let kept: Vec<&str> = bars.iter().map(|b| b.tag.as_str()).collect();
        assert_eq!(kept, vec!["external:5:mailto", "password-save:5"]);

        // Empty URL must never allow an external launch even on "open".
        let ext = bars.iter().next().unwrap().clone();
        let empty_url = Infobar {
            params: json!({ "origin": "https://a.example", "scheme": "mailto", "url": "" }),
            ..ext
        };
        let empty_answer = external_answer(&empty_url, "open", true).unwrap();
        assert!(!empty_answer.allow);
        assert_eq!(empty_answer.remember, None);
    }

    #[test]
    fn duplicate_prompt_and_login_requests_do_not_clobber_existing_inputs() {
        let mut bars = Infobars::default();
        assert!(bars.ask_dialog(1, 10, "https://a.example", "prompt", "Name?", "alice"));
        bars.bars[0].inputs[0].value = "typed-by-user".into();
        assert!(!bars.ask_dialog(1, 10, "https://a.example", "prompt", "Name?", "bob"));
        assert_eq!(bars.bars[0].inputs[0].value, "typed-by-user");

        assert!(bars.ask_login(1, 11, "https://a.example", "Realm"));
        bars.bars[1].inputs[0].value = "me@example.com".into();
        assert!(!bars.ask_login(1, 11, "https://a.example", "Realm"));
        assert_eq!(bars.bars[1].inputs[0].value, "me@example.com");
    }
}
