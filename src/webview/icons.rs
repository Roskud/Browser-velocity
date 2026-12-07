//! A page's icon as the browser fetches and keeps it (CEF tells which icons
//! a page names; the browser fetches one through the page's own network).

/// The size an icon of a page is fetched at: twice a tab's 16 pixels.
pub const ICON_PIXELS: u32 = 32;
/// The largest icon kept (as PNG).
pub const MAX_ICON_BYTES: usize = 64 * 1024;

/// The icon to fetch of those a page names: the first on the web or
/// already in the page (`data:`); none of another kind.
pub fn icon_to_fetch(urls: &[String]) -> Option<String> {
    urls.iter()
        .find(|url| {
            let lower = url.to_ascii_lowercase();
            lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("data:image/")
        })
        .cloned()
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

    #[test]
    fn the_first_icon_of_the_web_or_the_page_is_fetched() {
        let urls = |list: &[&str]| list.iter().map(|url| url.to_string()).collect::<Vec<_>>();
        assert_eq!(
            icon_to_fetch(&urls(&[
                "chrome://favicon/x",
                "https://a.example/i.png",
                "http://b/i.ico"
            ])),
            Some("https://a.example/i.png".into())
        );
        assert_eq!(
            icon_to_fetch(&urls(&["data:image/png;base64,AA"])),
            Some("data:image/png;base64,AA".into())
        );
        assert_eq!(
            icon_to_fetch(&urls(&["file:///c:/x.ico", "javascript:1"])),
            None
        );
        assert_eq!(icon_to_fetch(&[]), None);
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
