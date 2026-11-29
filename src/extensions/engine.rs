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

impl Core {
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
        if held {
            // The engine keeps them; they do not run.
            for extension in &mut wanted {
                extension.enabled = false;
            }
        }
        // A version the engine was not given yet is installed over the one
        // it has.
        let synced = store::read_synced(&context.data_dir);
        let renew = wanted
            .iter()
            .filter(|extension| synced.get(&extension.id) != Some(&extension.directory))
            .map(|extension| extension.id.clone())
            .collect();
        let given: HashMap<String, String> = wanted
            .iter()
            .map(|extension| (extension.id.clone(), extension.directory.clone()))
            .collect();
        // Written down before the engine has them (see store::synced_ahead).
        let ahead = store::synced_ahead(&synced, given.keys().map(String::as_str));
        if ahead != synced {
            store::write_synced(&context.data_dir, &ahead);
        }
        // Only what this browser gave the engine is ever taken from it.
        let given_before = synced.into_keys().collect();
        let owner = name.to_string();
        context.plan_extensions(ExtensionPlan {
            wanted,
            renew,
            given_before,
            done: Box::new(move |report| tell(report, owner, given)),
        });
    }
}

impl App {
    /// Reads the installed extensions and tells every engine what to run.
    /// `then` hears what the engine of ordinary tabs made of it.
    pub fn sync_extensions(&mut self, then: Then) {
        let root = store::root_of(self.core.profile_paths.dir());
        self.core.db_then(
            move |conn| store::wanted(conn, &root),
            move |app, wanted| {
                match wanted {
                    Ok(wanted) => app.core.extensions_wanted = wanted,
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
            unavailable = report.unavailable.as_deref().unwrap_or(""),
            "the engine was told its extensions"
        );
        for (id, why) in &report.refused {
            tracing::warn!(context, id, why, "the engine did not take an extension");
        }
        if report.unavailable.is_none() {
            if let Some(engine) = self.core.contexts.get(context) {
                let previous = store::read_synced(&engine.data_dir);
                store::write_synced(
                    &engine.data_dir,
                    &store::synced_after(&previous, given, report),
                );
            }
        }
        if context == DEFAULT_CONTEXT {
            self.core.extension_problems = report.refused.iter().cloned().collect();
        }
        // A plan left while the engine was busy with this one has its turn.
        self.carry_out_extension_plans();
    }
}
