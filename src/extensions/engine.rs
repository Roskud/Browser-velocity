//! Telling the web engines what extensions to run.
//!
//! Each network context is an engine of its own, with a profile of its own
//! that remembers the extensions it was given. What it should have is
//! decided here, from the installed extensions ([`super::store`]): a plan is
//! left with the context and carried out through a view of that context -
//! at once if there is one, when the first one is created otherwise.

use std::collections::HashMap;

use super::{
    store::{self, Wanted},
    EngineReport,
};
use crate::{
    app::shell::{App, Core, UserEvent},
    tabs::DEFAULT_CONTEXT,
    webview::host::ExtensionPlan,
};

/// Hears, on the UI thread, what an engine made of a plan.
pub type Then = Box<dyn FnOnce(&mut App, &EngineReport) + Send>;

fn unavailable(why: &str) -> EngineReport {
    EngineReport {
        unavailable: Some(why.to_string()),
        ..Default::default()
    }
}

/// Whether a completed engine report should update persistent sync state,
/// extension bridges, and surfaced problems (late or unavailable reports must
/// not overwrite newer state or clear existing refusals).
fn should_apply_report(report: &EngineReport) -> bool {
    report.unavailable.is_none() && !report.late
}

/// Disables every entry of `wanted` while `held` - "never silently fall
/// back to running extensions while a mandatory proxy's route is paused."
/// The engine still keeps them (see `plan_extensions`'s own doc comment);
/// they just do not run.
fn apply_held(wanted: &mut [Wanted], held: bool) {
    if held {
        for extension in wanted {
            extension.enabled = false;
        }
    }
}

/// Merges engine refusals with missing-file problems for `installed`/`wanted`
/// (missing files supersede engine refusals for the same id).
fn build_extension_problems(
    report: &EngineReport,
    installed: &[store::Installed],
    wanted: &[Wanted],
) -> HashMap<String, String> {
    let mut problems: HashMap<String, String> = report.refused.iter().cloned().collect();
    problems.extend(store::files_missing_problems(installed, wanted));
    problems
}

impl Core {
    /// How extensions stand in this run, as the toolbar and its menu say.
    pub fn extension_state(&self) -> super::toolbar::EngineState {
        super::toolbar::EngineState {
            supported: cfg!(windows),
            running: self.extensions_allowed,
            held: self.extensions_held(),
            restart_needed: !self.extensions_allowed
                && self
                    .extensions_wanted
                    .iter()
                    .any(|extension| extension.enabled),
        }
    }

    /// Are the extensions in the engine of ordinary tabs held back until
    /// the restart? They are whenever its pages are (see
    /// `ProxyService::route_paused`): the settings forbid direct
    /// connections, the engine of this run still connects the way it was
    /// started, and what an extension requests by itself - a page does not
    /// have to be open for that - would go out that way.
    pub fn extensions_held(&self) -> bool {
        self.extensions_allowed && self.proxy.route_paused(&self.settings)
    }

    /// Leaves with the context `name` the plan of what its engine should
    /// run: the extensions in `extensions_wanted` - none of them, in the
    /// engine of ordinary tabs, while they are held back.
    pub fn plan_extensions(&mut self, name: &str, then: Option<Then>) {
        let held = name == DEFAULT_CONTEXT && self.extensions_held();
        let events = self.events.clone();
        let tell = move |report: EngineReport, context: String, given: HashMap<String, String>| {
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                app.extensions_reported(&context, &report, &given);
                if let Some(then) = then {
                    then(app, &report);
                }
            })));
        };
        let Some(context) = self.contexts.get_mut(name) else {
            return tell(
                unavailable("no such context"),
                name.to_string(),
                HashMap::new(),
            );
        };
        if !context.extensions {
            return tell(
                unavailable("extensions are not allowed in this run of the engine"),
                name.to_string(),
                HashMap::new(),
            );
        }
        let mut wanted: Vec<Wanted> = self.extensions_wanted.clone();
        apply_held(&mut wanted, held);
        // What the engine has and is given is worked out when the plan is
        // carried out (see NetContext::apply_extension_plan).
        let given: HashMap<String, String> = wanted
            .iter()
            .map(|extension| (extension.id.clone(), extension.directory.clone()))
            .collect();
        let owner = name.to_string();
        context.plan_extensions(ExtensionPlan {
            wanted,
            done: Box::new(move |report| tell(report, owner, given)),
        });
    }
}

impl App {
    /// Tells every window that the installed extensions changed: its
    /// toolbar (the state, and the icons when they changed), an open
    /// extensions menu, an open extension's window that may not stay open,
    /// and the internal pages.
    pub fn extensions_changed(&mut self) {
        self.core.extension_rev = self.core.extension_rev.wrapping_add(1);
        let core = &mut self.core;
        for win in self.windows.values_mut() {
            win.mark_dirty();
            win.extensions_menu_changed(core);
            win.check_extension_popup(core);
            win.broadcast_page_event("extensions.changed", &serde_json::Value::Null);
        }
    }

    /// Reads the installed extensions and tells every engine what to run.
    /// `then` hears what the engine of ordinary tabs made of it.
    pub fn sync_extensions(&mut self, then: Then) {
        let root = store::root_of(self.core.profile_paths.dir());
        self.core.db_then(
            move |conn| store::installed_and_wanted(conn, &root),
            move |app, read| {
                match read {
                    Ok((installed, wanted)) => {
                        // The first extension installed on CEF: the tabs
                        // made before it are made again as pages it sees.
                        let ran = app.core.content_settings().extensions_run;
                        app.core.extensions_wanted = wanted;
                        let runs = app.core.content_settings().extensions_run;
                        if cfg!(all(windows, feature = "cef-engine")) && runs && !ran {
                            let core = &mut app.core;
                            for win in app.windows.values_mut() {
                                win.remake_tab_views(core);
                            }
                        }
                        if super::toolbar::icons_changed(&app.core.extensions_installed, &installed)
                        {
                            let mut payload = serde_json::json!({});
                            payload["icons"] = super::toolbar::icons(&installed);
                            for win in app.windows.values().filter(|win| !win.private) {
                                win.chrome_event("extension_icons", &payload);
                            }
                        }
                        app.core.extensions_installed = installed;
                        app.extensions_changed();
                    }
                    Err(err) => {
                        tracing::error!(%err, "the installed extensions could not be read");
                        return then(
                            app,
                            &unavailable("the installed extensions could not be read"),
                        );
                    }
                }
                let contexts: Vec<String> = app.core.contexts.keys().cloned().collect();
                let mut then = Some(then);
                for name in contexts {
                    let hears = if name == DEFAULT_CONTEXT {
                        then.take()
                    } else {
                        None
                    };
                    app.core.plan_extensions(&name, hears);
                }
                if let Some(then) = then {
                    // No engine for ordinary tabs yet: it gets its plan when
                    // it is created.
                    then(app, &unavailable("the engine is not running yet"));
                }
                app.carry_out_extension_plans();
            },
        );
    }

    /// Carries out the plans that wait, through views that are there.
    fn carry_out_extension_plans(&mut self) {
        let core = &mut self.core;
        for win in self.windows.values() {
            // The toolbar of every window lives in the engine of ordinary
            // tabs, and never in a private profile.
            if let Some(context) = core.contexts.get_mut(DEFAULT_CONTEXT) {
                win.chrome_view().apply_extension_plan(context);
            }
            if win.private {
                // Private tabs have a profile of their own, in which
                // extensions do not run.
                continue;
            }
            for (tab, view) in win.views() {
                let Some(name) = win.strip.get(*tab).map(|tab| tab.context.clone()) else {
                    continue;
                };
                if let Some(context) = core.contexts.get_mut(&name) {
                    view.apply_extension_plan(context);
                }
            }
        }
    }

    /// What an engine made of its plan: remembered beside it, and - for the
    /// engine of ordinary tabs - kept to be shown.
    fn extensions_reported(
        &mut self,
        context: &str,
        report: &EngineReport,
        given: &HashMap<String, String>,
    ) {
        tracing::info!(
            context,
            present = report.present.len(),
            refused = report.refused.len(),
            removed = report.removed.len(),
            engines_own = report.engines_own.len(),
            late = report.late,
            unavailable = report.unavailable.as_deref().unwrap_or(""),
            "the engine was told its extensions"
        );
        for (id, why) in &report.refused {
            tracing::warn!(context, id, why, "the engine did not take an extension");
        }
        // A late or unavailable answer is not applied: a later plan may have
        // been told and answered since, and an empty unavailable report must
        // not clear previously reported refusals.
        if should_apply_report(report) {
            let mut has_extensions = false;
            if let Some(engine) = self.core.contexts.get(context) {
                has_extensions = engine.extensions;
                let previous = store::read_synced(&engine.data_dir);
                store::write_synced(
                    &engine.data_dir,
                    &store::synced_after(&previous, &report.given_before, given, report),
                );
            }
            if has_extensions {
                // What runs there now: the extensions among these that open
                // windows of their own get their bridge pages.
                self.extension_bridges_wanted(context, &report.present);
                // What the engine was told to do sets every extension's APIs
                // again in its pages: Velocity's go back in their place.
                self.extension_windows.apis_may_have_been_reset(context);
            }
            if context == DEFAULT_CONTEXT {
                let problems = build_extension_problems(
                    report,
                    &self.core.extensions_installed,
                    &self.core.extensions_wanted,
                );
                if problems != self.core.extension_problems {
                    self.core.extension_problems = problems;
                    self.extensions_changed();
                }
            }
        }
        // A plan left while the engine was busy with this one has its turn.
        self.carry_out_extension_plans();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(id: &str, enabled: bool) -> Wanted {
        Wanted {
            id: id.into(),
            directory: "1".into(),
            path: std::path::PathBuf::new(),
            enabled,
            options_page: None,
            popup_page: None,
            sites: None,
        }
    }

    #[test]
    fn apply_held_disables_everything_while_held_and_nothing_otherwise() {
        let mut list = [wanted("a", true), wanted("b", false)];
        apply_held(&mut list, false);
        assert!(list[0].enabled);
        assert!(!list[1].enabled);

        apply_held(&mut list, true);
        assert!(!list[0].enabled, "held must disable an extension too");
        assert!(!list[1].enabled);
    }

    #[test]
    fn late_or_unavailable_reports_are_not_applied() {
        assert!(should_apply_report(&EngineReport::default()));
        assert!(!should_apply_report(&EngineReport {
            late: true,
            ..Default::default()
        }));
        assert!(!should_apply_report(&unavailable("engine busy")));
        assert!(!should_apply_report(&EngineReport {
            late: true,
            unavailable: Some("engine busy".into()),
            ..Default::default()
        }));
    }

    #[test]
    fn build_extension_problems_merges_refusals_and_missing_files() {
        let installed = [
            store::Installed {
                id: "missing".into(),
                name: "Missing".into(),
                version: "1.0".into(),
                description: String::new(),
                enabled: true,
                pinned: false,
                sites: None,
                directory: "1".into(),
                origin: "zip".into(),
                source: String::new(),
                verified: false,
                manifest_version: 3,
                assessment: serde_json::Value::Null,
                options_page: None,
                popup_page: None,
                icon: None,
                installed_at: 0,
                updated_at: 0,
            },
            store::Installed {
                id: "ok".into(),
                name: "Ok".into(),
                version: "1.0".into(),
                description: String::new(),
                enabled: true,
                pinned: false,
                sites: None,
                directory: "1".into(),
                origin: "zip".into(),
                source: String::new(),
                verified: false,
                manifest_version: 3,
                assessment: serde_json::Value::Null,
                options_page: None,
                popup_page: None,
                icon: None,
                installed_at: 0,
                updated_at: 0,
            },
        ];
        let wanted_now = [wanted("ok", true)];
        let report = EngineReport {
            refused: vec![
                ("ok".into(), "engine refused".into()),
                ("missing".into(), "stale refusal".into()),
            ],
            ..Default::default()
        };
        let problems = build_extension_problems(&report, &installed, &wanted_now);
        assert_eq!(
            problems.get("ok").map(String::as_str),
            Some("engine refused")
        );
        assert_eq!(
            problems.get("missing").map(String::as_str),
            Some("its files are missing")
        );
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn should_apply_report_accepts_refusals_when_fresh_and_available() {
        let report = EngineReport {
            refused: vec![("bad".into(), "manifest error".into())],
            ..Default::default()
        };
        assert!(should_apply_report(&report));
        let empty = build_extension_problems(&EngineReport::default(), &[], &[]);
        assert!(empty.is_empty());
    }
}
