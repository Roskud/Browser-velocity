//! What an extension may do, from its manifest and the user's choices:
//! which APIs it has, which pages it may read and script, whether it runs
//! in private windows - the questions the rest of the runtime asks before
//! it answers a call.

use std::collections::BTreeSet;

use super::patterns::MatchPattern;
use crate::extensions::manifest::Manifest;

/// One extension's access.
#[derive(Debug, Clone, Default)]
pub struct Access {
    apis: BTreeSet<String>,
    hosts: Vec<MatchPattern>,
    /// Sites the user gave it for now with `activeTab` (a tab's click on
    /// its button): the tabs, by number.
    active_tabs: BTreeSet<u64>,
    /// The user allowed it in private windows.
    pub private_allowed: bool,
}

impl Access {
    /// The access its manifest asks for and the user granted (`granted_hosts`:
    /// the host patterns the user left it; the manifest's when None).
    pub fn of(
        manifest: &Manifest,
        granted_hosts: Option<&[String]>,
        private_allowed: bool,
    ) -> Access {
        let hosts = granted_hosts.unwrap_or(&manifest.hosts);
        Access {
            apis: manifest.permissions.iter().cloned().collect(),
            hosts: hosts
                .iter()
                .filter_map(|pattern| MatchPattern::parse(pattern))
                .collect(),
            active_tabs: BTreeSet::new(),
            private_allowed,
        }
    }

    /// Does it have this API permission (`storage`, `tabs`...)?
    pub fn has(&self, api: &str) -> bool {
        self.apis.contains(api)
    }

    /// May it read and script a page at `address` (in tab `tab`)? Its host
    /// permissions, or the tab the user gave it with `activeTab`.
    pub fn may_access(&self, address: &str, tab: Option<u64>) -> bool {
        if tab.is_some_and(|tab| self.has("activeTab") && self.active_tabs.contains(&tab)) {
            return true;
        }
        let Ok(address) = url::Url::parse(address) else {
            return false;
        };
        self.hosts.iter().any(|pattern| pattern.matches(&address))
    }

    /// May it see a tab's address and title? With `tabs`, any tab's;
    /// otherwise those of the pages it may access.
    pub fn may_see_url(&self, address: &str, tab: Option<u64>) -> bool {
        self.has("tabs") || self.may_access(address, tab)
    }

    /// The user clicked its button (or used its shortcut) in tab `tab`:
    /// with `activeTab`, it has that tab until it navigates elsewhere.
    pub fn grant_active_tab(&mut self, tab: u64) {
        if self.has("activeTab") {
            self.active_tabs.insert(tab);
        }
    }

    /// The tab went to another site or closed: what `activeTab` gave goes.
    pub fn revoke_active_tab(&mut self, tab: u64) {
        self.active_tabs.remove(&tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Manifest {
        Manifest::parse(json.as_bytes()).unwrap()
    }

    #[test]
    fn host_permissions_and_tabs_decide_what_it_sees() {
        let switch = manifest(
            r#"{"manifest_version":3,"name":"Switch","version":"1","permissions":["storage"],
                "host_permissions":["https://*.youtube.com/*"]}"#,
        );
        let access = Access::of(&switch, None, false);
        assert!(access.has("storage"));
        assert!(!access.has("tabs"));
        assert!(access.may_access("https://www.youtube.com/watch?v=1", None));
        assert!(!access.may_access("https://example.com/", None));
        assert!(access.may_see_url("https://www.youtube.com/", Some(1)));
        assert!(!access.may_see_url("https://example.com/", Some(1)));
        // The user took the site away: only what is left counts.
        let narrowed = Access::of(&switch, Some(&[]), false);
        assert!(!narrowed.may_access("https://www.youtube.com/", None));

        let tabs =
            manifest(r#"{"manifest_version":3,"name":"T","version":"1","permissions":["tabs"]}"#);
        let access = Access::of(&tabs, None, false);
        assert!(access.may_see_url("https://example.com/", None));
        assert!(!access.may_access("https://example.com/", None));
    }

    #[test]
    fn active_tab_gives_the_clicked_tab_until_it_goes() {
        let manifest = manifest(
            r#"{"manifest_version":3,"name":"A","version":"1","permissions":["activeTab"]}"#,
        );
        let mut access = Access::of(&manifest, None, false);
        assert!(!access.may_access("https://example.com/", Some(4)));
        access.grant_active_tab(4);
        assert!(access.may_access("https://example.com/", Some(4)));
        assert!(!access.may_access("https://example.com/", Some(5)));
        access.revoke_active_tab(4);
        assert!(!access.may_access("https://example.com/", Some(4)));
        // Without the permission a click gives nothing.
        let plain = manifest_without_active();
        let mut access = Access::of(&plain, None, false);
        access.grant_active_tab(4);
        assert!(!access.may_access("https://example.com/", Some(4)));
    }

    fn manifest_without_active() -> Manifest {
        manifest(r#"{"manifest_version":3,"name":"P","version":"1"}"#)
    }
}
