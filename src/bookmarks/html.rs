//! Import and export of bookmarks in the Netscape bookmark file format - the
//! `bookmarks.html` every mainstream browser reads and writes.

use rusqlite::Connection;
use serde::Serialize;

use super::{add, children, is_allowed_url, Result, BAR_ID, OTHER_ID};

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportStats {
    pub bookmarks: usize,
    pub folders: usize,
    /// Entries skipped because their URL is not allowed (e.g. bookmarklets).
    pub skipped: usize,
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // Search bytes, not chars: the window may end inside a multi-byte
        // character, and ';' is ASCII so its byte index is a char boundary.
        let window = &rest.as_bytes()[..rest.len().min(12)];
        let Some(semi) = window.iter().position(|b| *b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn write_folder(conn: &Connection, parent: i64, depth: usize, out: &mut String) -> Result<()> {
    if depth > 64 {
        return Ok(());
    }
    let indent = "    ".repeat(depth);
    for item in children(conn, parent)? {
        let added = item.created_at / 1000;
        if item.is_folder {
            out.push_str(&format!(
                "{indent}<DT><H3 ADD_DATE=\"{added}\">{}</H3>\n{indent}<DL><p>\n",
                escape(&item.title)
            ));
            write_folder(conn, item.id, depth + 1, out)?;
            out.push_str(&format!("{indent}</DL><p>\n"));
        } else if let Some(url) = &item.url {
            out.push_str(&format!(
                "{indent}<DT><A HREF=\"{}\" ADD_DATE=\"{added}\">{}</A>\n",
                escape(url),
                escape(&item.title)
            ));
        }
    }
    Ok(())
}

/// Serializes all bookmarks as a Netscape bookmark file.
pub fn export_html(conn: &Connection) -> Result<String> {
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file. -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    out.push_str("    <DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks bar</H3>\n    <DL><p>\n");
    write_folder(conn, BAR_ID, 2, &mut out)?;
    out.push_str("    </DL><p>\n");
    write_folder(conn, OTHER_ID, 1, &mut out)?;
    out.push_str("</DL><p>\n");
    Ok(out)
}

/// Value of an attribute inside a tag's source text (case-insensitive name).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(found) = lower[search_from..].find(name) {
        let start = search_from + found;
        let before_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let after = &tag[start + name.len()..];
        let after_trim = after.trim_start();
        if before_ok && after_trim.starts_with('=') {
            let value = after_trim[1..].trim_start();
            return Some(match value.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let inner = &value[1..];
                    unescape(&inner[..inner.find(quote).unwrap_or(inner.len())])
                }
                _ => unescape(
                    value
                        .split(|c: char| c.is_ascii_whitespace() || c == '>')
                        .next()
                        .unwrap_or(""),
                ),
            });
        }
        search_from = start + name.len();
    }
    None
}

/// Imports a Netscape bookmark file below `parent_id`. The file's own toolbar
/// folder is merged into the bookmarks bar when importing at the top level.
pub fn import_html(conn: &Connection, html: &str, parent_id: i64) -> Result<ImportStats> {
    const MAX_ITEMS: usize = 50_000;
    let mut stats = ImportStats::default();
    // Stack of folder ids; `pending` is the folder a following <DL> opens.
    let mut stack: Vec<i64> = vec![parent_id];
    let mut pending: Option<i64> = None;
    let mut rest = html;

    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[1..close];
        let after_tag = &rest[close + 1..];
        let name = tag
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match name.as_str() {
            "h3" => {
                let end = find_ci(after_tag, "</h3").unwrap_or(after_tag.len());
                let title = unescape(strip_tags(&after_tag[..end]).trim());
                let is_toolbar = attribute(tag, "personal_toolbar_folder")
                    .map(|v| v.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                let current = *stack.last().unwrap_or(&parent_id);
                // Top level = directly inside the file's outermost <DL>.
                pending = Some(if is_toolbar && stack.len() <= 2 && parent_id == OTHER_ID {
                    BAR_ID
                } else {
                    stats.folders += 1;
                    add(conn, current, &title, None, None)?
                });
                rest = &after_tag[end..];
                continue;
            }
            "dl" => {
                stack.push(
                    pending
                        .take()
                        .unwrap_or(*stack.last().unwrap_or(&parent_id)),
                );
            }
            "/dl" => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            "a" => {
                let end = find_ci(after_tag, "</a").unwrap_or(after_tag.len());
                let title = unescape(strip_tags(&after_tag[..end]).trim());
                match attribute(tag, "href") {
                    Some(url) if is_allowed_url(&url) => {
                        let current = *stack.last().unwrap_or(&parent_id);
                        let title = if title.is_empty() { url.clone() } else { title };
                        add(conn, current, &title, Some(&url), None)?;
                        stats.bookmarks += 1;
                    }
                    _ => stats.skipped += 1,
                }
                rest = &after_tag[end..];
                if stats.bookmarks + stats.folders >= MAX_ITEMS {
                    break;
                }
                continue;
            }
            _ => {}
        }
        rest = after_tag;
    }
    Ok(stats)
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    haystack.to_ascii_lowercase().find(needle)
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bookmarks::{count, tree},
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    const CHROME_EXPORT: &str = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks</H1>
<DL><p>
    <DT><H3 ADD_DATE="1" LAST_MODIFIED="2" PERSONAL_TOOLBAR_FOLDER="true">Bookmarks bar</H3>
    <DL><p>
        <DT><A HREF="https://example.com/?a=1&amp;b=2" ADD_DATE="3" ICON="data:image/png;base64,AAAA">Example &amp; Co</A>
        <DT><H3 ADD_DATE="4">Dev &lt;tools&gt;</H3>
        <DL><p>
            <DT><A HREF="https://doc.rust-lang.org/">Rust <b>docs</b></A>
            <DT><A HREF="javascript:alert(document.cookie)">Bookmarklet</A>
        </DL><p>
    </DL><p>
    <DT><A HREF="https://other.example/">Привет</A>
</DL><p>
"#;

    #[test]
    fn imports_chrome_style_file() {
        let conn = conn();
        let stats = import_html(&conn, CHROME_EXPORT, OTHER_ID).unwrap();
        assert_eq!(
            stats,
            ImportStats {
                bookmarks: 3,
                folders: 1,
                skipped: 1
            }
        );
        let tree = tree(&conn).unwrap();
        let bar = &tree[0];
        assert_eq!(bar.children.len(), 2, "toolbar folder merges into the bar");
        assert_eq!(bar.children[0].bookmark.title, "Example & Co");
        assert_eq!(
            bar.children[0].bookmark.url.as_deref(),
            Some("https://example.com/?a=1&b=2")
        );
        assert_eq!(bar.children[1].bookmark.title, "Dev <tools>");
        assert_eq!(bar.children[1].children.len(), 1);
        assert_eq!(bar.children[1].children[0].bookmark.title, "Rust docs");
        assert_eq!(tree[1].children[0].bookmark.title, "Привет");
    }

    #[test]
    fn export_then_import_roundtrip() {
        let source = conn();
        import_html(&source, CHROME_EXPORT, OTHER_ID).unwrap();
        let exported = export_html(&source).unwrap();
        assert!(exported.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
        assert!(exported.contains("Example &amp; Co"));
        assert!(!exported.contains("javascript:"));

        let target = conn();
        let stats = import_html(&target, &exported, OTHER_ID).unwrap();
        assert_eq!(stats.bookmarks, 3);
        assert_eq!(stats.skipped, 0);
        assert_eq!(
            serde_json::to_value(tree(&source).unwrap()).unwrap()[0]["children"][1]["children"][0]
                ["url"],
            serde_json::to_value(tree(&target).unwrap()).unwrap()[0]["children"][1]["children"][0]
                ["url"]
        );
        assert_eq!(count(&source).unwrap(), count(&target).unwrap());
    }

    #[test]
    fn tolerates_garbage() {
        let conn = conn();
        for junk in [
            "",
            "<",
            "<<<<>>>>",
            "<DL><DL><DL></DL></DL></DL></DL></DL>",
            "<A HREF=>x</A>",
            "<a href='https://ok.example/'>single quotes</a><A HREF=https://bare.example/>bare</A>",
            "<H3>unterminated",
            "<A HREF=\"https://x.example/\">unterminated",
        ] {
            import_html(&conn, junk, OTHER_ID).unwrap();
        }
        let urls: Vec<String> = children(&conn, OTHER_ID)
            .unwrap()
            .into_iter()
            .filter_map(|b| b.url)
            .collect();
        assert!(urls.contains(&"https://ok.example/".to_string()));
        assert!(urls.contains(&"https://bare.example/".to_string()));
        assert!(urls.contains(&"https://x.example/".to_string()));
    }

    #[test]
    fn entity_decoding() {
        assert_eq!(
            unescape("a &amp; b &lt;c&gt; &quot;d&quot; &#39;e&#39; &#x41; &unknown; & x"),
            "a & b <c> \"d\" 'e' A &unknown; & x"
        );
        assert_eq!(
            escape("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        // Multi-byte text right after an ampersand must not split a character.
        assert_eq!(unescape("&привет мир и ещё"), "&привет мир и ещё");
        assert_eq!(unescape("&日本語日本語日本語;"), "&日本語日本語日本語;");
    }
}
