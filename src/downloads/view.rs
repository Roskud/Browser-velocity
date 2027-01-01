//! Display-only file classification. Never used to decide whether to open a file.
use super::{Download, DownloadState};
use serde_json::{json, Value};

fn badge(path: &str) -> (&'static str, String) {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let ext = name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or(String::new(), |(_, ext)| ext.to_lowercase());
    let kind = match ext.as_str() {
        "exe" | "msi" | "msix" | "appx" | "bat" | "cmd" | "ps1" | "com" | "scr" | "dmg" | "pkg"
        | "deb" | "rpm" | "apk" | "appimage" | "jar" => "program",
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" | "cab" => {
            "archive"
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "svg" | "ico" | "heic"
        | "tif" | "tiff" => "image",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "m4v" | "flv" => "video",
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "opus" | "wma" => "audio",
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "xls" | "xlsx" | "ods" | "csv"
        | "ppt" | "pptx" | "odp" | "epub" | "fb2" | "djvu" => "document",

        _ => "other",
    };
    (
        kind,
        if ext.encode_utf16().count() <= 4 {
            ext.to_uppercase()
        } else {
            String::new()
        },
    )
}

/// Translates legacy WebView2 `interrupt_reason_<n>` error strings stored in SQLite
/// into the semantic `dl.error.*` keys used by the UI and CEF backend.
pub fn normalize_error(error: &str) -> &str {
    match error {
        "interrupt_reason_1"
        | "interrupt_reason_7"
        | "interrupt_reason_10"
        | "interrupt_reason_11" => "file",
        "interrupt_reason_2" => "access_denied",
        "interrupt_reason_3" => "disk_full",
        "interrupt_reason_4" => "name_too_long",
        "interrupt_reason_5" => "too_large",
        "interrupt_reason_6" => "virus",
        "interrupt_reason_8" => "policy",
        "interrupt_reason_9" => "security_check",
        "interrupt_reason_12" | "interrupt_reason_14" | "interrupt_reason_16" => "network",
        "interrupt_reason_13" => "timeout",
        "interrupt_reason_15"
        | "interrupt_reason_17"
        | "interrupt_reason_23"
        | "interrupt_reason_24" => "server",
        "interrupt_reason_18" | "interrupt_reason_19" | "interrupt_reason_25" => "server_file",
        "interrupt_reason_20" | "interrupt_reason_22" => "no_permission",
        "interrupt_reason_21" => "certificate",
        "interrupt_reason_27" => "browser_closed",
        "interrupt_reason_29" => "crashed",
        other => other,
    }
}

pub fn row(item: &Download) -> Value {
    // Never clone a data payload into the display model. Keep the scheme
    // for older renderers. The actual retry operation reads the original DB row.
    let trimmed = item.url.trim_start();
    let (url, source_hidden) = match trimmed.split_once(':') {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("data") => ("data:", true),
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("blob") => ("blob:", true),
        _ => (item.url.as_str(), false),
    };
    let file_name = item
        .path
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(item.path.as_str());
    let error = item.error.as_deref().map(normalize_error);
    let copyable_url = (!source_hidden)
        .then(|| url::Url::parse(trimmed).ok())
        .flatten()
        .filter(|parsed| {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.username().is_empty()
                && parsed.password().is_none()
        })
        .map(|_| item.url.as_str());
    let finalizing = item.state == crate::downloads::DownloadState::InProgress
        && item.total_bytes > 0
        && item.received_bytes >= item.total_bytes;
    json!({
        "id": item.id, "url": url, "copyable_url": copyable_url,
        "path": item.path, "file_name": file_name,
        "source_hidden": source_hidden, "mime": item.mime,
        "total_bytes": item.total_bytes, "received_bytes": item.received_bytes,
        "finalizing": finalizing,
        "state": item.state, "danger": item.danger, "error": error,
        "started_at": item.started_at, "ended_at": item.ended_at,
        "badge": badge(&item.path),
        "retryable": url.len() == item.url.len() && super::retryable(item)
    })
}

/// Counts for this result window, including any look-ahead row.
pub fn summary(items: &[Download]) -> Value {
    let mut running = 0;
    let mut paused = 0;
    for item in items {
        match item.state {
            DownloadState::InProgress => running += 1,
            DownloadState::Paused => paused += 1,
            _ => {}
        }
    }
    json!({"running":running,"paused":paused,"finished":items.len()-running-paused})
}

#[test]
fn badges_follow_basename_and_hide_long_extensions() {
    assert_eq!(badge(r"C:\a.b\photo.JpG"), ("image", "JPG".into()));
    assert_eq!(badge(".exe"), ("other", String::new()));
    assert_eq!(badge("tool.appimage"), ("program", String::new()));
    assert_eq!(badge("archive.tar.gz"), ("archive", "GZ".into()));
    assert_eq!(summary(&[])["finished"], 0);
}

#[test]
fn normalize_error_maps_legacy_webview2_codes_and_preserves_semantic_keys() {
    assert_eq!(normalize_error("interrupt_reason_3"), "disk_full");
    assert_eq!(normalize_error("interrupt_reason_12"), "network");
    assert_eq!(normalize_error("interrupt_reason_21"), "certificate");
    assert_eq!(normalize_error("disk_full"), "disk_full");
    assert_eq!(
        normalize_error("cef_interrupt_reason_99"),
        "cef_interrupt_reason_99"
    );
}

#[test]
fn row_exposes_copyable_url_without_credentials_and_finalizing_flag() {
    let mut item = Download {
        id: 1,
        url: "https://user:pass@example.com/file.bin".into(),
        path: r"C:\Downloads\file.bin".into(),
        mime: "application/octet-stream".into(),
        total_bytes: 100,
        received_bytes: 100,
        state: DownloadState::InProgress,
        danger: crate::downloads::Danger::Safe,
        error: None,
        started_at: 1,
        ended_at: None,
        context: "default".into(),
        private: false,
    };
    let cred = row(&item);
    assert!(cred["copyable_url"].is_null());
    assert_eq!(cred["finalizing"], true);

    item.url = "https://example.com/archive.tar.gz".into();
    item.received_bytes = 50;
    let ok = row(&item);
    assert_eq!(ok["copyable_url"], "https://example.com/archive.tar.gz");
    assert_eq!(ok["finalizing"], false);

    item.url = "data:text/plain,secret".into();
    let hidden = row(&item);
    assert!(hidden["copyable_url"].is_null());
    assert_eq!(hidden["source_hidden"], true);
}
