//! Import and export of bookmarks in the Netscape bookmark file format - the
//! `bookmarks.html` every mainstream browser reads and writes.

use rusqlite::Connection;
use serde::Serialize;

use super::{add, append, is_allowed_url, NewBookmark, Result, BAR_ID, OTHER_ID};

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportStats {
    pub bookmarks: usize,
    pub folders: usize,
    /// Entries skipped because their URL is not allowed (e.g. bookmarklets).
    pub skipped: usize,
    /// The file holds more than one import takes ([`MAX_IMPORT_ITEMS`]):
    /// what follows the first that many entries was not imported.
    pub truncated: bool,
}

/// The most bookmarks and folders one import of a file adds.
pub const MAX_IMPORT_ITEMS: usize = 50_000;

fn push_escaped(out: &mut String, text: &str) {
    out.reserve(text.len());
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
}

#[cfg(test)]
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_escaped(&mut out, text);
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
                .filter(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .filter(|dec| !dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|dec| dec.parse().ok())
                })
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

struct ExportItem {
    id: i64,
    is_folder: bool,
    title: String,
    url: Option<String>,
    created_at: i64,
}

fn load_export_map(
    conn: &Connection,
) -> Result<std::collections::HashMap<Option<i64>, Vec<ExportItem>>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, parent_id, is_folder, title, url, created_at
         FROM bookmarks
         ORDER BY parent_id IS NOT NULL, parent_id, position, id",
    )?;
    let mut by_parent: std::collections::HashMap<Option<i64>, Vec<ExportItem>> =
        std::collections::HashMap::new();
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, Option<i64>>(1)?,
            ExportItem {
                id: row.get(0)?,
                is_folder: row.get::<_, i64>(2)? != 0,
                title: row.get(3)?,
                url: row.get(4)?,
                created_at: row.get(5)?,
            },
        ))
    })?;
    for row in rows {
        let (parent, item) = row?;
        by_parent.entry(parent).or_default().push(item);
    }
    Ok(by_parent)
}

fn write_folder(
    by_parent: &mut std::collections::HashMap<Option<i64>, Vec<ExportItem>>,
    parent: i64,
    depth: usize,
    spaces: &str,
    out: &mut String,
) {
    use std::fmt::Write as _;

    // Limit whitespace, not the contents of the backup. Keep the traversal on
    // the heap so deeply nested folders do not grow the call stack, and remove
    // each folder's children when entered so a corrupt cycle cannot loop.
    const MAX_INDENT_LEVELS: usize = 64;
    let indent = |level: usize| &spaces[..4 * level.min(MAX_INDENT_LEVELS)];
    let initial = by_parent.remove(&Some(parent)).unwrap_or_default();
    let mut stack = vec![initial.into_iter()];
    while !stack.is_empty() {
        let level = depth + stack.len() - 1;
        let Some(item) = stack.last_mut().and_then(Iterator::next) else {
            stack.pop();
            if !stack.is_empty() {
                out.push_str(indent(level - 1));
                out.push_str("</DL><p>\n");
            }
            continue;
        };
        let indent = indent(level);
        let added = item.created_at / 1000;
        if item.is_folder {
            out.push_str(indent);
            let _ = write!(out, "<DT><H3 ADD_DATE=\"{added}\">");
            push_escaped(out, &item.title);
            out.push_str("</H3>\n");
            out.push_str(indent);
            out.push_str("<DL><p>\n");
            let nested = by_parent.remove(&Some(item.id)).unwrap_or_default();
            stack.push(nested.into_iter());
        } else if let Some(url) = &item.url {
            out.push_str(indent);
            out.push_str("<DT><A HREF=\"");
            push_escaped(out, url);
            let _ = write!(out, "\" ADD_DATE=\"{added}\">");
            push_escaped(out, &item.title);
            out.push_str("</A>\n");
        }
    }
}

/// Serializes all bookmarks as a Netscape bookmark file using a single SQL query.
pub fn export_html(conn: &Connection) -> Result<String> {
    let mut by_parent = load_export_map(conn)?;
    let total_items: usize = by_parent.values().map(Vec::len).sum();
    let mut out = String::with_capacity(256 + total_items.saturating_mul(96));
    out.push_str(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file. -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    let spaces = "    ".repeat(64);
    out.push_str("    <DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks bar</H3>\n    <DL><p>\n");
    write_folder(&mut by_parent, BAR_ID, 2, &spaces, &mut out);
    out.push_str("    </DL><p>\n");
    write_folder(&mut by_parent, OTHER_ID, 1, &spaces, &mut out);
    out.push_str("</DL><p>\n");
    Ok(out)
}

/// Value of an attribute inside a tag's source text (case-insensitive name).
/// Tokenizes attributes sequentially so text inside another attribute's quotes
/// (e.g. `TITLE="foo href=bar" HREF="https://real.example/"`) is never matched.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut i = 0;
    // Skip the tag name itself.
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if key_start == i {
            i += 1;
            continue;
        }
        let key = &tag[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = &tag[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                Some(val)
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                Some(&tag[val_start..i])
            }
        } else {
            None
        };
        if key.eq_ignore_ascii_case(name) {
            return value.map(unescape);
        }
    }
    None
}

/// Imports a Netscape bookmark file below `parent_id`. The file's own toolbar
/// folder is merged into the bookmarks bar when importing at the top level.
/// Runs inside an internal savepoint so direct callers never leave a partial
/// import behind on error.
pub fn import_html(conn: &Connection, html: &str, parent_id: i64) -> Result<ImportStats> {
    conn.execute_batch("SAVEPOINT bookmark_import_html")?;
    let outcome = import_html_inner(conn, html, parent_id);
    if outcome.is_ok() {
        if let Err(err) = conn.execute_batch("RELEASE bookmark_import_html") {
            let _ = conn
                .execute_batch("ROLLBACK TO bookmark_import_html; RELEASE bookmark_import_html");
            return Err(err.into());
        }
    } else {
        let _ =
            conn.execute_batch("ROLLBACK TO bookmark_import_html; RELEASE bookmark_import_html");
    }
    outcome
}

fn import_html_inner(conn: &Connection, html: &str, parent_id: i64) -> Result<ImportStats> {
    let mut stats = ImportStats::default();
    // Stack of folder ids; `pending` is the folder a following <DL> opens.
    let mut stack: Vec<i64> = vec![parent_id];
    let mut pending: Option<i64> = None;
    // Bookmarks seen since the last flush, all for *stack.last() as it was
    // then: flushed together through append(), which looks at the folder
    // once rather than once per entry - as add() does - and matters when
    // thousands are added. Flushed before anything changes which folder
    // new entries would land in (a new child folder, or the stack itself),
    // so a flush can never reorder entries relative to the file.
    let mut pending_bookmarks: Vec<(String, String)> = Vec::new();
    let mut rest = html;

    macro_rules! flush {
        () => {
            if !pending_bookmarks.is_empty() {
                let current = *stack.last().unwrap_or(&parent_id);
                let entries: Vec<NewBookmark> = pending_bookmarks
                    .iter()
                    .map(|(title, url)| NewBookmark {
                        title: title.as_str(),
                        url: Some(url.as_str()),
                    })
                    .collect();
                append(conn, current, &entries)?;
                pending_bookmarks.clear();
            }
        };
    }

    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[1..close];
        let after_tag = &rest[close + 1..];
        let name = tag
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        let is_h3 = name.eq_ignore_ascii_case("h3");
        let is_a = name.eq_ignore_ascii_case("a");
        // One more entry than the import takes: what is left is reported,
        // not silently dropped.
        if (is_h3 || is_a) && stats.bookmarks + stats.folders >= MAX_IMPORT_ITEMS {
            stats.truncated = true;
            break;
        }
        if is_h3 {
            let end = text_end(after_tag, "</h3");
            let title = unescape(strip_tags(&after_tag[..end]).trim());
            let is_toolbar = attribute(tag, "personal_toolbar_folder")
                .map(|v| v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let current = *stack.last().unwrap_or(&parent_id);
            flush!();
            // Top level = directly inside the file's outermost <DL>.
            pending = Some(if is_toolbar && stack.len() <= 2 && parent_id == OTHER_ID {
                BAR_ID
            } else {
                stats.folders += 1;
                add(conn, current, &title, None, None)?
            });
            rest = &after_tag[end..];
            continue;
        } else if name.eq_ignore_ascii_case("dl") {
            flush!();
            stack.push(
                pending
                    .take()
                    .unwrap_or(*stack.last().unwrap_or(&parent_id)),
            );
        } else if name.eq_ignore_ascii_case("/dl") {
            flush!();
            if stack.len() > 1 {
                stack.pop();
            }
        } else if is_a {
            let end = text_end(after_tag, "</a");
            let title = unescape(strip_tags(&after_tag[..end]).trim());
            match attribute(tag, "href") {
                Some(url) if is_allowed_url(&url) => {
                    let title = if title.is_empty() { url.clone() } else { title };
                    pending_bookmarks.push((title, url));
                    // Bound temporary strings even for one flat 50k-item file.
                    // The surrounding transaction still rolls back all chunks.
                    if pending_bookmarks.len() >= 512 {
                        flush!();
                    }
                    stats.bookmarks += 1;
                }
                _ => stats.skipped += 1,
            }
            rest = &after_tag[end..];
            continue;
        }
        rest = after_tag;
    }
    flush!();
    Ok(stats)
}

/// How far after a tag its closing tag is looked for. Titles are short; a
/// file that never closes its tags must not make every tag scan the rest of
/// the file.
const CLOSING_TAG_WINDOW: usize = 8 * 1024;

/// Position of `needle` (ASCII) within the first [`CLOSING_TAG_WINDOW`]
/// bytes of `haystack`, ignoring ASCII case. Nothing is copied.
fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    let window = haystack.len().min(CLOSING_TAG_WINDOW);
    let bytes = &haystack.as_bytes()[..window];
    let needle = needle.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return None;
    }
    bytes
        .windows(needle.len())
        .position(|candidate| candidate.eq_ignore_ascii_case(needle))
}

/// Where the text of an element ends: at its closing tag if that is near,
/// otherwise at the next tag of any kind. A tag that is never closed thus
/// gets the text that follows it as its title and nothing more - the tags
/// after it are still read.
fn text_end(after_tag: &str, closing: &str) -> usize {
    find_ci(after_tag, closing).unwrap_or_else(|| after_tag.find('<').unwrap_or(after_tag.len()))
}

fn strip_tags(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('<') && !text.contains('>') {
        return std::borrow::Cow::Borrowed(text);
    }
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
    std::borrow::Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bookmarks::{children, count, tree},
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
    fn closing_tags_are_found_whatever_their_case_and_only_nearby() {
        assert_eq!(find_ci("Title</A>", "</a"), Some(5));
        assert_eq!(find_ci("Title</a>", "</a"), Some(5));
        assert_eq!(find_ci("Заголовок</H3>", "</h3"), Some("Заголовок".len()));
        assert_eq!(find_ci("no closing tag", "</a"), None);
        assert_eq!(find_ci("", "</a"), None);
        // Further away than a title can be long: not looked for.
        let far = format!("{}</a>", "я".repeat(CLOSING_TAG_WINDOW));
        assert_eq!(find_ci(&far, "</a"), None);

        // The text of an element: up to its closing tag, inline tags
        // included - or, if it is never closed, up to the next tag.
        assert_eq!(text_end("A <b>bold</b> title</A><DT>", "</a"), 19);
        assert_eq!(text_end("unclosed\n<DT><A HREF=x>next</A>", "</h3"), 9);
        assert_eq!(text_end("nothing follows", "</a"), 15);
        assert_eq!(text_end(&far, "</a"), far.find('<').unwrap());
    }

    #[test]
    fn a_file_of_unclosed_tags_is_read_in_one_pass() {
        // Every <A> used to search the whole rest of the file for its </A>,
        // copying it first: seconds for a file like this, minutes for a
        // larger one. Now the work per tag is bounded.
        let conn = conn();
        let mut html = String::from("<DL>");
        for n in 0..5_000 {
            html.push_str(&format!("<DT><A HREF=\"https://example.com/{n}\">t{n}\n"));
        }
        let started = std::time::Instant::now();
        let stats = import_html(&conn, &html, crate::bookmarks::OTHER_ID).unwrap();
        assert_eq!(stats.bookmarks, 5_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn max_items_is_enforced_for_folders_too() {
        // A file made almost entirely of folder markup, with few or no
        // bookmarks, used to never trip MAX_IMPORT_ITEMS at all: only the
        // bookmark ("a") arm checked it. Nested (rather than flat) so each
        // new folder's own child_count lookup stays O(1), not O(n).
        let conn = conn();
        let mut html = String::from("<DL><p>");
        for n in 0..50_100 {
            html.push_str(&format!("<DT><H3>folder{n}</H3>\n<DL><p>\n"));
        }
        let started = std::time::Instant::now();
        let stats = import_html(&conn, &html, crate::bookmarks::OTHER_ID).unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
        assert!(
            stats.folders <= MAX_IMPORT_ITEMS,
            "MAX_IMPORT_ITEMS did not cap folder-only growth: {}",
            stats.folders
        );
        assert!(stats.folders > 49_000, "too few: {}", stats.folders);
        assert!(stats.truncated, "the cut was not reported");
    }

    #[test]
    fn a_cut_import_says_so_and_a_full_one_does_not() {
        let file = |n: usize| {
            let mut html = String::from("<DL><p>");
            for i in 0..n {
                html.push_str(&format!(
                    "<DT><A HREF=\"https://example.com/{i}\">t{i}</A>\n"
                ));
            }
            html
        };
        // Exactly as many as one import takes: everything, no cut.
        let conn = conn();
        let stats = import_html(&conn, &file(MAX_IMPORT_ITEMS), OTHER_ID).unwrap();
        assert_eq!(
            (stats.bookmarks, stats.truncated),
            (MAX_IMPORT_ITEMS, false)
        );
        // One more: the first that many, and the rest reported.
        let conn = super::tests::conn();
        let stats = import_html(&conn, &file(MAX_IMPORT_ITEMS + 1), OTHER_ID).unwrap();
        assert_eq!((stats.bookmarks, stats.truncated), (MAX_IMPORT_ITEMS, true));
    }

    #[test]
    fn several_bookmarks_before_a_sibling_folder_keep_their_order() {
        // Regression test for batching bookmarks through append(): more
        // than one pending bookmark must flush in the order they appeared,
        // and still ahead of the folder that follows them.
        let conn = conn();
        let html = r#"<DL><p>
            <DT><A HREF="https://a.example/">A</A>
            <DT><A HREF="https://b.example/">B</A>
            <DT><A HREF="https://c.example/">C</A>
            <DT><H3>Later</H3>
            <DL><p></DL><p>
        </DL><p>"#;
        import_html(&conn, html, OTHER_ID).unwrap();
        let tree = tree(&conn).unwrap();
        let other = tree.iter().find(|n| n.bookmark.id == OTHER_ID).unwrap();
        let titles: Vec<&str> = other
            .children
            .iter()
            .map(|c| c.bookmark.title.as_str())
            .collect();
        assert_eq!(titles, ["A", "B", "C", "Later"]);
    }

    #[test]
    fn imports_chrome_style_file() {
        let conn = conn();
        let stats = import_html(&conn, CHROME_EXPORT, OTHER_ID).unwrap();
        assert_eq!(
            stats,
            ImportStats {
                bookmarks: 3,
                folders: 1,
                skipped: 1,
                truncated: false,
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
    fn export_preserves_bookmarks_in_deep_folders() {
        let source = conn();
        add(
            &source,
            BAR_ID,
            "Before",
            Some("https://example.test/before"),
            None,
        )
        .unwrap();
        let mut parent = BAR_ID;
        for i in 0..80 {
            parent = add(&source, parent, &format!("Folder {i}"), None, None).unwrap();
        }
        let url = "https://example.test/deep?a=1&b=2";
        add(&source, parent, "Deep & safe", Some(url), None).unwrap();
        add(
            &source,
            BAR_ID,
            "After",
            Some("https://example.test/after"),
            None,
        )
        .unwrap();

        let exported = export_html(&source).unwrap();
        assert!(exported.contains("Deep &amp; safe"));
        let target = conn();
        let stats = import_html(&target, &exported, OTHER_ID).unwrap();
        assert_eq!(
            (stats.folders, stats.bookmarks, stats.truncated),
            (80, 3, false)
        );
        let top = children(&target, BAR_ID).unwrap();
        assert_eq!(
            top.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(),
            ["Before", "Folder 0", "After"]
        );
        let mut parent = top[1].id;
        for i in 1..80 {
            let nested = children(&target, parent).unwrap();
            assert_eq!(nested.len(), 1);
            assert!(nested[0].is_folder);
            assert_eq!(nested[0].title, format!("Folder {i}"));
            parent = nested[0].id;
        }
        let leaf = children(&target, parent).unwrap();
        assert_eq!(leaf.len(), 1);
        assert_eq!(leaf[0].url.as_deref(), Some(url));
        assert_eq!(leaf[0].title, "Deep & safe");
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

    #[test]
    fn import_html_rolls_back_on_error_without_outer_transaction() {
        let conn = conn();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_second_bm BEFORE INSERT ON bookmarks
             WHEN NEW.url = 'https://boom.example/'
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        let html = r#"<DL><p>
            <DT><H3>Folder</H3><DL><p>
                <DT><A HREF="https://ok.example/">OK</A>
                <DT><A HREF="https://boom.example/">Boom</A>
            </DL><p>
        </DL><p>"#;
        assert!(import_html(&conn, html, OTHER_ID).is_err());
        assert_eq!(count(&conn).unwrap(), 0);
        assert!(children(&conn, OTHER_ID).unwrap().is_empty());
    }

    #[test]
    fn attribute_ignores_names_inside_quoted_values() {
        assert_eq!(
            attribute(
                r#"A TITLE="see href=https://evil.example/" HREF="https://real.example/?a=1&amp;b=2""#,
                "href"
            )
            .as_deref(),
            Some("https://real.example/?a=1&b=2")
        );
        assert_eq!(
            attribute(
                r#"A DATA-HREF='https://wrong.example/' hReF = 'https://single.example/'"#,
                "href"
            )
            .as_deref(),
            Some("https://single.example/")
        );
        assert_eq!(
            attribute(r#"A NOHREF HREF=https://bare.example/"#, "href").as_deref(),
            Some("https://bare.example/")
        );
        assert_eq!(
            attribute(r#"A TITLE="href=https://fake.example/""#, "href"),
            None
        );
        assert_eq!(
            attribute(
                r#"H3 PERSONAL_TOOLBAR_FOLDER="true""#,
                "personal_toolbar_folder"
            )
            .as_deref(),
            Some("true")
        );
    }

    #[test]
    fn export_html_handles_corrupt_folder_cycle_without_looping() {
        let conn = conn();
        let a = add(&conn, BAR_ID, "Folder A", None, None).unwrap();
        let b = add(&conn, a, "Folder B", None, None).unwrap();
        add(&conn, b, "Leaf", Some("https://leaf.example/"), None).unwrap();
        // Inject a corrupt cycle: Folder A -> parent is Folder B (B -> A -> B).
        conn.execute("UPDATE bookmarks SET parent_id = ?2 WHERE id = ?1", [a, b])
            .unwrap();
        let exported = export_html(&conn).unwrap();
        assert!(exported.contains("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
        // Terminates cleanly even with a cycle under BAR_ID.
        assert!(!exported.contains("infinite"));
    }

    #[test]
    fn export_html_roundtrips_many_folders_preserving_order() {
        let source = conn();
        for f in 0..40 {
            let folder = add(&source, BAR_ID, &format!("F{f:02}"), None, None).unwrap();
            let items: Vec<NewBookmark<'_>> = vec![
                NewBookmark {
                    title: "One",
                    url: Some("https://one.example/"),
                },
                NewBookmark {
                    title: "Two",
                    url: Some("https://two.example/"),
                },
            ];
            append(&source, folder, &items).unwrap();
        }
        let exported = export_html(&source).unwrap();
        let target = conn();
        let stats = import_html(&target, &exported, OTHER_ID).unwrap();
        assert_eq!(
            (stats.folders, stats.bookmarks, stats.truncated),
            (40, 80, false)
        );
        let top = children(&target, BAR_ID).unwrap();
        assert_eq!(top.len(), 40);
        assert_eq!(top[0].title, "F00");
        assert_eq!(top[39].title, "F39");
        assert_eq!(
            children(&target, top[15].id)
                .unwrap()
                .iter()
                .map(|b| b.title.as_str())
                .collect::<Vec<_>>(),
            ["One", "Two"]
        );
    }

    #[test]
    fn export_and_import_large_flat_folder_roundtrips_order() {
        let source = conn();
        let data: Vec<(String, String)> = (0..2_000)
            .map(|i| {
                (
                    format!("Title \"{i}\" & <tag>"),
                    format!("https://large.example/{i}?a=1&b=2"),
                )
            })
            .collect();
        let entries: Vec<NewBookmark<'_>> = data
            .iter()
            .map(|(t, u)| NewBookmark {
                title: t,
                url: Some(u),
            })
            .collect();
        append(&source, BAR_ID, &entries).unwrap();
        let exported = export_html(&source).unwrap();
        let target = conn();
        let stats = import_html(&target, &exported, OTHER_ID).unwrap();
        assert_eq!(
            stats,
            ImportStats {
                bookmarks: 2_000,
                folders: 0,
                skipped: 0,
                truncated: false,
            }
        );
        let imported = children(&target, BAR_ID).unwrap();
        assert_eq!(imported.len(), 2_000);
        assert_eq!(imported[0].title, "Title \"0\" & <tag>");
        assert_eq!(
            imported[0].url.as_deref(),
            Some("https://large.example/0?a=1&b=2")
        );
        assert_eq!(imported[1_999].title, "Title \"1999\" & <tag>");
    }

    #[test]
    fn unescape_rejects_signed_and_out_of_range_numeric_entities() {
        for bad in [
            "&#+65;",
            "&#-65;",
            "&#x+41;",
            "&#xD800;",
            "&#x110000;",
            "&#;",
            "&#x;",
        ] {
            assert_eq!(unescape(bad), bad, "{bad}");
        }
        assert_eq!(unescape("&#65;&#x42;&#X43;"), "ABC");
        assert!(matches!(
            strip_tags("Plain title"),
            std::borrow::Cow::Borrowed("Plain title")
        ));
        assert_eq!(strip_tags("A <b>B</b> C").as_ref(), "A B C");
    }

    #[test]
    fn import_html_skips_control_char_urls_and_handles_duplicate_attributes() {
        let conn = conn();
        let html = "<DL><p>\
            <DT><A HREF=\"https://first.example/\" HREF=\"https://second.example/\">Dup</A>\n\
            <DT><A HREF=\"https://bad.example/&#x00;nul\">Nul</A>\n\
            <DT><A HREF=\"https://bad.example/&#10;lf\">Lf</A>\n\
            <DT><A HREF=\"https://ok.example/\">OK</A>\n\
            </DL><p>";
        let stats = import_html(&conn, html, OTHER_ID).unwrap();
        assert_eq!((stats.bookmarks, stats.skipped), (2, 2));
        let urls: Vec<String> = children(&conn, OTHER_ID)
            .unwrap()
            .into_iter()
            .filter_map(|b| b.url)
            .collect();
        assert_eq!(urls, vec!["https://first.example/", "https://ok.example/"]);
    }

    #[test]
    fn import_html_empty_title_nested_toolbar_and_flush_boundary() {
        use std::fmt::Write as _;
        let conn = conn();
        let mut html = String::from(
            "<DL><p>\
             <DT><A HREF=\"https://notitle.example/\">   </A>\n\
             <DT><H3>Outer</H3><DL><p>\
             <DT><H3 PERSONAL_TOOLBAR_FOLDER=\"true\">Nested Bar</H3><DL><p>\
             <DT><A HREF=\"https://nested.example/\">Nested</A>\n\
             </DL><p></DL><p>",
        );
        for i in 0..513 {
            let _ = writeln!(html, "<DT><A HREF=\"https://chunk.example/{i}\">C{i}</A>");
        }
        html.push_str("</DL><p>");
        let stats = import_html(&conn, &html, OTHER_ID).unwrap();
        assert_eq!((stats.folders, stats.bookmarks, stats.skipped), (2, 515, 0));
        assert!(children(&conn, BAR_ID).unwrap().is_empty());
        let top = children(&conn, OTHER_ID).unwrap();
        assert_eq!(top.len(), 515); // 1 empty-title + 1 Outer folder + 513 chunked
        assert_eq!(top[0].title, "https://notitle.example/");
        assert_eq!(top[1].title, "Outer");
        assert_eq!(top[2].title, "C0");
        assert_eq!(top[514].title, "C512");
    }
}
