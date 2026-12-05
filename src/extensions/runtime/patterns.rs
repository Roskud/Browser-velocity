//! Match patterns: how an extension names the pages it is for
//! (`https://*.example.com/*`, `<all_urls>`), as content scripts, host
//! permissions and `tabs.query({url})` use them.
//!
//! A pattern is `<scheme>://<host><path>`: the scheme `*` (http or https)
//! or one of http, https, ws, wss, file, ftp; the host `*`, `*.` and a
//! name (the name and every name under it), or a name, with a port if the
//! pattern names one; the path with `*` matching anything, the query
//! included. `<all_urls>` is every address of those schemes.

/// One parsed match pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchPattern {
    kind: PatternKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternKind {
    AllUrls,
    Url {
        /// None: `*` (http and https).
        scheme: Option<String>,
        host: HostPattern,
        port: Option<u16>,
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    Any,
    /// The name and every name under it (`*.example.com`).
    Under(String),
    Exactly(String),
    /// `file:` addresses have none.
    None,
}

const SCHEMES: &[&str] = &["http", "https", "ws", "wss", "file", "ftp"];

impl MatchPattern {
    /// Parses a pattern; None if it is not one.
    pub fn parse(pattern: &str) -> Option<MatchPattern> {
        let pattern = pattern.trim();
        if pattern == "<all_urls>" {
            return Some(MatchPattern {
                kind: PatternKind::AllUrls,
            });
        }
        let (scheme, rest) = pattern.split_once("://")?;
        let scheme = match scheme {
            "*" => None,
            known if SCHEMES.contains(&known) => Some(known.to_string()),
            _ => return None,
        };
        let slash = rest.find('/')?;
        let (authority, path) = (&rest[..slash], &rest[slash..]);
        let (host, port) = if scheme.as_deref() == Some("file") {
            if !authority.is_empty() {
                return None;
            }
            (HostPattern::None, None)
        } else {
            let (name, port) = split_port(authority)?;
            let name = name.to_ascii_lowercase();
            let host = if name == "*" {
                HostPattern::Any
            } else if let Some(under) = name.strip_prefix("*.") {
                if under.is_empty() || under.contains('*') {
                    return None;
                }
                HostPattern::Under(under.to_string())
            } else if name.is_empty() || name.contains('*') {
                return None;
            } else {
                HostPattern::Exactly(name)
            };
            (host, port)
        };
        Some(MatchPattern {
            kind: PatternKind::Url {
                scheme,
                host,
                port,
                path: path.to_string(),
            },
        })
    }

    /// Does the pattern match `address`?
    pub fn matches(&self, address: &url::Url) -> bool {
        let scheme = address.scheme();
        match &self.kind {
            PatternKind::AllUrls => SCHEMES.contains(&scheme),
            PatternKind::Url {
                scheme: wanted,
                host,
                port,
                path,
            } => {
                let scheme_ok = match wanted {
                    None => scheme == "http" || scheme == "https",
                    Some(wanted) => wanted == scheme,
                };
                if !scheme_ok {
                    return false;
                }
                let name = address.host_str().unwrap_or("").to_ascii_lowercase();
                let host_ok = match host {
                    HostPattern::Any => true,
                    HostPattern::None => name.is_empty(),
                    HostPattern::Exactly(exact) => name == *exact,
                    HostPattern::Under(under) => {
                        name == *under || name.ends_with(&format!(".{under}"))
                    }
                };
                if !host_ok {
                    return false;
                }
                if let Some(port) = port {
                    if address.port_or_known_default() != Some(*port) {
                        return false;
                    }
                }
                let mut target = address.path().to_string();
                if let Some(query) = address.query() {
                    target.push('?');
                    target.push_str(query);
                }
                glob(path, &target)
            }
        }
    }
}

impl MatchPattern {
    /// Is every address `other` matches one this pattern matches too? How
    /// a granted permission is found to cover one an extension asks for.
    pub fn covers(&self, other: &MatchPattern) -> bool {
        let (
            PatternKind::Url {
                scheme,
                host,
                port,
                path,
            },
            PatternKind::Url {
                scheme: their_scheme,
                host: their_host,
                port: their_port,
                path: their_path,
            },
        ) = (&self.kind, &other.kind)
        else {
            return self.kind == PatternKind::AllUrls;
        };
        let scheme_ok = match (scheme, their_scheme) {
            (None, None) => true,
            (None, Some(theirs)) => theirs == "http" || theirs == "https",
            (Some(mine), Some(theirs)) => mine == theirs,
            (Some(_), None) => false,
        };
        let under = |name: &str, root: &str| name == root || name.ends_with(&format!(".{root}"));
        let host_ok = match (host, their_host) {
            (HostPattern::Any, theirs) => *theirs != HostPattern::None,
            (HostPattern::Under(root), HostPattern::Under(name) | HostPattern::Exactly(name)) => {
                under(name, root)
            }
            (HostPattern::Exactly(mine), HostPattern::Exactly(theirs)) => mine == theirs,
            (HostPattern::None, HostPattern::None) => true,
            _ => false,
        };
        let port_ok = port.is_none() || port == their_port;
        scheme_ok && host_ok && port_ok && glob(path, their_path)
    }
}

/// `host[:port]`: None if the port is not a number. An IPv6 address is in
/// brackets.
fn split_port(authority: &str) -> Option<(&str, Option<u16>)> {
    let colon = if authority.starts_with('[') {
        authority
            .find(']')
            .and_then(|end| authority[end..].find(':').map(|at| end + at))
    } else {
        authority.rfind(':')
    };
    match colon {
        Some(at) => {
            let port = authority[at + 1..].parse().ok()?;
            Some((&authority[..at], Some(port)))
        }
        None => Some((authority, None)),
    }
}

/// Does `text` match `pattern`, `*` matching any run of characters?
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((at, from)) = star {
            pi = at + 1;
            ti = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Does any of `patterns` match `address`? (Patterns that do not parse
/// match nothing.)
pub fn any_matches(patterns: &[String], address: &url::Url) -> bool {
    patterns
        .iter()
        .filter_map(|pattern| MatchPattern::parse(pattern))
        .any(|pattern| pattern.matches(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    fn matches(pattern: &str, address: &str) -> bool {
        MatchPattern::parse(pattern)
            .unwrap_or_else(|| panic!("{pattern} parses"))
            .matches(&url(address))
    }

    #[test]
    fn hosts_schemes_and_paths_match_as_extensions_expect() {
        assert!(matches(
            "https://*.youtube.com/*",
            "https://www.youtube.com/watch?v=1"
        ));
        assert!(matches("https://*.youtube.com/*", "https://youtube.com/"));
        assert!(!matches(
            "https://*.youtube.com/*",
            "https://notyoutube.com/"
        ));
        assert!(!matches(
            "https://*.youtube.com/*",
            "http://www.youtube.com/"
        ));
        assert!(matches("*://example.com/*", "http://example.com/a"));
        assert!(matches("*://example.com/*", "https://EXAMPLE.com/a"));
        assert!(!matches("*://example.com/*", "ftp://example.com/a"));
        assert!(matches(
            "https://example.com/watch*",
            "https://example.com/watch?v=2"
        ));
        assert!(!matches(
            "https://example.com/watch",
            "https://example.com/watch?v=2"
        ));
        assert!(matches(
            "https://example.com/*/edit",
            "https://example.com/a/b/edit"
        ));
        assert!(matches("file:///*", "file:///C:/notes.txt"));
        assert!(matches(
            "http://localhost:8080/*",
            "http://localhost:8080/x"
        ));
        assert!(!matches(
            "http://localhost:8080/*",
            "http://localhost:9090/x"
        ));
        assert!(matches("http://localhost/*", "http://localhost:9090/x"));
    }

    #[test]
    fn all_urls_is_every_address_of_the_web_schemes() {
        let all = MatchPattern::parse("<all_urls>").unwrap();
        for address in [
            "https://a.example/",
            "http://b.example/x",
            "file:///tmp/a",
            "wss://c.example/s",
        ] {
            assert!(all.matches(&url(address)), "{address}");
        }
        for address in [
            "chrome://settings/",
            "velocity://newtab",
            "data:text/html,x",
            "about:blank",
        ] {
            assert!(!all.matches(&url(address)), "{address}");
        }
    }

    #[test]
    fn what_is_not_a_pattern_is_refused() {
        for bad in [
            "",
            "example.com",
            "https://example.com",
            "gopher://example.com/*",
            "https://exa*mple.com/*",
            "https://*./*",
            "https://example.com:port/*",
            "file://host/*",
        ] {
            assert!(MatchPattern::parse(bad).is_none(), "{bad:?}");
        }
        assert!(!any_matches(
            &["nonsense".into()],
            &url("https://example.com/")
        ));
    }

    #[test]
    fn a_pattern_covers_the_narrower_ones() {
        let p = |text: &str| MatchPattern::parse(text).unwrap();
        assert!(p("<all_urls>").covers(&p("*://www.youtube.com/*")));
        assert!(p("<all_urls>").covers(&p("<all_urls>")));
        assert!(!p("*://*/*").covers(&p("<all_urls>")));
        assert!(p("*://*/*").covers(&p("https://example.com/a")));
        assert!(p("*://www.youtube.com/*").covers(&p("*://www.youtube.com/*")));
        assert!(p("*://*.rutube.ru/*").covers(&p("https://rutube.ru/video/*")));
        assert!(p("*://*.rutube.ru/*").covers(&p("*://*.m.rutube.ru/*")));
        assert!(!p("*://*.rutube.ru/*").covers(&p("*://*.ru/*")));
        assert!(!p("https://www.youtube.com/*").covers(&p("*://www.youtube.com/*")));
        assert!(!p("*://www.youtube.com/watch*").covers(&p("*://www.youtube.com/*")));
        assert!(!p("*://*/*").covers(&p("file:///*")));
        assert!(!p("*://example.com:8080/*").covers(&p("*://example.com/*")));
    }
}
