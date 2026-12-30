//! Per-site routing rules.
//!
//! A rule matches the *destination host of a connection*. That is the only
//! thing the gateway can know for certain about a request, and it is what
//! makes the routing verifiable: redirects, subdomains, WebSockets and
//! third-party resources are all just connections to some host, and each is
//! routed by the rule matching that host - not by the page that caused it.
//! The UI says so explicitly, because "proxy for example.com" does not cover
//! the CDN domains example.com loads its scripts from unless they are listed.
//! The Gemini domain shortcut adds exact fallback destinations at compile time.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

/// What to do with connections matching a rule.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    /// Connect without a proxy.
    Direct,
    /// Use the rule's proxy.
    Proxy,
    /// Refuse the connection.
    Block,
}

impl RuleAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            RuleAction::Direct => "direct",
            RuleAction::Proxy => "proxy",
            RuleAction::Block => "block",
        }
    }

    pub fn parse(value: &str) -> Option<RuleAction> {
        match value {
            "direct" => Some(RuleAction::Direct),
            "proxy" => Some(RuleAction::Proxy),
            "block" => Some(RuleAction::Block),
            _ => None,
        }
    }
}

/// A named group of endpoints belonging to one subscription. Zero means
/// the original subscription was deleted; retain the code to fail closed.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct RulePool {
    pub subscription_id: i64,
    pub code: String,
}

/// A stored rule.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct SiteRule {
    pub id: i64,
    pub position: i64,
    pub pattern: String,
    pub action: RuleAction,
    pub proxy_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_pool: Option<RulePool>,
    pub enabled: bool,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PatternError {
    #[error("the pattern is empty")]
    Empty,
    #[error("'{0}' is not a host name, IP address, network or wildcard pattern")]
    Invalid(String),
    #[error("a rule may list at most {0} patterns")]
    TooMany(usize),
}

/// The most patterns one rule may list.
pub const MAX_PATTERNS_PER_RULE: usize = 64;

/// The individual patterns of a rule: it stores them one per line, and a
/// rule made before this feature holds a single one.
pub fn rule_patterns(stored: &str) -> impl Iterator<Item = &str> {
    stored
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

/// Parses the patterns a user typed for one rule - several at once, one per
/// line or separated by commas or spaces - into canonical text, in order
/// and without repeats. Empty input, too many, or any entry that is not a
/// pattern is an error.
pub fn parse_patterns(input: &str) -> Result<Vec<String>, PatternError> {
    let mut out: Vec<String> = Vec::new();
    // Lists pasted from elsewhere are often written with semicolons, or
    // with spaces between the sites. Words separated by spaces are taken
    // as several sites only when each looks like one (a dot, a wildcard, an
    // address): "not a host" stays one entry, and an error.
    let pieces = input.split([',', ';', '\n', '\r']).flat_map(|piece| {
        let words: Vec<&str> = piece.split_whitespace().collect();
        let sites = words.len() > 1
            && words
                .iter()
                .all(|word| word.contains(['.', '*', ':', '/', '<', '[']));
        if sites {
            words
        } else {
            vec![piece]
        }
    });
    for piece in pieces {
        if piece.trim().is_empty() {
            continue;
        }
        let canonical = Pattern::parse(piece)?.canonical();
        if !out.contains(&canonical) {
            out.push(canonical);
        }
        if out.len() > MAX_PATTERNS_PER_RULE {
            return Err(PatternError::TooMany(MAX_PATTERNS_PER_RULE));
        }
    }
    if out.is_empty() {
        return Err(PatternError::Empty);
    }
    Ok(out)
}

/// A compiled host pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// `example.com` - the domain and every subdomain.
    Domain(String),
    /// `=example.com` - exactly this host.
    Exact(String),
    /// `*.example.com`, `*cdn*` - `*` matches any run of characters.
    Glob(String),
    /// `10.1.2.3`, `[::1]`
    Ip(IpAddr),
    /// `10.0.0.0/8`, `fd00::/8`
    Net(IpAddr, u8),
    /// `<local>` - names without a dot and private/loopback/link-local
    /// addresses.
    Local,
}

impl Pattern {
    /// Parses a pattern as typed by the user. The canonical text (lower
    /// case, punycode) is what gets stored.
    pub fn parse(input: &str) -> Result<Pattern, PatternError> {
        let text = input.trim();
        if text.is_empty() {
            return Err(PatternError::Empty);
        }
        let invalid = || PatternError::Invalid(text.chars().take(80).collect());
        if text.len() > 253 {
            return Err(invalid());
        }
        if text.eq_ignore_ascii_case("<local>") {
            return Ok(Pattern::Local);
        }
        // Users paste URLs; take the host out of them.
        let text = match text.split_once("://") {
            Some((_, rest)) => {
                let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
                // `user:password@host`: the host is after the last "@".
                authority.rsplit('@').next().unwrap_or(authority)
            }
            None => text,
        };
        if let Some((address, bits)) = text.split_once('/') {
            let unbracketed = address
                .strip_prefix('[')
                .and_then(|inner| inner.strip_suffix(']'))
                .unwrap_or(address);
            let ip: IpAddr = unbracketed.parse().map_err(|_| invalid())?;
            if bits.is_empty() || !bits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            let bits: u8 = bits.parse().map_err(|_| invalid())?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            if bits > max {
                return Err(invalid());
            }
            return Ok(Pattern::Net(mask(ip, bits), bits));
        }
        if let Some(ip) = parse_ip_with_optional_port(text) {
            return Ok(Pattern::Ip(ip));
        }
        let (exact, body) = match text.strip_prefix('=') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        if body.contains('*') {
            if exact {
                return Err(invalid());
            }
            let mut glob = String::with_capacity(body.len());
            let mut prev_star = false;
            let mut has_literal = false;
            for c in body.chars().map(|c| c.to_ascii_lowercase()) {
                if c == '*' {
                    if !prev_star {
                        glob.push('*');
                        prev_star = true;
                    }
                    continue;
                }
                if !(c.is_ascii_alphanumeric() || "-._".contains(c)) {
                    return Err(invalid());
                }
                if c != '.' {
                    has_literal = true;
                }
                glob.push(c);
                prev_star = false;
            }
            return if has_literal {
                Ok(Pattern::Glob(glob))
            } else {
                Err(invalid())
            };
        }
        // A leading dot is the common "suffix" notation; same meaning here.
        let body = body.strip_prefix('.').unwrap_or(body);
        // Strip a port if one was pasted along.
        let body = match body.rsplit_once(':') {
            Some((host, port))
                if !port.is_empty()
                    && port.bytes().all(|c| c.is_ascii_digit())
                    && port.parse::<u16>().is_ok_and(|p| p > 0) =>
            {
                host
            }
            _ => body,
        };
        let host = super::model::normalize_host(body).map_err(|_| invalid())?;
        if host.parse::<IpAddr>().is_ok() {
            return Err(invalid());
        }
        Ok(if exact {
            Pattern::Exact(host)
        } else {
            Pattern::Domain(host)
        })
    }

    /// Canonical text of the pattern (what `parse` accepts back).
    pub fn canonical(&self) -> String {
        match self {
            Pattern::Domain(domain) => domain.clone(),
            Pattern::Exact(host) => format!("={host}"),
            Pattern::Glob(glob) => glob.clone(),
            Pattern::Ip(ip) => ip.to_string(),
            Pattern::Net(ip, bits) => format!("{ip}/{bits}"),
            Pattern::Local => "<local>".to_string(),
        }
    }

    /// Does the pattern match this destination host (a lower-case DNS name
    /// or an IP literal without brackets)?
    pub fn matches(&self, host: &str) -> bool {
        self.matches_with_ip(host, destination_ip(host))
    }

    fn matches_with_ip(&self, host: &str, ip: Option<IpAddr>) -> bool {
        match self {
            Pattern::Domain(domain) => {
                ip.is_none()
                    && (host == domain
                        || host
                            .strip_suffix(domain.as_str())
                            .is_some_and(|prefix| prefix.ends_with('.')))
            }
            Pattern::Exact(exact) => ip.is_none() && host == exact,
            Pattern::Glob(glob) => ip.is_none() && glob_match(glob.as_bytes(), host.as_bytes()),
            Pattern::Ip(rule) => ip.is_some_and(|ip| same_address(ip, *rule)),
            Pattern::Net(net, bits) => ip.is_some_and(|ip| in_net(ip, *net, *bits)),
            Pattern::Local => is_local_destination_with_ip(host, ip),
        }
    }
}

/// `*` matches any run of characters (including none and including dots).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    // Iterative matcher with backtracking to the last star: linear in
    // practice and immune to pathological patterns.
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|b| *b == b'*')
}

fn mask(ip: IpAddr, bits: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let value = u32::from(v4);
            let mask = if bits == 0 {
                0
            } else if bits >= 32 {
                u32::MAX
            } else {
                u32::MAX << (32 - bits as u32)
            };
            IpAddr::V4(Ipv4Addr::from(value & mask))
        }
        IpAddr::V6(v6) => {
            let value = u128::from(v6);
            let mask = if bits == 0 {
                0
            } else if bits >= 128 {
                u128::MAX
            } else {
                u128::MAX << (128 - bits as u32)
            };
            IpAddr::V6(Ipv6Addr::from(value & mask))
        }
    }
}

/// IPv4-mapped IPv6 addresses are compared as the IPv4 address they carry.
fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn same_address(a: IpAddr, b: IpAddr) -> bool {
    unmap(a) == unmap(b)
}

fn parse_ip_with_optional_port(text: &str) -> Option<IpAddr> {
    if let Some(rest) = text.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        if !after.is_empty() {
            let port = after.strip_prefix(':')?;
            if port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
                || port.parse::<u16>().ok().filter(|p| *p > 0).is_none()
            {
                return None;
            }
        }
        return inner.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some(ip);
    }
    let (host, port) = text.rsplit_once(':')?;
    if port.is_empty()
        || !port.bytes().all(|b| b.is_ascii_digit())
        || port.parse::<u16>().ok().filter(|p| *p > 0).is_none()
    {
        return None;
    }
    host.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
}

fn in_net(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    let was_v6 = net.is_ipv6();
    let (ip, net) = (unmap(ip), unmap(net));
    match (ip, net) {
        (IpAddr::V4(_), IpAddr::V4(_)) => {
            if was_v6 {
                let effective_bits = bits.saturating_sub(96);
                mask(ip, effective_bits) == mask(net, effective_bits)
            } else {
                mask(ip, bits) == net
            }
        }
        (IpAddr::V6(_), IpAddr::V6(_)) => mask(ip, bits) == net,
        _ => false,
    }
}

/// Is the address one that can only be on this machine or the local network?
pub fn is_private_address(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                // 100.64.0.0/10, carrier-grade NAT
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                // fc00::/7 unique local, fe80::/10 link-local
                || (v6.segments()[0] & 0xFE00) == 0xFC00
                || (v6.segments()[0] & 0xFFC0) == 0xFE80
        }
    }
}

// A bracketed public IPv6 literal has no dots. Treating a parse miss
// as a short LAN hostname would incorrectly bypass the configured proxy.
pub(super) fn destination_ip(host: &str) -> Option<IpAddr> {
    let host = super::model::unbracket_host(host.trim().trim_end_matches('.'));
    if !host.as_bytes().first().is_some_and(u8::is_ascii_digit) && !host.contains(':') {
        return None;
    }
    host.parse().ok()
}

/// A destination that is local by its text alone: an address in a private
/// range, `localhost`, or a single-label name. Names are never resolved to
/// decide this, so a public name pointing at a private address is *not*
/// local - resolving it here would be exactly the DNS query a proxy user
/// does not want to make.
pub(super) fn is_local_destination_with_ip(host: &str, ip: Option<IpAddr>) -> bool {
    if let Some(ip) = ip {
        return is_private_address(ip);
    }
    host == "localhost"
        || host.ends_with(".localhost")
        || (!host.is_empty() && !host.contains(['.', ':', '[', ']']))
}

pub fn is_local_destination(host: &str) -> bool {
    is_local_destination_with_ip(host, destination_ip(host))
}

/// A loopback destination (`127.0.0.0/8`, `::1`, `localhost`, `*.localhost`).
/// A remote proxy can never reach this machine's loopback interface (such as
/// local OAuth callback servers).
pub fn is_loopback_destination(host: &str) -> bool {
    is_loopback_with_ip(host, destination_ip(host))
}

pub(super) fn is_loopback_with_ip(host: &str, ip: Option<IpAddr>) -> bool {
    if let Some(ip) = ip {
        return unmap(ip).is_loopback();
    }
    let unbracketed = super::model::unbracket_host(host.trim().trim_end_matches('.'));
    unbracketed.eq_ignore_ascii_case("localhost")
        || unbracketed
            .len()
            .checked_sub(".localhost".len())
            .is_some_and(|start| {
                unbracketed.as_bytes()[start..].eq_ignore_ascii_case(b".localhost")
            })
}

/// Normalizes a destination host from a request for matching: lower case,
/// no brackets, no trailing dot.
pub fn normalize_destination(host: &str) -> String {
    let trimmed = host.trim().trim_end_matches('.');
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.to_ascii_lowercase()
}

/// A rule ready for matching.
#[derive(Clone, Debug)]
pub struct CompiledRule {
    pub id: i64,
    pub pattern: Pattern,
    pub action: RuleAction,
    pub proxy_id: Option<i64>,
    pub proxy_pool: Option<RulePool>,
}

/// Compiles the enabled rules in order. Rules whose pattern no longer parses
/// are skipped (they cannot be created through the UI).
pub fn compile(rules: &[SiteRule]) -> Vec<CompiledRule> {
    let mut ordered: Vec<&SiteRule> = rules.iter().filter(|r| r.enabled).collect();
    ordered.sort_by_key(|r| (r.position, r.id));
    let mut compiled: Vec<_> = ordered
        .into_iter()
        .flat_map(|rule| {
            // One compiled rule per pattern the rule lists; they share its
            // id, action and proxy and keep the rule's place in the order.
            rule_patterns(&rule.pattern).filter_map(move |pattern| {
                Some(CompiledRule {
                    id: rule.id,
                    pattern: Pattern::parse(pattern).ok()?,
                    action: rule.action,
                    proxy_id: rule.proxy_id,
                    proxy_pool: rule.proxy_pool.clone(),
                })
            })
        })
        .collect();

    // Existing templates and hand-written domain rules predate Gemini's
    // separate web API. Follow the winning page rule (including its pool)
    // only on dedicated hosts without an explicit decision. Exact-only
    // rules, wildcards and shared Google services retain their normal scope.
    if let Some(page) = first_match(&compiled, GEMINI_SITE)
        .filter(|rule| {
            rule.action == RuleAction::Proxy
                && matches!(&rule.pattern, Pattern::Domain(domain) if domain == GEMINI_SITE)
        })
        .cloned()
    {
        for host in [
            "geminiweb-pa.clients6.google.com",
            "geminiweb-pa.googleapis.com",
            "gemini.gstatic.com",
        ] {
            if first_match(&compiled, host).is_none() {
                compiled.push(CompiledRule {
                    pattern: Pattern::Exact(host.to_owned()),
                    ..page.clone()
                });
            }
        }
    }
    compiled
}

const GEMINI_SITE: &str = "gemini.google.com";

/// A quick rule for Gemini must not also select Search, Mail and every
/// other Google site. Keep rotation's grouping independent of this choice.
pub fn quick_rule_site(host: &str) -> &str {
    let host = host.trim_end_matches('.');
    if host == GEMINI_SITE || host.ends_with(".gemini.google.com") {
        GEMINI_SITE
    } else {
        site_key(host)
    }
}

/// First matching rule, in list order.
pub fn first_match<'a>(rules: &'a [CompiledRule], host: &str) -> Option<&'a CompiledRule> {
    first_match_with_ip(rules, host, destination_ip(host))
}

pub(super) fn first_match_with_ip<'a>(
    rules: &'a [CompiledRule],
    host: &str,
    ip: Option<IpAddr>,
) -> Option<&'a CompiledRule> {
    rules
        .iter()
        .find(|rule| rule.pattern.matches_with_ip(host, ip))
}

/// The "site" a host belongs to, for keeping one proxy per site in rotation.
///
/// This is a heuristic (the last two labels, or three when the second-level
/// label is a generic one under a country code such as `co.uk`); it does not
/// use the public suffix list. It only groups hosts for proxy selection and
/// is never used for a security decision.
pub fn site_key(host: &str) -> &str {
    // `example.com.` is a valid, real host (a browser can carry it straight
    // through from the address bar) that would otherwise split into a
    // trailing empty label and throw off which labels are kept - every
    // `.com.` host collapsing to the single bogus key "com.". Most callers
    // already go through normalize_destination first, which strips this
    // same way, but this one is cheap enough to not have to trust that.
    let host = host.trim_end_matches('.');
    if host.parse::<IpAddr>().is_ok() {
        return host;
    }
    let Some(last_dot) = host.rfind('.') else {
        return host;
    };
    let tld = &host[last_dot + 1..];
    let before_tld = &host[..last_dot];
    let Some(second_dot) = before_tld.rfind('.') else {
        return host;
    };
    let second = &before_tld[second_dot + 1..];
    let generic = matches!(
        second,
        "co" | "com" | "net" | "org" | "gov" | "edu" | "ac" | "or" | "ne" | "go" | "gob" | "nom"
    );
    if tld.len() == 2 && generic {
        match host[..second_dot].rfind('.') {
            Some(third_dot) => &host[third_dot + 1..],
            None => host,
        }
    } else {
        &host[second_dot + 1..]
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_list_is_split_by_spaces_semicolons_and_tabs_too() {
        assert_eq!(
            parse_patterns("youtube.com googlevideo.com;\tytimg.com\r\n,, x.ai").unwrap(),
            vec!["youtube.com", "googlevideo.com", "ytimg.com", "x.ai"]
        );
    }

    #[test]
    fn a_pasted_address_with_a_login_gives_its_host() {
        assert_eq!(
            Pattern::parse("https://user:p@ss@www.example.com:8443/path?q#f")
                .unwrap()
                .canonical(),
            "www.example.com"
        );
    }

    use super::*;

    fn p(text: &str) -> Pattern {
        Pattern::parse(text).unwrap_or_else(|err| panic!("{text}: {err}"))
    }

    #[test]
    fn domain_patterns_cover_subdomains() {
        let rule = p("Example.COM");
        assert_eq!(rule, Pattern::Domain("example.com".into()));
        assert!(rule.matches("example.com"));
        assert!(rule.matches("www.example.com"));
        assert!(rule.matches("a.b.example.com"));
        // Not a suffix match on characters:
        assert!(!rule.matches("notexample.com"));
        assert!(!rule.matches("example.com.evil.org"));
        assert!(!rule.matches("example.co"));
        // The leading-dot notation means the same.
        assert_eq!(p(".example.com"), rule);
    }

    #[test]
    fn exact_patterns() {
        let rule = p("=example.com");
        assert!(rule.matches("example.com"));
        assert!(!rule.matches("www.example.com"));
        assert_eq!(rule.canonical(), "=example.com");
    }

    #[test]
    fn glob_patterns() {
        let subdomains = p("*.example.com");
        assert!(subdomains.matches("www.example.com"));
        assert!(subdomains.matches("a.b.example.com"));
        assert!(!subdomains.matches("example.com"));
        let anywhere = p("*cdn*");
        assert!(anywhere.matches("cdn.example.com"));
        assert!(anywhere.matches("static-cdn42.example.net"));
        assert!(!anywhere.matches("example.com"));
        let middle = p("img*.example.com");
        assert!(middle.matches("img.example.com"));
        assert!(middle.matches("img-7.example.com"));
        assert!(!middle.matches("www.example.com"));
        // Never matches IP literals.
        assert!(!p("*0*").matches("10.0.0.1"));
    }

    #[test]
    fn glob_matching_is_not_exponential() {
        let pattern = "*a*a*a*a*a*a*a*a*a*a*a*a*b";
        let text = "a".repeat(200);
        let started = std::time::Instant::now();
        assert!(!glob_match(pattern.as_bytes(), text.as_bytes()));
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
    }

    #[test]
    fn address_patterns() {
        assert!(p("10.1.2.3").matches("10.1.2.3"));
        assert!(!p("10.1.2.3").matches("10.1.2.4"));
        assert!(p("[::1]").matches("::1"));
        let net = p("192.168.0.0/16");
        assert!(net.matches("192.168.44.1"));
        assert!(!net.matches("192.169.0.1"));
        assert!(!net.matches("example.com"));
        // The network address is normalized.
        assert_eq!(p("192.168.77.5/16").canonical(), "192.168.0.0/16");
        let v6 = p("fd00::/8");
        assert!(v6.matches("fd12:3456::1"));
        assert!(!v6.matches("2001:db8::1"));
        assert!(p("0.0.0.0/0").matches("8.8.8.8"));
        // IPv4-mapped IPv6 is the same address.
        assert!(p("10.0.0.0/8").matches("::ffff:10.1.2.3"));
        // A domain rule never matches an address.
        assert!(!p("example.com").matches("93.184.216.34"));
    }

    #[test]
    fn public_ipv6_literals_do_not_become_short_lan_names() {
        let v6 = "[2001:db8::42]";
        assert!(!is_local_destination(v6));
        assert!(!p("<local>").matches(v6));
        assert!(p("2001:db8::/32").matches(v6));
        assert!(p("192.0.2.0/24").matches("[::ffff:192.0.2.1]"));
        assert!(!is_local_destination("[2001:db8::oops]"));
        assert!(is_local_destination("[fd00::1]"));
    }

    #[test]
    fn local_pattern() {
        let local = p("<local>");
        for host in [
            "localhost",
            "app.localhost",
            "intranet",
            "127.0.0.1",
            "10.0.0.7",
            "172.16.5.5",
            "192.168.1.1",
            "169.254.10.10",
            "100.64.1.1",
            "::1",
            "fe80::1",
            "fd00::5",
        ] {
            assert!(local.matches(host), "{host}");
        }
        for host in [
            "example.com",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "2001:db8::1",
        ] {
            assert!(!local.matches(host), "{host}");
        }
    }

    #[test]
    fn parsing_accepts_what_users_paste() {
        assert_eq!(
            p("https://www.example.com/path?q=1"),
            Pattern::Domain("www.example.com".into())
        );
        assert_eq!(p("example.com:8443"), Pattern::Domain("example.com".into()));
        assert_eq!(
            p("  пример.рф "),
            Pattern::Domain("xn--e1afmkfd.xn--p1ai".into())
        );
    }

    #[test]
    fn parsing_rejects_garbage() {
        for bad in [
            "",
            "   ",
            "*",
            "*.*",
            "exa mple.com",
            "10.0.0.0/33",
            "fd00::/129",
            "10.0.0.0/x",
            "=*.example.com",
            "a/b",
            "exa$mple.com",
        ] {
            assert!(Pattern::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn canonical_text_roundtrips() {
        for text in [
            "example.com",
            "=example.com",
            "*.example.com",
            "10.1.2.3",
            "10.0.0.0/8",
            "fd00::/8",
            "<local>",
        ] {
            let pattern = p(text);
            assert_eq!(Pattern::parse(&pattern.canonical()).unwrap(), pattern);
        }
    }

    fn rule(id: i64, position: i64, pattern: &str, action: RuleAction) -> SiteRule {
        SiteRule {
            id,
            position,
            pattern: pattern.into(),
            action,
            proxy_id: (action == RuleAction::Proxy).then_some(7),
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        }
    }

    #[test]
    fn first_match_wins_in_position_order() {
        let mut rules = vec![
            rule(1, 2, "example.com", RuleAction::Proxy),
            rule(2, 1, "api.example.com", RuleAction::Direct),
            rule(3, 3, "*.tracker.net", RuleAction::Block),
        ];
        let compiled = compile(&rules);
        assert_eq!(first_match(&compiled, "api.example.com").unwrap().id, 2);
        assert_eq!(first_match(&compiled, "www.example.com").unwrap().id, 1);
        assert_eq!(first_match(&compiled, "x.tracker.net").unwrap().id, 3);
        assert!(first_match(&compiled, "other.org").is_none());

        // Disabled rules do not take part.
        rules[1].enabled = false;
        let compiled = compile(&rules);
        assert_eq!(first_match(&compiled, "api.example.com").unwrap().id, 1);
    }

    #[test]
    fn a_rule_may_list_several_patterns() {
        // One rule, many domains (as YouTube needs). Parsing accepts them
        // one per line or by comma; the canonical text is stored one per
        // line, deduped and in order.
        let patterns =
            parse_patterns("youtube.com, *.googlevideo.com\nyoutube.com\nyoutu.be").unwrap();
        assert_eq!(patterns, ["youtube.com", "*.googlevideo.com", "youtu.be"]);

        // Each pattern of the rule matches, under the rule's one id.
        let listed = rule(1, 1, &patterns.join("\n"), RuleAction::Proxy);
        let compiled = compile(std::slice::from_ref(&listed));
        assert_eq!(compiled.len(), 3);
        for host in ["youtube.com", "www.googlevideo.com", "youtu.be"] {
            assert_eq!(first_match(&compiled, host).unwrap().id, 1);
        }
        assert!(first_match(&compiled, "example.com").is_none());

        // A list with one bad entry is rejected whole; an empty one too.
        assert!(matches!(
            parse_patterns("youtube.com\nnot a host"),
            Err(PatternError::Invalid(_))
        ));
        assert!(matches!(
            parse_patterns("  \n , "),
            Err(PatternError::Empty)
        ));
        let many = (0..=MAX_PATTERNS_PER_RULE)
            .map(|n| format!("h{n}.example"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(matches!(
            parse_patterns(&many),
            Err(PatternError::TooMany(_))
        ));
    }

    #[test]
    fn destinations_are_normalized() {
        assert_eq!(normalize_destination("WWW.Example.COM."), "www.example.com");
        assert_eq!(normalize_destination("[2001:DB8::1]"), "2001:db8::1");
    }

    #[test]
    fn gemini_quick_rule_is_scoped_to_the_service() {
        assert_eq!(quick_rule_site("gemini.google.com"), "gemini.google.com");
        assert_eq!(
            quick_rule_site("enterprise.gemini.google.com."),
            "gemini.google.com"
        );
        assert_eq!(quick_rule_site("fakegemini.google.com"), "google.com");
        assert_eq!(
            quick_rule_site("gemini.google.com.example.org"),
            "example.org"
        );
        assert_eq!(site_key("gemini.google.com"), "google.com");
    }

    #[test]
    fn site_keys() {
        assert_eq!(site_key("example.com"), "example.com");
        assert_eq!(site_key("www.example.com"), "example.com");
        assert_eq!(site_key("a.b.c.example.com"), "example.com");
        assert_eq!(site_key("www.example.co.uk"), "example.co.uk");
        assert_eq!(site_key("example.co.uk"), "example.co.uk");
        assert_eq!(site_key("shop.example.com.au"), "example.com.au");
        assert_eq!(site_key("localhost"), "localhost");
        assert_eq!(site_key("10.0.0.1"), "10.0.0.1");
        assert_eq!(site_key("2001:db8::1"), "2001:db8::1");
    }

    #[test]
    fn a_trailing_dot_does_not_change_the_site() {
        // "example.com." is a valid, real host (http://example.com./page
        // parses and loads like the non-dotted form) - it must not collapse
        // to the same key as every other `.com.` site.
        assert_eq!(site_key("example.com."), site_key("example.com"));
        assert_eq!(
            site_key("www.example.co.uk."),
            site_key("www.example.co.uk")
        );
        assert_eq!(
            site_key("shop.example.com.au."),
            site_key("shop.example.com.au")
        );
        assert_eq!(site_key("10.0.0.1."), "10.0.0.1");
        assert_ne!(site_key("example.com."), site_key("other.com."));
    }

    #[test]
    fn ipv4_mapped_cidr_and_loopback_do_not_panic_and_match_correctly() {
        let net = Pattern::parse("::ffff:10.0.0.0/104").unwrap();
        assert!(net.matches("10.1.2.3"));
        assert!(net.matches("::ffff:10.255.0.1"));
        assert!(!net.matches("192.168.1.1"));
        assert!(!net.matches("2001:db8::1"));
        assert!(is_loopback_destination("::ffff:127.0.0.1"));
        assert!(!is_loopback_destination("::ffff:10.0.0.1"));
        assert!(Pattern::parse("10.0.0.0/+24").is_err());
        assert!(Pattern::parse("fd00::/+64").is_err());
        // Adversarial glob pattern completes quickly without exponential backtracking.
        assert!(!glob_match(
            b"*a*a*a*a*a*a*a*a*b",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
    }

    #[test]
    fn pasted_ip_urls_ports_brackets_and_star_runs_normalize_properly() {
        assert_eq!(
            p("https://[::1]:8443/path"),
            Pattern::Ip("::1".parse().unwrap())
        );
        assert_eq!(
            p("[2001:db8::1]:443"),
            Pattern::Ip("2001:db8::1".parse().unwrap())
        );
        assert_eq!(p("10.0.0.1:8080"), Pattern::Ip("10.0.0.1".parse().unwrap()));
        assert_eq!(
            p("***cdn***.example.com"),
            Pattern::Glob("*cdn*.example.com".into())
        );
        assert_eq!(normalize_destination("  [2001:DB8::1]. "), "2001:db8::1");
        assert_eq!(normalize_destination("[2001:DB8::1"), "[2001:db8::1");
        for bad in [
            "[::1",
            "[10.0.0.0/24",
            "[10.0.0.1]",
            "[::1]:0",
            "[::1]:70000",
            "example.com:0",
            "example.com:99999",
        ] {
            assert!(Pattern::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn scaling_1500_mixed_rules_compile_and_match_accurately() {
        let mut rules = Vec::with_capacity(1505);
        for i in 0..500i64 {
            rules.push(rule(
                i * 3 + 1,
                i * 3 + 1,
                &format!("svc{i}.example.org"),
                RuleAction::Proxy,
            ));
            rules.push(rule(
                i * 3 + 2,
                i * 3 + 2,
                &format!("=exact{i}.example.net"),
                RuleAction::Direct,
            ));
            rules.push(rule(
                i * 3 + 3,
                i * 3 + 3,
                &format!("*cdn{i}*.example.com"),
                RuleAction::Block,
            ));
        }
        rules.push(rule(9001, 9001, "10.42.0.0/16", RuleAction::Direct));
        rules.push(rule(9002, 9002, "fd42::/16", RuleAction::Proxy));

        let started = std::time::Instant::now();
        let compiled = compile(&rules);
        assert_eq!(compiled.len(), 1502);
        assert_eq!(
            first_match(&compiled, "api.svc499.example.org").unwrap().id,
            499 * 3 + 1
        );
        assert_eq!(
            first_match(&compiled, "exact499.example.net")
                .unwrap()
                .action,
            RuleAction::Direct
        );
        assert!(first_match(&compiled, "sub.exact499.example.net").is_none());
        assert_eq!(
            first_match(&compiled, "edge-cdn499-eu.example.com")
                .unwrap()
                .action,
            RuleAction::Block
        );
        assert_eq!(first_match(&compiled, "10.42.99.5").unwrap().id, 9001);
        assert_eq!(first_match(&compiled, "fd42::1").unwrap().id, 9002);
        assert!(first_match(&compiled, "miss.example.invalid").is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn is_loopback_handles_brackets_case_and_trailing_dot_without_alloc() {
        assert!(is_loopback_destination("[::1]"));
        assert!(is_loopback_destination("[::ffff:127.0.0.1]"));
        assert!(is_loopback_destination("LOCALHOST."));
        assert!(is_loopback_destination("App.LocalHost."));
        assert!(!is_loopback_destination("notlocalhost"));
        assert!(!is_loopback_destination("example.com"));
        assert_eq!(
            Pattern::parse("*A***B*.Example.COM").unwrap(),
            Pattern::Glob("*a*b*.example.com".into())
        );
        assert!(Pattern::parse("*.*").is_err());
        assert!(Pattern::parse("*bad/char*").is_err());
    }
}
