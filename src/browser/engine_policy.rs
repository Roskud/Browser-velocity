//! Decisions about browser behavior. Native handles and callback ownership
//! stay in the engine adapter.

pub fn starts_ascii_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

pub fn download_display_url(url: String) -> String {
    if starts_ascii_ci(&url, "data:") {
        "data:".into()
    } else if starts_ascii_ci(&url, "blob:") {
        "blob:".into()
    } else {
        url
    }
}

/// Keep the suggested stem, but never let a redirect or Content-Disposition
/// turn a Save Image operation into a suggested executable or shell shortcut.
pub fn image_filename(suggested: &str, mime: &str) -> String {
    let name = crate::downloads::sanitize_filename(suggested);
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let (stem, suggested_ext) = name
        .rsplit_once('.')
        .map_or((name.as_str(), ""), |(stem, ext)| (stem, ext));
    let extension = match mime.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" | "image/apng" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "image/tiff" => "tif",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/jxl" => "jxl",
        // Keep a known safe image extension when a CDN serves generic/empty MIME.
        "" | "application/octet-stream" => match suggested_ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => "jpg",
            "png" => "png",
            "webp" => "webp",
            "gif" => "gif",
            "avif" => "avif",
            "bmp" => "bmp",
            "svg" => "svg",
            "tif" | "tiff" => "tif",
            "ico" => "ico",
            "jxl" => "jxl",
            _ => "bin",
        },
        _ => "bin",
    };
    let stem = if stem == "download" || stem.is_empty() {
        "image"
    } else {
        stem
    };
    crate::downloads::sanitize_filename(&format!("{stem}.{extension}"))
}

pub fn blob_download_allowed(source: &str, frame_url: &str) -> bool {
    if !starts_ascii_ci(source, "blob:") {
        return true;
    }
    let Ok(frame) = url::Url::parse(frame_url) else {
        return false;
    };
    if starts_ascii_ci(source, "blob:null/") {
        return matches!(frame.origin(), url::Origin::Opaque(_));
    }
    url::Url::parse(source).is_ok_and(|blob| blob.origin() == frame.origin())
}

/// Whether a Chromium download interrupt reason is terminal/non-resumable so
/// the held manager window and download callbacks can be released.
/// Network/server errors (20..=23, 30..=39) are kept resumable so cut-short
/// downloads can continue in place (see `cut_short_download_can_be_resumed`).
pub fn is_terminal_interrupt(reason: i32) -> bool {
    matches!(reason, 1..=3 | 5..=7 | 11..=15 | 24 | 40 | 50)
}

/// Whether a CEF `on_before_popup` request is eligible to be adopted directly
/// as a child browser preserving `window.opener` and `postMessage`.
pub fn can_adopt_popup(
    url: &str,
    mode: crate::webview::events::OpenMode,
    user_gesture: bool,
    no_javascript_access: bool,
) -> bool {
    user_gesture
        && !no_javascript_access
        && mode != crate::webview::events::OpenMode::NewWindow
        && (url.is_empty() || url == "about:blank" || crate::navigation::is_web_url(url))
}

pub fn interrupt_reason(reason: i32) -> String {
    // CEF uses Chromium's codes. Translate to the keys
    // shared by the downloads page and toolbar popup.
    match reason {
        1 | 10 | 13..=15 => "file",
        2 => "access_denied",
        3 => "disk_full",
        5 => "name_too_long",
        6 => "too_large",
        7 => "virus",
        11 => "policy",
        12 => "security_check",
        20 | 22 | 24 => "network",
        21 => "timeout",
        23 | 30 | 31 => "server",
        33 | 38 => "server_file",
        34 | 36 => "no_permission",
        35 => "certificate",
        _ => return format!("cef_interrupt_reason_{reason}"),
    }
    .to_owned()
}

/// Keep only bounded, consecutive duplicate hints. Empty strings are
/// meaningful (clear the title or hover target) and are emitted once.
#[derive(Default)]
pub struct PageSignals {
    title: Option<String>,
    status: Option<String>,
}

impl PageSignals {
    fn changed(slot: &mut Option<String>, value: &str) -> bool {
        if slot.as_deref() == Some(value) {
            return false;
        }
        if value.len() > 4096 {
            *slot = None;
        } else {
            let previous = slot.get_or_insert_with(String::new);
            previous.clear();
            previous.push_str(value);
        }
        true
    }
    pub fn title_changed(&mut self, value: &str) -> bool {
        Self::changed(&mut self.title, value)
    }
    pub fn status_changed(&mut self, value: &str) -> bool {
        Self::changed(&mut self.status, value)
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Converts CEF's parallel file-dialog filter lists into `(label, "*.ext;...")`
/// pairs, rejecting malformed or wildcard-only extension patterns.
pub fn file_dialog_accept(
    filters: &[String],
    extensions: &[String],
    descriptions: &[String],
) -> Vec<(String, String)> {
    (0..filters.len().max(extensions.len()))
        .filter_map(|index| {
            let fallback = filters.get(index).map(String::as_str).unwrap_or("");
            let source = extensions
                .get(index)
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(fallback);
            let patterns: Vec<String> = source
                .split(';')
                .filter_map(|extension| {
                    let extension = extension.trim().trim_start_matches('*');
                    (extension.len() > 1
                        && extension.starts_with('.')
                        && !extension.contains(['*', '?', ';', '\0'])
                        && !extension
                            .chars()
                            .any(|c| c.is_whitespace() || c.is_control())
                        && !extension.contains(['/', '\\', ':', '"', '<', '>', '|']))
                    .then(|| format!("*{extension}"))
                })
                .collect();
            (!patterns.is_empty()).then(|| {
                let spec = patterns.join(";");
                let label = descriptions
                    .get(index)
                    .filter(|label| !label.is_empty() && !label.chars().any(char::is_control))
                    .cloned()
                    .unwrap_or_else(|| spec.clone());
                (label, spec)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webview::events::OpenMode;
    #[test]
    fn file_filters_fall_back_to_extensions_without_paths_or_controls() {
        let rows = file_dialog_accept(
            &[".txt".into()],
            &["".into(), ".a/b;.png;.x:y;.bad*".into()],
            &["bad\0name".into()],
        );
        assert_eq!(
            rows,
            [
                ("*.txt".into(), "*.txt".into()),
                ("*.png".into(), "*.png".into())
            ]
        );
    }

    #[test]
    fn signals_do_not_suppress_new_documents_or_clears() {
        let mut state = PageSignals::default();
        assert!(state.title_changed("One"));
        assert!(!state.title_changed("One"));
        assert!(state.status_changed("One"));
        assert!(state.status_changed(""));
        assert!(!state.status_changed(""));
        state.reset();
        assert!(state.title_changed("One"));
        let long = "x".repeat(4097);
        assert!(state.status_changed(&long));
        assert!(state.status_changed(&long));
    }

    #[test]
    fn image_and_popup_policy_is_independent_of_native_callbacks() {
        assert_eq!(image_filename("payload.exe", "image/jpeg"), "payload.jpg");
        assert_eq!(download_display_url("DATA:image/png,large".into()), "data:");
        assert!(!blob_download_allowed(
            "blob:https://a.example/id",
            "https://b.example/"
        ));
        assert!(blob_download_allowed(
            "blob:https://a.example/id",
            "https://a.example/"
        ));
        assert!(!can_adopt_popup(
            "javascript:alert(1)",
            OpenMode::Foreground,
            true,
            false
        ));
        assert!(can_adopt_popup(
            "about:blank",
            OpenMode::Foreground,
            true,
            false
        ));
        assert_eq!(interrupt_reason(3), "disk_full");
        assert!(is_terminal_interrupt(3));
        assert!(!is_terminal_interrupt(21));
        assert_eq!(interrupt_reason(777), "cef_interrupt_reason_777");
    }
}
