//! What an extension asks to be allowed, weighed before it is installed.
//!
//! The user is told what the extension could do - in their own words, by
//! the page that asks them - and a few things are not on offer at all:
//! above all, an extension that asks to manage the proxy settings is not
//! installed, because the route of the traffic is what this browser answers
//! for, and the engine lets an extension's proxy settings take precedence
//! over the browser's.

use serde::Serialize;

use super::manifest::{Kind, Manifest};

/// Which sites an extension can read and change.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", content = "hosts", rename_all = "snake_case")]
pub enum SiteAccess {
    None,
    /// The hosts named by its patterns (`*.example.com`, `mail.example`).
    Listed(Vec<String>),
    All,
}

/// Why an extension is not installed. The page has the words.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    /// Asks to manage the proxy settings.
    ProxyPermission,
    /// A packaged or hosted app, not an extension.
    App,
    /// A theme for another browser.
    Theme,
    /// A manifest version the engine never ran, or does not know yet.
    ManifestVersion,
}

/// The judgement of a manifest.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    /// Not empty: the extension is not installed.
    pub blockers: Vec<Blocker>,
    pub sites: SiteAccess,
    /// It can also read local files opened in the browser.
    pub files: bool,
    /// What else it could do: codes the page explains, the gravest first.
    pub warnings: Vec<&'static str>,
    /// Permissions that need no warning, or that are not known here.
    pub other: Vec<String>,
    /// Named permissions it may ask for while running, as the manifest
    /// lists them - host permissions it may ask for later are judged the
    /// same way the ones it already has are, in `optional_sites` and
    /// `optional_files`, rather than left to the page to tell a plain
    /// `*.example.com` from a `*.co.uk` on its own.
    pub optional: Vec<String>,
    pub optional_sites: SiteAccess,
    /// It can also, later, ask to read local files opened in the browser.
    pub optional_files: bool,
    /// A manifest of version 2: current engines may refuse to run it.
    pub old_manifest: bool,
    /// It wants to replace pages of the browser, which this browser does
    /// not let it.
    pub overrides_pages: bool,
}

/// Derive optional disclosures on read so existing installed manifests
/// and new installation offers share the same severity and grouping.
pub fn project(assessment: &mut serde_json::Value) {
    use serde_json::Value;
    let Some(object) = assessment.as_object_mut() else {
        return;
    };
    let names = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<std::collections::HashSet<_>>()
    };
    let granted = names("warnings");
    let requested = names("optional");
    let mut codes = Vec::new();
    for &(name, code) in WARNINGS {
        if requested.contains(name) && !granted.contains(code) && !codes.contains(&code) {
            codes.push(code);
        }
    }
    object.insert("optional_warnings".into(), serde_json::json!(codes));
}

#[test]
fn card_warnings_are_unique_ranked_and_exclude_granted() {
    let mut value = serde_json::json!({"warnings":["tabs"],"optional":["webNavigation","tabCapture","debugger","desktopCapture","unknown"]});
    project(&mut value);
    assert_eq!(
        value["optional_warnings"],
        serde_json::json!(["debugger", "capture"])
    );
}

/// Permissions that are worth a warning, the gravest first, and the code of
/// the warning. Several permissions can share a warning.
const WARNINGS: &[(&str, &str)] = &[
    ("debugger", "debugger"),
    ("nativeMessaging", "native_messaging"),
    ("desktopCapture", "capture"),
    ("tabCapture", "capture"),
    ("pageCapture", "capture"),
    ("contentSettings", "content_settings"),
    ("privacy", "privacy"),
    ("management", "management"),
    ("webRequest", "web_request"),
    ("webRequestBlocking", "web_request"),
    ("declarativeNetRequest", "web_request"),
    ("declarativeNetRequestWithHostAccess", "web_request"),
    ("declarativeNetRequestFeedback", "web_request"),
    ("declarativeWebRequest", "web_request"),
    ("cookies", "cookies"),
    ("history", "history"),
    ("browsingData", "browsing_data"),
    ("tabs", "tabs"),
    ("webNavigation", "tabs"),
    ("activeTab", "active_tab"),
    ("scripting", "scripting"),
    ("userScripts", "scripting"),
    ("downloads", "downloads"),
    ("downloads.open", "downloads"),
    ("clipboardRead", "clipboard"),
    ("bookmarks", "bookmarks"),
    ("topSites", "history"),
    ("sessions", "history"),
    ("geolocation", "geolocation"),
    ("identity", "identity"),
    ("identity.email", "identity"),
];

/// Permissions that are refused outright.
const REFUSED: &[&str] = &["proxy"];

/// The host of a match pattern as it is shown, or what the pattern stands
/// for if it is not about one host.
enum Pattern {
    AllSites,
    Files,
    Host(String),
    /// Not a pattern of sites at all (a `chrome://` page, something
    /// unreadable): nothing to warn about.
    Other,
}

fn read_pattern(pattern: &str) -> Pattern {
    if pattern == "<all_urls>" {
        return Pattern::AllSites;
    }
    let Some((scheme, rest)) = pattern.split_once("://") else {
        return Pattern::Other;
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "file" {
        return Pattern::Files;
    }
    if !matches!(
        scheme.as_str(),
        "*" | "http" | "https" | "ws" | "wss" | "ftp"
    ) {
        return Pattern::Other;
    }
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    // A port does not narrow down whose site it is.
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit() || b == b'*') => name,
        _ => &host,
    };
    let host = host.trim_end_matches('.');
    match host {
        "" => Pattern::Other,
        "*" => Pattern::AllSites,
        // A host this reader cannot name (an escape, a name that is not
        // ASCII) is a host to the engine all the same, and which one is
        // anybody's guess: it counts as every site, never as none.
        _ if !host.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*' | '_' | '[' | ']' | ':')
        }) =>
        {
            Pattern::AllSites
        }
        // Every site under a top-level domain, or under a multi-label
        // public suffix many unrelated sites share (a UK second-level
        // domain, a free hosting platform's own domain), is as good as
        // every site - `*.example.co.uk` still names one organization and
        // stays narrow, but a bare `*.co.uk` does not.
        _ if host.strip_prefix("*.").is_some_and(|rest| {
            !rest.contains('.') || MULTI_LABEL_PUBLIC_SUFFIXES.contains(&rest)
        }) =>
        {
            Pattern::AllSites
        }
        _ => Pattern::Host(host.to_string()),
    }
}

/// Multi-label public suffixes under which `*.<suffix>` reaches as many
/// unrelated sites as a bare `*.com` would. Not a public suffix list - there
/// is no room here for one, and this feeds a warning shown before install,
/// not a security boundary - just the handful an extension's own host
/// permissions most often actually name.
const MULTI_LABEL_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "co.jp",
    "co.nz",
    "co.za",
    "com.au",
    "com.br",
    "github.io",
    "gitlab.io",
    "pages.dev",
    "netlify.app",
    "vercel.app",
    "herokuapp.com",
    "appspot.com",
    "web.app",
    "firebaseapp.com",
    "azurewebsites.net",
    "blogspot.com",
    "wordpress.com",
    "tumblr.com",
    "s3.amazonaws.com",
    "storage.googleapis.com",
    "cloudfront.net",
    "googleusercontent.com",
    "workers.dev",
    "ngrok-free.app",
    "ngrok.io",
    "surge.sh",
    "repl.co",
    "glitch.me",
];

/// Most hosts listed by name; an extension that names more is told to have
/// access to many sites, which the count says.
pub const MAX_LISTED_HOSTS: usize = 200;

/// What `patterns` (an extension's own host permissions, asked for now or
/// optionally later - the same judgement either way) reach: every site, the
/// hosts named, or none - and whether local files are among them.
fn classify_hosts(patterns: &[String]) -> (SiteAccess, bool) {
    let mut all_sites = false;
    let mut files = false;
    let mut hosts: Vec<String> = Vec::new();
    for pattern in patterns {
        match read_pattern(pattern) {
            Pattern::AllSites => all_sites = true,
            Pattern::Files => files = true,
            Pattern::Host(host) => hosts.push(host),
            Pattern::Other => {}
        }
    }
    hosts.sort();
    hosts.dedup();
    hosts.truncate(MAX_LISTED_HOSTS);
    let sites = if all_sites {
        SiteAccess::All
    } else if hosts.is_empty() {
        SiteAccess::None
    } else {
        SiteAccess::Listed(hosts)
    };
    (sites, files)
}

/// Weighs a manifest.
pub fn assess(manifest: &Manifest) -> Assessment {
    let mut blockers = Vec::new();
    match manifest.kind {
        Kind::App => blockers.push(Blocker::App),
        Kind::Theme => blockers.push(Blocker::Theme),
        Kind::Extension => {}
    }
    if !(2..=3).contains(&manifest.manifest_version) {
        blockers.push(Blocker::ManifestVersion);
    }
    // What it may ask for later counts like what it asks for now: there is
    // nobody to ask the user then.
    let asked = manifest
        .permissions
        .iter()
        .chain(&manifest.optional_permissions);
    if asked
        .clone()
        .any(|permission| REFUSED.contains(&permission.as_str()))
    {
        blockers.push(Blocker::ProxyPermission);
    }
    blockers.sort();
    blockers.dedup();

    let (sites, files) = classify_hosts(&manifest.hosts);
    let (optional_sites, optional_files) = classify_hosts(&manifest.optional_hosts);

    let mut warnings: Vec<&'static str> = Vec::new();
    let mut other = Vec::new();
    for permission in &manifest.permissions {
        if REFUSED.contains(&permission.as_str()) {
            continue;
        }
        match WARNINGS.iter().find(|(name, _)| name == permission) {
            Some((_, code)) => warnings.push(code),
            None => other.push(permission.clone()),
        }
    }
    // In the order of the table: the gravest first.
    let rank = |code: &&'static str| WARNINGS.iter().position(|(_, known)| known == code);
    warnings.sort_by_key(rank);
    warnings.dedup();

    let mut optional: Vec<String> = manifest.optional_permissions.to_vec();
    optional.sort();
    optional.dedup();
    optional.truncate(MAX_LISTED_HOSTS);

    Assessment {
        blockers,
        sites,
        files,
        warnings,
        other,
        optional,
        optional_sites,
        optional_files,
        old_manifest: manifest.manifest_version == 2,
        overrides_pages: manifest.overrides_pages,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: serde_json::Value) -> Manifest {
        let mut document = serde_json::json!({
            "manifest_version": 3, "name": "x", "version": "1",
        });
        for (key, value) in json.as_object().unwrap() {
            document[key] = value.clone();
        }
        Manifest::parse(document.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn an_extension_that_asks_for_little() {
        let assessment = assess(&manifest(serde_json::json!({
            "permissions": ["storage", "alarms", "contextMenus"],
        })));
        assert_eq!(
            assessment,
            Assessment {
                blockers: vec![],
                sites: SiteAccess::None,
                files: false,
                warnings: vec![],
                other: vec!["alarms".into(), "contextMenus".into(), "storage".into()],
                optional: vec![],
                optional_sites: SiteAccess::None,
                optional_files: false,
                old_manifest: false,
                overrides_pages: false,
            }
        );
    }

    #[test]
    fn sites_are_named_or_counted_as_all() {
        let sites = |hosts: &[&str]| {
            assess(&manifest(serde_json::json!({ "host_permissions": hosts }))).sites
        };
        for all in [
            &["<all_urls>"][..],
            &["*://*/*"],
            &["https://*/*"],
            &["http://*/*", "https://mail.example/*"],
            &["https://*:8443/*"],
            &["*://*.com/*"],
            &["wss://*/*"],
            // A host that cannot be named here is not "no site".
            &["https://%6dail.example.com/*"],
            &["https://\u{431}\u{430}\u{43d}\u{43a}.\u{440}\u{444}/*"],
        ] {
            assert_eq!(sites(all), SiteAccess::All, "{all:?}");
        }
        assert_eq!(
            sites(&[
                "https://*.Example.com/*",
                "https://mail.example:8443/inbox/*",
                "*://mail.example/*",
                "chrome://favicon/*",
                "nonsense",
                "https:///path",
            ]),
            SiteAccess::Listed(vec!["*.example.com".into(), "mail.example".into()])
        );
        assert_eq!(sites(&[]), SiteAccess::None);
        assert_eq!(sites(&["chrome://extensions/*"]), SiteAccess::None);
        // A wildcard directly under a multi-label public suffix reaches as
        // many unrelated sites as a bare "*.com" would - unlike one under a
        // specific organization's own domain, which stays narrow however
        // many labels that domain itself has.
        for all in [
            &["https://*.co.uk/*"][..],
            &["https://*.github.io/*"],
            &["*://*.blogspot.com/*"],
            // Multi-tenant cloud storage/hosting domains are exactly the
            // same shape of problem - a wildcard directly under one of
            // these reaches as many unrelated buckets/tunnels/apps as a
            // bare "*.com" would.
            &["https://*.s3.amazonaws.com/*"],
            &["https://*.storage.googleapis.com/*"],
            &["https://*.cloudfront.net/*"],
            &["https://*.googleusercontent.com/*"],
            &["https://*.workers.dev/*"],
            &["https://*.ngrok-free.app/*"],
            &["https://*.surge.sh/*"],
            &["https://*.repl.co/*"],
            &["https://*.glitch.me/*"],
        ] {
            assert_eq!(sites(all), SiteAccess::All, "{all:?}");
        }
        assert_eq!(
            sites(&["https://*.example.co.uk/*", "https://*.user.github.io/*"]),
            SiteAccess::Listed(vec!["*.example.co.uk".into(), "*.user.github.io".into()])
        );
        // Content scripts name sites as well; local files are told apart.
        let assessment = assess(&manifest(serde_json::json!({
            "content_scripts": [{ "matches": ["https://docs.example/*", "file:///*"] }],
        })));
        assert_eq!(
            assessment.sites,
            SiteAccess::Listed(vec!["docs.example".into()])
        );
        assert!(assessment.files);
        // More sites than are worth naming.
        let many: Vec<String> = (0..MAX_LISTED_HOSTS + 50)
            .map(|index| format!("https://site{index}.example/*"))
            .collect();
        let SiteAccess::Listed(listed) =
            assess(&manifest(serde_json::json!({ "host_permissions": many }))).sites
        else {
            panic!("listed");
        };
        assert_eq!(listed.len(), MAX_LISTED_HOSTS);
    }

    #[test]
    fn host_permissions_it_may_only_ask_for_later_are_judged_the_same_way() {
        // The same multi-label-suffix judgement as host_permissions - not
        // left to the page asking for it to tell a plain wildcard from one
        // under a public suffix on its own.
        let assessment = assess(&manifest(serde_json::json!({
            "optional_host_permissions": ["https://*.github.io/*", "file:///*"],
        })));
        assert_eq!(assessment.optional_sites, SiteAccess::All);
        assert!(assessment.optional_files);
        let assessment = assess(&manifest(serde_json::json!({
            "optional_host_permissions": ["https://*.example.co.uk/*"],
        })));
        assert_eq!(
            assessment.optional_sites,
            SiteAccess::Listed(vec!["*.example.co.uk".into()])
        );
        assert!(!assessment.optional_files);
    }

    #[test]
    fn warnings_come_the_gravest_first_and_once() {
        let assessment = assess(&manifest(serde_json::json!({
            "permissions": [
                "tabs", "cookies", "webNavigation", "storage", "declarativeNetRequest",
                "webRequest", "debugger", "somethingNew", "nativeMessaging", "privacy",
            ],
            "optional_permissions": ["history", "bookmarks"],
            "optional_host_permissions": ["https://*/*"],
        })));
        assert_eq!(
            assessment.warnings,
            [
                "debugger",
                "native_messaging",
                "privacy",
                "web_request",
                "cookies",
                "tabs"
            ]
        );
        assert_eq!(assessment.other, ["somethingNew", "storage"]);
        assert_eq!(assessment.optional, ["bookmarks", "history"]);
        assert_eq!(assessment.optional_sites, SiteAccess::All);
        assert!(assessment.blockers.is_empty());
    }

    #[test]
    fn an_extension_that_would_manage_the_proxy_is_not_installed() {
        for placement in ["permissions", "optional_permissions"] {
            let assessment = assess(&manifest(serde_json::json!({
                placement: ["storage", "proxy"],
            })));
            assert_eq!(
                assessment.blockers,
                [Blocker::ProxyPermission],
                "{placement}"
            );
            // Refused, not merely warned about.
            assert!(!assessment.other.contains(&"proxy".to_string()));
        }
        // In a manifest of version 2, among the sites.
        let assessment = assess(&manifest(serde_json::json!({
            "manifest_version": 2,
            "permissions": ["proxy", "<all_urls>"],
        })));
        assert_eq!(assessment.blockers, [Blocker::ProxyPermission]);
        assert!(assessment.old_manifest);
        assert_eq!(assessment.sites, SiteAccess::All);
    }

    #[test]
    fn what_is_not_an_extension_is_not_installed() {
        let blockers = |json: serde_json::Value| assess(&manifest(json)).blockers;
        assert_eq!(
            blockers(serde_json::json!({ "theme": {} })),
            [Blocker::Theme]
        );
        assert_eq!(
            blockers(serde_json::json!({ "manifest_version": 2, "app": { "launch": {} } })),
            [Blocker::App]
        );
        assert_eq!(
            blockers(serde_json::json!({ "manifest_version": 1 })),
            [Blocker::ManifestVersion]
        );
        assert_eq!(
            blockers(serde_json::json!({ "manifest_version": 4, "permissions": ["proxy"] })),
            [Blocker::ProxyPermission, Blocker::ManifestVersion]
        );
        let assessment = assess(&manifest(serde_json::json!({
            "chrome_url_overrides": { "newtab": "x.html" },
        })));
        assert!(assessment.overrides_pages && assessment.blockers.is_empty());
    }

    #[test]
    fn the_judgement_is_told_to_the_page_in_words_it_knows() {
        let assessment = assess(&manifest(serde_json::json!({
            "permissions": ["tabs", "proxy"],
            "host_permissions": ["https://mail.example/*"],
        })));
        let value = serde_json::to_value(&assessment).unwrap();
        assert_eq!(value["blockers"], serde_json::json!(["proxy_permission"]));
        assert_eq!(
            value["sites"],
            serde_json::json!({ "kind": "listed", "hosts": ["mail.example"] })
        );
        assert_eq!(value["warnings"], serde_json::json!(["tabs"]));
        let all = serde_json::to_value(SiteAccess::All).unwrap();
        assert_eq!(all, serde_json::json!({ "kind": "all" }));
        // optional_sites is the page's one source for this, under its own
        // name - not left to guess at from optional's raw strings.
        assert_eq!(
            value["optional_sites"],
            serde_json::json!({ "kind": "none" })
        );
    }

    #[test]
    fn trailing_dot_wildcards_do_not_bypass_all_sites_warning() {
        for pattern in [
            "https://*.com./*",
            "https://*.co.uk./*",
            "https://*.github.io../*",
        ] {
            let assessment = assess(&manifest(serde_json::json!({
                "host_permissions": [pattern],
            })));
            assert_eq!(
                assessment.sites,
                SiteAccess::All,
                "pattern {pattern} must be classified as All"
            );
        }
    }
}
