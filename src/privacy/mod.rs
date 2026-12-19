//! Privacy: site permissions, content blocking, browsing data, diagnostics.

pub mod cosmetic;
pub mod filter;
pub mod lists;
pub mod netrules;
pub mod permissions;
pub mod plan;
pub mod surrogate;

#[cfg(shell)]
pub mod commands;

use std::{
    cell::RefCell,
    collections::{HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
};

use filter::{FilterSet, RequestKind};

/// The script that takes YouTube's ads out of what its player plays (see
/// `youtube.js`): given to a tab's documents while blocking is on and
/// YouTube is not excepted.
pub const YOUTUBE_SCRIPT: &str = include_str!("youtube.js");
/// The script that takes Rutube's ads out of what its player plays (see
/// `rutube.js`): given to a tab's documents while blocking is on and
/// Rutube is not excepted.
pub const RUTUBE_SCRIPT: &str = include_str!("rutube.js");

/// Database key (in `settings`) of the user's own filter rules.
pub const CUSTOM_RULES_KEY: &str = "privacy.custom_rules";
/// `site_settings` key marking a site where blocking is switched off.
pub const SITE_PROTECTION_KEY: &str = "protection";

/// The content filter as the web views see it: shared, read on every
/// request to a listed host, replaced as a whole when rules change.
pub struct FilterShared {
    rules: RwLock<FilterRules>,
    enabled: AtomicBool,
    /// Hosts (and their subdomains) where the user switched blocking off.
    sites_off: RwLock<HashSet<String>>,
}

struct FilterRules {
    set: Arc<FilterSet>,
    revision: u64,
}

impl std::fmt::Debug for FilterShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilterShared")
            .field("enabled", &self.is_enabled())
            .field("rules", &self.current().len())
            .finish()
    }
}

impl Default for FilterShared {
    fn default() -> Self {
        FilterShared {
            rules: RwLock::new(FilterRules {
                set: Arc::new(FilterSet::builtin()),
                revision: 0,
            }),
            enabled: AtomicBool::new(true),
            sites_off: RwLock::new(HashSet::new()),
        }
    }
}

fn within_site(host: &str, site: &str) -> bool {
    host == site
        || host
            .strip_suffix(site)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn player_for(host: &str) -> Option<&'static str> {
    if within_site(host, "youtube.com") || within_site(host, "youtube-nocookie.com") {
        Some(YOUTUBE_SCRIPT)
    } else if within_site(host, "rutube.ru") {
        Some(RUTUBE_SCRIPT)
    } else {
        None
    }
}

/// Avoid modifying third-party embeds on sites with independent shield settings.
pub fn player_script(url: &str, top: Option<&str>, exceptions: &[String]) -> Option<&'static str> {
    let page = url::Url::parse(url).ok()?;
    if !matches!(page.scheme(), "http" | "https") {
        return None;
    }
    let host = page.host_str()?;
    let script = player_for(host)?;
    if exceptions.iter().any(|site| within_site(host, site)) {
        return None;
    }
    if let Some(top) = top {
        let parent = url::Url::parse(top).ok()?;
        if parent.origin() != page.origin() {
            return None;
        }
    }
    Some(script)
}

impl FilterShared {
    /// Only disclose exceptions relevant to the two player scripts to the renderer.
    pub fn player_exceptions(&self) -> Option<Vec<String>> {
        if !self.is_enabled() {
            return None;
        }
        let sites = self.sites_off.read().ok()?;
        Some(
            sites
                .iter()
                .filter(|host| player_for(host).is_some())
                .cloned()
                .collect(),
        )
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Rebuilds the filter from the built-in list plus the user's rules.
    pub fn set_custom_rules(&self, rules: &str) -> filter::ListStats {
        let mut set = FilterSet::builtin();
        let stats = set.add_list(rules);
        if let Ok(mut slot) = self.rules.write() {
            slot.revision = slot.revision.wrapping_add(1);
            slot.set = Arc::new(set);
        }
        stats
    }

    /// Marks the snapshot about to be compiled off the window's thread.
    pub fn begin_rebuild(&self) -> u64 {
        let mut slot = self.rules.write().unwrap_or_else(|err| err.into_inner());
        slot.revision = slot.revision.wrapping_add(1);
        slot.revision
    }

    pub fn is_latest_rebuild(&self, revision: u64) -> bool {
        self.rules
            .read()
            .is_ok_and(|slot| slot.revision == revision)
    }

    /// A slow rebuild must not replace a more recent filter configuration.
    pub fn install_rebuild(&self, revision: u64, set: FilterSet) -> bool {
        let Ok(mut slot) = self.rules.write() else {
            return false;
        };
        if slot.revision != revision {
            return false;
        }
        let previous = std::mem::replace(&mut slot.set, Arc::new(set));
        drop(slot);
        drop(previous);
        true
    }

    pub fn current(&self) -> Arc<FilterSet> {
        self.rules
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .set
            .clone()
    }

    pub fn set_sites_off(&self, hosts: impl IntoIterator<Item = String>) {
        if let Ok(mut sites) = self.sites_off.write() {
            *sites = hosts.into_iter().collect();
        }
    }

    pub fn set_site_protection(&self, host: &str, protect: bool) {
        if let Ok(mut sites) = self.sites_off.write() {
            if protect {
                sites.remove(host);
            } else {
                sites.insert(host.to_string());
            }
        }
    }

    /// Is blocking active for pages of `page_host`?
    pub fn protects(&self, page_host: &str) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let Ok(sites) = self.sites_off.read() else {
            return true;
        };
        if sites.is_empty() {
            return true;
        }
        // As with the filter's own lookups: a suffix longer than any host
        // (and so than any entry) is skipped, not hashed.
        let mut candidate = page_host;
        loop {
            if candidate.len() <= 253 && sites.contains(candidate) {
                return false;
            }
            match candidate.split_once('.') {
                Some((_, parent)) if parent.contains('.') => candidate = parent,
                _ => return true,
            }
        }
    }

    /// Should this request be blocked?
    pub fn blocks(&self, request_host: &str, page_host: &str, kind: RequestKind) -> bool {
        self.protects(page_host) && self.current().should_block(request_host, page_host, kind)
    }
}

/// Does a cookie stored for `cookie_domain` belong to the site at `host`?
///
/// True for cookies the host itself receives (its own and those set for a
/// parent domain) and for cookies of its subdomains. The engine refuses
/// cookies for public suffixes when they are set, so a parent-domain match
/// cannot reach an unrelated site.
pub fn cookie_belongs_to_site(cookie_domain: &str, host: &str) -> bool {
    let domain = cookie_domain
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() || host.is_empty() {
        return false;
    }
    domain == host || host.ends_with(&format!(".{domain}")) || domain.ends_with(&format!(".{host}"))
}

/// Addresses the child frames of one view have recently started navigating
/// to.
///
/// The engine reports a frame's document request and the page's own in the
/// same way. A document request is filtered only when it is found here;
/// anything else is taken for the page the user is opening and is never
/// blocked. A frame that is missed loads; a page the user asked for is not
/// replaced by an error.
#[derive(Default)]
pub struct FrameNavigations(RefCell<VecDeque<String>>);

impl FrameNavigations {
    /// How many navigations are remembered.
    pub const KEPT: usize = 128;

    fn key(url: &str) -> &str {
        url.split_once('#').map_or(url, |(before, _)| before)
    }

    /// A child frame is about to navigate to `url`.
    pub fn note(&self, url: &str) {
        let mut recent = self.0.borrow_mut();
        if recent.len() >= Self::KEPT {
            recent.pop_front();
        }
        recent.push_back(Self::key(url).to_string());
    }

    /// Is a document request for `url` known to come from a child frame?
    pub fn contains(&self, url: &str) -> bool {
        let url = Self::key(url);
        self.0.borrow().iter().any(|recent| recent == url)
    }

    /// The main frame is navigating: frames of the page being left no longer
    /// matter, and an address one of them used must not make the new page
    /// look like a frame.
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

#[test]
fn player_scripts_use_the_document_site_and_only_relevant_exceptions() {
    let filter = FilterShared::default();
    filter.set_enabled(true);
    filter.set_site_protection("m.youtube.com", false);
    filter.set_site_protection("bank.example", false);
    let sites = filter.player_exceptions().unwrap();
    assert_eq!(sites, ["m.youtube.com"]);
    let script = |url| player_script(url, None, &sites);
    assert!(script("https://m.youtube.com/").is_none());
    assert!(script("https://sub.m.youtube.com/").is_none());
    assert!(script("https://notyoutube.com/").is_none());
    assert!(script("https://www.youtube.com/").is_some());
    assert!(script("https://youtube-nocookie.com/").is_some());
    assert!(script("https://rutube.ru/").is_some());
    assert!(player_script("https://rutube.ru/", Some("https://bank.example"), &sites).is_none());
    filter.set_enabled(false);
    assert!(filter.player_exceptions().is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUB: RequestKind = RequestKind::Subresource;

    #[test]
    fn a_slow_list_rebuild_cannot_replace_newer_custom_rules() {
        let filter = FilterShared::default();
        let revision = filter.begin_rebuild();
        let mut old = FilterSet::builtin();
        old.add_list("||old-filter.example^");

        filter.set_custom_rules("||new-filter.example^");
        assert!(!filter.install_rebuild(revision, old));

        assert!(filter.current().is_listed("new-filter.example"));
        assert!(!filter.current().is_listed("old-filter.example"));
    }

    #[test]
    fn frame_navigations_are_matched_without_fragments_and_bounded() {
        let frames = FrameNavigations::default();
        assert!(!frames.contains("https://ads.example/frame"));
        frames.note("https://ads.example/frame#slot-1");
        assert!(frames.contains("https://ads.example/frame"));
        assert!(frames.contains("https://ads.example/frame#other"));
        assert!(!frames.contains("https://ads.example/frame?x=1"));
        // A new main-frame navigation forgets them.
        frames.clear();
        assert!(!frames.contains("https://ads.example/frame"));
        // Old entries make room for new ones.
        for n in 0..=FrameNavigations::KEPT {
            frames.note(&format!("https://ads.example/{n}"));
        }
        assert!(!frames.contains("https://ads.example/0"));
        assert!(frames.contains("https://ads.example/1"));
        assert!(frames.contains(&format!("https://ads.example/{}", FrameNavigations::KEPT)));
    }

    #[test]
    fn site_cookies_are_those_the_host_receives_and_those_of_its_subdomains() {
        // Its own, with or without the leading dot.
        assert!(cookie_belongs_to_site(
            "mail.example.com",
            "mail.example.com"
        ));
        assert!(cookie_belongs_to_site(
            ".Mail.Example.com",
            "mail.example.com"
        ));
        // Set for a parent domain, so sent to this host.
        assert!(cookie_belongs_to_site(".example.com", "mail.example.com"));
        // Of a subdomain.
        assert!(cookie_belongs_to_site(
            "eu.mail.example.com",
            "mail.example.com"
        ));
        // A sibling, or a look-alike, is another site.
        assert!(!cookie_belongs_to_site(
            "docs.example.com",
            "mail.example.com"
        ));
        assert!(!cookie_belongs_to_site("notexample.com", "example.com"));
        assert!(!cookie_belongs_to_site(
            "example.com.evil.test",
            "example.com"
        ));
        assert!(!cookie_belongs_to_site("", "example.com"));
        assert!(!cookie_belongs_to_site("example.com", ""));
    }

    /// The hosts the browser's self-test lists on a real engine.
    #[test]
    fn local_test_hosts_can_be_listed() {
        let shared = FilterShared::default();
        let stats = shared.set_custom_rules("tracker.localhost\nlate.localhost");
        assert_eq!(stats.blocked, 2);
        assert!(shared.blocks("tracker.localhost", "127.0.0.1", SUB));
        assert!(shared.blocks("late.localhost", "127.0.0.1", SUB));
        assert!(!shared.blocks("allowed.localhost", "127.0.0.1", SUB));
        // The listed host itself can always be opened as a page.
        assert!(!shared.blocks("tracker.localhost", "127.0.0.1", RequestKind::MainFrame));
        // And is first party to itself.
        assert!(!shared.blocks("tracker.localhost", "tracker.localhost", SUB));
    }

    #[test]
    fn switching_protection_per_site_and_globally() {
        let shared = FilterShared::default();
        assert!(shared.blocks("doubleclick.net", "news.example", SUB));
        // Off for one site (and its subdomains) only.
        shared.set_site_protection("news.example", false);
        assert!(!shared.blocks("doubleclick.net", "news.example", SUB));
        assert!(!shared.blocks("doubleclick.net", "m.news.example", SUB));
        assert!(shared.blocks("doubleclick.net", "other.example", SUB));
        shared.set_site_protection("news.example", true);
        assert!(shared.blocks("doubleclick.net", "news.example", SUB));
        // Off everywhere.
        shared.set_enabled(false);
        assert!(!shared.blocks("doubleclick.net", "other.example", SUB));
    }

    #[test]
    fn custom_rules_extend_and_override_the_builtin_list() {
        let shared = FilterShared::default();
        assert!(!shared.blocks("ads.mine.example", "page.test", SUB));
        let stats = shared.set_custom_rules("ads.mine.example\n@@||doubleclick.net^\n");
        assert_eq!((stats.blocked, stats.allowed), (1, 1));
        assert!(shared.blocks("ads.mine.example", "page.test", SUB));
        assert!(!shared.blocks("doubleclick.net", "page.test", SUB));
        // Replacing the rules drops the previous ones.
        shared.set_custom_rules("");
        assert!(!shared.blocks("ads.mine.example", "page.test", SUB));
        assert!(shared.blocks("doubleclick.net", "page.test", SUB));
    }
}
