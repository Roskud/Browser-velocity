//! A download the browser writes itself, for an engine that has none of its
//! own (Servo): the file's name from what the server said, the bytes into a
//! file beside the final one, and on Windows the mark that it came from the
//! internet, before it takes its name.
//!
//! The mark (the `Zone.Identifier` stream, "Mark of the Web") is what
//! SmartScreen and Office's Protected View look at; WebView2 wrote it for
//! its downloads, and a browser writing its own must too.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::sanitize_filename;

/// The ending of a file still being written.
pub const PART_SUFFIX: &str = ".velocity-part";

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// The parameters of a `Content-Disposition` header, names in lower case.
fn parameters(header: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = header.split_once(';').map_or("", |(_, rest)| rest);
    loop {
        rest = rest.trim_start_matches([' ', '\t', ';']);
        let Some((name, after)) = rest.split_once('=') else {
            break;
        };
        let name = name.trim().to_ascii_lowercase();
        let after = after.trim_start();
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            // A quoted string, `\` escaping the next character.
            let mut value = String::new();
            let mut chars = quoted.char_indices();
            let mut end = quoted.len();
            while let Some((at, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, escaped)) = chars.next() {
                            value.push(escaped);
                        }
                    }
                    '"' => {
                        end = at + 1;
                        break;
                    }
                    c => value.push(c),
                }
            }
            (value, &quoted[end.min(quoted.len())..])
        } else {
            let end = after.find(';').unwrap_or(after.len());
            (after[..end].trim().to_string(), &after[end..])
        };
        out.push((name, value));
        rest = next;
    }
    out
}

/// `filename*=UTF-8''na%C3%AFve.txt` (RFC 8187): UTF-8 or ISO-8859-1.
fn extended_value(value: &str) -> Option<String> {
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?.to_ascii_lowercase();
    let _language = parts.next()?;
    let bytes = percent_decode(parts.next()?)?;
    match charset.as_str() {
        "utf-8" => String::from_utf8(bytes).ok(),
        "iso-8859-1" => Some(bytes.into_iter().map(char::from).collect()),
        _ => None,
    }
}

/// A plain `filename=`: as given, or percent-decoded when it is escaped
/// UTF-8 (as many servers send a name that is not ASCII).
fn plain_value(value: &str) -> String {
    if value.contains('%') {
        if let Some(decoded) = percent_decode(value).and_then(|b| String::from_utf8(b).ok()) {
            return decoded;
        }
    }
    value.to_string()
}

/// The extension a type is saved with, when the name has none.
fn extension_for(content_type: &str) -> Option<&'static str> {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    Some(match essence.as_str() {
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/pdf" => "pdf",
        "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
        "application/x-msi" | "application/x-ms-installer" => "msi",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" | "application/x-rar-compressed" => "rar",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-tar" => "tar",
        "application/json" => "json",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "audio/mpeg" => "mp3",
        "video/mp4" => "mp4",
        "font/woff2" => "woff2",
        _ => return None,
    })
}

/// The name to save a download under, made safe for a single file name:
/// the server's `Content-Disposition` (`filename*` over `filename`), else
/// `fallback` (a link's `download` attribute), else the last part of the
/// address, else "download"; with an extension from its type when it has
/// none.
pub fn suggested_name(
    disposition: Option<&str>,
    fallback: Option<&str>,
    url: &str,
    content_type: Option<&str>,
) -> String {
    let parameters = disposition.map(parameters).unwrap_or_default();
    let find = |key: &str| {
        parameters
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    let from_header = find("filename*")
        .and_then(extended_value)
        .or_else(|| find("filename").map(plain_value))
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            fallback
                .map(str::to_string)
                .filter(|name| !name.trim().is_empty())
        });
    let name = from_header.or_else(|| {
        let parsed = url::Url::parse(url).ok()?;
        let last = parsed.path_segments()?.next_back()?.to_string();
        let decoded = percent_decode(&last)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or(last);
        (!decoded.is_empty()).then_some(decoded)
    });
    let mut name = sanitize_filename(name.as_deref().unwrap_or("download"));
    let has_extension = name
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty());
    if !has_extension {
        if let Some(extension) = content_type.and_then(extension_for) {
            name = sanitize_filename(&format!("{name}.{extension}"));
        }
    }
    name
}

/// An address as the mark records it: web addresses without the user name
/// and password in them; anything else (data:, blob:...) as the internet in
/// general, as for a private window's download.
fn recorded(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) if matches!(parsed.scheme(), "http" | "https") => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_fragment(None);
            parsed.into()
        }
        _ => "about:internet".into(),
    }
}

/// The content of the `Zone.Identifier` stream: zone 3, the internet, and
/// where it came from - unless it came in a private window, which leaves no
/// address behind.
pub fn zone_identifier(url: &str, referrer: Option<&str>, private: bool) -> String {
    let mut text = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");
    if private {
        text.push_str("HostUrl=about:internet\r\n");
        return text;
    }
    if let Some(referrer) = referrer.filter(|r| !r.is_empty()) {
        let referrer = recorded(referrer);
        if referrer != "about:internet" {
            text.push_str(&format!("ReferrerUrl={referrer}\r\n"));
        }
    }
    text.push_str(&format!("HostUrl={}\r\n", recorded(url)));
    text
}

/// Where it came from, for the mark.
#[derive(Debug, Clone, Default)]
pub struct Origin {
    pub url: String,
    pub referrer: Option<String>,
    pub private: bool,
}

/// A download being written: to `<name>.velocity-part` beside its final
/// path, which it takes only once it is whole and marked. Dropped before
/// that, it leaves nothing.
pub struct Transfer {
    path: PathBuf,
    part: PathBuf,
    file: Option<File>,
    received: u64,
}

fn part_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(PART_SUFFIX);
    path.with_file_name(name)
}

impl Transfer {
    /// Starts writing what is to become `path` (a name kept for it, as
    /// `reserve_unique_path` gives).
    pub fn begin(path: PathBuf) -> io::Result<Transfer> {
        let part = part_of(&path);
        let file = File::options().write(true).create_new(true).open(&part)?;
        Ok(Transfer {
            path,
            part,
            file: Some(file),
            received: 0,
        })
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("the download has ended"))?;
        file.write_all(bytes)?;
        self.received += bytes.len() as u64;
        Ok(())
    }

    pub fn received(&self) -> u64 {
        self.received
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where it is to end up after all: the place the user chose while it
    /// was being written ("Ask where to save"). It is still written beside
    /// the first name, and moved there when whole.
    pub fn set_destination(&mut self, path: PathBuf) {
        self.path = path;
    }

    /// The body is whole: on disk, marked, under its name.
    pub fn finish(mut self, origin: &Origin) -> io::Result<PathBuf> {
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        mark_of_the_web(&self.part, origin)?;
        if std::fs::rename(&self.part, &self.path).is_err() {
            // Another disk: copied, marked again (a copy may not carry the
            // mark), and the part removed only once the copy is whole.
            let copied = std::fs::copy(&self.part, &self.path)
                .and_then(|_| mark_of_the_web(&self.path, origin));
            if let Err(error) = copied {
                let _ = std::fs::remove_file(&self.path);
                return Err(error);
            }
            let _ = std::fs::remove_file(&self.part);
        }
        Ok(self.path.clone())
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        // Not finished (cancelled, failed): the part goes.
        if self.file.take().is_some() || self.part.exists() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

/// Writes the `Zone.Identifier` stream of `path`. A disk that keeps no
/// streams (FAT32, some network shares) has no place for it: that is not
/// an error, as with any browser.
#[cfg(windows)]
fn mark_of_the_web(path: &Path, origin: &Origin) -> io::Result<()> {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    let text = zone_identifier(&origin.url, origin.referrer.as_deref(), origin.private);
    match std::fs::write(PathBuf::from(stream), text) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        Err(error) if error.raw_os_error() == Some(123) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Other systems keep no such mark.
#[cfg(not(windows))]
fn mark_of_the_web(_path: &Path, _origin: &Origin) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_comes_from_the_header_then_the_address() {
        let name = |d: Option<&str>, url: &str, t: Option<&str>| suggested_name(d, None, url, t);
        assert_eq!(
            name(
                Some("attachment; filename=\"report.pdf\""),
                "https://x.test/get?id=1",
                None
            ),
            "report.pdf"
        );
        assert_eq!(
            name(
                Some("attachment; filename=\"fallback.txt\"; filename*=UTF-8''%D0%BE%D1%82%D1%87%D1%91%D1%82.pdf"),
                "https://x.test/",
                None
            ),
            "отчёт.pdf"
        );
        assert_eq!(
            name(
                Some("attachment; filename*=iso-8859-1'en'caf%E9.txt"),
                "https://x.test/",
                None
            ),
            "café.txt"
        );
        assert_eq!(
            name(
                Some("attachment; filename=\"a \\\"quoted\\\" name.zip\""),
                "https://x.test/",
                None
            ),
            "a _quoted_ name.zip"
        );
        assert_eq!(
            name(
                Some("attachment; filename=%D1%84%D0%B0%D0%B9%D0%BB.zip"),
                "https://x.test/",
                None
            ),
            "файл.zip"
        );
        assert_eq!(
            name(
                Some("attachment"),
                "https://x.test/files/setup%20v2.exe",
                None
            ),
            "setup v2.exe"
        );
        assert_eq!(name(None, "https://x.test/", None), "download");
        // A link's `download` name: after the server's, before the address.
        let linked = |d: Option<&str>| {
            suggested_name(d, Some("my report.pdf"), "https://x.test/r?id=1", None)
        };
        assert_eq!(linked(None), "my report.pdf");
        assert_eq!(
            linked(Some("attachment; filename=server.pdf")),
            "server.pdf"
        );
        assert_eq!(
            suggested_name(None, Some("../../evil.exe"), "https://x.test/", None),
            "evil.exe"
        );
        assert_eq!(
            name(None, "https://x.test/export", Some("application/zip")),
            "export.zip"
        );
        assert_eq!(
            name(None, "https://x.test/data.bin", Some("application/zip")),
            "data.bin"
        );
    }

    #[test]
    fn a_name_from_a_server_cannot_lead_out_or_mislead() {
        let name = |d: &str| suggested_name(Some(d), None, "https://x.test/", None);
        assert_eq!(name("attachment; filename=\"../../evil.exe\""), "evil.exe");
        assert_eq!(
            name("attachment; filename=\"C:\\\\Windows\\\\evil.dll\""),
            "evil.dll"
        );
        assert_eq!(
            name("attachment; filename*=UTF-8''..%2F..%2Fevil.bat"),
            "evil.bat"
        );
        assert_eq!(name("attachment; filename=\"con.txt\""), "_con.txt");
        assert_eq!(
            name("attachment; filename*=UTF-8''invoice%E2%80%AEfdp.exe"),
            "invoice_fdp.exe"
        );
    }

    #[test]
    fn the_mark_says_where_it_came_from_unless_private() {
        let marked = zone_identifier(
            "https://user:secret@files.test/a.exe#part",
            Some("https://site.test/page"),
            false,
        );
        assert_eq!(
            marked,
            "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://site.test/page\r\nHostUrl=https://files.test/a.exe\r\n"
        );
        assert!(!marked.contains("secret"));
        assert_eq!(
            zone_identifier("https://files.test/a.exe", Some("https://site.test/"), true),
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=about:internet\r\n"
        );
        assert_eq!(
            zone_identifier("blob:https://site.test/1", None, false),
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=about:internet\r\n"
        );
    }

    #[test]
    fn a_download_takes_its_name_only_when_whole() {
        let dir = std::env::temp_dir().join(format!("velocity-transfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.zip");
        let mut transfer = Transfer::begin(path.clone()).unwrap();
        transfer.write(b"hello ").unwrap();
        transfer.write(b"world").unwrap();
        assert_eq!(transfer.received(), 11);
        assert!(!path.exists());
        assert!(dir.join("file.zip.velocity-part").exists());
        let done = transfer.finish(&Origin::default()).unwrap();
        assert_eq!(std::fs::read(&done).unwrap(), b"hello world");
        assert!(!dir.join("file.zip.velocity-part").exists());

        // Cancelled: nothing stays.
        let other = dir.join("other.zip");
        let mut transfer = Transfer::begin(other.clone()).unwrap();
        transfer.write(b"part").unwrap();
        drop(transfer);
        assert!(!other.exists());
        assert!(!dir.join("other.zip.velocity-part").exists());
        // A place chosen while it was written: moved there when whole.
        let elsewhere = dir.join("chosen");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut transfer = Transfer::begin(dir.join("asked.zip")).unwrap();
        transfer.write(b"chosen").unwrap();
        transfer.set_destination(elsewhere.join("mine.zip"));
        let done = transfer.finish(&Origin::default()).unwrap();
        assert_eq!(done, elsewhere.join("mine.zip"));
        assert_eq!(std::fs::read(&done).unwrap(), b"chosen");
        assert!(!dir.join("asked.zip").exists());
        assert!(!dir.join("asked.zip.velocity-part").exists());
        // A part that is there already is not overwritten.
        std::fs::write(dir.join("taken.zip.velocity-part"), b"x").unwrap();
        assert!(Transfer::begin(dir.join("taken.zip")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
