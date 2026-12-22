//! Cosmetic rules of filter lists: what of a site's pages is hidden.
//!
//! `site.example,~sub.site.example##.ad-banner` hides what the selector
//! matches on the pages of the sites named (and their subdomains, but not
//! those after a `~`); `site.example#@#.ad-banner` takes that back for a
//! site. Only rules for named sites are kept: generic ones (`##.ad`, for
//! every page there is) run to tens of thousands of selectors, a style
//! sheet every frame of every page would have to take.
//!
//! What lists write with other markers (`#?#`, `#$#`, `##+js(...)`,
//! `##^`...) is not CSS and is left out.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use super::netrules::{host_matches_domain, is_entity_tld};

/// The longest selector kept.
const MAX_SELECTOR: usize = 512;
/// The most selectors kept, all sites together.
pub const MAX_COSMETIC: usize = 200_000;

#[derive(Clone, Debug, Default)]
pub struct Cosmetic {
    /// Site -> selectors hidden on its pages.
    hide: HashMap<Box<str>, Vec<Box<str>>>,
    /// Entity stem (`yandex` from `yandex.*`) -> selectors hidden on any TLD.
    entity_hide: HashMap<Box<str>, Vec<Box<str>>>,
    /// Site -> selectors not hidden on its pages after all.
    unhide: HashMap<Box<str>, HashSet<Box<str>>>,
    /// Entity stem (`yandex` from `yandex.*#@#...`) -> selectors not hidden.
    entity_unhide: HashMap<Box<str>, HashSet<Box<str>>>,
    /// Selectors kept for a site, but not for some of its subdomains:
    /// (selector, the subdomains or entity domains it is not for).
    except_on: HashMap<Box<str>, Vec<Box<str>>>,
    count: usize,
}

/// Could a selector break out of the rule it is put in, or not be a
/// selector at all?
fn safe_selector(selector: &str) -> bool {
    !selector.is_empty()
        && selector.len() <= MAX_SELECTOR
        && !selector.contains(['{', '}', '<', '\\', '\n', '\r'])
        && !selector.contains("/*")
        // Procedural and scriptlet rules of uBlock's own syntax.
        && !selector.starts_with('+')
        && !selector.starts_with('^')
        && !selector.contains(":-abp-")
        && !selector.contains(":contains(")
        && !selector.contains(":has-text(")
        && !selector.contains(":xpath(")
        && !selector.contains(":style(")
        && !selector.contains(":remove(")
        && !selector.contains(":remove-attr(")
        && !selector.contains(":remove-class(")
        && !selector.contains(":matches-")
        && !selector.contains(":upward(")
        && !selector.contains(":nth-ancestor(")
        && !selector.contains(":others(")
        && !selector.contains(":watch-attr(")
        && !selector.contains(":min-text-length(")
}

fn valid_site(site: &str) -> bool {
    if site.is_empty() || site.len() > 253 {
        return false;
    }
    let check = match site.strip_suffix(".*") {
        Some(stem) if !stem.is_empty() => stem,
        Some(_) => return false,
        None => site,
    };
    !check.starts_with('.')
        && !check.ends_with('.')
        && check
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// Entity stems (`yandex` from `music.yandex.ru`, `google` from `www.google.co.uk`)
/// for matching `site.*` cosmetic rules without allocating.
fn entity_stems(host: &str) -> impl Iterator<Item = &str> {
    suffixes(host).filter_map(|suffix| {
        let (stem, tld) = suffix.split_once('.')?;
        (!stem.is_empty() && is_entity_tld(tld)).then_some(stem)
    })
}

/// The site and each domain above it: `a.b.example` -> `a.b.example`,
/// `b.example`, `example`.
fn suffixes(host: &str) -> impl Iterator<Item = &str> {
    let mut next = Some(host);
    std::iter::from_fn(move || {
        let current = next?;
        next = current.split_once('.').map(|(_, rest)| rest);
        Some(current)
    })
}

impl Cosmetic {
    /// Takes one line of a list; false when it is not a cosmetic rule this
    /// keeps.
    pub fn add_line(&mut self, line: &str) -> bool {
        let line = line.trim();
        let (sites, selector, exception) = if let Some((sites, selector)) = line.split_once("#@#") {
            (sites, selector, true)
        } else if let Some((sites, selector)) = line.split_once("##") {
            (sites, selector, false)
        } else {
            return false;
        };
        let selector = selector.trim();
        // `#?#`, `#$#` and the like split earlier than `##`.
        if sites.ends_with(['?', '$', '%', '@']) || !safe_selector(selector) {
            return false;
        }
        let sites = sites.trim().to_ascii_lowercase();
        if sites.is_empty() {
            // Generic: see the module's documentation.
            return false;
        }
        let mut on = Vec::new();
        let mut not_on = Vec::new();
        for site in sites.split(',').map(str::trim) {
            match site.strip_prefix('~') {
                Some(site) if valid_site(site) => not_on.push(site.to_string()),
                None if valid_site(site) => on.push(site.to_string()),
                _ => return false,
            }
        }
        if on.is_empty() || self.count >= MAX_COSMETIC {
            return false;
        }
        let selector: Box<str> = selector.into();
        if !exception && !not_on.is_empty() {
            let list = self.except_on.entry(selector.clone()).or_default();
            for not in &not_on {
                if !list.iter().any(|existing| &**existing == not.as_str()) {
                    list.push(not.as_str().into());
                }
            }
        }
        for site in on {
            if let Some(stem) = site.strip_suffix(".*") {
                let stem: Box<str> = stem.into();
                if exception {
                    self.entity_unhide
                        .entry(stem)
                        .or_default()
                        .insert(selector.clone());
                } else {
                    self.entity_hide
                        .entry(stem)
                        .or_default()
                        .push(selector.clone());
                }
            } else {
                let site: Box<str> = site.into();
                if exception {
                    self.unhide
                        .entry(site)
                        .or_default()
                        .insert(selector.clone());
                } else {
                    self.hide.entry(site).or_default().push(selector.clone());
                }
            }
            self.count += 1;
        }
        true
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The selectors hidden on the pages of `host`.
    pub fn selectors_for(&self, host: &str) -> Vec<&str> {
        let trimmed = host.trim_end_matches('.');
        let host: Cow<'_, str> = if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(trimmed.to_ascii_lowercase())
        } else {
            Cow::Borrowed(trimmed)
        };
        let has_exact = suffixes(&host).any(|site| self.hide.contains_key(site));
        let has_entity = !self.entity_hide.is_empty()
            && entity_stems(&host).any(|stem| self.entity_hide.contains_key(stem));
        if !has_exact && !has_entity {
            return Vec::new();
        }
        let mut unhidden: HashSet<&str> = suffixes(&host)
            .filter_map(|site| self.unhide.get(site))
            .flat_map(|set| set.iter().map(|s| &**s))
            .collect();
        if !self.entity_unhide.is_empty() {
            unhidden.extend(
                entity_stems(&host)
                    .filter_map(|stem| self.entity_unhide.get(stem))
                    .flat_map(|set| set.iter().map(|s| &**s)),
            );
        }
        let excepted = |selector: &str| {
            self.except_on
                .get(selector)
                .is_some_and(|sites| sites.iter().any(|site| host_matches_domain(&host, site)))
        };
        let mut seen = HashSet::new();
        suffixes(&host)
            .filter_map(|site| self.hide.get(site))
            .chain(entity_stems(&host).filter_map(|stem| self.entity_hide.get(stem)))
            .flat_map(|selectors| selectors.iter().map(|s| &**s))
            .filter(|selector| !unhidden.contains(selector) && !excepted(selector))
            .filter(|selector| seen.insert(*selector))
            .collect()
    }

    /// The style sheet that hides them: a rule of its own for each, so that
    /// one the engine does not know takes none of the others with it.
    pub fn style_for(&self, host: &str) -> String {
        const RULE_SUFFIX: &str = "{display:none!important}\n";
        let selectors = self.selectors_for(host);
        if selectors.is_empty() {
            return String::new();
        }
        let capacity: usize = selectors.iter().map(|s| s.len() + RULE_SUFFIX.len()).sum();
        let mut css = String::with_capacity(capacity);
        for selector in selectors {
            css.push_str(selector);
            css.push_str(RULE_SUFFIX);
        }
        css
    }
}

/// Remove only the style injected by the content filter.
pub const CLEAR_STYLE: &str =
    "(()=>{const s=window.__velocityCosmeticSheet;if(s&&document.adoptedStyleSheets){document.adoptedStyleSheets=document.adoptedStyleSheets.filter(x=>x!==s);delete window.__velocityCosmeticSheet;}document.querySelector('style#velocity-cosmetic[data-velocity-filter]')?.remove();})()";

/// A script that puts `css` into the document it runs in, once, as soon as
/// the document has somewhere to put it. Prefers `adoptedStyleSheets` so
/// strict `style-src` CSP pages do not block cosmetic rules.
pub fn style_script(css: &str) -> String {
    let css = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(()=>{{const css={css};const add=()=>{{if(typeof CSSStyleSheet==='function'&&Array.isArray(document.adoptedStyleSheets)){{try{{let s=window.__velocityCosmeticSheet;if(!s){{s=new CSSStyleSheet();window.__velocityCosmeticSheet=s;}}s.replaceSync(css);if(!document.adoptedStyleSheets.includes(s))document.adoptedStyleSheets=[...document.adoptedStyleSheets,s];document.querySelector('style#velocity-cosmetic[data-velocity-filter]')?.remove();return true;}}catch(_){{}}}}\
const old=document.getElementById('velocity-cosmetic');\
if(old){{if(old.matches('style[data-velocity-filter]')&&old.textContent!==css)old.textContent=css;return true;}}\
const root=document.head||document.documentElement;if(!root)return false;\
const style=document.createElement('style');style.id='velocity-cosmetic';style.dataset.velocityFilter='';style.textContent=css;\
root.appendChild(style);return true;}};\
if(!add()){{const retry=()=>{{if(add())document.removeEventListener('readystatechange',retry);}};\
document.addEventListener('readystatechange',retry);}}}})();"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosmetic(lines: &[&str]) -> Cosmetic {
        let mut c = Cosmetic::default();
        for line in lines {
            c.add_line(line);
        }
        c
    }

    #[test]
    fn rules_hide_on_their_sites_and_below() {
        let c = cosmetic(&[
            "example.com,other.org##.ad-banner",
            "news.example.com##div[id^=\"ad_\"]",
            "example.com,~shop.example.com##.sponsored",
        ]);
        assert_eq!(
            c.selectors_for("example.com"),
            vec![".ad-banner", ".sponsored"]
        );
        assert_eq!(
            c.selectors_for("www.news.example.com"),
            vec!["div[id^=\"ad_\"]", ".ad-banner", ".sponsored"]
        );
        assert_eq!(c.selectors_for("shop.example.com"), vec![".ad-banner"]);
        assert_eq!(c.selectors_for("other.org"), vec![".ad-banner"]);
        assert!(c.selectors_for("unrelated.net").is_empty());
        assert!(c.selectors_for("notexample.com").is_empty());
    }

    #[test]
    fn exceptions_take_a_rule_back() {
        let c = cosmetic(&[
            "example.com##.ad",
            "example.com##.promo",
            "m.example.com#@#.ad",
        ]);
        assert_eq!(c.selectors_for("example.com"), vec![".ad", ".promo"]);
        assert_eq!(c.selectors_for("m.example.com"), vec![".promo"]);
    }

    #[test]
    fn what_is_not_css_or_not_for_a_site_is_left_out() {
        let mut c = Cosmetic::default();
        assert!(!c.add_line("##.generic-ad"));
        assert!(!c.add_line("example.com#?#.ad:-abp-has(.x)"));
        assert!(!c.add_line("example.com#$#abort-on-property-read x"));
        assert!(!c.add_line("example.com##+js(set-constant, x, 1)"));
        assert!(!c.add_line("example.com##^script:has-text(ad)"));
        assert!(!c.add_line("example.com##.a{color:red}"));
        assert!(!c.add_line("example.com##.a:has-text(Ad)"));
        assert!(!c.add_line("exa mple.com##.a"));
        assert!(!c.add_line("||ads.example^"));
        assert!(c.is_empty());
    }

    #[test]
    fn the_script_carries_the_style_as_text() {
        let script = style_script(".a[title=\"x\"]{display:none!important}\n");
        assert!(script.contains(r#"const css=".a[title=\"x\"]{display:none!important}\n""#));
        assert!(script.contains("velocity-cosmetic"));
        assert!(script.contains("adoptedStyleSheets"));
        assert!(script.contains("removeEventListener('readystatechange',retry)"));
    }

    #[test]
    fn the_style_has_a_rule_for_each_selector() {
        let c = cosmetic(&["example.com##.a", "example.com##.b"]);
        assert_eq!(
            c.style_for("example.com"),
            ".a{display:none!important}\n.b{display:none!important}\n"
        );
        assert_eq!(c.style_for("x.org"), "");
    }

    #[test]
    fn multi_site_negations_are_not_duplicated_in_except_on() {
        let c = cosmetic(&[
            "a.example,b.example,c.example,~sub.a.example##.promo",
            "d.example,~sub.a.example##.promo",
        ]);
        assert_eq!(c.except_on.get(".promo").map(Vec::len), Some(1));
        assert_eq!(c.selectors_for("a.example"), vec![".promo"]);
        assert!(c.selectors_for("sub.a.example").is_empty());
    }

    #[test]
    fn entity_domains_and_procedural_filtering_work() {
        let c = cosmetic(&[
            "yandex.*##.direct-ad",
            "yandex.*,~music.yandex.ru##.promo-bar",
            "yandex.com.tr#@#.direct-ad",
            "google.*##.commercial-unit",
            // Invalid wildcards and AdGuard/uBlock procedural pseudo-classes are ignored.
            "*##.generic",
            "a*b.com##.bad",
            "example.com##.ad:contains(Promo)",
            "example.com##.ad:remove-attr(href)",
            "example.com##.ad:nth-ancestor(2)",
        ]);
        assert_eq!(
            c.selectors_for("yandex.ru"),
            vec![".direct-ad", ".promo-bar"]
        );
        assert_eq!(c.selectors_for("music.yandex.ru"), vec![".direct-ad"]);
        assert_eq!(c.selectors_for("yandex.com.tr"), vec![".promo-bar"]);
        assert_eq!(
            c.selectors_for("www.google.co.uk"),
            vec![".commercial-unit"]
        );
        assert!(c.selectors_for("notyandex.ru").is_empty());
        assert!(c.selectors_for("example.com").is_empty());
    }
}
