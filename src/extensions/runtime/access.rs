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
    /// The host patterns it has, as written, and parsed.
    hosts: Vec<(String, MatchPattern)>,
    /// What its manifest asks for at install, and what it may ask for later
    /// (`optional_permissions`, `optional_host_permissions`).
    required_apis: BTreeSet<String>,
    required_hosts: Vec<MatchPattern>,
    optional_apis: BTreeSet<String>,
    optional_hosts: Vec<MatchPattern>,
    /// Sites the user gave it for now with `activeTab` (a tab's click on
    /// its button): the tabs, by number.
    active_tabs: BTreeSet<u64>,
    /// The user allowed it in private windows.
    pub private_allowed: bool,
}

/// What `permissions.request`, `contains` and `remove` name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    pub apis: Vec<String>,
    pub origins: Vec<String>,
}

impl Wanted {
    /// `{permissions: [...], origins: [...]}` as the page gives it.
    pub fn from_json(value: &serde_json::Value) -> Result<Wanted, String> {
        let list = |key: &str| -> Result<Vec<String>, String> {
            match value.get(key) {
                None | Some(serde_json::Value::Null) => Ok(Vec::new()),
                Some(serde_json::Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| format!("{key} must be strings"))
                    })
                    .collect(),
                Some(_) => Err(format!("{key} must be a list")),
            }
        };
        Ok(Wanted {
            apis: list("permissions")?,
            origins: list("origins")?,
        })
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"permissions": self.apis, "origins": self.origins})
    }

    pub fn is_empty(&self) -> bool {
        self.apis.is_empty() && self.origins.is_empty()
    }
}

fn parse_all(patterns: &[String]) -> Vec<MatchPattern> {
    patterns
        .iter()
        .filter_map(|pattern| MatchPattern::parse(pattern))
        .collect()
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
                .filter_map(|pattern| Some((pattern.clone(), MatchPattern::parse(pattern)?)))
                .collect(),
            required_apis: manifest.permissions.iter().cloned().collect(),
            required_hosts: parse_all(&manifest.hosts),
            optional_apis: manifest.optional_permissions.iter().cloned().collect(),
            optional_hosts: parse_all(&manifest.optional_hosts),
            active_tabs: BTreeSet::new(),
            private_allowed,
        }
    }

    /// Everything it has now: `permissions.getAll`.
    pub fn all(&self) -> Wanted {
        Wanted {
            apis: self.apis.iter().cloned().collect(),
            origins: self.hosts.iter().map(|(text, _)| text.clone()).collect(),
        }
    }

    fn granted_origin(&self, origin: &MatchPattern) -> bool {
        self.hosts.iter().any(|(_, have)| have.covers(origin))
    }

    /// `permissions.contains`: does it have all of `wanted`?
    pub fn contains(&self, wanted: &Wanted) -> bool {
        wanted.apis.iter().all(|api| self.apis.contains(api))
            && wanted.origins.iter().all(|origin| {
                MatchPattern::parse(origin).is_some_and(|origin| self.granted_origin(&origin))
            })
    }

    /// May it ask for `wanted` (`permissions.request`)? Only what its
    /// manifest names, as Chrome allows. Ok(true): it has it all already.
    pub fn may_request(&self, wanted: &Wanted) -> Result<bool, String> {
        const NOT_IN_MANIFEST: &str =
            "Only permissions specified in the manifest may be requested.";
        for api in &wanted.apis {
            if !self.optional_apis.contains(api) && !self.required_apis.contains(api) {
                return Err(NOT_IN_MANIFEST.into());
            }
        }
        for origin in &wanted.origins {
            let parsed = MatchPattern::parse(origin)
                .ok_or_else(|| format!("Invalid value for origin pattern {origin}"))?;
            let named = self
                .optional_hosts
                .iter()
                .chain(&self.required_hosts)
                .any(|named| named.covers(&parsed));
            if !named {
                return Err(NOT_IN_MANIFEST.into());
            }
        }
        Ok(self.contains(wanted))
    }

    /// The user gave it `wanted` (checked with `may_request`): what it did
    /// not have before, for `permissions.onAdded`.
    pub fn grant(&mut self, wanted: &Wanted) -> Wanted {
        let mut added = Wanted::default();
        for api in &wanted.apis {
            if self.apis.insert(api.clone()) {
                added.apis.push(api.clone());
            }
        }
        for origin in &wanted.origins {
            let Some(parsed) = MatchPattern::parse(origin) else {
                continue;
            };
            if !self.hosts.iter().any(|(text, _)| text == origin) {
                self.hosts.push((origin.clone(), parsed));
                added.origins.push(origin.clone());
            }
        }
        added
    }

    /// `permissions.remove`: only what it asked for later can go; what
    /// went, for `permissions.onRemoved`.
    pub fn remove(&mut self, wanted: &Wanted) -> Result<Wanted, String> {
        const REQUIRED: &str = "You cannot remove required permissions.";
        if wanted
            .apis
            .iter()
            .any(|api| self.required_apis.contains(api))
        {
            return Err(REQUIRED.into());
        }
        for origin in &wanted.origins {
            let parsed = MatchPattern::parse(origin)
                .ok_or_else(|| format!("Invalid value for origin pattern {origin}"))?;
            if self
                .required_hosts
                .iter()
                .any(|required| required.covers(&parsed))
            {
                return Err(REQUIRED.into());
            }
        }
        let mut removed = Wanted::default();
        for api in &wanted.apis {
            if self.apis.remove(api) {
                removed.apis.push(api.clone());
            }
        }
        for origin in &wanted.origins {
            let before = self.hosts.len();
            self.hosts.retain(|(text, _)| text != origin);
            if self.hosts.len() != before {
                removed.origins.push(origin.clone());
            }
        }
        Ok(removed)
    }

    /// What it was given beyond its manifest's install-time permissions, to
    /// keep between runs of the browser.
    pub fn optional_granted(&self) -> Wanted {
        Wanted {
            apis: self
                .apis
                .iter()
                .filter(|api| !self.required_apis.contains(*api))
                .cloned()
                .collect(),
            origins: self
                .hosts
                .iter()
                .filter(|(_, pattern)| !self.required_hosts.iter().any(|r| r.covers(pattern)))
                .map(|(text, _)| text.clone())
                .collect(),
        }
    }

    /// Does it have this API permission (`storage`, `tabs`...)?
    pub fn has(&self, api: &str) -> bool {
        self.apis.contains(api)
    }

    /// May it read and script a page at `address` (in tab `tab`)? Its host
    /// permissions, or the tab the user gave it with `activeTab`.
    pub fn may_access(&self, address: &str, tab: Option<u64>) -> bool {
        // The browser's own pages are no extension's, whatever it was
        // given: on Servo they are at https addresses of their own
        // (`navigation::internal`), which `<all_urls>` would match.
        if crate::navigation::internal::targets_reserved_origin(address)
            || address
                .get(..9)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("velocity:"))
        {
            return false;
        }
        if tab.is_some_and(|tab| self.has("activeTab") && self.active_tabs.contains(&tab)) {
            return true;
        }
        let Ok(address) = url::Url::parse(address) else {
            return false;
        };
        self.hosts
            .iter()
            .any(|(_, pattern)| pattern.matches(&address))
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
    fn the_browser_s_own_pages_are_no_extension_s() {
        let all = manifest(
            r#"{"manifest_version":3,"name":"All","version":"1","permissions":["activeTab"],
                "host_permissions":["<all_urls>"]}"#,
        );
        let mut access = Access::of(&all, None, false);
        access.grant_active_tab(1);
        assert!(access.may_access("https://example.com/", None));
        for page in [
            "https://velocity-internal.localhost/settings",
            "https://velocity-ui.localhost/chrome.html",
            "velocity://settings",
        ] {
            assert!(!access.may_access(page, None), "{page}");
            assert!(!access.may_access(page, Some(1)), "{page} with activeTab");
        }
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
    fn the_browser_s_own_pages_are_never_an_extension_s() {
        let all = manifest(
            r#"{"manifest_version":3,"name":"All","version":"1","permissions":["activeTab"],
                "host_permissions":["<all_urls>"]}"#,
        );
        let mut access = Access::of(&all, None, false);
        for page in [
            "https://velocity-internal.localhost/pages/error.html?code=x",
            "velocity-internal://localhost/pages/settings.html",
        ] {
            assert!(!access.may_access(page, Some(1)), "{page}");
            access.grant_active_tab(1);
            assert!(!access.may_access(page, Some(1)), "{page}");
        }
        assert!(access.may_access("https://example.com/", None));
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

    /// Shaped as an extension that is switched on for a site by the user:
    /// the site and `scripting` are optional.
    const OPT_IN: &str = r#"{"manifest_version":3,"name":"O","version":"1",
        "permissions":["storage","activeTab"],"optional_permissions":["scripting"],
        "optional_host_permissions":["*://www.youtube.com/*","*://*.rutube.ru/*"],
        "content_scripts":[{"matches":["*://*.vk.com/*"],"js":["c.js"]}]}"#;

    fn wanted(apis: &[&str], origins: &[&str]) -> Wanted {
        Wanted {
            apis: apis.iter().map(|s| s.to_string()).collect(),
            origins: origins.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn optional_permissions_are_asked_for_granted_and_taken_back() {
        let mut access = Access::of(&manifest(OPT_IN), None, false);
        let youtube = wanted(&["scripting"], &["*://www.youtube.com/*"]);
        assert!(!access.contains(&youtube));
        assert_eq!(access.may_request(&youtube), Ok(false));
        assert!(access
            .may_request(&wanted(&["tabs"], &[]))
            .unwrap_err()
            .contains("manifest"));
        assert!(access
            .may_request(&wanted(&[], &["*://example.com/*"]))
            .is_err());
        // Narrower than what the manifest names is fine.
        assert_eq!(
            access.may_request(&wanted(&[], &["https://rutube.ru/video/*"])),
            Ok(false)
        );

        assert_eq!(access.grant(&youtube), youtube);
        assert!(access.contains(&youtube));
        assert!(access.may_access("https://www.youtube.com/watch?v=1", None));
        assert_eq!(access.may_request(&youtube), Ok(true));
        assert_eq!(access.grant(&youtube), Wanted::default());
        assert_eq!(access.optional_granted(), youtube);

        assert!(access.remove(&wanted(&["storage"], &[])).is_err());
        assert!(access.remove(&wanted(&[], &["*://*.vk.com/*"])).is_err());
        assert_eq!(access.remove(&youtube), Ok(youtube.clone()));
        assert!(!access.contains(&youtube));
        assert!(!access.may_access("https://www.youtube.com/watch?v=1", None));
        assert_eq!(access.optional_granted(), Wanted::default());
        assert!(access.all().apis.contains(&"storage".to_string()));

        assert_eq!(
            Wanted::from_json(&serde_json::json!({"permissions": ["scripting"]})),
            Ok(wanted(&["scripting"], &[]))
        );
        assert!(Wanted::from_json(&serde_json::json!({"origins": "x"})).is_err());
    }
}
