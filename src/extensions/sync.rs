//! What an engine has to do to have the extensions it should: worked out
//! from what it lists, the same way for every engine.

use super::store::Wanted;

/// An extension as an engine lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub enabled: bool,
    /// The sites it runs on, if the engine can limit them (it asks for
    /// sites in its manifest): `None` for all of them, or these hosts.
    /// `Unlimited` for an extension the engine cannot limit.
    pub sites: Sites,
}

/// Sentinel entry stored in `Wanted::sites` to represent `ON_CLICK` host
/// access while preserving the `Option<Vec<String>>` wire/storage shape.
/// Valid hostnames from `store::site_host` always contain `.`, so this never
/// collides with a real site.
pub const ON_CLICK_MARKER: &str = "on_click";

/// Desired site-access mode derived from `Wanted::sites`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SitePolicy {
    All,
    OnClick,
    Only(Vec<String>),
}

impl SitePolicy {
    pub fn from_wanted(wanted: Option<&[String]>) -> SitePolicy {
        match wanted {
            None => SitePolicy::All,
            Some([single]) if single == ON_CLICK_MARKER => SitePolicy::OnClick,
            Some(hosts) => SitePolicy::Only(hosts.to_vec()),
        }
    }

    pub fn into_wanted(self) -> Option<Vec<String>> {
        match self {
            SitePolicy::All => None,
            SitePolicy::OnClick => Some(vec![ON_CLICK_MARKER.to_string()]),
            SitePolicy::Only(hosts) => Some(hosts),
        }
    }
}

/// What an engine says of an extension's sites.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Sites {
    /// It asks for no sites, or the engine cannot limit them.
    #[default]
    Unlimited,
    /// Every site it asks for.
    All,
    /// Only when the user clicks the extension on the site.
    OnClick,
    /// Only these hosts.
    Only(Vec<String>),
}

impl Sites {
    /// Whether it is as `wanted` says (`None`: every site).
    fn is(&self, wanted: Option<&[String]>) -> bool {
        match (self, SitePolicy::from_wanted(wanted)) {
            (Sites::Unlimited, _) | (Sites::All, SitePolicy::All) => true,
            (Sites::OnClick, SitePolicy::OnClick) => true,
            (Sites::Only(have), SitePolicy::Only(mut wanted)) => {
                let mut have = have.clone();
                have.sort();
                wanted.sort();
                have == wanted
            }
            _ => false,
        }
    }
}

/// What an engine is to do, in this order: take away, install, turn on or
/// off. What needs nothing is `present` already.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Steps {
    /// Given by the browser before and not wanted any more.
    pub remove: Vec<String>,
    /// Not there, or there with files that are new.
    pub install: Vec<Wanted>,
    /// There, but turned the other way.
    pub set_enabled: Vec<(String, bool)>,
    /// Limited to other sites than wanted (`None`: every site).
    pub set_sites: Vec<(String, Option<Vec<String>>)>,
    /// There as wanted.
    pub present: Vec<(String, bool)>,
    /// Listed by the engine but never given by the browser: its own, left as
    /// they are.
    pub engines_own: Vec<String>,
}

/// The steps for an engine that lists `listed`, to have `wanted`. `renew`
/// are installed again although they are there (their files are new);
/// `given_before` are the only extensions the browser may take away.
pub fn steps(
    listed: &[Listed],
    wanted: &[Wanted],
    renew: &[String],
    given_before: &[String],
) -> Steps {
    use std::collections::{HashMap, HashSet};
    let wanted_ids: HashSet<&str> = wanted.iter().map(|w| w.id.as_str()).collect();
    let given_ids: HashSet<&str> = given_before.iter().map(String::as_str).collect();
    let renew_ids: HashSet<&str> = renew.iter().map(String::as_str).collect();
    let listed_by_id: HashMap<&str, &Listed> =
        listed.iter().map(|item| (item.id.as_str(), item)).collect();
    let mut steps = Steps::default();
    for listed in listed {
        if wanted_ids.contains(listed.id.as_str()) {
            continue;
        }
        if given_ids.contains(listed.id.as_str()) {
            steps.remove.push(listed.id.clone());
        } else {
            steps.engines_own.push(listed.id.clone());
        }
    }
    for wanted in wanted {
        let existing = listed_by_id
            .get(wanted.id.as_str())
            .copied()
            .filter(|_| !renew_ids.contains(wanted.id.as_str()));
        if let Some(listed) = existing {
            if !listed.sites.is(wanted.sites.as_deref()) {
                steps
                    .set_sites
                    .push((listed.id.clone(), wanted.sites.clone()));
            }
        }
        match existing {
            Some(listed) if listed.enabled == wanted.enabled => {
                steps.present.push((listed.id.clone(), listed.enabled))
            }
            Some(listed) => steps.set_enabled.push((listed.id.clone(), wanted.enabled)),
            None => steps.install.push(wanted.clone()),
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn wanted(id: &str, enabled: bool) -> Wanted {
        Wanted {
            id: id.into(),
            directory: "1.0_0".into(),
            path: PathBuf::from(format!("/x/{id}")),
            enabled,
            options_page: None,
            popup_page: None,
            sites: None,
        }
    }

    fn listed(id: &str, enabled: bool) -> Listed {
        Listed {
            id: id.into(),
            enabled,
            sites: Sites::All,
        }
    }

    #[test]
    fn sites_are_set_only_where_the_engine_has_others() {
        let mut only = wanted("a", true);
        only.sites = Some(vec!["b.example".into(), "a.example".into()]);
        let mut there = listed("a", true);
        there.sites = Sites::Only(vec!["a.example".into(), "b.example".into()]);
        assert!(steps(&[there.clone()], &[only.clone()], &[], &[])
            .set_sites
            .is_empty());
        let all = listed("a", true);
        assert_eq!(
            steps(&[all], &[only.clone()], &[], &[]).set_sites,
            vec![("a".to_string(), only.sites.clone())]
        );
        // Back to every site.
        assert_eq!(
            steps(&[there], &[wanted("a", true)], &[], &[]).set_sites,
            vec![("a".to_string(), None)]
        );
        // An extension the engine cannot limit is left as it is.
        let mut unlimited = listed("a", true);
        unlimited.sites = Sites::Unlimited;
        assert!(steps(&[unlimited], &[only], &[], &[]).set_sites.is_empty());
    }

    #[test]
    fn on_click_mode_is_distinct_from_all_and_specific_sites() {
        let mut want_click = wanted("a", true);
        want_click.sites = SitePolicy::OnClick.into_wanted();

        let mut at_click = listed("a", true);
        at_click.sites = Sites::OnClick;
        assert!(steps(&[at_click.clone()], &[want_click.clone()], &[], &[])
            .set_sites
            .is_empty());

        // Switching from All -> OnClick and OnClick -> All.
        let at_all = listed("a", true);
        assert_eq!(
            steps(&[at_all], &[want_click.clone()], &[], &[]).set_sites,
            vec![("a".to_string(), Some(vec![ON_CLICK_MARKER.to_string()]))]
        );
        assert_eq!(
            steps(&[at_click.clone()], &[wanted("a", true)], &[], &[]).set_sites,
            vec![("a".to_string(), None)]
        );

        // OnClick must not falsely match specific-sites (even an empty list).
        let mut want_empty_only = wanted("a", true);
        want_empty_only.sites = Some(vec![]);
        assert_eq!(
            steps(&[at_click], &[want_empty_only], &[], &[]).set_sites,
            vec![("a".to_string(), Some(vec![]))]
        );
    }

    #[test]
    fn nothing_listed_installs_all_that_is_wanted() {
        let steps = steps(&[], &[wanted("a", true), wanted("b", false)], &[], &[]);
        assert_eq!(steps.install.len(), 2);
        assert!(steps.remove.is_empty() && steps.present.is_empty());
    }

    #[test]
    fn what_is_there_is_turned_on_or_off_as_wanted_or_left() {
        let steps = steps(
            &[listed("a", true), listed("b", true)],
            &[wanted("a", true), wanted("b", false)],
            &[],
            &["a".into(), "b".into()],
        );
        assert_eq!(steps.present, vec![("a".into(), true)]);
        assert_eq!(steps.set_enabled, vec![("b".into(), false)]);
        assert!(steps.install.is_empty());
    }

    #[test]
    fn only_what_the_browser_gave_is_taken_away() {
        let steps = steps(
            &[listed("old", true), listed("engines", true)],
            &[],
            &[],
            &["old".into()],
        );
        assert_eq!(steps.remove, vec!["old".to_string()]);
        assert_eq!(steps.engines_own, vec!["engines".to_string()]);
    }

    #[test]
    fn new_files_are_installed_again_over_what_is_there() {
        let steps = steps(
            &[listed("a", true)],
            &[wanted("a", true)],
            &["a".into()],
            &["a".into()],
        );
        assert_eq!(steps.install.len(), 1);
        assert!(steps.present.is_empty() && steps.remove.is_empty());
    }
}
