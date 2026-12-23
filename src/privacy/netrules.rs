//! Network rules of filter lists: what of an address is blocked, not only
//! its host.
//!
//! The subset of the Adblock Plus syntax (which EasyList, RuAdList and most
//! lists are written in) that decides on a request by its address, its kind
//! and the page it comes from:
//!
//! * patterns: `||host^path` (from the start of the host or of one of its
//!   subdomains), `|https://...` and `...|` (the start or end of the
//!   address), `*` (anything), `^` (a separator: anything but a letter, a
//!   digit or one of `_-.%`, or the end);
//! * `@@` exceptions;
//! * options: `third-party`/`3p` and their negation (`~third-party`,
//!   `first-party`, `1p`), the kinds of request (`script`, `image`,
//!   `stylesheet`, `xmlhttprequest`, `subdocument`, `media`, `font`,
//!   `object`, `ping`, `websocket`, `other`, `all`, and their negations),
//!   `domain=a.com|~b.a.com` (the page's site), `important`, `match-case`,
//!   and `document` on exceptions (nothing blocked on those pages).
//!
//! A rule with any other option (`redirect=`, `csp=`, `removeparam`,
//! `popup`...) is left out: it means something this engine does not do, and
//! applied as a plain block it could break the page.
//!
//! Matching is indexed the way blockers do it: each rule is filed under one
//! token of its pattern (a run of letters and digits that any address it
//! matches must hold whole), and an address is only tested against the
//! rules of its own tokens.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use crate::proxy::rules::site_key;

/// Hosts have already been normalized. The common same-host case needs
/// neither IP parsing nor a registrable-domain lookup.
pub(super) fn third_party(request_host: &str, page_host: &str) -> bool {
    page_host.is_empty()
        || (request_host != page_host && site_key(request_host) != site_key(page_host))
}

/// The kinds of request a rule can be narrowed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Kind {
    Document = 1,
    Subdocument = 1 << 1,
    Script = 1 << 2,
    Image = 1 << 3,
    Stylesheet = 1 << 4,
    Xhr = 1 << 5,
    Media = 1 << 6,
    Font = 1 << 7,
    Object = 1 << 8,
    Ping = 1 << 9,
    WebSocket = 1 << 10,
    Other = 1 << 11,
}

/// Every kind but the document itself: what a rule without kinds covers.
const ALL_BUT_DOCUMENT: u16 = 0x0FFF & !(Kind::Document as u16);

fn kind_of(name: &str) -> Option<u16> {
    Some(match name {
        "document" | "doc" => Kind::Document as u16,
        "subdocument" | "frame" => Kind::Subdocument as u16,
        "script" => Kind::Script as u16,
        "image" => Kind::Image as u16,
        "stylesheet" | "css" => Kind::Stylesheet as u16,
        "xmlhttprequest" | "xhr" => Kind::Xhr as u16,
        "media" => Kind::Media as u16,
        "font" => Kind::Font as u16,
        "object" | "object-subrequest" => Kind::Object as u16,
        "ping" | "beacon" => Kind::Ping as u16,
        "websocket" => Kind::WebSocket as u16,
        "other" => Kind::Other as u16,
        "all" => 0x0FFF,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Party {
    Any,
    First,
    Third,
}

/// Where in the address a pattern must begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Anywhere,
    /// `|`: the very start of the address.
    Address,
    /// `||`: the start of the host or of a subdomain of it.
    Host,
}

#[derive(Clone, Debug)]
struct Rule {
    /// Lower case, without its anchors.
    pattern: Box<str>,
    start: Start,
    /// `|` at the end: the end of the address.
    end: bool,
    kinds: u16,
    party: Party,
    /// `domain=`: sites the rule is for, and sites it is not for.
    domains: Box<[Box<str>]>,
    not_domains: Box<[Box<str>]>,
    important: bool,
}

/// What a line of a list is, read as a network rule.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// A rule, taken.
    Rule,
    /// Not a network rule at all (a comment, a cosmetic rule).
    NotNetwork,
    /// A network rule with something this engine does not do.
    Unsupported,
}

/// The compiled network rules of the lists.
#[derive(Clone, Debug, Default)]
pub struct NetRules {
    rules: Vec<Rule>,
    exceptions: Vec<Rule>,
    /// Token -> rules (indices into `rules`) filed under it.
    index: HashMap<Box<str>, Vec<u32>>,
    exception_index: HashMap<Box<str>, Vec<u32>>,
    /// Rules with no token to file them under: tested against every request.
    untokened: Vec<u32>,
    exception_untokened: Vec<u32>,
    /// Exceptions with `$document`: nothing is blocked on pages they match.
    documents: Vec<Rule>,
    /// Token -> indices into `documents`, avoiding a linear scan over thousands
    /// of `$document` exceptions on every blocked request.
    document_index: HashMap<Box<str>, Vec<u32>>,
    document_untokened: Vec<u32>,
    /// True once at least one blocking rule with `$important` has been added.
    has_important: bool,
    /// Canonical signatures of rules cancelled by `$badfilter`.
    badfilters: HashSet<Box<str>>,
}

fn is_token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'%'
}

fn is_separator(c: u8) -> bool {
    !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'%'))
}

/// The tokens of an address (capped to [`MAX_MATCHED`] bytes so megabyte
/// `data:` URLs are never scanned past the matched prefix): runs of letters,
/// digits and `%`.
fn tokens(url: &str) -> impl Iterator<Item = &str> {
    let prefix = if url.len() > MAX_MATCHED {
        let mut end = MAX_MATCHED;
        while end > 0 && !url.is_char_boundary(end) {
            end -= 1;
        }
        &url[..end]
    } else {
        url
    };
    prefix
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '%'))
        .filter(|token| token.len() >= 2)
}

/// The best token of a pattern to file its rule under: the longest run of
/// token characters that an address it matches must hold whole - bounded on
/// both sides by something other than `*` and a token character (or by an
/// anchor). Falls back to a common token before leaving a rule untokened.
fn best_token(pattern: &str, start: Start, end: bool) -> Option<&str> {
    let bytes = pattern.as_bytes();
    let mut best: Option<&str> = None;
    let mut fallback: Option<&str> = None;
    let mut i = 0;
    while i < bytes.len() {
        if !is_token_char(bytes[i]) {
            i += 1;
            continue;
        }
        let from = i;
        while i < bytes.len() && is_token_char(bytes[i]) {
            i += 1;
        }
        let left_ok = if from == 0 {
            start != Start::Anywhere
        } else {
            bytes[from - 1] != b'*'
        };
        let right_ok = if i == bytes.len() {
            end
        } else {
            bytes[i] != b'*'
        };
        let token = &pattern[from..i];
        if left_ok && right_ok && token.len() >= 2 {
            // Too common to narrow anything down when a better token exists.
            let common = matches!(token, "http" | "https" | "www" | "com" | "js");
            if !common {
                if best.is_none_or(|b| token.len() > b.len()) {
                    best = Some(token);
                }
            } else if fallback.is_none_or(|b| token.len() > b.len()) {
                fallback = Some(token);
            }
        }
    }
    best.or(fallback)
}

/// Does `pattern` (with `*` and `^`) match `text` from its start? With
/// `to_end`, it must cover `text` to its end.
fn matches_at(pattern: &[u8], text: &[u8], to_end: bool) -> bool {
    let (mut p, mut t) = (0, 0);
    // The last `*` seen, and where in the text it was tried from.
    let mut star: Option<(usize, usize)> = None;
    loop {
        if p == pattern.len() {
            if !to_end || t == text.len() {
                return true;
            }
        } else {
            match pattern[p] {
                b'*' => {
                    star = Some((p, t));
                    p += 1;
                    continue;
                }
                b'^' => {
                    if t == text.len() {
                        // The end of the address counts as a separator.
                        p += 1;
                        continue;
                    }
                    if is_separator(text[t]) {
                        p += 1;
                        t += 1;
                        continue;
                    }
                }
                c => {
                    if t < text.len() && text[t] == c {
                        p += 1;
                        t += 1;
                        continue;
                    }
                }
            }
        }
        // A mismatch: let the last `*` take one more character.
        match star {
            Some((star_p, star_t)) if star_t < text.len() => {
                star = Some((star_p, star_t + 1));
                p = star_p + 1;
                t = star_t + 1;
            }
            _ => return false,
        }
    }
}

/// How much of an address is matched.
const MAX_MATCHED: usize = 4096;

/// Where the host of an address starts and ends.
fn host_span(url: &str) -> Option<(usize, usize)> {
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).map_or(url.len(), |i| start + i);
    // Credentials in the address are not the host.
    let host_start = url[start..end]
        .rfind('@')
        .map_or(start, |at| start + at + 1);
    Some((host_start, end))
}

/// Does `host` match a `$domain=` entry (exact domain, subdomain, or an entity
/// wildcard like `yandex.*` / `google.*`)?
pub(crate) fn host_matches_domain(host: &str, domain: &str) -> bool {
    if let Some(stem) = domain.strip_suffix(".*") {
        if stem.is_empty() || stem.contains('*') {
            return false;
        }
        let mut rest = host;
        loop {
            if let Some(after) = rest.strip_prefix(stem).and_then(|s| s.strip_prefix('.')) {
                if is_entity_tld(after) {
                    return true;
                }
            }
            match rest.split_once('.') {
                Some((_, next)) => rest = next,
                None => return false,
            }
        }
    }
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// Accepts a single-label TLD (`ru`, `com`) or a common two-label public
/// suffix (`co.uk`, `com.tr`, `com.ua`, `org.ru`) for entity domains (`site.*`).
pub(crate) fn is_entity_tld(tld: &str) -> bool {
    if tld.is_empty() {
        return false;
    }
    match tld.split_once('.') {
        None => true,
        Some((first, second)) => {
            !first.is_empty() && first.len() <= 3 && second.len() == 2 && !second.contains('.')
        }
    }
}

impl Rule {
    fn matches_url(&self, url: &str) -> bool {
        let pattern = self.pattern.as_bytes();
        // Data addresses run to megabytes; what decides is at their start.
        let text = &url.as_bytes()[..url.len().min(MAX_MATCHED)];
        match self.start {
            Start::Address => matches_at(pattern, text, self.end),
            Start::Host => {
                let Some((host_start, host_end)) = host_span(url) else {
                    return false;
                };
                // From the start of the host and from after each of its dots.
                let mut from = host_start;
                loop {
                    if from > text.len() {
                        return false;
                    }
                    if matches_at(pattern, &text[from..], self.end) {
                        return true;
                    }
                    match url[from..host_end].find('.') {
                        Some(dot) => from += dot + 1,
                        None => return false,
                    }
                }
            }
            Start::Anywhere => {
                // Tried at every place its first character is at (the token
                // index keeps the rules tried this way few).
                let first = pattern[0];
                (0..text.len()).any(|from| {
                    let fits = match first {
                        b'^' => is_separator(text[from]),
                        c => text[from] == c,
                    };
                    fits && matches_at(pattern, &text[from..], self.end)
                }) || (first == b'^' && pattern.len() == 1)
            }
        }
    }

    fn applies(&self, kind: Kind, third_party: bool, page_host: &str) -> bool {
        if self.kinds & kind as u16 == 0 {
            return false;
        }
        match self.party {
            Party::First if third_party => return false,
            Party::Third if !third_party => return false,
            _ => {}
        }
        let on = |domain: &str| host_matches_domain(page_host, domain);
        if self.not_domains.iter().any(|domain| on(domain)) {
            return false;
        }
        self.domains.is_empty() || self.domains.iter().any(|domain| on(domain))
    }
}

/// Canonical key for matching `$badfilter` rules against the rules they disable,
/// independent of option order or load order. `domains` and `not_domains` are
/// pre-sorted and deduplicated during `parse()`.
fn rule_key(rule: &Rule, exception: bool) -> Box<str> {
    let mut key = format!(
        "{}|{}|{}|{}|{}|{}|{}|",
        u8::from(exception),
        rule.start as u8,
        u8::from(rule.end),
        rule.pattern,
        rule.kinds,
        rule.party as u8,
        u8::from(rule.important),
    );
    for (i, d) in rule.domains.iter().enumerate() {
        if i > 0 {
            key.push(',');
        }
        key.push_str(d);
    }
    key.push('|');
    for (i, d) in rule.not_domains.iter().enumerate() {
        if i > 0 {
            key.push(',');
        }
        key.push_str(d);
    }
    key.into_boxed_str()
}

/// Reads one line as a network rule. `Ok(None)` for a line that is not one.
/// Returns `(rule, exception, badfilter)`.
fn parse(line: &str) -> Result<Option<(Rule, bool, bool)>, ()> {
    let line = line.trim();
    if line.is_empty()
        || line.starts_with('!')
        || line.starts_with('[')
        || line.contains("##")
        || line.contains("#@#")
        || line.contains("#?#")
        || line.contains("#$#")
        || line.contains("#%#")
        || line.contains("#@$#")
        || line.contains("#@?#")
        || line.contains("#@%#")
        || line.contains("$$")
        || line.contains("$@$")
    {
        return Ok(None);
    }
    let (body, exception) = match line.strip_prefix("@@") {
        Some(rest) => (rest, true),
        None => (line, false),
    };
    let (pattern, options) = match body.rfind('$') {
        // `$` inside a pattern is rare; an option list has no `/`.
        Some(at) if !body[at + 1..].contains('/') => (&body[..at], &body[at + 1..]),
        _ => (body, ""),
    };
    // A regular expression rule (with or without `$options`): not done here.
    if pattern.starts_with('/') && pattern.len() > 1 && pattern.ends_with('/') {
        return Err(());
    }
    let mut kinds = 0u16;
    let mut not_kinds = 0u16;
    let mut party = Party::Any;
    let mut domains = Vec::new();
    let mut not_domains = Vec::new();
    let mut important = false;
    let mut badfilter = false;
    for option in options.split(',').map(str::trim).filter(|o| !o.is_empty()) {
        let option = option.to_ascii_lowercase();
        match option.as_str() {
            "third-party" | "3p" | "~first-party" | "~1p" => party = Party::Third,
            "~third-party" | "~3p" | "first-party" | "1p" => party = Party::First,
            "important" => important = true,
            "badfilter" => badfilter = true,
            "match-case" => {}
            _ => {
                if let Some(list) = option
                    .strip_prefix("domain=")
                    .or_else(|| option.strip_prefix("from="))
                {
                    for domain in list.split('|').filter(|d| !d.is_empty()) {
                        match domain.strip_prefix('~') {
                            Some(not) => not_domains.push(not.into()),
                            None => domains.push(domain.into()),
                        }
                    }
                    continue;
                }
                let (negated, name) = match option.strip_prefix('~') {
                    Some(name) => (true, name),
                    None => (false, option.as_str()),
                };
                match kind_of(name) {
                    Some(kind) if negated => not_kinds |= kind,
                    Some(kind) => kinds |= kind,
                    None => return Err(()),
                }
            }
        }
    }
    if kinds == 0 {
        kinds = ALL_BUT_DOCUMENT;
    }
    kinds &= !not_kinds;
    // `$document` blocks whole pages: not done (the user asked for the
    // page); on an exception it means "nothing on this page".
    if !exception && kinds & Kind::Document as u16 != 0 && kinds == Kind::Document as u16 {
        return Err(());
    }
    if !exception {
        kinds &= !(Kind::Document as u16);
    }
    if kinds == 0 {
        return Err(());
    }

    let mut pattern = pattern.to_ascii_lowercase();
    let start = if let Some(rest) = pattern.strip_prefix("||") {
        pattern = rest.to_string();
        Start::Host
    } else if let Some(rest) = pattern.strip_prefix('|') {
        pattern = rest.to_string();
        Start::Address
    } else {
        Start::Anywhere
    };
    let end = pattern.ends_with('|');
    if end {
        pattern.pop();
    }
    // `*` at either end of an unanchored pattern adds nothing.
    let pattern = if start == Start::Anywhere {
        pattern.trim_start_matches('*').to_string()
    } else {
        pattern
    };
    let pattern = if !end {
        pattern.trim_end_matches('*').to_string()
    } else {
        pattern
    };
    // A pattern too short to mean anything (`*`, ``, `a`) would match
    // everything.
    if pattern.len() < 3 && start == Start::Anywhere {
        return Err(());
    }
    if pattern.is_empty() || pattern.chars().any(|c| c.is_whitespace() || !c.is_ascii()) {
        return Err(());
    }
    // An address alone (a stray line of a hosts file) is not a pattern.
    if start == Start::Anywhere && pattern.parse::<std::net::IpAddr>().is_ok() {
        return Err(());
    }
    domains.sort_unstable();
    domains.dedup();
    not_domains.sort_unstable();
    not_domains.dedup();
    Ok(Some((
        Rule {
            pattern: pattern.into(),
            start,
            end,
            kinds,
            party,
            domains: domains.into(),
            not_domains: not_domains.into(),
            important,
        },
        exception,
        badfilter,
    )))
}

/// The most rules kept, all lists together.
pub const MAX_NET_RULES: usize = 400_000;

fn lower_cow(text: &str) -> Cow<'_, str> {
    if text.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(text.to_ascii_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

impl NetRules {
    /// Adds one line of a list.
    pub fn add_line(&mut self, line: &str) -> Parsed {
        let (rule, exception, badfilter) = match parse(line) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => return Parsed::NotNetwork,
            Err(()) => return Parsed::Unsupported,
        };
        // `$badfilter` disables an existing rule rather than adding one, so it
        // must still be recorded even if the list has reached `MAX_NET_RULES`.
        if badfilter {
            self.badfilters.insert(rule_key(&rule, exception));
            return Parsed::Rule;
        }
        if self.len() >= MAX_NET_RULES {
            return Parsed::Unsupported;
        }
        let token = best_token(&rule.pattern, rule.start, rule.end).map(Box::<str>::from);
        if exception && rule.kinds & Kind::Document as u16 != 0 {
            let doc_id = self.documents.len() as u32;
            let doc_only = rule.kinds & ALL_BUT_DOCUMENT == 0;
            if doc_only {
                self.documents.push(rule);
                match token {
                    Some(token) => self.document_index.entry(token).or_default().push(doc_id),
                    None => self.document_untokened.push(doc_id),
                }
                return Parsed::Rule;
            }
            self.documents.push(rule.clone());
            match token.clone() {
                Some(token) => self.document_index.entry(token).or_default().push(doc_id),
                None => self.document_untokened.push(doc_id),
            }
        }
        if !exception && rule.important {
            self.has_important = true;
        }
        let (list, index, untokened) = if exception {
            (
                &mut self.exceptions,
                &mut self.exception_index,
                &mut self.exception_untokened,
            )
        } else {
            (&mut self.rules, &mut self.index, &mut self.untokened)
        };
        let id = list.len() as u32;
        list.push(rule);
        match token {
            Some(token) => index.entry(token).or_default().push(id),
            None => untokened.push(id),
        }
        Parsed::Rule
    }

    pub fn len(&self) -> usize {
        self.rules.len() + self.exceptions.len() + self.documents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn is_badfiltered(&self, rule: &Rule, exception: bool) -> bool {
        !self.badfilters.is_empty() && self.badfilters.contains(rule_key(rule, exception).as_ref())
    }

    /// Is nothing to be blocked on the page at `page_url` (an exception
    /// with `$document` for it)?
    pub fn page_allowed(&self, page_url: &str, page_host: &str) -> bool {
        if self.documents.is_empty() {
            return false;
        }
        let page_url = lower_cow(page_url);
        Self::first_match(
            &self.documents,
            &self.document_index,
            &self.document_untokened,
            &page_url,
            |rule| {
                rule.applies(Kind::Document, false, page_host)
                    && rule.matches_url(&page_url)
                    && !self.is_badfiltered(rule, true)
            },
        )
        .is_some()
    }

    fn first_match<'a>(
        rules: &'a [Rule],
        index: &HashMap<Box<str>, Vec<u32>>,
        untokened: &[u32],
        url: &str,
        test: impl Fn(&Rule) -> bool,
    ) -> Option<&'a Rule> {
        let mut seen = [""; 16];
        let mut seen_len = 0usize;
        for token in tokens(url) {
            if seen[..seen_len].contains(&token) {
                continue;
            }
            if seen_len < seen.len() {
                seen[seen_len] = token;
                seen_len += 1;
            }
            if let Some(ids) = index.get(token) {
                for &id in ids {
                    let rule = &rules[id as usize];
                    if test(rule) {
                        return Some(rule);
                    }
                }
            }
        }
        for &id in untokened {
            let rule = &rules[id as usize];
            if test(rule) {
                return Some(rule);
            }
        }
        None
    }

    /// Does a rule block this request (and no exception let it through)?
    /// `url` as requested, `page_host` the site of the page it is for.
    pub fn blocks(&self, url: &str, request_host: &str, page_host: &str, kind: Kind) -> bool {
        self.blocks_classified(url, third_party(request_host, page_host), page_host, kind)
    }

    pub(super) fn blocks_classified(
        &self,
        url: &str,
        third_party: bool,
        page_host: &str,
        kind: Kind,
    ) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let url = lower_cow(url);
        let block_applies = |rule: &Rule| {
            rule.applies(kind, third_party, page_host)
                && rule.matches_url(&url)
                && !self.is_badfiltered(rule, false)
        };
        let exc_applies = |rule: &Rule| {
            rule.applies(kind, third_party, page_host)
                && rule.matches_url(&url)
                && !self.is_badfiltered(rule, true)
        };
        let Some(rule) = Self::first_match(
            &self.rules,
            &self.index,
            &self.untokened,
            &url,
            block_applies,
        ) else {
            return false;
        };
        if rule.important {
            return true;
        }
        let excepted = Self::first_match(
            &self.exceptions,
            &self.exception_index,
            &self.exception_untokened,
            &url,
            exc_applies,
        )
        .is_some();
        if !excepted {
            return true;
        }
        self.has_important
            && Self::first_match(&self.rules, &self.index, &self.untokened, &url, |rule| {
                rule.important && block_applies(rule)
            })
            .is_some()
    }

    /// Does an exception let this request through, whatever blocks it
    /// (the hosts of the lists included)?
    pub fn excepts(&self, url: &str, request_host: &str, page_host: &str, kind: Kind) -> bool {
        self.excepts_classified(url, third_party(request_host, page_host), page_host, kind)
    }

    pub(super) fn excepts_classified(
        &self,
        url: &str,
        third_party: bool,
        page_host: &str,
        kind: Kind,
    ) -> bool {
        if self.exceptions.is_empty() {
            return false;
        }
        let url = lower_cow(url);
        Self::first_match(
            &self.exceptions,
            &self.exception_index,
            &self.exception_untokened,
            &url,
            |rule| {
                rule.applies(kind, third_party, page_host)
                    && rule.matches_url(&url)
                    && !self.is_badfiltered(rule, true)
            },
        )
        .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(lines: &[&str]) -> NetRules {
        let mut rules = NetRules::default();
        for line in lines {
            rules.add_line(line);
        }
        rules
    }

    fn blocked(rules: &NetRules, url: &str, page: &str, kind: Kind) -> bool {
        let host = url::Url::parse(url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string();
        rules.blocks(url, &host, page, kind)
    }

    #[test]
    fn host_anchored_paths_are_blocked_on_the_site_itself() {
        let r = rules(&["||youtube.com/pagead/", "||youtube.com/api/stats/ads^"]);
        assert!(blocked(
            &r,
            "https://www.youtube.com/pagead/viewthroughconversion/1",
            "www.youtube.com",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://youtube.com/api/stats/ads?ver=2",
            "www.youtube.com",
            Kind::Xhr
        ));
        assert!(!blocked(
            &r,
            "https://www.youtube.com/watch?v=x",
            "www.youtube.com",
            Kind::Xhr
        ));
        // Not a suffix match on characters.
        assert!(!blocked(
            &r,
            "https://notyoutube.com/pagead/x",
            "a.example",
            Kind::Image
        ));
        // `^` wants a separator: `ads` must not run on.
        assert!(!blocked(
            &r,
            "https://youtube.com/api/stats/adsense",
            "a.example",
            Kind::Xhr
        ));
    }

    #[test]
    fn wildcards_separators_and_anchors() {
        let r = rules(&["/banner/*/img^", "|https://ads.", ".swf|", "&ad_type="]);
        assert!(blocked(
            &r,
            "https://x.example/banner/foo/img?x",
            "x.example",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://x.example/banner/a/b/img",
            "x.example",
            Kind::Image
        ));
        assert!(!blocked(
            &r,
            "https://x.example/banner/foo/imgs",
            "x.example",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://ads.example.net/a.js",
            "x.example",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://x.example/?q=https://ads.",
            "x.example",
            Kind::Xhr
        ));
        assert!(blocked(
            &r,
            "https://x.example/movie.swf",
            "x.example",
            Kind::Object
        ));
        assert!(!blocked(
            &r,
            "https://x.example/movie.swf?x",
            "x.example",
            Kind::Object
        ));
        assert!(blocked(
            &r,
            "https://x.example/q?a=1&ad_type=2",
            "x.example",
            Kind::Xhr
        ));
    }

    #[test]
    fn options_narrow_the_rules() {
        let r = rules(&[
            "||cdn.example/ads/$script,third-party",
            "||tracker.example^$image,domain=news.example|~sport.news.example",
            "||pixel.example^$~image",
        ]);
        assert!(blocked(
            &r,
            "https://cdn.example/ads/a.js",
            "site.example",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://cdn.example/ads/a.png",
            "site.example",
            Kind::Image
        ));
        // First party: not this rule's.
        assert!(!blocked(
            &r,
            "https://cdn.example/ads/a.js",
            "www.cdn.example",
            Kind::Script
        ));
        assert!(blocked(
            &r,
            "https://tracker.example/p.gif",
            "news.example",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://tracker.example/p.gif",
            "m.news.example",
            Kind::Image
        ));
        assert!(!blocked(
            &r,
            "https://tracker.example/p.gif",
            "sport.news.example",
            Kind::Image
        ));
        assert!(!blocked(
            &r,
            "https://tracker.example/p.gif",
            "other.example",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://pixel.example/x.js",
            "a.example",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://pixel.example/x.gif",
            "a.example",
            Kind::Image
        ));
    }

    #[test]
    fn exceptions_let_through_unless_important() {
        let r = rules(&[
            "||ads.example^",
            "@@||ads.example/needed.js$script",
            "||evil.example^$important",
            "@@||evil.example^",
        ]);
        assert!(blocked(
            &r,
            "https://ads.example/banner.js",
            "a.example",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://ads.example/needed.js",
            "a.example",
            Kind::Script
        ));
        assert!(blocked(
            &r,
            "https://evil.example/x",
            "a.example",
            Kind::Script
        ));
        assert!(r.excepts(
            "https://ads.example/needed.js",
            "ads.example",
            "a.example",
            Kind::Script
        ));
    }

    #[test]
    fn document_exceptions_turn_a_page_off() {
        let r = rules(&["||ads.example^", "@@||shop.example^$document"]);
        assert!(r.page_allowed("https://shop.example/cart", "shop.example"));
        assert!(!r.page_allowed("https://news.example/", "news.example"));
    }

    #[test]
    fn what_is_not_done_is_left_out() {
        let mut r = NetRules::default();
        assert_eq!(r.add_line("! a comment"), Parsed::NotNetwork);
        assert_eq!(r.add_line("example.com##.ad"), Parsed::NotNetwork);
        assert_eq!(
            r.add_line("||a.example^$redirect=noop.js"),
            Parsed::Unsupported
        );
        assert_eq!(r.add_line("||a.example^$popup"), Parsed::Unsupported);
        assert_eq!(r.add_line("/ads?[0-9]+/"), Parsed::Unsupported);
        assert_eq!(r.add_line("||a.example^$document"), Parsed::Unsupported);
        // Too short to mean anything.
        assert_eq!(r.add_line("*"), Parsed::Unsupported);
        assert_eq!(r.add_line("ad"), Parsed::Unsupported);
        assert!(r.is_empty());
        // Never the page itself.
        let r = rules(&["||a.example^"]);
        assert!(!blocked(
            &r,
            "https://a.example/",
            "a.example",
            Kind::Document
        ));
    }

    #[test]
    fn rules_are_found_through_their_tokens_and_without() {
        let r = rules(&["||adserver.example^", "*/advert-*", "-ad-banner."]);
        assert!(r.untokened.len() <= 1);
        assert!(blocked(
            &r,
            "https://adserver.example/x",
            "a.example",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://a.example/x/advert-1.png",
            "a.example",
            Kind::Image
        ));
        assert!(blocked(
            &r,
            "https://a.example/img-ad-banner.png",
            "a.example",
            Kind::Image
        ));
        assert!(!blocked(
            &r,
            "https://a.example/plain.png",
            "a.example",
            Kind::Image
        ));
    }

    #[test]
    fn the_matcher_backtracks_and_ends_well() {
        assert!(matches_at(b"a*b*c", b"axxbyyc", true));
        assert!(!matches_at(b"a*b*c", b"axxbyy", true));
        assert!(matches_at(b"ab^", b"ab", true));
        assert!(matches_at(b"ab^", b"ab/", false));
        assert!(!matches_at(b"ab^", b"abc", false));
        // A long address with many near misses ends in time.
        let text = "a".repeat(5000);
        assert!(!matches_at(b"*a*a*a*b", text.as_bytes(), false));
    }

    #[test]
    fn all_and_document_exceptions_also_allow_subresources() {
        let r = rules(&[
            "||cdn.example^",
            "@@||cdn.example^$all,domain=ivi.ru",
            "@@||api.example^$document,script",
            "||api.example^",
        ]);
        // `$all` whitelists subresources requested from ivi.ru without disabling
        // blocking on ivi.ru itself.
        assert!(!r.page_allowed("https://www.ivi.ru/watch/1", "www.ivi.ru"));
        assert!(!blocked(
            &r,
            "https://cdn.example/player.js",
            "www.ivi.ru",
            Kind::Script
        ));
        assert!(r.excepts(
            "https://cdn.example/player.js",
            "cdn.example",
            "www.ivi.ru",
            Kind::Script
        ));
        // Still blocked on unrelated pages.
        assert!(blocked(
            &r,
            "https://cdn.example/player.js",
            "other.example",
            Kind::Script
        ));
        // `$document,script` allows both the document and script subresources.
        assert!(r.page_allowed("https://api.example/", "api.example"));
        assert!(!blocked(
            &r,
            "https://api.example/sdk.js",
            "news.example",
            Kind::Script
        ));
        assert!(blocked(
            &r,
            "https://api.example/pixel.gif",
            "news.example",
            Kind::Image
        ));
    }

    #[test]
    fn entity_domains_match_tlds_and_negations() {
        let r = rules(&[
            "||tracker.example^$domain=yandex.*|google.*",
            "||player-cdn.example^$domain=~ivi.*",
        ]);
        assert!(blocked(
            &r,
            "https://tracker.example/a.js",
            "music.yandex.ru",
            Kind::Script
        ));
        assert!(blocked(
            &r,
            "https://tracker.example/a.js",
            "yandex.com.tr",
            Kind::Script
        ));
        assert!(blocked(
            &r,
            "https://tracker.example/a.js",
            "www.google.co.uk",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://tracker.example/a.js",
            "notyandex.ru",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://tracker.example/a.js",
            "yandex.evil.example.com",
            Kind::Script
        ));
        // Negated entity domain must protect ivi.ru and ivi.tv.
        assert!(!blocked(
            &r,
            "https://player-cdn.example/drm.js",
            "www.ivi.ru",
            Kind::Script
        ));
        assert!(!blocked(
            &r,
            "https://player-cdn.example/drm.js",
            "www.ivi.tv",
            Kind::Script
        ));
        assert!(blocked(
            &r,
            "https://player-cdn.example/drm.js",
            "other.example",
            Kind::Script
        ));
    }

    #[test]
    fn regex_with_options_and_adguard_extended_rules_are_not_misread() {
        let mut r = NetRules::default();
        assert_eq!(
            r.add_line("/ads[0-9]+\\.js/$script,3p"),
            Parsed::Unsupported
        );
        assert_eq!(
            r.add_line("/^https:\\/\\/ad\\.example\\//$script"),
            Parsed::Unsupported
        );
        assert_eq!(r.add_line("ivi.ru$$script"), Parsed::NotNetwork);
        assert_eq!(r.add_line("ivi.ru$@$script"), Parsed::NotNetwork);
        assert_eq!(
            r.add_line("ivi.ru#@%#//scriptlet('set-constant','a','1')"),
            Parsed::NotNetwork
        );
        assert_eq!(
            r.add_line("ivi.ru#@$#body{overflow:auto!important}"),
            Parsed::NotNetwork
        );
        assert_eq!(
            r.add_line("ivi.ru#@?#.ad:contains(promo)"),
            Parsed::NotNetwork
        );
        assert!(r.is_empty());
    }

    #[test]
    fn document_exceptions_are_token_indexed_and_long_urls_stay_bounded() {
        let mut r = NetRules::default();
        for i in 0..3000 {
            assert_eq!(
                r.add_line(&format!("@@||site{i:04}.org^$document")),
                Parsed::Rule
            );
        }
        assert!(r.document_untokened.is_empty());
        assert_eq!(r.document_index.len(), 3000);
        assert!(r.page_allowed("https://site2499.org/watch", "site2499.org"));
        assert!(!r.page_allowed("https://other.org/watch", "other.org"));

        // A rule containing only common tokens still gets indexed via fallback.
        assert_eq!(r.add_line("||www.com/js^$script"), Parsed::Rule);
        assert!(r.untokened.is_empty());

        // Megabyte data: URLs never scan tokens past MAX_MATCHED.
        let mut huge = String::from("data:text/plain;base64,");
        huge.push_str(&"A".repeat(MAX_MATCHED + 64 * 1024));
        huge.push_str("/never-scanned-token/");
        assert!(!tokens(&huge).any(|t| t == "scanned"));
    }

    #[test]
    fn badfilter_cancels_matching_rules_regardless_of_order() {
        let mut r = NetRules::default();
        assert_eq!(
            r.add_line("||cdn.example/widget.js$script,domain=b.test|a.test"),
            Parsed::Rule
        );
        assert!(blocked(
            &r,
            "https://cdn.example/widget.js",
            "a.test",
            Kind::Script
        ));
        // Disable regardless of domain option ordering.
        assert_eq!(
            r.add_line("||cdn.example/widget.js$domain=a.test|b.test,script,badfilter"),
            Parsed::Rule
        );
        assert!(!blocked(
            &r,
            "https://cdn.example/widget.js",
            "a.test",
            Kind::Script
        ));
        // Badfilter declared before the rule also cancels it.
        assert_eq!(
            r.add_line("||early.example/ad.js$script,badfilter"),
            Parsed::Rule
        );
        assert_eq!(r.add_line("||early.example/ad.js$script"), Parsed::Rule);
        assert!(!blocked(
            &r,
            "https://early.example/ad.js",
            "site.test",
            Kind::Script
        ));
        // Unrelated rules remain active.
        assert_eq!(r.add_line("||other.example/ad.js$script"), Parsed::Rule);
        assert!(blocked(
            &r,
            "https://other.example/ad.js",
            "site.test",
            Kind::Script
        ));
        // Exception badfilter re-enables blocking.
        assert_eq!(r.add_line("@@||other.example/ad.js$script"), Parsed::Rule);
        assert!(!blocked(
            &r,
            "https://other.example/ad.js",
            "site.test",
            Kind::Script
        ));
        assert_eq!(
            r.add_line("@@||other.example/ad.js$script,badfilter"),
            Parsed::Rule
        );
        assert!(blocked(
            &r,
            "https://other.example/ad.js",
            "site.test",
            Kind::Script
        ));
        // Duplicate domains in $domain= normalize identically.
        assert_eq!(
            r.add_line("||dup.example/ad.js$script,domain=a.test|a.test|b.test"),
            Parsed::Rule
        );
        assert_eq!(
            r.add_line("||dup.example/ad.js$script,domain=b.test|a.test,badfilter"),
            Parsed::Rule
        );
        assert!(!blocked(
            &r,
            "https://dup.example/ad.js",
            "a.test",
            Kind::Script
        ));
    }
}
