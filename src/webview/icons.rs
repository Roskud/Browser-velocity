//! A page's icon as the browser fetches and keeps it (CEF tells which icons
//! a page names; the browser fetches one through the page's own network).

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Weak,
};

/// Only the most recent list of icons in a document may update the tab.
/// Queued UI events and the fallback worker never keep the document alive.
#[derive(Clone, Debug)]
pub struct IconRequest {
    origin: IconSite,
    paused: Weak<AtomicBool>,
}

impl PartialEq for IconRequest {
    fn eq(&self, other: &Self) -> bool {
        self.paused.ptr_eq(&other.paused)
    }
}

impl IconRequest {
    pub fn applies_to(&self, url: &str) -> bool {
        self.paused
            .upgrade()
            .is_some_and(|paused| !paused.load(Ordering::Acquire))
            && site_of(url).as_ref() == Some(&self.origin)
    }

    /// A refusal stops the chain, including repeated notifications from CEF.
    pub fn accept_status(&self, status: i32) -> bool {
        let Some(paused) = self.paused.upgrade() else {
            return false;
        };
        if pause_icon_requests(status) {
            paused.store(true, Ordering::Release);
        }
        !paused.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub struct IconRequests {
    active: Option<(u64, IconSite, Arc<AtomicBool>)>,
}

impl IconRequests {
    pub fn reset(&mut self) {
        self.active = None;
    }

    pub fn begin(&mut self, url: &str, candidates: &[String]) -> Option<IconRequest> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let origin = site_of(url)?;
        if candidates.is_empty() {
            return None;
        }
        // Keep a fixed-size fingerprint instead of retaining large data URLs.
        // Include origin so navigating to another site with the same CDN icon
        // URL still triggers an icon update.
        let mut hasher = DefaultHasher::new();
        origin.hash(&mut hasher);
        candidates.hash(&mut hasher);
        let fingerprint = hasher.finish();
        if self
            .active
            .as_ref()
            .is_some_and(|(last, last_origin, paused)| {
                *last == fingerprint || (*last_origin == origin && paused.load(Ordering::Acquire))
            })
        {
            return None;
        }
        let paused = Arc::new(AtomicBool::new(false));
        let request = IconRequest {
            origin: origin.clone(),
            paused: Arc::downgrade(&paused),
        };
        self.active = Some((fingerprint, origin, paused));
        Some(request)
    }
}

/// The size an icon of a page is fetched at: twice a tab's 16 pixels.
pub const ICON_PIXELS: u32 = 32;
/// The largest raster icon kept (as PNG or downloaded image bytes).
pub const MAX_ICON_BYTES: usize = 128 * 1024;
/// The largest SVG icon kept.
pub const MAX_SVG_ICON_BYTES: usize = 64 * 1024;

/// The most icons tried for one page, the site's `/favicon.ico` included.
pub const MAX_CANDIDATES: usize = 8;

/// Do not issue speculative icon requests while access is denied, the
/// server is overloaded, or a login or rate limit is in effect.
pub fn pause_icon_requests(status: i32) -> bool {
    matches!(status, 401 | 403 | 407 | 429 | 503)
}

/// A successful transfer may contain SVG under a raster filename.
/// A missing resource or failed connection is not a decoder failure.
pub fn retry_icon_decode(status: i32) -> bool {
    (200..300).contains(&status) && !matches!(status, 204 | 205)
}

fn starts_ascii(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
}

fn svg_path(path: &str) -> bool {
    path.get(path.len().saturating_sub(4)..)
        .is_some_and(|s| s.eq_ignore_ascii_case(".svg"))
}

/// Whether `url` is visibly an SVG icon (`data:image/svg+xml…` or a path
/// ending in `.svg`), which CEF's `DownloadImage` bitmap decoder cannot draw.
pub fn is_svg_url(url: &str) -> bool {
    let trimmed = url.trim();
    if starts_ascii(trimmed, "data:") {
        return starts_ascii(trimmed, "data:image/svg+xml");
    }
    url::Url::parse(trimmed).is_ok_and(|parsed| svg_path(parsed.path()))
}

/// The site's own `/favicon.ico` URL for an `http`/`https` page.
pub fn site_favicon_url(page_url: &str) -> Option<String> {
    let page = url::Url::parse(page_url)
        .ok()
        .filter(|page| matches!(page.scheme(), "http" | "https"))?;
    page.host_str()?;
    let mut ico = page;
    ico.set_path("/favicon.ico");
    ico.set_query(None);
    ico.set_fragment(None);
    let _ = ico.set_username("");
    let _ = ico.set_password(None);
    Some(ico.to_string())
}

/// The icons to try for a page, best first, as many as are worth a try:
///
/// - named raster icons first (in page order) so CEF's bitmap decoder
///   succeeds immediately without wasting round-trips on `.svg` links;
/// - named `.svg` icons next (in page order), handled either inline or via
///   routed fallback fetch when no raster icon succeeds;
/// - on an `https` page, an icon named on `http` is asked for on `https`
///   (as Chromium upgrades the images of such a page), never on `http`;
/// - last, the site's own `/favicon.ico`, which most sites have even when
///   their pages name another icon or none.
pub fn icon_candidates(page_url: &str, urls: &[String]) -> Vec<String> {
    let page = url::Url::parse(page_url).ok();
    let secure = page.as_ref().is_some_and(|page| page.scheme() == "https");
    let mut raster: Vec<String> = Vec::new();
    let mut svg: Vec<String> = Vec::new();

    for url in urls {
        if raster.len() == MAX_CANDIDATES {
            break;
        }
        let trimmed = url.trim();
        let (normalized, is_svg) = if starts_ascii(trimmed, "data:image/") {
            (
                trimmed.to_string(),
                starts_ascii(trimmed, "data:image/svg+xml"),
            )
        } else {
            let Ok(mut parsed) = url::Url::parse(trimmed) else {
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
            // Fragments never reach the HTTP server. Keep the query, which
            // can distinguish different sizes or versions of an icon.
            parsed.set_fragment(None);
            let is_svg = svg_path(parsed.path());
            (String::from(parsed), is_svg)
        };
        let bucket = if is_svg { &mut svg } else { &mut raster };
        if bucket.len() < MAX_CANDIDATES && !bucket.contains(&normalized) {
            bucket.push(normalized);
        }
    }

    let mut out: Vec<String> = Vec::with_capacity(MAX_CANDIDATES);
    for candidate in raster.into_iter().chain(svg) {
        if out.len() >= MAX_CANDIDATES {
            break;
        }
        out.push(candidate);
    }

    if let Some(ico) = site_favicon_url(page_url) {
        if !out.contains(&ico) {
            // The site's own icon is always tried, in place of the last
            // named one if the list is full.
            if out.len() >= MAX_CANDIDATES {
                out.pop();
            }
            out.push(ico);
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

pub type IconSite = (String, String, Option<u16>);

/// Include the effective port so a late icon cannot cross origins.
pub fn site_of(url: &str) -> Option<IconSite> {
    let url = url::Url::parse(url).ok()?;
    Some((
        url.scheme().to_string(),
        url.host_str()?.to_string(),
        url.port_or_known_default(),
    ))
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

/// Validates and converts raw downloaded icon bytes (PNG, ICO, WEBP, GIF,
/// JPEG, or safe SVG) into a `data:image/…;base64,…` URL. Returns `None` for
/// HTML error pages, unknown formats, oversized payloads, or unsafe SVGs.
pub fn icon_data_url_from_bytes(bytes: &[u8]) -> Option<String> {
    use base64::Engine;
    if bytes.is_empty() || bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.len() >= 6
        && (bytes.starts_with(&[0, 0, 1, 0]) || bytes.starts_with(&[0, 0, 2, 0]))
    {
        "image/x-icon"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else {
        let svg = sanitize_svg_icon(bytes)?;
        return Some(format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(svg)
        ));
    };
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// Validates an inline `data:image/…` favicon URL and normalizes it to a safe
/// `data:image/…;base64,…` URL without making a network request.
pub fn inline_icon_data_url(url: &str) -> Option<String> {
    use base64::Engine;
    let trimmed = url.trim();
    if !starts_ascii(trimmed, "data:") {
        return None;
    }
    let rest = &trimmed[5..];
    let (meta, payload) = rest.split_once(',')?;
    if !starts_ascii(meta, "image/") {
        return None;
    }
    let is_base64 = meta
        .split(';')
        .skip(1)
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let decoded = if is_base64 {
        // Bound the compacted buffer while scanning so an oversized data URL
        // is rejected without allocating the whole raw payload first.
        let limit = MAX_ICON_BYTES * 2;
        let mut compact = Vec::with_capacity(payload.len().min(limit));
        for byte in payload.bytes() {
            if byte.is_ascii_whitespace() {
                continue;
            }
            if compact.len() >= limit {
                return None;
            }
            compact.push(byte);
        }
        base64::engine::general_purpose::STANDARD
            .decode(&compact)
            .ok()?
    } else {
        if payload.len() > MAX_SVG_ICON_BYTES * 3 {
            return None;
        }
        percent_encoding::percent_decode_str(payload).collect::<Vec<u8>>()
    };
    icon_data_url_from_bytes(&decoded)
}

/// Strict defense-in-depth validation for SVG favicons. Even though Chromium
/// renders `<img src="data:image/svg+xml;…">` in a scriptless, network-isolated
/// SVGImage context, rejecting active/external markup ensures only clean static
/// vector icons are stored in the profile database.
pub fn sanitize_svg_icon(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.is_empty() || bytes.len() > MAX_SVG_ICON_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return None;
    }
    if bytes
        .iter()
        .any(|&b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')))
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("<svg") || lower.starts_with("<?xml") || lower.starts_with("<!--")) {
        return None;
    }
    if !lower.contains("<svg") || !lower.contains("</svg>") {
        return None;
    }
    // Reject DTD / entity declarations and active/embedded elements.
    const FORBIDDEN_SNIPPETS: &[&str] = &[
        "<!doctype",
        "<!entity",
        "<?xml-stylesheet",
        "<script",
        "</script",
        "<foreignobject",
        "<iframe",
        "<embed",
        "<object",
        "<applet",
        "<meta",
        "<link",
        "<base",
        "<form",
        "<handler",
        "<listener",
        "javascript:",
        "vbscript:",
        "data:text/html",
        "data:application/",
        "@import",
        "expression(",
    ];
    if FORBIDDEN_SNIPPETS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return None;
    }
    // Reject event handler attributes (`onload=`, `onerror=`, `onclick=`, …)
    // and external `href` / `xlink:href` / `src` / `url(…)` references while
    // keeping standard `xmlns="http://www.w3.org/2000/svg"` and internal
    // fragment references (`href="#a"`, `url(#grad)`).
    if has_unsafe_svg_attributes(&lower) || has_external_css_url(&lower) {
        return None;
    }
    Some(trimmed.as_bytes())
}

fn has_unsafe_svg_attributes(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= bytes.len() {
            break;
        }
        // Skip comments (`<!-- ... -->`) and processing instructions (`<? ... ?>`).
        if bytes[i..].starts_with(b"!--") {
            if let Some(end) = lower[i + 3..].find("-->") {
                i += 3 + end + 3;
                continue;
            }
            return true;
        }
        if bytes[i] == b'?' {
            if let Some(end) = lower[i + 1..].find("?>") {
                i += 1 + end + 2;
                continue;
            }
            return true;
        }
        // Advance past the tag name.
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
            i += 1;
        }
        // Parse attributes inside this tag until `>`.
        while i < bytes.len() {
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] == b'>' {
                i += 1;
                break;
            }
            let name_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'='
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            let attr_name = &lower[name_start..i];
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut attr_value = "";
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let quote = bytes[i];
                    i += 1;
                    let val_start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    attr_value = &lower[val_start..i];
                    if i < bytes.len() {
                        i += 1;
                    }
                } else {
                    let val_start = i;
                    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                    attr_value = &lower[val_start..i];
                }
            }
            // Any inline event handler (`on*`) is rejected.
            if attr_name.len() > 2
                && attr_name.starts_with("on")
                && attr_name.as_bytes()[2..]
                    .iter()
                    .all(u8::is_ascii_alphabetic)
            {
                return true;
            }
            // `href`, `xlink:href`, `src`, `action`, and `formaction` may only
            // reference internal `#id` fragments.
            if matches!(
                attr_name,
                "href" | "xlink:href" | "src" | "action" | "formaction"
            ) {
                let val = attr_value.trim();
                if !val.is_empty() && !val.starts_with('#') {
                    return true;
                }
            }
        }
    }
    false
}

fn has_external_css_url(lower: &str) -> bool {
    let mut rest = lower;
    while let Some(pos) = rest.find("url(") {
        let after = rest[pos + 4..].trim_start();
        let inner = after
            .strip_prefix('"')
            .or_else(|| after.strip_prefix('\''))
            .unwrap_or(after)
            .trim_start();
        if !inner.starts_with('#') {
            return true;
        }
        rest = &rest[pos + 4..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_notifications_and_late_results_follow_the_current_document() {
        let url = "https://a.example:8080/a";
        let icons = icon_candidates(url, &[]);
        let mut state = IconRequests::default();
        let first = state.begin(url, &icons).unwrap();
        for _ in 0..100 {
            assert!(state.begin(url, &icons).is_none());
        }
        assert!(first.applies_to("https://a.example:8080/b"));
        assert!(!first.applies_to("https://a.example:8443/b"));
        let changed = icon_candidates(url, &strings(&["https://a.example/unread.png"]));
        let second = state.begin(url, &changed).unwrap();
        assert!(!first.applies_to(url));
        assert!(second.applies_to(url));
        state.reset();
        assert!(!second.applies_to(url));
        let reload = state.begin(url, &changed).unwrap();
        drop(state);
        assert!(!reload.applies_to(url));
    }

    #[test]
    fn retry_after_refusal_waits_for_a_new_document() {
        let url = "https://a.example/login";
        let mut state = IconRequests::default();
        let icons = icon_candidates(url, &[]);
        let first = state.begin(url, &icons).unwrap();
        assert!(first.accept_status(404));
        assert!(!first.accept_status(429));
        let other = icon_candidates(url, &strings(&["https://a.example/icon.svg"]));
        assert!(state.begin(url, &other).is_none());
        state.reset();
        let next = state.begin(url, &other).unwrap();
        assert!(!first.accept_status(403));
        assert!(next.accept_status(200));
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|url| url.to_string()).collect()
    }

    #[test]
    fn fragments_do_not_trigger_duplicate_network_requests_for_an_icon() {
        let icons = icon_candidates(
            "https://a.example/",
            &strings(&[
                "https://a.example/favicon.ico#small",
                "https://a.example/favicon.ico#large",
                "https://a.example/favicon.ico?v=2",
            ]),
        );
        assert_eq!(
            icons,
            strings(&[
                "https://a.example/favicon.ico",
                "https://a.example/favicon.ico?v=2"
            ])
        );
    }

    #[test]
    fn denied_and_missing_icons_are_not_downloaded_again() {
        for code in [401, 403, 407, 429, 503] {
            assert!(pause_icon_requests(code));
            assert!(!retry_icon_decode(code));
        }
        for code in [0, 204, 205, 302, 404, 410, 500] {
            assert!(!pause_icon_requests(code));
            assert!(!retry_icon_decode(code));
        }
        assert!(!pause_icon_requests(200));
        assert!(retry_icon_decode(200));
    }

    #[test]
    fn bounded_svg_candidates_still_allow_a_late_raster_icon() {
        let mut urls: Vec<_> = (0..100)
            .map(|i| format!("https://a.example/{i}.SvG?q=1"))
            .collect();
        urls.push("DATA:IMAGE/PNG;base64,AAAA".into());
        let list = icon_candidates("https://a.example", &urls);
        assert_eq!(list.len(), MAX_CANDIDATES);
        assert_eq!(list[0], urls[100]);
        assert!(is_svg_url(&list[1]));
        assert!(!is_svg_url("https://a.example/ああ"));
        assert!(is_svg_url("DATA:IMAGE/SVG+XML,<svg/>"));
    }

    #[test]
    fn raster_icons_are_tried_before_svg_and_then_the_sites_own() {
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
                "https://cdn.example/i.png",
                "https://a.example/icon.svg",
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
        let named: Vec<String> = (0..12)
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

    #[test]
    fn detects_raster_and_safe_svg_icon_bytes() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
        assert!(icon_data_url_from_bytes(png)
            .unwrap()
            .starts_with("data:image/png;base64,"));

        let ico = [0u8, 0, 1, 0, 1, 0, 16, 16];
        assert!(icon_data_url_from_bytes(&ico)
            .unwrap()
            .starts_with("data:image/x-icon;base64,"));

        let webp = b"RIFF\x10\x00\x00\x00WEBP";
        assert!(icon_data_url_from_bytes(webp)
            .unwrap()
            .starts_with("data:image/webp;base64,"));

        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><defs><linearGradient id="g"><stop offset="0%" stop-color="#4285f4"/></linearGradient></defs><path fill="url(#g)" d="M8 0l8 8-8 8-8-8z"/><use href="#g"/></svg>"##;
        assert!(icon_data_url_from_bytes(svg)
            .unwrap()
            .starts_with("data:image/svg+xml;base64,"));

        // Rejects HTML 404 pages and unsafe SVG payloads.
        assert_eq!(
            icon_data_url_from_bytes(b"<!doctype html><html>404</html>"),
            None
        );
        assert_eq!(
            icon_data_url_from_bytes(b"<svg><script>alert(1)</script></svg>"),
            None
        );
        assert_eq!(
            icon_data_url_from_bytes(b"<svg onload=\"alert(1)\"></svg>"),
            None
        );
        assert_eq!(
            icon_data_url_from_bytes(b"<svg><foreignObject></foreignObject></svg>"),
            None
        );
        assert_eq!(icon_data_url_from_bytes(b"<!DOCTYPE svg><svg></svg>"), None);
        assert_eq!(
            icon_data_url_from_bytes(b"<svg><image href=\"https://evil.example/x.png\"/></svg>"),
            None
        );
        assert_eq!(
            icon_data_url_from_bytes(
                b"<svg style=\"background:url(https://evil.example/x)\"></svg>"
            ),
            None
        );
    }

    #[test]
    fn inline_data_svg_and_png_icons_are_validated_directly() {
        let inline_svg = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%3E%3Ccircle%20r%3D%228%22%2F%3E%3C%2Fsvg%3E";
        assert!(inline_icon_data_url(inline_svg)
            .unwrap()
            .starts_with("data:image/svg+xml;base64,"));

        let unsafe_svg = "data:image/svg+xml,%3Csvg%20onload%3Dalert(1)%3E%3C%2Fsvg%3E";
        assert_eq!(inline_icon_data_url(unsafe_svg), None);

        let png_b64 = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
        assert!(inline_icon_data_url(png_b64)
            .unwrap()
            .starts_with("data:image/png;base64,"));

        let oversized = format!(
            "data:image/png;base64,{}",
            "A".repeat(MAX_ICON_BYTES * 2 + 4)
        );
        assert_eq!(inline_icon_data_url(&oversized), None);
    }

    #[test]
    fn identical_cdn_icon_candidates_still_fire_on_a_new_origin() {
        let shared = strings(&["https://cdn.example/icon.png"]);
        let mut state = IconRequests::default();
        let first = state.begin("https://a.example/", &shared).unwrap();
        assert!(state.begin("https://a.example/other", &shared).is_none());
        let second = state.begin("https://b.example/", &shared).unwrap();
        assert!(!first.applies_to("https://a.example/"));
        assert!(second.applies_to("https://b.example/"));
    }

    #[test]
    fn refusal_pause_does_not_leak_to_a_different_origin_and_svg_rejects_xml_stylesheet() {
        let mut state = IconRequests::default();
        let a_icons = strings(&["https://a.example/favicon.ico"]);
        let a_req = state.begin("https://a.example/login", &a_icons).unwrap();
        assert!(!a_req.accept_status(429));
        // Same origin stays paused even for different icon URLs.
        assert!(state
            .begin(
                "https://a.example/other",
                &strings(&["https://a.example/alt.png"])
            )
            .is_none());
        // Navigating to a different origin unblocks favicon requests cleanly.
        let b_req = state
            .begin(
                "https://b.example/",
                &strings(&["https://b.example/favicon.ico"]),
            )
            .unwrap();
        assert!(b_req.applies_to("https://b.example/page"));
        assert!(!a_req.applies_to("https://a.example/login"));

        let xsl_svg =
            br#"<?xml-stylesheet type="text/xsl" href="https://evil.example/x.xsl"?><svg></svg>"#;
        assert_eq!(icon_data_url_from_bytes(xsl_svg), None);
    }

    #[test]
    fn sanitize_svg_rejects_control_bytes_and_inline_accepts_mixed_case_meta() {
        assert_eq!(sanitize_svg_icon(b"<svg>\x00<path/></svg>"), None);
        assert_eq!(sanitize_svg_icon(b"<svg>\x07<path/></svg>"), None);
        assert_eq!(
            sanitize_svg_icon(b"<svg><a formaction=\"https://evil.example/\"></a></svg>"),
            None
        );
        assert!(sanitize_svg_icon(b"<svg>\n\t<path d=\"M0 0\"/>\r\n</svg>").is_some());

        let mixed = "DATA:IMAGE/PNG;CHARSET=utf-8;BASE64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
        assert!(inline_icon_data_url(mixed)
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert_eq!(
            inline_icon_data_url("data:text/html;base64,PGgxPkE8L2gxPg=="),
            None
        );
    }
}
