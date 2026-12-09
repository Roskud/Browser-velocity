//! A page's icon as the browser fetches and keeps it (CEF tells which icons
//! a page names; the browser fetches one through the page's own network).

/// The size an icon of a page is fetched at: twice a tab's 16 pixels.
pub const ICON_PIXELS: u32 = 32;
/// The largest icon kept (as PNG).
pub const MAX_ICON_BYTES: usize = 64 * 1024;

/// The most icons tried for one page, the site's `/favicon.ico` included.
pub const MAX_CANDIDATES: usize = 4;

/// The icons to try for a page, best first, as many as are worth a try:
///
/// - those the page names that the browser can fetch (on the web, or
///   already in the page as `data:image/…`), in the page's order: the first
///   may be one the engine cannot draw (an SVG of some sites) or one that
///   is gone, and the next is tried then;
/// - on an `https` page, an icon named on `http` is asked for on `https`
///   (as Chromium upgrades the images of such a page), never on `http`;
/// - last, the site's own `/favicon.ico`, which most sites have even when
///   their pages name another icon or none.
pub fn icon_candidates(page_url: &str, urls: &[String]) -> Vec<String> {
    let page = url::Url::parse(page_url).ok();
    let secure = page.as_ref().is_some_and(|page| page.scheme() == "https");
    let mut out: Vec<String> = Vec::new();
    let push = |candidate: String, out: &mut Vec<String>| {
        if out.len() < MAX_CANDIDATES && !out.contains(&candidate) {
            out.push(candidate);
        }
    };
    for url in urls {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("data:image/") {
            push(url.trim().to_string(), &mut out);
            continue;
        }
        let Ok(mut parsed) = url::Url::parse(url.trim()) else {
            continue;
        };
        match parsed.scheme() {
            "https" => {}
            "http" if secure => {
                if parsed.set_scheme("https").is_err() {
                    continue;
                }
                // The port of `http` is not the port of `https`.
                if parsed.port() == Some(80) {
                    let _ = parsed.set_port(None);
                }
            }
            "http" => {}
            _ => continue,
        }
        if parsed.host_str().is_none() {
            continue;
        }
        push(parsed.to_string(), &mut out);
    }
    if let Some(page) = page.filter(|page| matches!(page.scheme(), "http" | "https")) {
        if page.host_str().is_some() {
            let mut ico = page.clone();
            ico.set_path("/favicon.ico");
            ico.set_query(None);
            ico.set_fragment(None);
            let _ = ico.set_username("");
            let _ = ico.set_password(None);
            let ico = ico.to_string();
            if !out.contains(&ico) {
                // The site's own icon is always tried, in place of the last
                // named one if the list is full.
                if out.len() >= MAX_CANDIDATES {
                    out.pop();
                }
                out.push(ico);
            }
        }
    }
    out
}

/// The icon a tab shows once a fetch for its page is over: the one fetched,
/// or - when none could be - the one it had (the icon known for the site
/// is never wiped by a failed fetch). `None` when nothing changes.
pub fn icon_after_fetch(current: Option<&str>, fetched: Option<String>) -> Option<String> {
    fetched.filter(|data| current != Some(data.as_str()))
}

/// The site (scheme and host) of an address, to tell a page that moved on.
pub fn site_of(url: &str) -> Option<(String, String)> {
    let url = url::Url::parse(url).ok()?;
    Some((url.scheme().to_string(), url.host_str()?.to_string()))
}

/// A page's icon as the browser keeps it, if it is not too large.
pub fn icon_data_url(png: &[u8]) -> Option<String> {
    use base64::Engine;
    (!png.is_empty() && png.len() <= MAX_ICON_BYTES).then(|| {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|url| url.to_string()).collect()
    }

    #[test]
    fn every_icon_named_is_tried_in_order_and_then_the_sites_own() {
        assert_eq!(
            icon_candidates(
                "https://a.example/page?q=1#x",
                &strings(&[
                    "https://a.example/icon.svg",
                    "https://cdn.example/i.png",
                    "chrome://favicon/x",
                    "javascript:alert(1)",
                ])
            ),
            strings(&[
                "https://a.example/icon.svg",
                "https://cdn.example/i.png",
                "https://a.example/favicon.ico",
            ])
        );
    }

    #[test]
    fn a_page_that_names_no_icon_gets_the_sites_own() {
        assert_eq!(
            icon_candidates("https://user:pw@a.example:8443/x/y", &[]),
            strings(&["https://a.example:8443/favicon.ico"])
        );
        assert_eq!(
            icon_candidates("http://b.example/", &[]),
            strings(&["http://b.example/favicon.ico"])
        );
        assert!(icon_candidates("about:blank", &[]).is_empty());
        assert!(icon_candidates("file:///c:/x.html", &[]).is_empty());
    }

    #[test]
    fn an_https_page_asks_for_an_http_icon_on_https_only() {
        let list = icon_candidates(
            "https://a.example/",
            &strings(&["http://a.example/i.png", "http://b.example:80/j.ico"]),
        );
        assert_eq!(
            list,
            strings(&[
                "https://a.example/i.png",
                "https://b.example/j.ico",
                "https://a.example/favicon.ico"
            ])
        );
        assert!(list.iter().all(|url| !url.starts_with("http:")));
        // A page on http may have its icon on http.
        assert_eq!(
            icon_candidates("http://a.example/", &strings(&["http://a.example/i.png"]))[0],
            "http://a.example/i.png"
        );
    }

    #[test]
    fn the_list_is_short_has_no_repeats_and_keeps_the_sites_own() {
        let named: Vec<String> = (0..10)
            .map(|n| format!("https://a.example/{n}.png"))
            .collect();
        let mut with_repeat = named.clone();
        with_repeat.insert(1, named[0].clone());
        let list = icon_candidates("https://a.example/", &with_repeat);
        assert_eq!(list.len(), MAX_CANDIDATES);
        assert_eq!(list[0], "https://a.example/0.png");
        assert_eq!(list[1], "https://a.example/1.png");
        assert_eq!(list.last().unwrap(), "https://a.example/favicon.ico");
        // Named by the page itself: not tried twice.
        assert_eq!(
            icon_candidates(
                "https://a.example/",
                &strings(&["https://a.example/favicon.ico"])
            ),
            strings(&["https://a.example/favicon.ico"])
        );
    }

    #[test]
    fn a_failed_fetch_keeps_the_icon_known_for_the_site() {
        assert_eq!(
            icon_after_fetch(Some("data:image/png;base64,AA"), None),
            None
        );
        assert_eq!(icon_after_fetch(None, None), None);
        assert_eq!(
            icon_after_fetch(
                Some("data:image/png;base64,AA"),
                Some("data:image/png;base64,AA".into())
            ),
            None
        );
        assert_eq!(
            icon_after_fetch(
                Some("data:image/png;base64,AA"),
                Some("data:image/png;base64,BB".into())
            ),
            Some("data:image/png;base64,BB".into())
        );
    }

    #[test]
    fn an_icon_in_the_page_is_tried_as_it_is() {
        assert_eq!(
            icon_candidates(
                "https://a.example/",
                &strings(&[" data:image/png;base64,AA "])
            )[0],
            "data:image/png;base64,AA"
        );
    }

    #[test]
    fn a_page_on_another_site_is_told_apart() {
        assert_eq!(
            site_of("https://a.example/x"),
            site_of("https://a.example/y?z")
        );
        assert_ne!(site_of("https://a.example/"), site_of("https://b.example/"));
        assert_ne!(site_of("http://a.example/"), site_of("https://a.example/"));
        assert_eq!(site_of("about:blank"), None);
    }

    #[test]
    fn an_icon_is_kept_only_if_it_is_small() {
        assert_eq!(
            icon_data_url(&[1, 2]),
            Some("data:image/png;base64,AQI=".into())
        );
        assert_eq!(icon_data_url(&[]), None);
        assert_eq!(icon_data_url(&vec![0; MAX_ICON_BYTES + 1]), None);
    }
}
