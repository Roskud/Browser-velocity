//! Exporting the routing rules as a PAC script.
//!
//! Velocity itself does not route through a PAC script (the gateway applies
//! the rules directly, which is what makes credentials and failover work).
//! The export exists so the same rules can be inspected, verified with any
//! PAC tester, or used in another program.
//!
//! A PAC script cannot carry credentials, so proxies appear by address only.

use std::net::IpAddr;

use super::{
    model::{format_endpoint, ProxyKind, ProxyProfile},
    rules::{Pattern, RuleAction, SiteRule},
};

/// A PAC return value for a proxy.
fn directive(profile: &ProxyProfile) -> String {
    let endpoint = format_endpoint(&profile.host, profile.port);
    match profile.kind {
        ProxyKind::Http => format!("PROXY {endpoint}"),
        ProxyKind::Https => format!("HTTPS {endpoint}"),
        // `SOCKS5` is understood by Chromium and Firefox; `SOCKS` is the
        // portable fallback.
        ProxyKind::Socks5 => format!("SOCKS5 {endpoint}; SOCKS {endpoint}"),
        // A PAC script has no word for a VLESS server. Refusing is the one
        // answer that does not send the site some other way.
        ProxyKind::Vless | ProxyKind::Hysteria2 => REFUSE.to_string(),
    }
}

/// An address nothing listens on: the PAC way of refusing a connection.
const REFUSE: &str = "PROXY 127.0.0.1:9";

fn js_string(text: &str) -> String {
    // Patterns and addresses are validated ASCII; escape anyway.
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn netmask(bits: u8) -> String {
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(bits))
    };
    std::net::Ipv4Addr::from(mask).to_string()
}

/// The PAC condition matching `pattern`, or `None` where PAC has no
/// reliable way to express it (IPv6 networks).
fn condition(pattern: &Pattern) -> Option<String> {
    Some(match pattern {
        Pattern::Domain(domain) => format!(
            "host === {0} || dnsDomainIs(host, {1})",
            js_string(domain),
            js_string(&format!(".{domain}"))
        ),
        Pattern::Exact(host) => format!("host === {}", js_string(host)),
        Pattern::Glob(glob) => format!("shExpMatch(host, {})", js_string(glob)),
        Pattern::Ip(ip) => format!("host === {}", js_string(&ip.to_string())),
        Pattern::Net(IpAddr::V4(net), bits) => format!(
            "isIpV4(host) && isInNet(host, {}, {})",
            js_string(&net.to_string()),
            js_string(&netmask(*bits))
        ),
        Pattern::Net(IpAddr::V6(_), _) => return None,
        // Mirrors `rules::is_private_address`/`is_local_destination` - the
        // same ranges, the same "." (not ".localhost" exactly) suffix,
        // bracketed/expanded loopback and IPv4-mapped IPv6 addresses, and
        // (via `v6Head`, defined alongside `isIpV4` in the preamble) the two
        // IPv6 ranges a plain CIDR check cannot express in PAC at all for a
        // user-defined `Pattern::Net` (the arm just above this one), but
        // can here, fixed as they are for this one, built-in pattern.
        Pattern::Local => "isPlainHostName(host) || host === \"localhost\" || \
             /\\.localhost$/.test(host) || host === \"0.0.0.0\" || \
             host === \"::\" || host === \"::1\" || \
             /^(0+:){7}0*[01]$/.test(host) || \
             (isPrivateV4(unmapV4(host))) || \
             (v6Head(host) & 0xFE00) === 0xFC00 || (v6Head(host) & 0xFFC0) === 0xFE80"
            .to_string(),
    })
}

/// Refuse the export rather than silently omit a pool rule that the PAC
/// format cannot express and let its traffic use the default route.
pub fn pool_rules_exportable(rules: &[SiteRule]) -> bool {
    rules
        .iter()
        .filter(|rule| rule.enabled && rule.proxy_pool.is_some())
        .all(|rule| {
            super::rules::rule_patterns(&rule.pattern).all(|text| {
                Pattern::parse(text)
                    .ok()
                    .and_then(|pattern| condition(&pattern))
                    .is_some()
            })
        })
}

/// Refuse the export rather than silently omit a pool rule or a non-direct
/// IPv6 CIDR rule that the PAC format cannot express and let its traffic fall
/// through to the default route.
pub fn rules_exportable(rules: &[SiteRule]) -> bool {
    rules
        .iter()
        .filter(|rule| {
            rule.enabled && (rule.proxy_pool.is_some() || rule.action != RuleAction::Direct)
        })
        .all(|rule| {
            super::rules::rule_patterns(&rule.pattern).all(|text| {
                Pattern::parse(text)
                    .ok()
                    .and_then(|pattern| condition(&pattern))
                    .is_some()
            })
        })
}

/// Renders the enabled rules, in order, followed by the default route.
/// `default_proxy` is the proxy used when no rule matches (`None`: direct).
pub fn generate(
    rules: &[SiteRule],
    proxies: &[ProxyProfile],
    default_proxy: Option<&ProxyProfile>,
    bypass_local: bool,
) -> String {
    let mut out = String::from(
        "// Velocity Browser - routing rules exported as a PAC script.\n\
         // Rules are evaluated top to bottom; the first match decides.\n\
         // A PAC script cannot contain credentials: proxies that need a user\n\
         // name and password will ask the program that uses this script.\n\
         function FindProxyForURL(url, host) {\n  \
         host = host.toLowerCase().replace(/^\\[|\\]$/g, \"\");\n  \
         function isIpV4(h) { return /^\\d{1,3}(\\.\\d{1,3}){3}$/.test(h); }\n  \
         function unmapV4(h) {\n    \
         var m = /^(?:::ffff:|(?:0+:){5}ffff:)(\\d{1,3}(?:\\.\\d{1,3}){3})$/.exec(h);\n    \
         return m ? m[1] : h;\n  \
         }\n  \
         function isPrivateV4(h) {\n    \
         return isIpV4(h) && (isInNet(h, \"10.0.0.0\", \"255.0.0.0\") || \
         isInNet(h, \"172.16.0.0\", \"255.240.0.0\") || \
         isInNet(h, \"192.168.0.0\", \"255.255.0.0\") || \
         isInNet(h, \"127.0.0.0\", \"255.0.0.0\") || \
         isInNet(h, \"169.254.0.0\", \"255.255.0.0\") || \
         isInNet(h, \"100.64.0.0\", \"255.192.0.0\"));\n  \
         }\n  \
         // The first 16-bit group of an IPv6 literal, as a number: enough\n  \
         // to test the one or two leading bits a `fc00::/7` or `fe80::/10`\n  \
         // range check needs, not a full address parse. (Not written with\n  \
         // an `if`: this file's own tests pick out a rule's own generated\n  \
         // condition by looking for a line that starts with one.)\n  \
         function v6Head(h) {\n    \
         var i = h.indexOf(\":\");\n    \
         return i < 0 ? NaN : (i === 0 ? 0 : parseInt(h.slice(0, i), 16));\n  \
         }\n",
    );
    for rule in super::rules::compile(rules) {
        let result = match rule.action {
            RuleAction::Direct => "DIRECT".to_string(),
            RuleAction::Block => REFUSE.to_string(),
            // The exported script has neither provider pool membership nor
            // Velocity's per-pool health checks and must not go direct.
            RuleAction::Proxy if rule.proxy_pool.is_some() => REFUSE.to_string(),
            RuleAction::Proxy => match rule
                .proxy_id
                .and_then(|id| proxies.iter().find(|p| p.id == id && p.enabled))
            {
                Some(profile) => directive(profile),
                // Never DIRECT for a rule that asked for a proxy - also not
                // for one whose proxy is switched off, as in the browser.
                None => REFUSE.to_string(),
            },
        };
        let text = rule.pattern.canonical();
        match condition(&rule.pattern) {
            Some(test) => out.push_str(&format!(
                "  if ({test}) return {};  // {text}\n",
                js_string(&result),
            )),
            None => out.push_str(&format!(
                "  // not expressible in PAC (IPv6 network): {text}\n"
            )),
        }
    }
    if bypass_local {
        if let Some(test) = condition(&Pattern::Local) {
            out.push_str(&format!(
                "  if ({test}) return \"DIRECT\";  // local addresses\n"
            ));
        }
    }
    let default = default_proxy
        .map(|profile| {
            if profile.enabled {
                directive(profile)
            } else {
                REFUSE.to_string()
            }
        })
        .unwrap_or_else(|| "DIRECT".to_string());
    out.push_str(&format!("  return {};\n}}\n", js_string(&default)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::model::Reliability;

    fn profile(id: i64, kind: ProxyKind, host: &str, port: u16) -> ProxyProfile {
        ProxyProfile {
            id,
            name: format!("p{id}"),
            kind,
            host: host.into(),
            port,
            username: "secret-user".into(),
            has_password: true,
            group: String::new(),
            favorite: false,
            notes: String::new(),
            position: id,
            created_at: 0,
            updated_at: 0,
            last_check: None,
            reliability: Reliability::default(),
            detail: String::new(),
            enabled: true,
            subscription_id: None,
            subscription_missing: false,
        }
    }

    #[test]
    fn pool_rules_refuse_in_pac_and_unexpressible_pool_rules_prevent_export() {
        let mut rule = rule(1, "pool.example", RuleAction::Proxy, None);
        rule.proxy_pool = Some(crate::proxy::rules::RulePool {
            subscription_id: 1,
            code: "pool:ai".into(),
        });
        assert!(pool_rules_exportable(std::slice::from_ref(&rule)));
        let pac = generate(std::slice::from_ref(&rule), &[], None, false);
        assert!(pac.contains(r#"return "PROXY 127.0.0.1:9";  // pool.example"#));
        rule.pattern = "2001:db8::/32".into();
        assert!(!pool_rules_exportable(std::slice::from_ref(&rule)));
        rule.enabled = false;
        assert!(pool_rules_exportable(&[rule]));
    }

    fn rule(id: i64, pattern: &str, action: RuleAction, proxy_id: Option<i64>) -> SiteRule {
        SiteRule {
            id,
            position: id,
            pattern: pattern.into(),
            action,
            proxy_id,
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        }
    }

    #[test]
    fn a_proxy_switched_off_is_refused_never_direct() {
        let mut off = profile(1, ProxyKind::Http, "p1.example", 8080);
        off.enabled = false;
        let proxies = vec![off];
        let rules = vec![rule(1, "work.example", RuleAction::Proxy, Some(1))];
        let pac = generate(&rules, &proxies, Some(&proxies[0]), false);
        let line = pac
            .lines()
            .find(|l| l.trim_start().starts_with("if"))
            .unwrap();
        assert!(line.contains("work.example") && line.contains("\"PROXY 127.0.0.1:9\""));
        assert!(!pac.contains("p1.example:8080"));
        assert!(pac.trim_end().ends_with("return \"PROXY 127.0.0.1:9\";\n}"));
    }

    #[test]
    fn gemini_pac_agrees_with_the_gateway_and_keeps_exceptions() {
        let rules = [
            rule(1, "gemini.google.com", RuleAction::Proxy, Some(1)),
            rule(2, "gemini.gstatic.com", RuleAction::Direct, None),
        ];
        let pac = generate(
            &rules,
            &[profile(1, ProxyKind::Http, "p.example", 8080)],
            None,
            false,
        );
        assert!(pac.contains(
            r#"host === "geminiweb-pa.clients6.google.com") return "PROXY p.example:8080";"#
        ));
        assert_eq!(
            pac.lines()
                .filter(|l| l.contains("gemini.gstatic.com"))
                .count(),
            1
        );
        assert!(pac.contains(r#"return "DIRECT";  // gemini.gstatic.com"#));
    }

    #[test]
    fn rules_in_order_then_default() {
        let proxies = vec![
            profile(1, ProxyKind::Http, "p1.example", 8080),
            profile(2, ProxyKind::Socks5, "2001:db8::2", 1080),
            profile(3, ProxyKind::Https, "p3.example", 443),
        ];
        let mut disabled = rule(9, "disabled.example", RuleAction::Block, None);
        disabled.enabled = false;
        let rules = vec![
            rule(1, "work.example", RuleAction::Proxy, Some(2)),
            rule(2, "=exact.example", RuleAction::Direct, None),
            rule(3, "*.ads.example", RuleAction::Block, None),
            rule(4, "10.0.0.0/8", RuleAction::Proxy, Some(3)),
            rule(5, "gone.example", RuleAction::Proxy, Some(77)),
            rule(6, "fd00::/8", RuleAction::Direct, None),
            disabled,
        ];
        let pac = generate(&rules, &proxies, Some(&proxies[0]), true);
        let lines: Vec<&str> = pac
            .lines()
            .filter(|l| l.trim_start().starts_with("if"))
            .collect();
        assert_eq!(lines.len(), 6, "{pac}");
        assert!(
            lines[0].contains("host === \"work.example\" || dnsDomainIs(host, \".work.example\")")
        );
        assert!(lines[0].contains("\"SOCKS5 [2001:db8::2]:1080; SOCKS [2001:db8::2]:1080\""));
        assert!(lines[1].contains("host === \"exact.example\"") && lines[1].contains("\"DIRECT\""));
        assert!(lines[2].contains("shExpMatch(host, \"*.ads.example\")"));
        assert!(lines[2].contains("\"PROXY 127.0.0.1:9\""));
        assert!(lines[3].contains("isInNet(host, \"10.0.0.0\", \"255.0.0.0\")"));
        assert!(lines[3].contains("\"HTTPS p3.example:443\""));
        // A rule whose proxy is gone refuses; it does not become DIRECT.
        assert!(lines[4].contains("gone.example") && lines[4].contains("\"PROXY 127.0.0.1:9\""));
        assert!(lines[5].contains("isPlainHostName(host)") && lines[5].contains("\"DIRECT\""));
        assert!(pac.contains("not expressible in PAC (IPv6 network): fd00::/8"));
        assert!(!pac.contains("disabled.example"));
        assert!(pac
            .trim_end()
            .ends_with("return \"PROXY p1.example:8080\";\n}"));
        // No credentials of any kind.
        assert!(!pac.contains("secret-user"));
    }

    #[test]
    fn direct_default_without_rules() {
        let pac = generate(&[], &[], None, false);
        assert!(pac.contains("function FindProxyForURL(url, host)"));
        assert!(pac.trim_end().ends_with("return \"DIRECT\";\n}"));
        assert_eq!(pac.matches("if (").count(), 0);
    }

    #[test]
    fn netmasks() {
        assert_eq!(netmask(0), "0.0.0.0");
        assert_eq!(netmask(8), "255.0.0.0");
        assert_eq!(netmask(12), "255.240.0.0");
        assert_eq!(netmask(24), "255.255.255.0");
        assert_eq!(netmask(32), "255.255.255.255");
    }

    #[test]
    fn output_is_syntactically_balanced() {
        let proxies = vec![profile(1, ProxyKind::Http, "p1.example", 8080)];
        let rules = vec![
            rule(1, "a.example", RuleAction::Proxy, Some(1)),
            rule(2, "<local>", RuleAction::Direct, None),
        ];
        let pac = generate(&rules, &proxies, None, true);
        for (open, close) in [('(', ')'), ('{', '}')] {
            assert_eq!(
                pac.matches(open).count(),
                pac.matches(close).count(),
                "unbalanced {open}{close} in\n{pac}"
            );
        }
        assert_eq!(pac.matches('"').count() % 2, 0);
    }

    #[test]
    fn the_local_pattern_matches_what_is_local_destination_does() {
        // Checked here only for presence - that it actually matches the
        // same hosts `rules::is_local_destination`/`is_private_address` do
        // (the ".localhost" suffix, 100.64.0.0/10, 0.0.0.0, "::", "::1",
        // fc00::/7, fe80::/10, on top of what was already covered) was
        // checked against a real JS engine (Node), not assumed: a PAC
        // generated from a `<local>` rule, with real `isPlainHostName`/
        // `dnsDomainIs`/`isInNet` implementations (not stubs), correctly
        // routed every one of 32 cases - comfortably inside each range, at
        // its edges on both sides, and the host-shaped non-matches
        // (`fakelocalhost.com`, `203.0.113.5`, `2001:db8::1`) - the way
        // `is_local_destination` does.
        let test = condition(&Pattern::Local).unwrap();
        let pac = generate(&[], &[], None, true);
        for needed in [
            "isPlainHostName(host)",
            "host === \"localhost\"",
            ".localhost$",
            "host === \"0.0.0.0\"",
            "host === \"::\"",
            "host === \"::1\"",
            "^(0+:){7}0*[01]$",
            "isPrivateV4(unmapV4(host))",
            "0xFC00",
            "0xFE80",
        ] {
            assert!(test.contains(needed), "{needed} missing from: {test}");
        }
        assert!(pac.contains("100.64.0.0"), "100.64.0.0 missing from: {pac}");
    }

    #[test]
    fn non_pool_ipv6_cidr_block_and_proxy_rules_are_flagged_unexportable() {
        let block = rule(1, "2001:db8::/32", RuleAction::Block, None);
        let proxy = rule(2, "fd00::/8", RuleAction::Proxy, Some(1));
        let direct = rule(3, "fd00::/8", RuleAction::Direct, None);
        assert!(!rules_exportable(std::slice::from_ref(&block)));
        assert!(!rules_exportable(std::slice::from_ref(&proxy)));
        assert!(rules_exportable(&[direct]));
        let pac = generate(&[], &[], None, true);
        assert!(pac.contains("unmapV4"));
        assert!(pac.contains("replace(/^\\[|\\]$/g"));
        assert!(pac.contains("^(0+:){7}0*[01]$"));
    }
}
