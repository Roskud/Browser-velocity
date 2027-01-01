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

pub fn row(item: &Download) -> Value {
    let mut value = json!(item);
    value["badge"] = json!(badge(&item.path));
    value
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
