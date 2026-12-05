//! `chrome.history` and `chrome.bookmarks`, to read: what an extension with
//! those permissions (which the user was told of when it was installed) asks
//! of the browser's history and bookmarks, answered from the profile's
//! database in the shape Chrome gives.
//!
//! Only reading is offered here - history searched and a page's visits;
//! bookmarks as a tree, one, a folder's children, a search. Changing them
//! (`addUrl`, `deleteUrl`, `create`, `remove`...) is not, and the calls say
//! so.

use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value};

use crate::bookmarks::Bookmark;

/// What an extension asks to read.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    /// `history.search`: pages by text and time, newest first.
    HistorySearch {
        text: String,
        start_ms: Option<f64>,
        end_ms: Option<f64>,
        max: u32,
    },
    /// `history.getVisits`.
    HistoryVisits {
        url: String,
    },
    /// `topSites.get`: the pages visited most (the new tab page's own).
    TopSites,
    BookmarksTree,
    BookmarksGet(Vec<i64>),
    BookmarksChildren(i64),
    BookmarksSearch {
        query: String,
        url: Option<String>,
        title: Option<String>,
    },
}

/// The most results a call gives.
const MOST: u32 = 1000;

/// A bookmark's id, as Chrome words ids (text).
fn id_of(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number.as_i64(),
        _ => None,
    }
}

/// Reads a call of `namespace` (`history`, `bookmarks`) `method` with its
/// arguments.
pub fn parse(namespace: &str, method: &str, args: &[Value]) -> std::result::Result<Call, String> {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    match (namespace, method) {
        ("history", "search") => {
            let query = arg(0);
            let text = query
                .get("text")
                .and_then(Value::as_str)
                .ok_or("The text to search for is needed (it may be empty).")?;
            Ok(Call::HistorySearch {
                text: text.to_string(),
                start_ms: query.get("startTime").and_then(Value::as_f64),
                end_ms: query.get("endTime").and_then(Value::as_f64),
                max: query
                    .get("maxResults")
                    .and_then(Value::as_u64)
                    .map_or(100, |max| max.min(u64::from(MOST)) as u32),
            })
        }
        ("history", "getVisits") => Ok(Call::HistoryVisits {
            url: arg(0)
                .get("url")
                .and_then(Value::as_str)
                .ok_or("The url is needed.")?
                .to_string(),
        }),
        ("topSites", "get") => Ok(Call::TopSites),
        ("bookmarks", "getTree") => Ok(Call::BookmarksTree),
        ("bookmarks", "get") => {
            let ids = match arg(0) {
                Value::Array(list) => list.iter().map(id_of).collect::<Option<Vec<_>>>(),
                one => id_of(one).map(|id| vec![id]),
            };
            Ok(Call::BookmarksGet(ids.ok_or("An id is a number as text.")?))
        }
        ("bookmarks", "getChildren") => Ok(Call::BookmarksChildren(
            id_of(arg(0)).ok_or("An id is a number as text.")?,
        )),
        ("bookmarks", "search") => match arg(0) {
            Value::String(query) => Ok(Call::BookmarksSearch {
                query: query.clone(),
                url: None,
                title: None,
            }),
            Value::Object(fields) => Ok(Call::BookmarksSearch {
                query: fields
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                url: fields
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                title: fields
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }),
            _ => Err("The search needs a query.".into()),
        },
        _ => Err(format!(
            "chrome.{namespace}.{method} is not supported in Velocity yet"
        )),
    }
}

/// `history.HistoryItem` of a row.
fn history_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let id: i64 = row.get(0)?;
    let url: String = row.get(1)?;
    let title: String = row.get(2)?;
    let visits: i64 = row.get(3)?;
    let typed: i64 = row.get(4)?;
    let last: i64 = row.get(5)?;
    Ok(json!({
        "id": id.to_string(),
        "url": url,
        "title": title,
        "lastVisitTime": last as f64,
        "visitCount": visits,
        "typedCount": typed,
    }))
}

/// `bookmarks.BookmarkTreeNode` of a bookmark (its children not included).
fn node(bookmark: &Bookmark) -> Value {
    let mut node = json!({
        "id": bookmark.id.to_string(),
        "index": bookmark.position,
        "title": bookmark.title,
        "dateAdded": bookmark.created_at as f64,
    });
    if let Some(parent) = bookmark.parent_id {
        node["parentId"] = json!(parent.to_string());
    }
    match &bookmark.url {
        Some(url) if !bookmark.is_folder => node["url"] = json!(url),
        _ => {
            node["dateGroupModified"] = json!(bookmark.created_at as f64);
        }
    }
    node
}

fn with_children(nodes: &[crate::bookmarks::BookmarkNode]) -> Vec<Value> {
    nodes
        .iter()
        .map(|each| {
            let mut value = node(&each.bookmark);
            if each.bookmark.is_folder {
                value["children"] = Value::Array(with_children(&each.children));
            }
            value
        })
        .collect()
}

/// Answers `call` from the profile's database.
pub fn answer(conn: &Connection, call: &Call) -> std::result::Result<Value, String> {
    let db_err = |error: rusqlite::Error| error.to_string();
    Ok(match call {
        Call::HistorySearch {
            text,
            start_ms,
            end_ms,
            max,
        } => {
            let words: Vec<String> = text
                .split_whitespace()
                .map(|word| {
                    format!(
                        "%{}%",
                        crate::history::escape_like(&crate::history::fold(word))
                    )
                })
                .take(8)
                .collect();
            let mut sql = String::from(
                "SELECT id, url, title, visit_count, typed_count, last_visit
                 FROM history_urls WHERE last_visit >= ?1 AND last_visit <= ?2",
            );
            for i in 0..words.len() {
                sql.push_str(&format!(" AND search_text LIKE ?{} ESCAPE '\\'", i + 4));
            }
            sql.push_str(" ORDER BY last_visit DESC LIMIT ?3");
            let mut values: Vec<rusqlite::types::Value> = vec![
                (start_ms.unwrap_or(0.0) as i64).into(),
                (end_ms.map_or(i64::MAX, |end| end as i64)).into(),
                i64::from(*max).into(),
            ];
            values.extend(words.into_iter().map(rusqlite::types::Value::from));
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(params_from_iter(values), history_item)
                .map_err(db_err)?;
            Value::Array(rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?)
        }
        Call::HistoryVisits { url } => {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT v.id, v.visit_time FROM history_visits v
                     JOIN history_urls u ON u.id = v.url_id
                     WHERE u.url = ?1 ORDER BY v.visit_time DESC LIMIT ?2",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(rusqlite::params![url, MOST], |row| {
                    let id: i64 = row.get(0)?;
                    let time: i64 = row.get(1)?;
                    Ok(json!({
                        "id": url_id(conn, url).to_string(),
                        "visitId": id.to_string(),
                        "visitTime": time as f64,
                        "referringVisitId": "0",
                        "transition": "link",
                    }))
                })
                .map_err(db_err)?;
            Value::Array(rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?)
        }
        Call::TopSites => {
            let sites = crate::history::top_sites(conn, 20).map_err(|error| error.to_string())?;
            Value::Array(
                sites
                    .iter()
                    .map(|site| json!({"url": site.url, "title": site.title}))
                    .collect(),
            )
        }
        Call::BookmarksTree => {
            let roots = crate::bookmarks::tree(conn).map_err(|error| error.to_string())?;
            // Chrome's root holds the bar and the other bookmarks.
            json!([{
                "id": "0",
                "title": "",
                "dateAdded": 0.0,
                "children": with_children(&roots),
            }])
        }
        Call::BookmarksGet(ids) => {
            let mut out = Vec::new();
            for id in ids {
                match crate::bookmarks::get(conn, *id) {
                    Ok(bookmark) => out.push(node(&bookmark)),
                    Err(_) => return Err("Can't find bookmark for id.".into()),
                }
            }
            Value::Array(out)
        }
        Call::BookmarksChildren(id) => Value::Array(
            crate::bookmarks::children(conn, *id)
                .map_err(|error| error.to_string())?
                .iter()
                .map(node)
                .collect(),
        ),
        Call::BookmarksSearch { query, url, title } => {
            let found =
                crate::bookmarks::search(conn, query, MOST).map_err(|error| error.to_string())?;
            Value::Array(
                found
                    .iter()
                    .filter(|bookmark| {
                        url.as_ref()
                            .is_none_or(|url| bookmark.url.as_ref() == Some(url))
                    })
                    .filter(|bookmark| title.as_ref().is_none_or(|title| &bookmark.title == title))
                    .map(node)
                    .collect(),
            )
        }
    })
}

fn url_id(conn: &Connection, url: &str) -> i64 {
    conn.query_row("SELECT id FROM history_urls WHERE url = ?1", [url], |row| {
        row.get(0)
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    #[test]
    fn calls_are_read_and_the_ones_that_change_things_are_refused() {
        assert_eq!(
            parse(
                "history",
                "search",
                &[json!({"text": "", "maxResults": 5000})]
            ),
            Ok(Call::HistorySearch {
                text: String::new(),
                start_ms: None,
                end_ms: None,
                max: 1000
            })
        );
        assert!(parse("history", "search", &[json!({})]).is_err());
        assert_eq!(
            parse("bookmarks", "get", &[json!(["3", 4])]),
            Ok(Call::BookmarksGet(vec![3, 4]))
        );
        assert!(parse("bookmarks", "get", &[json!("x")]).is_err());
        for (namespace, method) in [
            ("history", "deleteAll"),
            ("bookmarks", "create"),
            ("bookmarks", "remove"),
        ] {
            assert!(parse(namespace, method, &[Value::Null])
                .unwrap_err()
                .contains("not supported"));
        }
    }

    #[test]
    fn history_and_bookmarks_are_answered_in_chrome_s_shape() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        crate::history::record_visit(
            &conn,
            "https://news.example/a",
            "Daily News",
            1_000,
            crate::history::Transition::Link,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history_urls (url, title, host, search_text, visit_count, typed_count, last_visit)
             VALUES ('https://shop.example/', 'Shop', 'shop.example', 'https://shop.example/ shop', 3, 1, 5000)",
            [],
        )
        .unwrap();
        let all = answer(
            &conn,
            &Call::HistorySearch {
                text: String::new(),
                start_ms: None,
                end_ms: None,
                max: 10,
            },
        )
        .unwrap();
        assert_eq!(all[0]["url"], "https://shop.example/");
        assert_eq!(all[0]["visitCount"], 3);
        assert_eq!(all[0]["lastVisitTime"], 5000.0);
        let shop = answer(
            &conn,
            &Call::HistorySearch {
                text: "SHOP".into(),
                start_ms: Some(4000.0),
                end_ms: None,
                max: 10,
            },
        )
        .unwrap();
        assert_eq!(shop.as_array().unwrap().len(), 1);
        assert!(answer(&conn, &Call::TopSites).unwrap().is_array());
        assert_eq!(parse("topSites", "get", &[]), Ok(Call::TopSites));
        let tree = answer(&conn, &Call::BookmarksTree).unwrap();
        assert_eq!(tree[0]["id"], "0");
        assert!(tree[0]["children"]
            .as_array()
            .is_some_and(|roots| !roots.is_empty()));
        let first = tree[0]["children"][0]["id"].as_str().unwrap().to_string();
        let kids = answer(&conn, &Call::BookmarksChildren(first.parse().unwrap())).unwrap();
        assert!(kids.is_array());
        assert!(answer(&conn, &Call::BookmarksGet(vec![987_654])).is_err());
    }
}
