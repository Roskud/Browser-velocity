//! Content blocking: which requests of a page are not made at all.
//!
//! The filter is host based. A request is blocked when
//!
//! * it is a subresource (the page itself is never blocked - the user asked
//!   for it),
//! * it goes to a *different site* than the page (a tracker is third party
//!   by definition; a site's requests to itself are its own business), and
//! * its host, or a parent domain of it, is on the block list and not on the
//!   allow list.
//!
//! That is deliberately simpler than a full Adblock-syntax engine: it is
//! predictable, costs a hash lookup per request, and cannot break pages with
//! cosmetic rules. Lists in hosts format, plain domain lists and the
//! `||domain^` subset of Adblock syntax can be loaded on top of the built-in
//! list.

use std::collections::HashSet;

use crate::proxy::rules::site_key;

/// Hosts known for cross-site tracking and advertising, with all their
/// subdomains. A short, hand-maintained list of the most widespread ones; the
/// user can add full lists.
pub const BUILTIN_BLOCKLIST: &[&str] = &[
    // Analytics and tag managers
    "google-analytics.com",
    "googletagmanager.com",
    "googletagservices.com",
    "analytics.google.com",
    "ssl.google-analytics.com",
    "stats.g.doubleclick.net",
    "hotjar.com",
    "hotjar.io",
    "mixpanel.com",
    "segment.io",
    "segment.com",
    "amplitude.com",
    "fullstory.com",
    "mouseflow.com",
    "crazyegg.com",
    "luckyorange.com",
    "clarity.ms",
    "newrelic.com",
    "nr-data.net",
    "scorecardresearch.com",
    "quantserve.com",
    "quantcount.com",
    "chartbeat.com",
    "chartbeat.net",
    "statcounter.com",
    "matomo.cloud",
    "mc.yandex.ru",
    "mc.yandex.com",
    "metrika.yandex.ru",
    "top-fwz1.mail.ru",
    "counter.yadro.ru",
    "tns-counter.ru",
    "liveinternet.ru",
    "branch.io",
    "app-measurement.com",
    "adjust.com",
    "appsflyer.com",
    "kochava.com",
    "optimizely.com",
    "bugsnag.com",
    // Advertising networks and exchanges
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "adservice.google.com",
    "pagead2.googlesyndication.com",
    "adnxs.com",
    "adsrvr.org",
    "adform.net",
    "adroll.com",
    "advertising.com",
    "amazon-adsystem.com",
    "criteo.com",
    "criteo.net",
    "casalemedia.com",
    "openx.net",
    "pubmatic.com",
    "rubiconproject.com",
    "taboola.com",
    "outbrain.com",
    "moatads.com",
    "media.net",
    "smartadserver.com",
    "bidswitch.net",
    "yieldmo.com",
    "sharethrough.com",
    "teads.tv",
    "lijit.com",
    "contextweb.com",
    "indexww.com",
    "3lift.com",
    "rlcdn.com",
    "bluekai.com",
    "krxd.net",
    "demdex.net",
    "everesttech.net",
    "omtrdc.net",
    "2o7.net",
    "mathtag.com",
    "serving-sys.com",
    "zedo.com",
    "revcontent.com",
    "mgid.com",
    "popads.net",
    "propellerads.com",
    "adriver.ru",
    "an.yandex.ru",
    "yabs.yandex.ru",
    "ads.adfox.ru",
    "adfox.ru",
    "ad.mail.ru",
    "target.my.com",
    // Social widgets used for cross-site tracking
    "connect.facebook.net",
    "pixel.facebook.com",
    "an.facebook.com",
    "analytics.twitter.com",
    "ads-twitter.com",
    "static.ads-twitter.com",
    "ads.linkedin.com",
    "px.ads.linkedin.com",
    "snap.licdn.com",
    "analytics.tiktok.com",
    "ads.tiktok.com",
    "ct.pinterest.com",
    "bat.bing.com",
    "tr.snapchat.com",
    "sc-static.net",
    // Fingerprinting and session replay
    "fingerprintjs.com",
    "fpjs.io",
    "sessioncam.com",
    "inspectlet.com",
    "smartlook.com",
    "logrocket.io",
    "lr-ingest.io",
];

/// A compiled block list.
#[derive(Clone, Debug, Default)]
pub struct FilterSet {
    blocked: HashSet<String>,
    allowed: HashSet<String>,
}

/// What kind of request is being made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    /// The page shown in the tab.
    MainFrame,
    /// Anything the page loads: scripts, images, frames, fetches.
    Subresource,
}

/// Result of parsing a list.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ListStats {
    pub blocked: usize,
    pub allowed: usize,
    /// Lines that are not host rules (cosmetic rules, path rules, garbage).
    pub ignored: usize,
}

/// Upper bounds that keep a pasted list from exhausting memory.
pub const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_RULES: usize = 300_000;

fn valid_domain(text: &str) -> Option<String> {
    let domain = text.trim().trim_end_matches('.').to_ascii_lowercase();
    let ok = !domain.is_empty()
        && domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        // An address is not a domain rule.
        && domain.parse::<std::net::IpAddr>().is_err();
    ok.then_some(domain)
}

/// Parses one line of a list. `Some((domains, is_exception))` for a host
/// rule, `None` for anything else. Ordinary hosts(5) syntax allows several
/// names after one address (`0.0.0.0 host-one host-two host-three`), so more
/// than one domain can come back for a single line.
fn parse_line(line: &str) -> Option<(Vec<String>, bool)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('!') || line.starts_with('#') || line.starts_with('[') {
        return None;
    }
    // Adblock syntax: `||example.com^` blocks, `@@||example.com^` allows.
    let (body, exception) = match line.strip_prefix("@@") {
        Some(rest) => (rest, true),
        None => (line, false),
    };
    if let Some(rest) = body.strip_prefix("||") {
        // Options after `$` are accepted only when they do not narrow the
        // rule to something a host filter cannot express.
        let (pattern, options) = rest.split_once('$').unwrap_or((rest, ""));
        if !options.is_empty() && options != "third-party" && options != "3p" {
            return None;
        }
        let domain = pattern.strip_suffix('^').unwrap_or(pattern);
        if domain.contains(['/', '*', '^', '?', '=', ':']) {
            return None;
        }
        return valid_domain(domain).map(|domain| (vec![domain], exception));
    }
    if body.contains("##") || body.contains("#@#") || body.contains(['/', '*', '^', '$', '|']) {
        // Cosmetic and path rules.
        return None;
    }
    // Hosts format: `0.0.0.0 example.com` / `127.0.0.1 one.example two.example`.
    // `#` starts a comment that runs to the end of the line, whether or not
    // it is glued to the word before it - stripped before splitting into
    // words, so a comment's own words are never mistaken for more names.
    let body = body.split('#').next().unwrap_or(body);
    let mut fields = body.split_whitespace();
    let first = fields.next()?;
    let targets: Vec<&str> = if matches!(first, "0.0.0.0" | "127.0.0.1" | "::" | "::1") {
        fields.collect()
    } else {
        let rest: Vec<&str> = fields.collect();
        if rest.is_empty() {
            vec![first]
        } else {
            // Not an address followed by names, and more than one bare
            // word: not a rule this format recognizes.
            return None;
        }
    };
    let domains: Vec<String> = targets
        .into_iter()
        .filter(|target| {
            !matches!(
                *target,
                "localhost" | "localhost.localdomain" | "broadcasthost" | "local"
            )
        })
        .filter_map(valid_domain)
        .collect();
    (!domains.is_empty()).then_some((domains, exception))
}

impl FilterSet {
    /// The built-in list only.
    pub fn builtin() -> FilterSet {
        FilterSet {
            blocked: BUILTIN_BLOCKLIST.iter().map(|d| d.to_string()).collect(),
            allowed: HashSet::new(),
        }
    }

    /// Adds the rules of a list (hosts file, domain list, or the host subset
    /// of Adblock syntax).
    pub fn add_list(&mut self, text: &str) -> ListStats {
        let mut stats = ListStats::default();
        let cut = text.len().min(MAX_LIST_BYTES);
        // `cut` can land inside a multi-byte character of a huge pasted or
        // fetched list; move back to the nearest real character boundary
        // instead of slicing through one, which panics.
        let cut = (0..=cut)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        let text = &text[..cut];
        for line in text.lines() {
            match parse_line(line) {
                Some((domains, true)) => {
                    for domain in domains {
                        if self.allowed.len() >= MAX_RULES {
                            stats.ignored += 1;
                        } else if self.allowed.insert(domain) {
                            stats.allowed += 1;
                        }
                    }
                }
                Some((domains, false)) => {
                    for domain in domains {
                        if self.blocked.len() >= MAX_RULES {
                            stats.ignored += 1;
                        } else if self.blocked.insert(domain) {
                            stats.blocked += 1;
                        }
                    }
                }
                None => {
                    let trimmed = line.trim();
                    let comment = trimmed.is_empty()
                        || trimmed.starts_with('!')
                        || trimmed.starts_with('#')
                        || trimmed.starts_with('[');
                    if !comment {
                        stats.ignored += 1;
                    }
                }
            }
        }
        stats
    }

    pub fn len(&self) -> usize {
        self.blocked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocked.is_empty()
    }

    /// The blocked domains (for registering request filters).
    pub fn blocked_domains(&self) -> impl Iterator<Item = &str> {
        self.blocked.iter().map(String::as_str)
    }

    fn listed(set: &HashSet<String>, host: &str) -> bool {
        // The host itself, then each parent domain - bounded to
        // `MAX_LABELS` of them. No real rule has anywhere near that many
        // (the built-in list and any ordinary pasted one top out around
        // ten); without the bound, a request host with far more - nothing
        // stops one `fetch()` call from naming one, and `host_of` puts no
        // cap of its own on what it hands this - would cost this hash
        // lookup once per label tried, for a parent no rule could ever be
        // that many labels long to begin with.
        const MAX_LABELS: usize = 24;
        let mut candidate = host;
        for _ in 0..MAX_LABELS {
            if set.contains(candidate) {
                return true;
            }
            match candidate.split_once('.') {
                Some((_, parent)) if parent.contains('.') => candidate = parent,
                _ => return false,
            }
        }
        false
    }

    /// Is the host on the block list (regardless of where it is requested
    /// from)?
    pub fn is_listed(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        Self::listed(&self.blocked, &host) && !Self::listed(&self.allowed, &host)
    }

    /// Should a request from a page on `page_host` to `request_host` be
    /// blocked?
    pub fn should_block(&self, request_host: &str, page_host: &str, kind: RequestKind) -> bool {
        if kind == RequestKind::MainFrame || request_host.is_empty() {
            return false;
        }
        let request_host = request_host.trim_end_matches('.').to_ascii_lowercase();
        let page_host = page_host.trim_end_matches('.').to_ascii_lowercase();
        // First-party requests are never blocked.
        if !page_host.is_empty() && site_key(&request_host) == site_key(&page_host) {
            return false;
        }
        Self::listed(&self.blocked, &request_host) && !Self::listed(&self.allowed, &request_host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUB: RequestKind = RequestKind::Subresource;

    #[test]
    fn builtin_list_is_well_formed() {
        let mut seen = HashSet::new();
        for domain in BUILTIN_BLOCKLIST {
            assert_eq!(
                valid_domain(domain).as_deref(),
                Some(*domain),
                "{domain} is not a canonical domain"
            );
            assert!(seen.insert(domain), "{domain} is listed twice");
        }
        assert!(BUILTIN_BLOCKLIST.len() >= 100);
    }

    #[test]
    fn third_party_trackers_are_blocked_with_subdomains() {
        let filter = FilterSet::builtin();
        assert!(filter.should_block("doubleclick.net", "news.example", SUB));
        assert!(filter.should_block("stats.g.doubleclick.net", "news.example", SUB));
        assert!(filter.should_block("WWW.Google-Analytics.com.", "news.example", SUB));
        assert!(filter.should_block("mc.yandex.ru", "shop.example", SUB));
        // Not a suffix match on characters.
        assert!(!filter.should_block("notdoubleclick.net", "news.example", SUB));
        assert!(!filter.should_block("doubleclick.net.example.org", "news.example", SUB));
        // Sibling hosts of a listed subdomain are not affected.
        assert!(!filter.should_block("yandex.ru", "shop.example", SUB));
        assert!(!filter.should_block("maps.yandex.ru", "shop.example", SUB));
    }

    #[test]
    fn the_page_itself_and_first_party_requests_are_never_blocked() {
        let filter = FilterSet::builtin();
        // Visiting a listed site directly works.
        assert!(!filter.should_block("hotjar.com", "", RequestKind::MainFrame));
        assert!(!filter.should_block("hotjar.com", "example.com", RequestKind::MainFrame));
        // A listed site's requests to itself are first party.
        assert!(!filter.should_block("static.hotjar.com", "www.hotjar.com", SUB));
        assert!(!filter.should_block("analytics.twitter.com", "twitter.com", SUB));
        // But the same host is blocked from elsewhere.
        assert!(filter.should_block("static.hotjar.com", "shop.example", SUB));
    }

    #[test]
    fn unlisted_hosts_pass() {
        let filter = FilterSet::builtin();
        for host in [
            "cdn.jsdelivr.net",
            "fonts.googleapis.com",
            "example.com",
            "10.0.0.1",
            "",
        ] {
            assert!(!filter.should_block(host, "news.example", SUB), "{host}");
        }
    }

    #[test]
    fn lists_in_three_formats() {
        let mut filter = FilterSet::default();
        let stats = filter.add_list(
            "! Title: test\n\
             [Adblock Plus 2.0]\n\
             # hosts section\n\
             0.0.0.0 tracker-one.example\n\
             127.0.0.1   tracker-two.example  # comment\n\
             127.0.0.1 localhost\n\
             tracker-three.example\n\
             ||tracker-four.example^\n\
             ||tracker-five.example^$third-party\n\
             @@||good.tracker-four.example^\n\
             ||example.org/path/to/ad.js\n\
             ||tracker-six.example^$script,domain=a.example\n\
             example.com##.ad-banner\n\
             /banner/*/img^\n\
             not a rule at all\n\
             192.168.1.1\n",
        );
        assert_eq!(
            stats,
            ListStats {
                blocked: 5,
                allowed: 1,
                // localhost, a path rule, a rule with options, a cosmetic
                // rule, a pattern, free text and an address.
                ignored: 7
            }
        );
        for host in [
            "tracker-one.example",
            "a.tracker-two.example",
            "tracker-three.example",
            "x.tracker-four.example",
            "tracker-five.example",
        ] {
            assert!(filter.should_block(host, "page.test", SUB), "{host}");
        }
        // The exception wins, for the host and below it.
        assert!(!filter.should_block("good.tracker-four.example", "page.test", SUB));
        assert!(!filter.should_block("cdn.good.tracker-four.example", "page.test", SUB));
        // Rules that a host filter cannot express are ignored, not widened.
        assert!(!filter.should_block("example.org", "page.test", SUB));
        assert!(!filter.should_block("tracker-six.example", "page.test", SUB));
        assert!(!filter.should_block("localhost", "page.test", SUB));
    }

    #[test]
    fn a_hosts_line_can_name_several_hosts() {
        // Ordinary hosts(5) syntax, found in real hand-written and
        // tutorial-copied block lists: one address, several names on the
        // same line - and a trailing comment is a comment, not more names.
        let mut filter = FilterSet::default();
        let stats = filter.add_list(
            "0.0.0.0 host-one.example host-two.example host-three.example\n\
                              0.0.0.0 host-four.example # not.a.host.example\n",
        );
        assert_eq!(
            stats,
            ListStats {
                blocked: 4,
                allowed: 0,
                ignored: 0
            }
        );
        for host in [
            "host-one.example",
            "host-two.example",
            "host-three.example",
            "host-four.example",
        ] {
            assert!(filter.should_block(host, "page.test", SUB), "{host}");
        }
        assert!(!filter.should_block("not.a.host.example", "page.test", SUB));
    }

    #[test]
    fn the_allow_list_is_capped_the_same_way_the_block_list_is() {
        let mut filter = FilterSet::default();
        // Fill the allow list past MAX_RULES with distinct domains.
        let list: String = (0..MAX_RULES + 10)
            .map(|i| format!("@@||allow{i}.example^\n"))
            .collect();
        let stats = filter.add_list(&list);
        assert_eq!(stats.allowed, MAX_RULES);
        assert_eq!(stats.ignored, 10);
    }

    #[test]
    fn adding_a_list_twice_adds_nothing_new() {
        let mut filter = FilterSet::builtin();
        let before = filter.len();
        let list = "ads.one.example\nads.two.example\ndoubleclick.net\n";
        assert_eq!(filter.add_list(list).blocked, 2);
        assert_eq!(filter.add_list(list).blocked, 0);
        assert_eq!(filter.len(), before + 2);
    }

    #[test]
    fn allow_rules_unblock_builtin_entries() {
        let mut filter = FilterSet::builtin();
        assert!(filter.should_block("www.googletagmanager.com", "shop.example", SUB));
        filter.add_list("@@||googletagmanager.com^\n");
        assert!(!filter.should_block("www.googletagmanager.com", "shop.example", SUB));
        assert!(!filter.is_listed("googletagmanager.com"));
        assert!(filter.is_listed("doubleclick.net"));
    }

    #[test]
    fn hostile_input_is_harmless() {
        let mut filter = FilterSet::default();
        let long = "a".repeat(5000);
        let stats = filter.add_list(&format!(
            "{long}.example\n..\n.\n-\n||^\n@@\n||\u{0}bad.example^\n0.0.0.0\n\u{feff}\n"
        ));
        assert_eq!(stats.blocked, 0);
        assert!(filter.is_empty());
        // Oversized input is cut, not rejected with a panic.
        let big = "x.example\n".repeat(10).repeat(1000);
        assert!(filter.add_list(&big).blocked <= 1);
    }

    #[test]
    fn a_multibyte_character_straddling_the_cutoff_does_not_panic() {
        let mut filter = FilterSet::default();
        // The byte offset MAX_LIST_BYTES can land in the middle of a
        // multi-byte character of a pasted or fetched list; the cut must
        // move to a real character boundary instead of slicing through one.
        let text = format!("{}{}\ntail.example\n", "a".repeat(MAX_LIST_BYTES - 1), "é");
        filter.add_list(&text);
    }

    #[test]
    fn lookups_stay_fast_on_large_lists() {
        let mut filter = FilterSet::builtin();
        let list: String = (0..100_000)
            .map(|i| format!("0.0.0.0 t{i}.ads.example\n"))
            .collect();
        assert_eq!(filter.add_list(&list).blocked, 100_000);
        let started = std::time::Instant::now();
        let mut blocked = 0;
        for i in 0..200_000 {
            if filter.should_block(
                &format!("a.b.t{}.ads.example", i % 150_000),
                "page.test",
                SUB,
            ) {
                blocked += 1;
            }
        }
        assert!(blocked > 100_000);
        // Generous bound: this is hundreds of nanoseconds per request.
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn a_pathologically_label_dense_host_is_still_cheap_to_check() {
        // Nothing upstream caps how many `a.b.c....` labels a request host
        // can have (`host_of` just hands back whatever the URL named); a
        // real rule is never anywhere near this deep, but `listed` must not
        // cost more, and more, for each extra label a page's own request
        // happens to have.
        let filter = FilterSet::builtin();
        let deep = format!("{}doubleclick.net", "a.".repeat(5000));
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            assert!(!filter.should_block(&deep, "page.test", SUB));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // A real rule within the bound still matches, parent domain and all.
        let within_bound = format!("{}doubleclick.net", "a.".repeat(10));
        assert!(filter.should_block(&within_bound, "page.test", SUB));
    }
}
