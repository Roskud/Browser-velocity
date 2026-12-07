//! What an engine has to do to have the extensions it should: worked out
//! from what it lists, the same way for every engine.

use super::store::Wanted;

/// An extension as an engine lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub enabled: bool,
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
    let mut steps = Steps::default();
    for listed in listed {
        if wanted.iter().any(|wanted| wanted.id == listed.id) {
            continue;
        }
        if given_before.contains(&listed.id) {
            steps.remove.push(listed.id.clone());
        } else {
            steps.engines_own.push(listed.id.clone());
        }
    }
    for wanted in wanted {
        let existing = listed
            .iter()
            .find(|listed| listed.id == wanted.id)
            .filter(|_| !renew.contains(&wanted.id));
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
        }
    }

    fn listed(id: &str, enabled: bool) -> Listed {
        Listed {
            id: id.into(),
            enabled,
        }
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
