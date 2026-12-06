//! `chrome.declarativeNetRequest`: the rules an extension gives the browser
//! to block, allow, upgrade or redirect requests - what the content blockers
//! of Manifest V3 are made of - and their matching against a request.
//!
//! An extension's rules come from its static rule sets (files its manifest
//! names in `declarative_net_request.rule_resources`, those enabled), its
//! dynamic rules (kept in its data folder) and its session rules (this run
//! of the browser). For a request, each extension's best matching rule is
//! taken - the highest `priority`, then `allow`/`allowAllRequests` over
//! `block` over `upgradeScheme` over `redirect`, as in Chrome - and across
//! extensions a block wins, then a redirect, then an upgrade.
//!
//! A `regexFilter` is RE2's syntax, as Rust's `regex` reads it (the same:
//! no back-references, no look-around), within a size limit as Chrome's.
//!
//! `modifyHeaders` changes the headers of the request and of the response
//! (`set`, `append`, `remove`); every matching rule applies, the higher
//! priority first, and a header a higher rule set or removed is not touched
//! by a lower one. The engine's network layer makes the changes.

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Map, Value};

/// What a request is, as `resourceTypes` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    MainFrame,
    SubFrame,
    Stylesheet,
    Script,
    Image,
    Font,
    Object,
    XmlHttpRequest,
    Ping,
    CspReport,
    Media,
    WebSocket,
    WebTransport,
    WebBundle,
    Other,
}

impl ResourceType {
    pub fn parse(name: &str) -> Option<ResourceType> {
        Some(match name {
            "main_frame" => ResourceType::MainFrame,
            "sub_frame" => ResourceType::SubFrame,
            "stylesheet" => ResourceType::Stylesheet,
            "script" => ResourceType::Script,
            "image" => ResourceType::Image,
            "font" => ResourceType::Font,
            "object" => ResourceType::Object,
            "xmlhttprequest" => ResourceType::XmlHttpRequest,
            "ping" => ResourceType::Ping,
            "csp_report" => ResourceType::CspReport,
            "media" => ResourceType::Media,
            "websocket" => ResourceType::WebSocket,
            "webtransport" => ResourceType::WebTransport,
            "webbundle" => ResourceType::WebBundle,
            "other" => ResourceType::Other,
            _ => return None,
        })
    }

    /// The name `webRequest` gives the type (those it has no name for are
    /// "other").
    pub fn as_str(self) -> &'static str {
        match self {
            ResourceType::MainFrame => "main_frame",
            ResourceType::SubFrame => "sub_frame",
            ResourceType::Stylesheet => "stylesheet",
            ResourceType::Script => "script",
            ResourceType::Image => "image",
            ResourceType::Font => "font",
            ResourceType::Object => "object",
            ResourceType::XmlHttpRequest => "xmlhttprequest",
            ResourceType::Ping => "ping",
            ResourceType::CspReport => "csp_report",
            ResourceType::Media => "media",
            ResourceType::WebSocket => "websocket",
            ResourceType::WebTransport | ResourceType::WebBundle | ResourceType::Other => "other",
        }
    }

    fn is_frame(self) -> bool {
        matches!(self, ResourceType::MainFrame | ResourceType::SubFrame)
    }
}

/// A request, as the engine's layer describes it.
#[derive(Debug, Clone)]
pub struct RequestInfo<'a> {
    pub url: &'a url::Url,
    /// Upper case (`GET`, `POST`...).
    pub method: &'a str,
    pub resource_type: ResourceType,
    /// The host of the document that made the request (none for a page the
    /// user went to).
    pub initiator: Option<&'a str>,
    /// The request's site is not the initiator's (the engine knows the
    /// public suffixes; a request without an initiator is first party).
    pub third_party: bool,
    pub tab: Option<u64>,
    /// The headers the request has as the engine hands it over (name,
    /// value); `webRequest.onBeforeSendHeaders` tells them.
    pub headers: &'a [(String, String)],
}

/// What a rule does.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Block,
    Allow,
    AllowAllRequests,
    UpgradeScheme,
    Redirect(Redirect),
    /// Changes of the request's headers.
    ModifyHeaders(Vec<HeaderEdit>),
}

/// One change of a header of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderEdit {
    /// Of the response to come, not of the request.
    pub response: bool,
    /// Lower case.
    pub name: String,
    pub change: HeaderChange,
    /// For `Set` and `Append`.
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderChange {
    Set,
    Append,
    Remove,
}

impl HeaderChange {
    /// The word `net` messages call it by.
    pub fn word(self) -> &'static str {
        match self {
            HeaderChange::Set => "set",
            HeaderChange::Append => "append",
            HeaderChange::Remove => "remove",
        }
    }
}

/// Headers the browser alone sets: no rule may change them (the message's
/// framing and the connection's, and what authenticates to a proxy).
pub const FIXED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "proxy-authorization",
    "proxy-connection",
];

/// The headers of a response no rule may change (what its body is read by).
pub const FIXED_RESPONSE_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "content-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
];

fn header_edits(action: &Value) -> Result<Vec<HeaderEdit>, NotTaken> {
    let invalid = |why: &str| NotTaken::Invalid(why.to_string());
    let lists = |key: &str| {
        action
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let (requests, responses) = (lists("requestHeaders"), lists("responseHeaders"));
    if requests.is_empty() && responses.is_empty() {
        return Err(invalid(
            "A modifyHeaders rule needs requestHeaders or responseHeaders.",
        ));
    }
    let mut edits = Vec::new();
    for (response, each) in requests
        .iter()
        .map(|each| (false, each))
        .chain(responses.iter().map(|each| (true, each)))
    {
        let name = each
            .get("header")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("A header change needs the header's name."))?
            .to_ascii_lowercase();
        let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
        let fixed = if response {
            FIXED_RESPONSE_HEADERS
        } else {
            FIXED_HEADERS
        };
        if name.is_empty() || !name.chars().all(token) || fixed.contains(&name.as_str()) {
            return Err(invalid("A header that cannot be changed."));
        }
        let change = match each.get("operation").and_then(Value::as_str) {
            Some("set") => HeaderChange::Set,
            Some("append") => HeaderChange::Append,
            Some("remove") => HeaderChange::Remove,
            _ => return Err(invalid("A header change needs an operation.")),
        };
        let value = each
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if change != HeaderChange::Remove
            && (each.get("value").is_none() || value.contains(['\r', '\n', '\0']))
        {
            return Err(invalid("A set or append needs a value of one line."));
        }
        edits.push(HeaderEdit {
            response,
            name,
            change,
            value,
        });
    }
    Ok(edits)
}

impl Action {
    /// Its rank among rules of the same priority (lower first).
    fn rank(&self) -> u8 {
        match self {
            Action::Allow | Action::AllowAllRequests => 0,
            Action::Block => 1,
            Action::UpgradeScheme => 2,
            Action::Redirect(_) => 3,
            Action::ModifyHeaders(_) => 4,
        }
    }
}

/// Where a redirect goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Redirect {
    Url(String),
    /// A path in the extension (`/page.html`).
    ExtensionPath(String),
    Transform(Value),
    /// The address the rule's `regexFilter` matched, with its match put in
    /// `regexSubstitution` (`\0` to `\9`).
    RegexSubstitution(Pattern, String),
}

/// A rule's regular expression.
#[derive(Debug, Clone)]
pub struct Pattern(regex::Regex);

impl PartialEq for Pattern {
    fn eq(&self, other: &Pattern) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

/// The most a rule's regular expression may take, compiled, as Chrome
/// limits its own (RE2's program memory).
const REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// Why a regular expression is not taken (`isRegexSupported`'s reasons).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegexRefused {
    SyntaxError,
    MemoryLimitExceeded,
}

impl RegexRefused {
    pub fn as_str(self) -> &'static str {
        match self {
            RegexRefused::SyntaxError => "syntaxError",
            RegexRefused::MemoryLimitExceeded => "memoryLimitExceeded",
        }
    }
}

/// Compiles a rule's regular expression.
pub fn compile_regex(text: &str, case_sensitive: bool) -> Result<Pattern, RegexRefused> {
    regex::RegexBuilder::new(text)
        .case_insensitive(!case_sensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map(Pattern)
        .map_err(|error| match error {
            regex::Error::CompiledTooBig(_) => RegexRefused::MemoryLimitExceeded,
            _ => RegexRefused::SyntaxError,
        })
}

/// `regexSubstitution` with what `pattern` matched in `url`: `\0` the
/// whole match, `\1` to `\9` its groups, `\\` a backslash. The match is
/// put in place within the address, as Chrome does.
fn substituted(pattern: &Pattern, substitution: &str, url: &str) -> Option<String> {
    let captures = pattern.0.captures(url)?;
    let whole = captures.get(0)?;
    let mut replaced = String::new();
    let mut chars = substitution.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            replaced.push(c);
            continue;
        }
        match chars.next() {
            Some(digit @ '0'..='9') => {
                let group = digit as usize - '0' as usize;
                if let Some(text) = captures.get(group) {
                    replaced.push_str(text.as_str());
                }
            }
            Some('\\') => replaced.push('\\'),
            Some(other) => {
                replaced.push('\\');
                replaced.push(other);
            }
            None => replaced.push('\\'),
        }
    }
    Some(format!(
        "{}{replaced}{}",
        &url[..whole.start()],
        &url[whole.end()..]
    ))
}

/// One rule, read.
#[derive(Debug, Clone)]
pub struct Rule {
    pub id: i64,
    pub priority: i64,
    pub action: Action,
    filter: Option<UrlFilter>,
    regex: Option<Pattern>,
    request_domains: Vec<String>,
    excluded_request_domains: Vec<String>,
    initiator_domains: Option<Vec<String>>,
    excluded_initiator_domains: Vec<String>,
    resource_types: Option<Vec<ResourceType>>,
    excluded_resource_types: Vec<ResourceType>,
    request_methods: Option<Vec<String>>,
    excluded_request_methods: Vec<String>,
    domain_type: Option<bool>,
    /// The rule as given (what `getDynamicRules` gives back).
    source: Value,
}

/// Why a rule is not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotTaken {
    /// Wrong: `updateDynamicRules` fails with this.
    Invalid(String),
    /// Right, and something the browser does not do.
    Unsupported(&'static str),
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    value.and_then(Value::as_array).map(|list| {
        list.iter()
            .filter_map(Value::as_str)
            .map(|item| item.to_ascii_lowercase())
            .collect()
    })
}

fn types(value: Option<&Value>) -> Result<Option<Vec<ResourceType>>, NotTaken> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Ok(None);
    };
    list.iter()
        .map(|item| {
            item.as_str()
                .and_then(ResourceType::parse)
                .ok_or_else(|| NotTaken::Invalid(format!("{item} is not a resource type")))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

impl Rule {
    pub fn parse(value: &Value) -> Result<Rule, NotTaken> {
        let invalid = |words: &str| NotTaken::Invalid(words.to_string());
        let id = value
            .get("id")
            .and_then(Value::as_i64)
            .filter(|id| *id >= 1)
            .ok_or_else(|| invalid("A rule's id must be a number of 1 or more."))?;
        let priority = match value.get("priority") {
            None => 1,
            Some(priority) => priority
                .as_i64()
                .filter(|priority| *priority >= 1)
                .ok_or_else(|| invalid("A rule's priority must be a number of 1 or more."))?,
        };
        let condition = value
            .get("condition")
            .ok_or_else(|| invalid("A rule needs a condition."))?;
        let case_sensitive = condition
            .get("isUrlFilterCaseSensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let regex = match condition.get("regexFilter") {
            None => None,
            Some(text) => {
                if condition.get("urlFilter").is_some() {
                    return Err(invalid(
                        "A rule has a urlFilter or a regexFilter, not both.",
                    ));
                }
                let text = text
                    .as_str()
                    .filter(|text| !text.is_empty() && text.is_ascii())
                    .ok_or_else(|| invalid("A regexFilter must be ASCII text, not empty."))?;
                Some(compile_regex(text, case_sensitive).map_err(|refused| {
                    NotTaken::Invalid(format!(
                        "The regexFilter is not taken: {}.",
                        refused.as_str()
                    ))
                })?)
            }
        };
        let action = value
            .get("action")
            .ok_or_else(|| invalid("A rule needs an action."))?;
        let action = match action.get("type").and_then(Value::as_str) {
            Some("block") => Action::Block,
            Some("allow") => Action::Allow,
            Some("allowAllRequests") => Action::AllowAllRequests,
            Some("upgradeScheme") => Action::UpgradeScheme,
            Some("redirect") => {
                let redirect = action
                    .get("redirect")
                    .ok_or_else(|| invalid("A redirect rule needs its redirect."))?;
                if let Some(url) = redirect.get("url").and_then(Value::as_str) {
                    let parsed = url::Url::parse(url)
                        .map_err(|_| invalid("A redirect's url must be an address."))?;
                    if parsed.scheme() == "javascript" {
                        return Err(invalid("A redirect may not go to a script."));
                    }
                    Action::Redirect(Redirect::Url(url.to_string()))
                } else if let Some(path) = redirect.get("extensionPath").and_then(Value::as_str) {
                    if !path.starts_with('/') {
                        return Err(invalid("An extensionPath starts with a /."));
                    }
                    Action::Redirect(Redirect::ExtensionPath(path.to_string()))
                } else if let Some(transform) = redirect.get("transform") {
                    Action::Redirect(Redirect::Transform(transform.clone()))
                } else if let Some(substitution) =
                    redirect.get("regexSubstitution").and_then(Value::as_str)
                {
                    let pattern = regex.clone().ok_or_else(|| {
                        invalid("A regexSubstitution needs the rule's regexFilter.")
                    })?;
                    Action::Redirect(Redirect::RegexSubstitution(
                        pattern,
                        substitution.to_string(),
                    ))
                } else {
                    return Err(invalid(
                        "A redirect needs a url, an extensionPath or a transform.",
                    ));
                }
            }
            Some("modifyHeaders") => Action::ModifyHeaders(header_edits(action)?),
            _ => return Err(invalid("Unknown action type.")),
        };
        let filter = match condition.get("urlFilter") {
            None => None,
            Some(text) => {
                let text = text
                    .as_str()
                    .filter(|text| !text.is_empty() && text.is_ascii())
                    .ok_or_else(|| invalid("A urlFilter must be ASCII text, not empty."))?;
                Some(UrlFilter::parse(text, case_sensitive))
            }
        };
        // `domains` and `excludedDomains` are the older names.
        let initiator_domains = strings(condition.get("initiatorDomains"))
            .or_else(|| strings(condition.get("domains")));
        let excluded_initiator_domains = strings(condition.get("excludedInitiatorDomains"))
            .or_else(|| strings(condition.get("excludedDomains")))
            .unwrap_or_default();
        let resource_types = types(condition.get("resourceTypes"))?;
        let excluded_resource_types =
            types(condition.get("excludedResourceTypes"))?.unwrap_or_default();
        if resource_types.as_ref().is_some_and(Vec::is_empty) {
            return Err(invalid("resourceTypes may not be empty."));
        }
        if action == Action::AllowAllRequests
            && !resource_types
                .as_ref()
                .is_some_and(|list| list.iter().all(|kind| kind.is_frame()))
        {
            return Err(invalid(
                "allowAllRequests is for main_frame and sub_frame only.",
            ));
        }
        let upper = |value: Option<&Value>| {
            strings(value).map(|list| list.into_iter().map(|m| m.to_ascii_uppercase()).collect())
        };
        Ok(Rule {
            id,
            priority,
            action,
            filter,
            regex,
            request_domains: strings(condition.get("requestDomains")).unwrap_or_default(),
            excluded_request_domains: strings(condition.get("excludedRequestDomains"))
                .unwrap_or_default(),
            initiator_domains,
            excluded_initiator_domains,
            resource_types,
            excluded_resource_types,
            request_methods: upper(condition.get("requestMethods")),
            excluded_request_methods: upper(condition.get("excludedRequestMethods"))
                .unwrap_or_default(),
            domain_type: match condition.get("domainType").and_then(Value::as_str) {
                Some("thirdParty") => Some(true),
                Some("firstParty") => Some(false),
                _ => None,
            },
            source: value.clone(),
        })
    }

    pub fn source(&self) -> &Value {
        &self.source
    }

    /// The domains a request's host must be under for this rule to match,
    /// if it names any: what the rule is found by.
    fn keys(&self) -> Vec<&str> {
        if !self.request_domains.is_empty() {
            return self.request_domains.iter().map(String::as_str).collect();
        }
        match &self.filter {
            Some(filter) => filter.domain().into_iter().collect(),
            None => Vec::new(),
        }
    }

    fn matches(&self, request: &RequestInfo) -> bool {
        let host = request.url.host_str().unwrap_or("").to_ascii_lowercase();
        let under =
            |domains: &[String], host: &str| domains.iter().any(|domain| is_under(host, domain));
        if !self.request_domains.is_empty() && !under(&self.request_domains, &host) {
            return false;
        }
        if under(&self.excluded_request_domains, &host) {
            return false;
        }
        let initiator = request.initiator.unwrap_or("").to_ascii_lowercase();
        if let Some(domains) = &self.initiator_domains {
            if request.initiator.is_none() || !under(domains, &initiator) {
                return false;
            }
        }
        if request.initiator.is_some() && under(&self.excluded_initiator_domains, &initiator) {
            return false;
        }
        match &self.resource_types {
            Some(list) if !list.contains(&request.resource_type) => return false,
            // With neither list, every type but the top document.
            None if self.excluded_resource_types.is_empty()
                && request.resource_type == ResourceType::MainFrame =>
            {
                return false
            }
            _ => {}
        }
        if self
            .excluded_resource_types
            .contains(&request.resource_type)
        {
            return false;
        }
        let method = request.method.to_ascii_uppercase();
        if let Some(methods) = &self.request_methods {
            if !methods.contains(&method) {
                return false;
            }
        }
        if self.excluded_request_methods.contains(&method) {
            return false;
        }
        if let Some(third) = self.domain_type {
            if third != request.third_party {
                return false;
            }
        }
        if let Some(pattern) = &self.regex {
            return pattern.0.is_match(request.url.as_str());
        }
        match &self.filter {
            Some(filter) => filter.matches(request.url),
            None => true,
        }
    }
}

/// Is `host` `domain` or under it?
fn is_under(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

/// A `urlFilter`: `*` any characters, `^` a separator (or the end), `|` at
/// the start or end anchors there, `||` at the start anchors at the host or
/// one of its parent domains.
#[derive(Debug, Clone)]
struct UrlFilter {
    domain_anchor: bool,
    start_anchor: bool,
    end_anchor: bool,
    body: Vec<u8>,
    case_sensitive: bool,
    /// Its longest run of plain characters: an address without it cannot
    /// match, and that is found much faster than the pattern is tried.
    literal: Vec<u8>,
}

impl UrlFilter {
    fn parse(text: &str, case_sensitive: bool) -> UrlFilter {
        let (domain_anchor, rest) = match text.strip_prefix("||") {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (start_anchor, rest) = match (domain_anchor, rest.strip_prefix('|')) {
            (false, Some(rest)) => (true, rest),
            _ => (false, rest),
        };
        let (end_anchor, rest) = match rest.strip_suffix('|') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let body = if case_sensitive {
            rest.as_bytes().to_vec()
        } else {
            rest.to_ascii_lowercase().into_bytes()
        };
        let literal = body
            .split(|byte| matches!(byte, b'*' | b'^'))
            .max_by_key(|run| run.len())
            .unwrap_or(&[])
            .to_vec();
        UrlFilter {
            domain_anchor,
            start_anchor,
            end_anchor,
            body,
            case_sensitive,
            literal,
        }
    }

    /// Three characters every address it matches contains (lower case).
    fn trigram(&self) -> Option<[u8; 3]> {
        let at = self.literal.len().checked_sub(3)?;
        let run = &self.literal[at..];
        Some([
            run[0].to_ascii_lowercase(),
            run[1].to_ascii_lowercase(),
            run[2].to_ascii_lowercase(),
        ])
    }

    /// For `||example.com^...` (or `/`, `:` after the domain):
    /// `example.com`, what the rule is indexed by. Not for `||example.com`
    /// alone, which matches `example.com.other` too.
    fn domain(&self) -> Option<&str> {
        if !self.domain_anchor {
            return None;
        }
        let end = self.body.iter().position(|byte| {
            !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        })?;
        if !matches!(self.body[end], b'^' | b'/' | b':') {
            return None;
        }
        let domain = std::str::from_utf8(&self.body[..end]).ok()?;
        (!domain.is_empty() && !domain.bytes().any(|b| b.is_ascii_uppercase())).then_some(domain)
    }

    fn matches(&self, url: &url::Url) -> bool {
        let text = if self.case_sensitive {
            url.as_str().to_string()
        } else {
            url.as_str().to_ascii_lowercase()
        };
        let text = text.as_bytes();
        if !self.literal.is_empty()
            && !text
                .windows(self.literal.len())
                .any(|window| window == self.literal.as_slice())
        {
            return false;
        }
        if self.domain_anchor {
            // At the host's start, or after a dot in the host.
            let Some(host) = url.host_str() else {
                return false;
            };
            let Some(start) = url.as_str().find(host) else {
                return false;
            };
            let host_end = start + host.len();
            (start..host_end)
                .filter(|&at| at == start || text[at - 1] == b'.')
                .any(|at| self.matches_at(text, at))
        } else if self.start_anchor {
            self.matches_at(text, 0)
        } else {
            (0..=text.len()).any(|at| self.matches_at(text, at))
        }
    }

    fn matches_at(&self, text: &[u8], at: usize) -> bool {
        glob(&self.body, &text[at..], self.end_anchor)
    }
}

fn is_separator(byte: u8) -> bool {
    !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'%'))
}

/// Does `pattern` match the start of `text` (all of it, with `end`)?
fn glob(pattern: &[u8], text: &[u8], end: bool) -> bool {
    match pattern.first() {
        None => !end || text.is_empty(),
        Some(b'*') => {
            let rest = &pattern[1..];
            (0..=text.len()).any(|skip| glob(rest, &text[skip..], end))
        }
        Some(b'^') => match text.first() {
            // A separator, or the end of the address.
            None => glob(&pattern[1..], text, end),
            Some(&byte) => is_separator(byte) && glob(&pattern[1..], &text[1..], end),
        },
        Some(&want) => text.first() == Some(&want) && glob(&pattern[1..], &text[1..], end),
    }
}

/// Rules indexed by the domain they are for.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    rules: Vec<Rule>,
    by_domain: HashMap<String, Vec<usize>>,
    /// Rules found by three characters their `urlFilter` must contain
    /// (lower case): an address without them cannot match.
    by_trigram: HashMap<[u8; 3], Vec<usize>>,
    anywhere: Vec<usize>,
    /// Rules not taken because the browser does not do what they ask, by
    /// what that is.
    pub skipped: BTreeMap<&'static str, usize>,
    /// Rules not taken because they are wrong.
    pub invalid: usize,
}

impl RuleSet {
    /// Reads a list of rules; those not taken are counted.
    pub fn read(list: &Value) -> RuleSet {
        let mut set = RuleSet::default();
        for value in list.as_array().into_iter().flatten() {
            match Rule::parse(value) {
                Ok(rule) => set.push(rule),
                Err(NotTaken::Unsupported(what)) => *set.skipped.entry(what).or_default() += 1,
                Err(NotTaken::Invalid(_)) => set.invalid += 1,
            }
        }
        set
    }

    pub fn push(&mut self, rule: Rule) {
        let index = self.rules.len();
        let keys: Vec<String> = rule.keys().into_iter().map(str::to_string).collect();
        if keys.is_empty() {
            match rule.filter.as_ref().and_then(UrlFilter::trigram) {
                Some(trigram) => self.by_trigram.entry(trigram).or_default().push(index),
                None => self.anywhere.push(index),
            }
        } else {
            for key in keys {
                self.by_domain.entry(key).or_default().push(index);
            }
        }
        self.rules.push(rule);
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The rules that may match a request to `url` (at `host`).
    fn candidates<'a>(&'a self, host: &str, url: &str) -> impl Iterator<Item = &'a Rule> + 'a {
        let mut found: Vec<usize> = self.anywhere.clone();
        if !self.by_trigram.is_empty() {
            let lower = url.to_ascii_lowercase();
            for window in lower.as_bytes().windows(3) {
                if let Some(list) = self.by_trigram.get(&[window[0], window[1], window[2]]) {
                    found.extend(list);
                }
            }
        }
        let mut rest = host;
        loop {
            if let Some(list) = self.by_domain.get(rest) {
                found.extend(list);
            }
            match rest.split_once('.') {
                Some((_, parent)) => rest = parent,
                None => break,
            }
        }
        found.sort_unstable();
        found.dedup();
        found.into_iter().map(move |index| &self.rules[index])
    }
}

/// The better of two matching rules: the higher priority, then the action
/// that ranks first.
fn better<'a>(a: Option<&'a Rule>, b: &'a Rule) -> &'a Rule {
    match a {
        None => b,
        Some(a) => {
            if (b.priority, std::cmp::Reverse(b.action.rank()))
                > (a.priority, std::cmp::Reverse(a.action.rank()))
            {
                b
            } else {
                a
            }
        }
    }
}

/// The best rule of `sets` matching `request`.
pub fn best<'a>(
    sets: impl Iterator<Item = &'a RuleSet>,
    request: &RequestInfo,
) -> Option<&'a Rule> {
    let host = request.url.host_str().unwrap_or("").to_ascii_lowercase();
    let mut chosen: Option<&Rule> = None;
    for set in sets {
        for rule in set.candidates(&host, request.url.as_str()) {
            if !matches!(rule.action, Action::ModifyHeaders(_)) && rule.matches(request) {
                chosen = Some(better(chosen, rule));
            }
        }
    }
    chosen
}

/// The header changes of the rules of `sets` matching `request` with a
/// priority above `above` (an allow rule's), in the order they apply: the
/// highest priority first; a header one set or removed is left alone by the
/// rest, and appends add up.
pub fn header_edits_for<'a>(
    sets: impl Iterator<Item = &'a RuleSet>,
    request: &RequestInfo,
    above: Option<i64>,
) -> Vec<HeaderEdit> {
    let host = request.url.host_str().unwrap_or("").to_ascii_lowercase();
    let mut rules: Vec<&Rule> = Vec::new();
    for set in sets {
        for rule in set.candidates(&host, request.url.as_str()) {
            if matches!(rule.action, Action::ModifyHeaders(_))
                && above.is_none_or(|floor| rule.priority > floor)
                && rule.matches(request)
            {
                rules.push(rule);
            }
        }
    }
    rules.sort_by_key(|rule| std::cmp::Reverse(rule.priority));
    let mut settled: Vec<(bool, String)> = Vec::new();
    let mut out = Vec::new();
    for rule in rules {
        let Action::ModifyHeaders(edits) = &rule.action else {
            continue;
        };
        let mut here = Vec::new();
        for edit in edits {
            if settled.contains(&(edit.response, edit.name.clone())) {
                continue;
            }
            if edit.change != HeaderChange::Append {
                here.push((edit.response, edit.name.clone()));
            }
            out.push(edit.clone());
        }
        settled.extend(here);
    }
    out
}

/// The address a redirect rule sends `url` to; None if it cannot be made
/// (a transform to something that is not an address).
pub fn redirected(redirect: &Redirect, url: &url::Url, extension: &str) -> Option<String> {
    match redirect {
        Redirect::Url(to) => Some(to.clone()),
        Redirect::ExtensionPath(path) => Some(format!("chrome-extension://{extension}{path}")),
        Redirect::Transform(transform) => transformed(transform, url),
        Redirect::RegexSubstitution(pattern, substitution) => {
            let to = substituted(pattern, substitution, url.as_str())?;
            // Only to an address, and never to a script.
            let parsed = url::Url::parse(&to).ok()?;
            (parsed.scheme() != "javascript").then_some(to)
        }
    }
}

fn transformed(transform: &Value, url: &url::Url) -> Option<String> {
    let mut out = url.clone();
    let text = |key: &str| transform.get(key).and_then(Value::as_str);
    if let Some(scheme) = text("scheme") {
        if !matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp") {
            return None;
        }
        out.set_scheme(scheme).ok()?;
    }
    if let Some(host) = text("host") {
        out.set_host(Some(host)).ok()?;
    }
    if let Some(port) = text("port") {
        if port.is_empty() {
            out.set_port(None).ok()?;
        } else {
            out.set_port(Some(port.parse().ok()?)).ok()?;
        }
    }
    if let Some(path) = text("path") {
        out.set_path(path);
    }
    if let Some(query) = text("query") {
        let query = query.strip_prefix('?').unwrap_or(query);
        out.set_query((!query.is_empty()).then_some(query));
    }
    if let Some(changes) = transform.get("queryTransform") {
        let remove = strings(changes.get("removeParams")).unwrap_or_default();
        let mut pairs: Vec<(String, String)> = out
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .filter(|(key, _)| !remove.iter().any(|gone| gone.eq_ignore_ascii_case(key)))
            .collect();
        for change in changes
            .get("addOrReplaceParams")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(key), Some(value)) = (
                change.get("key").and_then(Value::as_str),
                change.get("value").and_then(Value::as_str),
            ) else {
                continue;
            };
            let only_replace = change.get("replaceOnly").and_then(Value::as_bool) == Some(true);
            match pairs.iter_mut().find(|(k, _)| k == key) {
                Some(pair) => pair.1 = value.to_string(),
                None if !only_replace => pairs.push((key.to_string(), value.to_string())),
                None => {}
            }
        }
        if pairs.is_empty() {
            out.set_query(None);
        } else {
            out.query_pairs_mut().clear().extend_pairs(pairs);
        }
    }
    if let Some(fragment) = text("fragment") {
        let fragment = fragment.strip_prefix('#').unwrap_or(fragment);
        out.set_fragment((!fragment.is_empty()).then_some(fragment));
    }
    Some(out.to_string())
}

/// One extension's rules: its static rule sets (by id, enabled or not),
/// its dynamic and session rules.
#[derive(Debug, Clone, Default)]
pub struct ExtensionRules {
    /// Shared, not copied: a set can hold tens of thousands of rules, and
    /// the rules are copied before every change, to be put back if it is
    /// not kept.
    pub static_sets: BTreeMap<String, (bool, std::sync::Arc<RuleSet>)>,
    pub dynamic: RuleSet,
    pub session: RuleSet,
}

/// The most dynamic and session rules an extension may have.
pub const MOST_DYNAMIC_RULES: usize = 30_000;
pub const MOST_SESSION_RULES: usize = 5_000;

impl ExtensionRules {
    /// The rule sets the manifest names (`declarative_net_request`), read
    /// from the extension's folder; `enabled`: which are on, if the
    /// extension changed that (else the manifest's own choice).
    pub fn load(
        document: &Map<String, Value>,
        files_dir: &std::path::Path,
        enabled: Option<&[String]>,
    ) -> ExtensionRules {
        let mut rules = ExtensionRules::default();
        let resources = document
            .get("declarative_net_request")
            .and_then(|dnr| dnr.get("rule_resources"))
            .and_then(Value::as_array);
        for resource in resources.into_iter().flatten() {
            let (Some(id), Some(path)) = (
                resource.get("id").and_then(Value::as_str),
                resource.get("path").and_then(Value::as_str),
            ) else {
                continue;
            };
            let on = match enabled {
                Some(list) => list.iter().any(|each| each == id),
                None => resource
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            };
            let Some(path) = super::content_scripts::inner_path(path) else {
                continue;
            };
            let set = std::fs::read(files_dir.join(&path))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .map(|list| RuleSet::read(&list))
                .unwrap_or_default();
            rules
                .static_sets
                .insert(id.to_string(), (on, std::sync::Arc::new(set)));
        }
        rules
    }

    /// The sets that apply now.
    pub fn applying(&self) -> impl Iterator<Item = &RuleSet> {
        self.static_sets
            .values()
            .filter(|(on, _)| *on)
            .map(|(_, set)| &**set)
            .chain([&self.dynamic, &self.session])
    }

    pub fn enabled_ids(&self) -> Vec<String> {
        self.static_sets
            .iter()
            .filter(|(_, (on, _))| *on)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// `updateDynamicRules` / `updateSessionRules`: the rules with
    /// `removeRuleIds` go, then `addRules` come; all or nothing.
    pub fn update(&mut self, session: bool, options: &Value) -> Result<(), String> {
        let set = if session {
            &self.session
        } else {
            &self.dynamic
        };
        let remove: Vec<i64> = options
            .get("removeRuleIds")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let mut kept: Vec<Rule> = set
            .rules()
            .iter()
            .filter(|rule| !remove.contains(&rule.id))
            .cloned()
            .collect();
        for value in options
            .get("addRules")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let rule = match Rule::parse(value) {
                Ok(rule) => rule,
                Err(NotTaken::Invalid(words)) => return Err(words),
                Err(NotTaken::Unsupported(what)) => {
                    return Err(format!(
                        "Rules with {what} are not supported in Velocity yet."
                    ))
                }
            };
            if kept.iter().any(|other| other.id == rule.id) {
                return Err(format!(
                    "Rule with id {} does not have a unique ID.",
                    rule.id
                ));
            }
            kept.push(rule);
        }
        let most = if session {
            MOST_SESSION_RULES
        } else {
            MOST_DYNAMIC_RULES
        };
        if kept.len() > most {
            return Err(format!("At most {most} rules."));
        }
        let mut fresh = RuleSet::default();
        for rule in kept {
            fresh.push(rule);
        }
        if session {
            self.session = fresh;
        } else {
            self.dynamic = fresh;
        }
        Ok(())
    }

    /// `getDynamicRules` / `getSessionRules` (`ruleIds` to pick some).
    pub fn listed(&self, session: bool, filter: &Value) -> Value {
        let set = if session {
            &self.session
        } else {
            &self.dynamic
        };
        let wanted: Option<Vec<i64>> = filter
            .get("ruleIds")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect());
        Value::Array(
            set.rules()
                .iter()
                .filter(|rule| wanted.as_ref().is_none_or(|ids| ids.contains(&rule.id)))
                .map(|rule| rule.source().clone())
                .collect(),
        )
    }

    /// `updateEnabledRulesets`: all or nothing.
    pub fn set_enabled(&mut self, options: &Value) -> Result<(), String> {
        let ids = |key: &str| -> Vec<String> {
            options
                .get(key)
                .and_then(Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let (off, on) = (ids("disableRulesetIds"), ids("enableRulesetIds"));
        if let Some(unknown) = off
            .iter()
            .chain(on.iter())
            .find(|id| !self.static_sets.contains_key(*id))
        {
            return Err(format!("Invalid ruleset id: {unknown}."));
        }
        for id in off {
            if let Some((state, _)) = self.static_sets.get_mut(&id) {
                *state = false;
            }
        }
        for id in on {
            if let Some((state, _)) = self.static_sets.get_mut(&id) {
                *state = true;
            }
        }
        Ok(())
    }

    /// What was skipped of the static rule sets, for the browser's report.
    pub fn skipped(&self) -> Value {
        let mut out: BTreeMap<&str, usize> = BTreeMap::new();
        let mut invalid = 0;
        for (_, set) in self.static_sets.values() {
            for (what, count) in &set.skipped {
                *out.entry(what).or_default() += count;
            }
            invalid += set.invalid;
        }
        json!({"unsupported": out, "invalid": invalid})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request<'a>(
        url: &'a url::Url,
        kind: ResourceType,
        initiator: Option<&'a str>,
    ) -> RequestInfo<'a> {
        RequestInfo {
            url,
            method: "GET",
            resource_type: kind,
            initiator,
            third_party: initiator.is_some_and(|i| !url.host_str().unwrap_or("").ends_with(i)),
            tab: Some(1),
            headers: &[],
        }
    }

    fn filter_matches(filter: &str, url: &str) -> bool {
        UrlFilter::parse(filter, false).matches(&url::Url::parse(url).unwrap())
    }

    #[test]
    fn url_filters_read_as_chrome_reads_them() {
        assert!(filter_matches("||ads.example^", "https://ads.example/x.js"));
        assert!(filter_matches(
            "||ads.example^",
            "https://cdn.ads.example/x.js"
        ));
        assert!(!filter_matches(
            "||ads.example^",
            "https://badads.example/x.js"
        ));
        assert!(!filter_matches(
            "||ads.example^",
            "https://ads.example.com/x.js"
        ));
        assert!(!filter_matches(
            "||ads.example^",
            "https://site.example/?u=ads.example"
        ));
        assert!(filter_matches(
            "/banner/*/img^",
            "https://a.example/banner/foo/img?x"
        ));
        assert!(filter_matches(
            "/banner/*/img^",
            "https://a.example/banner/foo/img"
        ));
        assert!(!filter_matches(
            "/banner/*/img^",
            "https://a.example/banner/foo/imgs"
        ));
        assert!(filter_matches(
            "|https://a.example/",
            "https://a.example/page"
        ));
        assert!(!filter_matches("|a.example", "https://a.example/page"));
        assert!(filter_matches(".gif|", "https://a.example/x.gif"));
        assert!(!filter_matches(".gif|", "https://a.example/x.gif?y"));
        assert!(filter_matches("ADS", "https://a.example/ads"));
        assert!(!UrlFilter::parse("ADS", true)
            .matches(&url::Url::parse("https://a.example/ads").unwrap()));
        assert_eq!(
            UrlFilter::parse("||ads.example^$x", false).domain(),
            Some("ads.example")
        );
        assert_eq!(UrlFilter::parse("/ads/", false).domain(), None);
        // Not indexed by the domain: it matches longer hosts too.
        assert_eq!(UrlFilter::parse("||ads.example", false).domain(), None);
        assert!(filter_matches("||ads.example", "https://ads.example.com/"));
        let set = RuleSet::read(
            &json!([{"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "||ads.example"}}]),
        );
        let url = url::Url::parse("https://x.ads.example.com/a.js").unwrap();
        assert!(best(
            std::iter::once(&set),
            &request(&url, ResourceType::Script, None)
        )
        .is_some());
    }

    #[test]
    fn rules_without_a_domain_are_found_by_their_text() {
        let set = RuleSet::read(&json!([
            {"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "/Ad-Path/*^"}},
            {"id": 2, "action": {"type": "block"},
             "condition": {"urlFilter": "/CaseOnly/", "isUrlFilterCaseSensitive": true}},
            {"id": 3, "action": {"type": "block"}, "condition": {"urlFilter": "?a"}}
        ]));
        assert!(
            set.anywhere.len() == 1 && set.by_trigram.len() == 2,
            "{:?}",
            set.by_trigram.keys()
        );
        let id = |url: &str| {
            let url = url::Url::parse(url).unwrap();
            best(
                std::iter::once(&set),
                &request(&url, ResourceType::Image, None),
            )
            .map(|rule| rule.id)
        };
        assert_eq!(id("https://x.example/AD-PATH/banner.png"), Some(1));
        assert_eq!(id("https://x.example/CaseOnly/x.png"), Some(2));
        assert_eq!(id("https://x.example/caseonly/x.png"), None);
        assert_eq!(id("https://x.example/p?a=1"), Some(3));
        assert_eq!(id("https://x.example/plain.png"), None);
    }

    #[test]
    fn conditions_narrow_a_rule() {
        let rule = Rule::parse(&json!({
            "id": 1, "action": {"type": "block"},
            "condition": {
                "requestDomains": ["tracker.example"],
                "excludedInitiatorDomains": ["friend.example"],
                "resourceTypes": ["script", "image"],
                "domainType": "thirdParty"
            }
        }))
        .unwrap();
        let url = url::Url::parse("https://cdn.tracker.example/t.js").unwrap();
        assert!(rule.matches(&request(&url, ResourceType::Script, Some("news.example"))));
        assert!(!rule.matches(&request(&url, ResourceType::Script, Some("friend.example"))));
        assert!(!rule.matches(&request(
            &url,
            ResourceType::Stylesheet,
            Some("news.example")
        )));
        // First party: its own site.
        assert!(!rule.matches(&request(
            &url,
            ResourceType::Script,
            Some("tracker.example")
        )));
        let other = url::Url::parse("https://other.example/t.js").unwrap();
        assert!(!rule.matches(&request(&other, ResourceType::Script, Some("news.example"))));
        // Without resource types, every type but the page itself.
        let any = Rule::parse(
            &json!({"id": 2, "action": {"type": "block"}, "condition": {"urlFilter": "x"}}),
        )
        .unwrap();
        let page = url::Url::parse("https://x.example/").unwrap();
        assert!(!any.matches(&request(&page, ResourceType::MainFrame, None)));
        assert!(any.matches(&request(&page, ResourceType::SubFrame, None)));
    }

    #[test]
    fn header_changes_apply_by_priority_and_leave_the_fixed_headers() {
        let set = RuleSet::read(&json!([
            {"id": 1, "priority": 1, "action": {"type": "modifyHeaders", "requestHeaders": [
                {"header": "X-Test", "operation": "set", "value": "low"},
                {"header": "Accept-Language", "operation": "append", "value": "de"}]},
             "condition": {"urlFilter": "||site.example^"}},
            {"id": 2, "priority": 2, "action": {"type": "modifyHeaders", "requestHeaders": [
                {"header": "x-test", "operation": "set", "value": "high"},
                {"header": "Referer", "operation": "remove"}]},
             "condition": {"urlFilter": "||site.example^"}},
            {"id": 3, "priority": 5, "action": {"type": "allow"}, "condition": {"urlFilter": "||site.example/free^"}},
            {"id": 4, "action": {"type": "modifyHeaders", "requestHeaders": [{"header": "Host", "operation": "set", "value": "x"}]}, "condition": {}},
            {"id": 5, "action": {"type": "modifyHeaders", "requestHeaders": [{"header": "x-a", "operation": "set"}]}, "condition": {}}
        ]));
        // The fixed header and the value-less set are refused.
        assert_eq!(set.len(), 3);
        assert_eq!(set.invalid, 2);
        let url = url::Url::parse("https://site.example/page").unwrap();
        let info = request(&url, ResourceType::Script, Some("site.example"));
        assert!(best(std::iter::once(&set), &info).is_none());
        let edits = header_edits_for(std::iter::once(&set), &info, None);
        let words: Vec<_> = edits
            .iter()
            .map(|edit| (edit.name.as_str(), edit.change.word(), edit.value.as_str()))
            .collect();
        // The higher rule's set stands; the lower one's set of the same
        // header does not; its append stays.
        assert_eq!(
            words,
            [
                ("x-test", "set", "high"),
                ("referer", "remove", ""),
                ("accept-language", "append", "de")
            ]
        );
        // Above an allow rule's priority only.
        let free = url::Url::parse("https://site.example/free").unwrap();
        let info = request(&free, ResourceType::Script, Some("site.example"));
        assert_eq!(
            best(std::iter::once(&set), &info).map(|rule| rule.id),
            Some(3)
        );
        assert!(header_edits_for(std::iter::once(&set), &info, Some(5)).is_empty());
    }

    #[test]
    fn the_best_rule_is_the_highest_priority_then_allow_over_block() {
        let set = RuleSet::read(&json!([
            {"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "||ads.example^"}},
            {"id": 2, "action": {"type": "allow"}, "condition": {"urlFilter": "||ads.example/ok^"}},
            {"id": 3, "priority": 2, "action": {"type": "block"}, "condition": {"urlFilter": "/ok/strict"}},
            {"id": 4, "action": {"type": "block"}, "condition": {"regexFilter": "ads[0-9]"}},
            {"id": 5, "action": {"type": "modifyHeaders"}, "condition": {}},
            {"id": 0, "action": {"type": "block"}, "condition": {}}
        ]));
        assert_eq!(set.len(), 4);
        assert_eq!(set.invalid, 2);
        let best_id = |url: &str| {
            let url = url::Url::parse(url).unwrap();
            best(
                std::iter::once(&set),
                &request(&url, ResourceType::Script, Some("site.example")),
            )
            .map(|rule| rule.id)
        };
        assert_eq!(best_id("https://ads.example/x.js"), Some(1));
        assert_eq!(best_id("https://cdn.example/ADS7.js"), Some(4));
        assert_eq!(best_id("https://ads.example/ok/x.js"), Some(2));
        assert_eq!(best_id("https://ads.example/ok/strict.js"), Some(3));
        assert_eq!(best_id("https://site.example/x.js"), None);
    }

    #[test]
    fn redirects_go_where_their_rule_says() {
        let url = url::Url::parse("https://shop.example/item?id=1&utm_source=x&ref=y#top").unwrap();
        let transform = Redirect::Transform(json!({
            "queryTransform": {"removeParams": ["utm_source", "REF"], "addOrReplaceParams": [{"key": "id", "value": "2"}]},
            "fragment": ""
        }));
        assert_eq!(
            redirected(&transform, &url, "x").unwrap(),
            "https://shop.example/item?id=2"
        );
        let to_https =
            Redirect::Transform(json!({"scheme": "https", "host": "safe.example", "port": ""}));
        let plain = url::Url::parse("http://old.example:8080/a").unwrap();
        assert_eq!(
            redirected(&to_https, &plain, "x").unwrap(),
            "https://safe.example/a"
        );
        let script = Redirect::Transform(json!({"scheme": "javascript"}));
        assert_eq!(redirected(&script, &plain, "x"), None);
        assert_eq!(
            redirected(&Redirect::ExtensionPath("/empty.js".into()), &url, "abcd").unwrap(),
            "chrome-extension://abcd/empty.js"
        );
        assert!(Rule::parse(&json!({"id": 1, "action": {"type": "redirect", "redirect": {"url": "javascript:alert(1)"}}, "condition": {}})).is_err());
    }

    #[test]
    fn dynamic_rules_are_updated_all_or_nothing() {
        let mut rules = ExtensionRules::default();
        let rule = |id: i64| json!({"id": id, "action": {"type": "block"}, "condition": {"urlFilter": "x"}});
        rules
            .update(false, &json!({"addRules": [rule(1), rule(2)]}))
            .unwrap();
        assert!(rules
            .update(false, &json!({"addRules": [rule(3), rule(2)]}))
            .is_err());
        assert_eq!(rules.dynamic.len(), 2);
        rules
            .update(false, &json!({"removeRuleIds": [1], "addRules": [rule(1)]}))
            .unwrap();
        assert_eq!(
            rules.listed(false, &json!({"ruleIds": [2]})),
            json!([rule(2)])
        );
        assert!(rules
            .update(true, &json!({"addRules": [{"id": 9, "action": {"type": "block"}, "condition": {"regexFilter": "a("}}]}))
            .unwrap_err()
            .contains("regexFilter"));
    }

    #[test]
    fn static_rule_sets_are_read_from_the_extension_and_switched() {
        let dir = std::env::temp_dir().join(format!("velocity-dnr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("rules")).unwrap();
        std::fs::write(
            dir.join("rules/ads.json"),
            json!([{"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "||ads.example^"}}]).to_string(),
        )
        .unwrap();
        let document = json!({"declarative_net_request": {"rule_resources": [
            {"id": "ads", "enabled": true, "path": "rules/ads.json"},
            {"id": "extra", "enabled": false, "path": "rules/missing.json"},
            {"id": "outside", "enabled": true, "path": "../secret.json"}
        ]}});
        let mut rules = ExtensionRules::load(document.as_object().unwrap(), &dir, None);
        assert_eq!(rules.enabled_ids(), vec!["ads".to_string()]);
        assert_eq!(rules.applying().map(RuleSet::len).sum::<usize>(), 1);
        rules
            .set_enabled(&json!({"disableRulesetIds": ["ads"], "enableRulesetIds": ["extra"]}))
            .unwrap();
        assert_eq!(rules.enabled_ids(), vec!["extra".to_string()]);
        assert!(rules
            .set_enabled(&json!({"enableRulesetIds": ["nope"]}))
            .is_err());
        let again = ExtensionRules::load(
            document.as_object().unwrap(),
            &dir,
            Some(&["ads".to_string()]),
        );
        assert_eq!(again.enabled_ids(), vec!["ads".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_regex_filter_matches_and_its_substitution_redirects() {
        let rule = Rule::parse(&json!({
            "id": 1,
            "action": {"type": "redirect", "redirect": {"regexSubstitution": "https://\\1.example/clean?\\2"}},
            "condition": {"regexFilter": "^https://(www|m)\\.site\\.example/track\\?(.*)$"}
        }))
        .unwrap();
        let url = url::Url::parse("https://www.site.example/track?a=1").unwrap();
        assert!(rule.matches(&request(&url, ResourceType::Script, Some("news.example"))));
        let Action::Redirect(redirect) = &rule.action else {
            panic!("not a redirect");
        };
        assert_eq!(
            redirected(redirect, &url, "x").as_deref(),
            Some("https://www.example/clean?a=1")
        );
        let other = url::Url::parse("https://www.site.example/page").unwrap();
        assert!(!rule.matches(&request(&other, ResourceType::Script, Some("news.example"))));
        // Not both filters; no substitution without a regexFilter.
        assert!(Rule::parse(&json!({"id": 2, "action": {"type": "block"}, "condition": {"regexFilter": "a", "urlFilter": "b"}})).is_err());
        assert!(Rule::parse(&json!({"id": 3, "action": {"type": "redirect", "redirect": {"regexSubstitution": "x"}}, "condition": {"urlFilter": "b"}})).is_err());
    }

    #[test]
    fn regexes_are_supported_within_a_size_limit() {
        assert!(compile_regex("^https?://[a-z]+\\.example/", false).is_ok());
        assert_eq!(
            compile_regex("a(", false).err(),
            Some(RegexRefused::SyntaxError)
        );
        assert_eq!(
            compile_regex("(\\w{50}){50}", false).err(),
            Some(RegexRefused::MemoryLimitExceeded)
        );
    }
}
