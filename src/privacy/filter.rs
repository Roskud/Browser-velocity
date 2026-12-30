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

use std::{borrow::Cow, collections::HashSet};

use crate::privacy::netrules::third_party;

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
    "top.mail.ru",
    "r.vk.ru",
    "ads.vk.com",
    "yandexadexchange.net",
    "ssp.rambler.ru",
    "begun.ru",
    "adhigh.net",
    "betweenx.com",
    "rutarget.ru",
    "soloway.ru",
    "hybrid.ai",
    "otm-r.com",
    "buzzoola.com",
    "seedr.com",
    "relap.io",
    "smi2.ru",
    "lentainform.com",
    "marketgid.com",
    "directadvert.ru",
    "actionpay.ru",
    "cityads.com",
    "admitad.com",
    "gdeslon.ru",
    "imasdk.googleapis.com",
    "pubads.g.doubleclick.net",
    "securepubads.g.doubleclick.net",
    "tpc.googlesyndication.com",
    "s0.2mdn.net",
    "adservice.google.ru",
    "doubleverify.com",
    "adsafeprotected.com",
    "moatpixel.com",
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

/// Rules of addresses on top of the hosts: ads served by sites from their own
/// hosts, which no host rule can reach without blocking the site.
pub const BUILTIN_NET_RULES: &[&str] = &[
    // YouTube: its ads' own requests (impressions, the ad of the middle of
    // a video, conversions), never the video's.
    "||youtube.com/pagead/",
    "||youtube.com/api/stats/ads^",
    "||youtube.com/get_midroll_info^",
    "||youtube.com/ptracking^",
    "||youtube.com/pcs/activeview^",
    "||youtube.com/get_video_info?*&adformat=",
    "||youtube.com/api/stats/qoe?*adformat=",
    "||youtube.com/generate_204?*adformat=",
    "||youtube.com/youtubei/v1/log_event",
    "||googlevideo.com/initplayback?*&oad=",
    // Rutube: first-party ad/SSP/telemetry endpoints and AdFox video ads.
    "||a.rutube.ru/api/v1/ad^",
    "||yast.rutube.ru/gowast/",
    "||ssp.rutube.ru^",
    "||pic.rutube.ru/ssp/",
    "||rutube.ru/rutube-metrika/",
    "||yastatic.net/pcode/adfox/",
    // VK: ad rotation and retargeting endpoints.
    "||vk.com/ads_rotate.php",
    "||vk.com/rtrg",
    "||vk.com/al_ad.php",
    // Yandex's and Mail.ru's ads on other sites, by their paths.
    "||yandex.ru/ads/$third-party",
    "||yandex.ru/an/$third-party",
    "||mail.ru/ad/$third-party",
];

/// A compiled block list.
#[derive(Clone, Debug, Default)]
pub struct FilterSet {
    blocked: HashSet<String>,
    allowed: HashSet<String>,
    /// The rules of the lists that decide on more than a host.
    net: crate::privacy::netrules::NetRules,
    /// What the lists hide of sites' pages.
    cosmetic: crate::privacy::cosmetic::Cosmetic,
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
    /// Rules of addresses (paths, options), beyond hosts.
    pub network: usize,
    /// Rules of what is hidden on sites' pages.
    pub cosmetic: usize,
    /// Lines that are not host rules (cosmetic rules, path rules, garbage).
    pub ignored: usize,
}

/// Upper bounds that keep a pasted list from exhausting memory. Each of the
/// block and the allow list holds at most `MAX_RULES` hosts.
pub const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_RULES: usize = 300_000;

/// The longest name a DNS host - and so any entry of a list - can have.
const MAX_DOMAIN_LEN: usize = 253;

fn canonical_domain_slice(text: &str) -> Option<&str> {
    let domain = text.trim().trim_end_matches('.');
    let ok = !domain.is_empty()
        && domain.len() <= MAX_DOMAIN_LEN
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        // An address is not a domain rule.
        && domain.parse::<std::net::IpAddr>().is_err();
    ok.then_some(domain)
}

#[cfg(test)]
fn valid_domain(text: &str) -> Option<String> {
    canonical_domain_slice(text).map(str::to_ascii_lowercase)
}

/// Names a hosts file maps to the machine itself rather than to a host to
/// block.
fn is_local_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("localhost")
        || name.eq_ignore_ascii_case("localhost.localdomain")
        || name.eq_ignore_ascii_case("broadcasthost")
        || name.eq_ignore_ascii_case("local")
}

/// Inserts a validated domain slice into `set`, avoiding heap allocation when
/// an already-lowercase entry is already present.
fn insert_domain(raw: &str, set: &mut HashSet<String>, added: &mut usize, ignored: &mut usize) {
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        if set.contains(raw) {
            return;
        }
        if set.len() >= MAX_RULES {
            *ignored += 1;
        } else {
            set.insert(raw.to_owned());
            *added += 1;
        }
    } else {
        let domain = raw.to_ascii_lowercase();
        if set.contains(&domain) {
            return;
        }
        if set.len() >= MAX_RULES {
            *ignored += 1;
        } else {
            set.insert(domain);
            *added += 1;
        }
    }
}

/// Parses one line of a list and invokes `visit` for each validated domain
/// without allocating a `Vec`. Returns `Some(is_exception)` when at least one
/// domain rule was emitted, or `None` for comments / non-host rules.
fn parse_line<'a>(line: &'a str, mut visit: impl FnMut(&'a str, bool)) -> Option<bool> {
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
        if !options.is_empty()
            && !options.eq_ignore_ascii_case("third-party")
            && !options.eq_ignore_ascii_case("3p")
        {
            return None;
        }
        let domain = pattern.strip_suffix('^').unwrap_or(pattern);
        if domain.contains(['/', '*', '^', '?', '=', ':']) {
            return None;
        }
        let domain = canonical_domain_slice(domain)?;
        visit(domain, exception);
        return Some(exception);
    }
    if body.contains("##") || body.contains("#@#") || body.contains(['/', '*', '^', '$', '|']) {
        // Cosmetic and path rules.
        return None;
    }
    // Everything after a `#` is a comment.
    let body = body.split('#').next().unwrap_or(body);
    let mut fields = body.split_whitespace();
    let first = fields.next()?;
    let mut emitted = false;
    if !exception && matches!(first, "0.0.0.0" | "127.0.0.1" | "::" | "::1") {
        // Hosts format: `0.0.0.0 example.com`, and the same address for
        // several names on one line: `0.0.0.0 a.example b.example`.
        for name in fields {
            if let Some(domain) = canonical_domain_slice(name).filter(|d| !is_local_name(d)) {
                visit(domain, false);
                emitted = true;
            }
        }
    } else if fields.next().is_none() {
        // A plain domain list: one name per line.
        if let Some(domain) = canonical_domain_slice(first).filter(|d| !is_local_name(d)) {
            visit(domain, exception);
            emitted = true;
        }
    } else {
        return None;
    }
    emitted.then_some(exception)
}

impl FilterSet {
    /// The built-in list only.
    pub fn builtin() -> FilterSet {
        let mut net = crate::privacy::netrules::NetRules::default();
        for rule in BUILTIN_NET_RULES {
            net.add_line(rule);
        }
        FilterSet {
            blocked: BUILTIN_BLOCKLIST.iter().map(|d| d.to_string()).collect(),
            allowed: HashSet::new(),
            net,
            cosmetic: Default::default(),
        }
    }

    /// Adds the rules of a list (hosts file, domain list, or the host subset
    /// of Adblock syntax).
    pub fn add_list(&mut self, text: &str) -> ListStats {
        let mut stats = ListStats::default();
        // A cut inside a rule (especially an exception) can turn a long
        // hostname into a valid but unrelated shorter one. Only parse
        // complete lines. Newlines are also UTF-8 boundaries.
        let text = if text.len() > MAX_LIST_BYTES {
            let end = text.as_bytes()[..=MAX_LIST_BYTES]
                .iter()
                .rposition(|&b| b == b'\n')
                .unwrap_or(0);
            &text[..end]
        } else {
            text
        };
        for line in text.lines() {
            let parsed = parse_line(line, |domain, exception| {
                // The allow list is held to the same bound as the block list:
                // either one alone could otherwise fill memory.
                let (set, added) = if exception {
                    (&mut self.allowed, &mut stats.allowed)
                } else {
                    (&mut self.blocked, &mut stats.blocked)
                };
                insert_domain(domain, set, added, &mut stats.ignored);
            });
            match parsed {
                Some(exception) => {
                    // An exception for a host also lets through what rules of
                    // addresses would block on it.
                    if exception {
                        self.net.add_line(line);
                    }
                }
                None => {
                    let trimmed = line.trim();
                    let comment = trimmed.is_empty()
                        || trimmed.starts_with('!')
                        || (trimmed.starts_with('#') && !trimmed.starts_with("##"))
                        || trimmed.starts_with('[');
                    if comment {
                        continue;
                    }
                    if trimmed.contains("##") || trimmed.contains("#@#") {
                        if self.cosmetic.add_line(trimmed) {
                            stats.cosmetic += 1;
                        } else {
                            stats.ignored += 1;
                        }
                        continue;
                    }
                    match self.net.add_line(trimmed) {
                        crate::privacy::netrules::Parsed::Rule => stats.network += 1,
                        _ => stats.ignored += 1,
                    }
                }
            }
        }
        stats
    }

    pub fn len(&self) -> usize {
        self.blocked.len() + self.net.len() + self.cosmetic.len()
    }

    /// The style sheet that hides what the lists hide on pages of `host`;
    /// empty when there is nothing to hide.
    pub fn cosmetic_style(&self, host: &str) -> String {
        self.cosmetic.style_for(host)
    }

    pub fn is_empty(&self) -> bool {
        self.blocked.is_empty()
    }

    /// The blocked domains (for registering request filters).
    pub fn blocked_domains(&self) -> impl Iterator<Item = &str> {
        self.blocked.iter().map(String::as_str)
    }

    fn listed(set: &HashSet<String>, host: &str) -> bool {
        if set.is_empty() {
            return false;
        }
        // Jump straight past oversized prefixes: no entry in `set` can be
        // longer than `MAX_DOMAIN_LEN`, so any matching parent domain starts
        // right after a `.` at or after `host.len() - MAX_DOMAIN_LEN - 1`.
        let mut candidate = if host.len() > MAX_DOMAIN_LEN {
            let start = host.len() - MAX_DOMAIN_LEN - 1;
            let Some(dot) = host.as_bytes()[start..].iter().position(|&b| b == b'.') else {
                return false;
            };
            &host[start + dot + 1..]
        } else {
            host
        };
        while let Some((_, parent)) = candidate.split_once('.') {
            if set.contains(candidate) {
                return true;
            }
            candidate = parent;
        }
        false
    }

    fn normalize_host(host: &str) -> Cow<'_, str> {
        let trimmed = host.trim_end_matches('.');
        if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(trimmed.to_ascii_lowercase())
        } else {
            Cow::Borrowed(trimmed)
        }
    }

    fn listed_normalized(&self, host: &str) -> bool {
        Self::listed(&self.blocked, host) && !Self::listed(&self.allowed, host)
    }

    /// Is the host on the block list (regardless of where it is requested
    /// from)?
    pub fn is_listed(&self, host: &str) -> bool {
        let host = Self::normalize_host(host);
        self.listed_normalized(&host)
    }

    /// Should this request be blocked, by its whole address: the hosts of
    /// the lists (for other sites' requests only, as [`Self::should_block`])
    /// and their rules of addresses, with their exceptions. `page_url` is
    /// the page's address, for exceptions that turn a whole page off.
    pub fn should_block_url(
        &self,
        url: &str,
        request_host: &str,
        page_url: &str,
        page_host: &str,
        kind: crate::privacy::netrules::Kind,
    ) -> bool {
        use crate::privacy::netrules::Kind;
        if kind == Kind::Document || request_host.is_empty() {
            return false;
        }
        if self.net.is_empty() {
            return self.should_block(request_host, page_host, RequestKind::Subresource);
        }
        let request_host = Self::normalize_host(request_host);
        let page_host = Self::normalize_host(page_host);
        // The host list, URL rules and exceptions all use the same site boundary.
        let external = third_party(&request_host, &page_host);
        let by_host = external && self.listed_normalized(&request_host);
        let by_rule = !by_host && self.net.blocks_classified(url, external, &page_host, kind);
        if !(by_host || by_rule) {
            return false;
        }
        if self.net.page_allowed(page_url, &page_host) {
            return false;
        }
        // A rule's own exceptions were weighed in `blocks`; a host of a
        // list may still be let through by an exception of an address.
        !(by_host && self.net.excepts_classified(url, external, &page_host, kind))
    }

    /// Should a request from a page on `page_host` to `request_host` be
    /// blocked?
    pub fn should_block(&self, request_host: &str, page_host: &str, kind: RequestKind) -> bool {
        if kind == RequestKind::MainFrame
            || request_host.is_empty()
            || self.blocked.is_empty()
            || request_host.eq_ignore_ascii_case(page_host)
        {
            return false;
        }
        let request_host = Self::normalize_host(request_host);
        let page_host = Self::normalize_host(page_host);
        third_party(&request_host, &page_host) && self.listed_normalized(&request_host)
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
    fn host_rules_and_network_exceptions_use_the_same_site_boundary() {
        use crate::privacy::netrules::Kind::Script;
        let mut filter = FilterSet::builtin();
        filter.add_list("/site-only.js$script,first-party\n/remote.js$script,third-party\n@@||doubleclick.net/ok.js$script,third-party");
        let blocked = |host, page, path| {
            filter.should_block_url(&format!("https://{host}/{path}"), host, "", page, Script)
        };
        for (host, page, external) in [
            ("example.com", "EXAMPLE.COM.", false),
            ("cdn.example.co.uk", "store.example.co.uk", false),
            ("cdn.other.co.uk", "store.example.co.uk", true),
            ("192.0.2.1", "192.0.2.2", true),
            ("192.0.2.1", "192.0.2.1", false),
            ("example.com", "", true),
        ] {
            assert_eq!(blocked(host, page, "site-only.js"), !external);
            assert_eq!(blocked(host, page, "remote.js"), external);
        }
        assert!(!blocked("doubleclick.net", "example.com", "ok.js"));
        assert!(blocked("doubleclick.net", "example.com", "other.js"));
    }

    #[test]
    fn builtins_allow_verification_widgets_but_respect_explicit_blocks() {
        use crate::privacy::netrules::Kind::{Script, Subdocument, Xhr};
        let mut filter = FilterSet::builtin();
        let page = "https://shop.example/login";
        let cases = [
            (
                "https://challenges.cloudflare.com/turnstile/v0/api.js",
                Script,
            ),
            (
                "https://challenges.cloudflare.com/cdn-cgi/challenge-platform/",
                Subdocument,
            ),
            ("https://www.google.com/recaptcha/api.js", Script),
            (
                "https://www.gstatic.com/recaptcha/releases/example/recaptcha__en.js",
                Script,
            ),
            ("https://www.google.com/recaptcha/api2/anchor", Subdocument),
            ("https://www.recaptcha.net/recaptcha/api2/reload", Xhr),
            ("https://js.hcaptcha.com/1/api.js", Script),
            (
                "https://newassets.hcaptcha.com/captcha/v1/example/static/hcaptcha.html",
                Subdocument,
            ),
            ("https://api.hcaptcha.com/checksiteconfig", Xhr),
        ];
        for (url, kind) in cases {
            let parsed = url::Url::parse(url).unwrap();
            let host = parsed.host_str().unwrap();
            assert!(
                !filter.should_block_url(url, host, page, "shop.example", kind),
                "{url}"
            );
        }
        filter.add_list("||challenges.cloudflare.com^");
        assert!(filter.should_block_url(
            cases[0].0,
            "challenges.cloudflare.com",
            page,
            "shop.example",
            Script
        ));
    }

    #[test]
    fn builtin_rules_take_youtubes_ads_and_leave_its_videos() {
        use crate::privacy::netrules::Kind;
        let filter = FilterSet::builtin();
        let blocks = |url: &str| {
            let host = url::Url::parse(url)
                .unwrap()
                .host_str()
                .unwrap()
                .to_string();
            filter.should_block_url(
                url,
                &host,
                "https://www.youtube.com/watch?v=x",
                "www.youtube.com",
                Kind::Xhr,
            )
        };
        assert!(blocks("https://www.youtube.com/pagead/adview?ai=1"));
        assert!(blocks("https://www.youtube.com/api/stats/ads?ver=2"));
        assert!(blocks("https://www.youtube.com/get_midroll_info?ei=1"));
        assert!(blocks(
            "https://www.youtube.com/generate_204?v=1&adformat=2_15_1"
        ));
        assert!(!blocks("https://www.youtube.com/generate_204?reload=1"));
        assert!(!blocks("https://www.youtube.com/generate_204?read=1"));
        assert!(!blocks("https://www.youtube.com/generate_204?header=1"));
        assert!(!blocks("https://www.youtube.com/youtubei/v1/player?key=1"));
        assert!(!blocks(
            "https://rr3---sn-a.googlevideo.com/videoplayback?id=1"
        ));
        assert!(!blocks("https://www.youtube.com/api/stats/watchtime?x=1"));
        for rule in BUILTIN_NET_RULES {
            let mut set = crate::privacy::netrules::NetRules::default();
            assert_eq!(
                set.add_line(rule),
                crate::privacy::netrules::Parsed::Rule,
                "{rule}"
            );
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
                // A path rule, a rule with options and a pattern.
                network: 3,
                cosmetic: 1,
                // localhost, free text and an address.
                ignored: 3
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
        // Rules that a host filter cannot express are not widened to hosts...
        assert!(!filter.should_block("example.org", "page.test", SUB));
        assert!(!filter.should_block("tracker-six.example", "page.test", SUB));
        assert!(!filter.should_block("localhost", "page.test", SUB));
        // ... but block what they name, by the whole address.
        use crate::privacy::netrules::Kind;
        let url_blocked = |url: &str, page: &str, kind: Kind| {
            let host = url::Url::parse(url)
                .unwrap()
                .host_str()
                .unwrap()
                .to_string();
            filter.should_block_url(url, &host, &format!("https://{page}/"), page, kind)
        };
        assert!(url_blocked(
            "https://example.org/path/to/ad.js",
            "page.test",
            Kind::Script
        ));
        assert!(!url_blocked(
            "https://example.org/other.js",
            "page.test",
            Kind::Script
        ));
        assert!(url_blocked(
            "https://tracker-six.example/t.js",
            "a.example",
            Kind::Script
        ));
        assert!(!url_blocked(
            "https://tracker-six.example/t.js",
            "b.example",
            Kind::Script
        ));
        assert!(url_blocked(
            "https://cdn.test/banner/x/img",
            "page.test",
            Kind::Image
        ));
        assert!(url_blocked(
            "https://tracker-one.example/x",
            "page.test",
            Kind::Image
        ));
        // The page itself, never.
        assert!(!url_blocked(
            "https://example.org/path/to/ad.js",
            "page.test",
            Kind::Document
        ));
    }

    #[test]
    fn a_hosts_line_can_name_several_hosts() {
        let mut filter = FilterSet::default();
        let stats = filter.add_list(
            "0.0.0.0 ads.one.example ads.two.example localhost ads.three.example # trailing\n\
             127.0.0.1\tads.four.example\tads.five.example#comment ads.six.example\n\
             plain.example # a plain domain with a comment\n",
        );
        assert_eq!(stats.blocked, 6);
        assert_eq!(stats.ignored, 0);
        for host in [
            "ads.one.example",
            "ads.two.example",
            "ads.three.example",
            "ads.four.example",
            "ads.five.example",
            "plain.example",
        ] {
            assert!(filter.should_block(host, "page.test", SUB), "{host}");
        }
        // Text after the `#` is a comment, not a host.
        assert!(!filter.should_block("ads.six.example", "page.test", SUB));
        assert!(!filter.should_block("trailing", "page.test", SUB));
    }

    #[test]
    fn the_allow_list_is_bounded_like_the_block_list() {
        let mut filter = FilterSet::default();
        let list: String = (0..MAX_RULES + 10)
            .map(|i| format!("@@||a{i}.example^\n"))
            .collect();
        assert!(list.len() <= MAX_LIST_BYTES);
        let stats = filter.add_list(&list);
        assert_eq!(stats.allowed, MAX_RULES);
        assert_eq!(stats.ignored, 10);
        assert_eq!(filter.allowed.len(), MAX_RULES);
        // A host already allowed is not counted against the bound again.
        assert_eq!(filter.add_list("@@||a0.example^\n").ignored, 0);
    }

    #[test]
    fn an_absurdly_long_host_is_checked_in_linear_time() {
        let mut filter = FilterSet::builtin();
        filter.add_list("0.0.0.0 tracker.example\n");
        // Hundreds of thousands of one-letter labels: hashing each of its
        // suffixes would take minutes.
        let long = format!("{}tracker.example", "a.".repeat(200_000));
        let started = std::time::Instant::now();
        for _ in 0..5 {
            assert!(filter.should_block(&long, "page.test", SUB));
            assert!(!filter.should_block(&long[2..long.len() - 15], "page.test", SUB));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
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
    fn third_party_option_and_mixed_case_trailing_dot_hosts_behave_consistently() {
        let mut filter = FilterSet::default();
        let stats = filter.add_list(
            "||Tracker.Example.^$third-party\n\
             ||Other.Example.^$3p\n\
             ||Unsupported.Example.^$script\n\
             @@||Sub.Tracker.Example.^\n",
        );
        assert_eq!(stats.blocked, 2);
        assert_eq!(stats.allowed, 1);
        assert_eq!(stats.network, 1);
        assert!(filter.should_block("TRACKER.EXAMPLE.", "PAGE.EXAMPLE.", SUB));
        assert!(filter.should_block("cdn.other.example", "page.example", SUB));
        assert!(!filter.should_block("tracker.example", "www.tracker.example.", SUB));
        assert!(!filter.should_block("sub.tracker.example", "page.example", SUB));
        assert!(!filter.should_block("cdn.sub.tracker.example", "page.example", SUB));
        assert!(!filter.should_block("tracker.example", "page.example", RequestKind::MainFrame));
    }

    #[test]
    fn ip_and_local_names_are_never_added_as_domain_rules() {
        let mut filter = FilterSet::default();
        let stats = filter.add_list(
            "0.0.0.0 localhost localhost.localdomain broadcasthost local\n\
             0.0.0.0 LOCALHOST.LOCALDOMAIN. Broadcasthost.\n\
             127.0.0.1 10.0.0.1 2001:db8::1\n\
             ::1 good.example\n",
        );
        assert_eq!(stats.blocked, 1);
        assert!(filter.should_block("good.example", "page.example", SUB));
        assert!(!filter.should_block("localhost", "page.example", SUB));
        assert!(!filter.should_block("localhost.localdomain", "page.example", SUB));
        assert!(!filter.should_block("10.0.0.1", "page.example", SUB));
    }

    #[test]
    fn valid_domain_rejects_leading_and_trailing_hyphens_and_accepts_punycode() {
        assert_eq!(valid_domain("-bad.example.com"), None);
        assert_eq!(valid_domain("bad-.example.com"), None);
        assert_eq!(valid_domain("a.-.b"), None);
        assert_eq!(
            valid_domain("XN--E1AFMKFD.XN--P1AI.").as_deref(),
            Some("xn--e1afmkfd.xn--p1ai")
        );
        assert_eq!(
            valid_domain("_dmarc.example.com").as_deref(),
            Some("_dmarc.example.com")
        );
    }

    #[test]
    fn listed_jumps_past_oversized_prefix_and_matches_exact_max_domain_boundary() {
        let mut set = HashSet::new();
        // Construct a domain of exact length MAX_DOMAIN_LEN (253):
        // 63 + 1 + 63 + 1 + 63 + 1 + 61 = 253.
        let exact = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61)
        );
        assert_eq!(exact.len(), MAX_DOMAIN_LEN);
        set.insert(exact.clone());
        let with_prefix = format!("sub.sub.{exact}");
        assert!(FilterSet::listed(&set, &exact));
        assert!(FilterSet::listed(&set, &with_prefix));
        // Overlong host with no dot in the trailing MAX_DOMAIN_LEN + 1 bytes.
        let no_dot_tail = format!("bad.{}", "x".repeat(MAX_DOMAIN_LEN + 5));
        assert!(!FilterSet::listed(&set, &no_dot_tail));
        assert!(!FilterSet::listed(&HashSet::new(), &exact));
    }

    #[test]
    fn hosts_format_ignores_exception_prefix_and_case_insensitive_options_work() {
        let mut filter = FilterSet::default();
        let stats = filter.add_list(
            "||block-upper.example^$THIRD-PARTY\n\
             ||block-3p.example^$3P\n\
             @@0.0.0.0 block-upper.example\n\
             @@||block-3p.example^$3P\n",
        );
        assert_eq!(stats.blocked, 2);
        assert_eq!(stats.allowed, 1);
        assert!(filter.should_block("block-upper.example", "site.example", SUB));
        assert!(!filter.should_block("block-3p.example", "site.example", SUB));
    }

    #[test]
    fn exception_precedence_respects_host_allow_path_allow_and_page_allow() {
        use crate::privacy::netrules::Kind::Script;
        let mut filter = FilterSet::builtin();
        filter.add_list(
            "||custom-tracker.example^\n\
             @@||custom-tracker.example/safe.js\n\
             @@||trusted.example^$document\n",
        );
        assert!(filter.should_block_url(
            "https://custom-tracker.example/track.js",
            "custom-tracker.example",
            "https://news.example/article",
            "news.example",
            Script,
        ));
        assert!(!filter.should_block_url(
            "https://custom-tracker.example/safe.js",
            "custom-tracker.example",
            "https://news.example/article",
            "news.example",
            Script,
        ));
        assert!(!filter.should_block_url(
            "https://custom-tracker.example/track.js",
            "custom-tracker.example",
            "https://trusted.example/page",
            "trusted.example",
            Script,
        ));
    }

    #[test]
    fn fast_paths_handle_empty_lists_same_host_and_trailing_dots() {
        use crate::privacy::netrules::Kind::Script;
        let empty = FilterSet::default();
        assert!(!empty.should_block("ads.example", "page.example", SUB));
        assert!(!empty.should_block_url(
            "https://ads.example/a.js",
            "ads.example",
            "https://page.example/",
            "page.example",
            Script,
        ));
        assert!(!empty.should_block("", "page.example", SUB));
        assert!(!empty.should_block_url(
            "https://ads.example/a.js",
            "",
            "https://page.example/",
            "page.example",
            Script,
        ));

        let mut host_only = FilterSet::default();
        host_only.add_list("0.0.0.0 tracker.example\n");
        // Empty `net` falls back cleanly to `should_block`.
        assert!(host_only.should_block_url(
            "https://sub.tracker.example/x.js",
            "sub.tracker.example",
            "https://news.example/",
            "news.example",
            Script,
        ));
        // Same-host case-insensitive fast exit and trailing-dot normalization.
        assert!(!host_only.should_block("TRACKER.EXAMPLE", "tracker.example", SUB));
        assert!(!host_only.should_block("tracker.example.", "tracker.example", SUB));
        assert!(!host_only.is_listed("com"));
        assert!(!host_only.is_listed("localhost"));
        assert!(host_only.is_listed("SUB.TRACKER.EXAMPLE."));
    }
}
