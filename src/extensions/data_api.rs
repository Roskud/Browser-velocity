//! `chrome.history` and `chrome.bookmarks`, to read: what an extension with
//! those permissions (which the user was told of when it was installed) asks
//! of the browser's history and bookmarks, answered from the profile's
//! database in the shape Chrome gives.
//!
//! History is searched, a page's visits read, a page added (`addUrl`) and
//! pages deleted (`deleteUrl`, `deleteRange`, `deleteAll`); bookmarks are read
//! as a tree, one, a folder's children, a search, and made, changed, moved and
//! removed (`create`, `update`, `move`, `remove`, `removeTree`). The events
//! (`onVisited`, `onCreated`...) are not offered.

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
    /// `history.addUrl`.
    HistoryAdd {
        url: String,
        title: String,
    },
    HistoryDeleteUrl {
        url: String,
    },
    /// `history.deleteRange`: milliseconds since the epoch.
    HistoryDeleteRange {
        start_ms: i64,
        end_ms: i64,
    },
    HistoryDeleteAll,
    /// `bookmarks.create`: a folder when there is no url.
    BookmarksCreate {
        parent: Option<i64>,
        index: Option<i64>,
        title: String,
        url: Option<String>,
    },
    BookmarksUpdate {
        id: i64,
        title: Option<String>,
        url: Option<String>,
    },
    BookmarksMove {
        id: i64,
        parent: Option<i64>,
        index: Option<i64>,
    },
    /// `remove` (a bookmark or an empty folder) and `removeTree` (anything).
    BookmarksRemove {
        id: i64,
        tree: bool,
    },
}

impl Call {
    /// Does it change the bookmarks (the windows show them again)?
    pub fn changes_bookmarks(&self) -> bool {
        matches!(
            self,
            Call::BookmarksCreate { .. }
                | Call::BookmarksUpdate { .. }
                | Call::BookmarksMove { .. }
                | Call::BookmarksRemove { .. }
        )
    }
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
        ("history", "addUrl") => {
            let url = arg(0)
                .get("url")
                .and_then(Value::as_str)
                .ok_or("The url is needed.")?;
            if !crate::history::should_record(url) {
                return Err("The url cannot be kept in history.".into());
            }
            Ok(Call::HistoryAdd {
                url: url.to_string(),
                title: arg(0)
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        }
        ("history", "deleteUrl") => Ok(Call::HistoryDeleteUrl {
            url: arg(0)
                .get("url")
                .and_then(Value::as_str)
                .ok_or("The url is needed.")?
                .to_string(),
        }),
        ("history", "deleteRange") => {
            let time = |key: &str| {
                arg(0)
                    .get(key)
                    .and_then(Value::as_f64)
                    .ok_or(format!("The {key} is needed."))
            };
            Ok(Call::HistoryDeleteRange {
                start_ms: time("startTime")? as i64,
                end_ms: time("endTime")? as i64,
            })
        }
        ("history", "deleteAll") => Ok(Call::HistoryDeleteAll),
        ("bookmarks", "create") => {
            let details = arg(0);
            let title = details
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let url = details
                .get("url")
                .and_then(Value::as_str)
                .map(str::to_string);
            Ok(Call::BookmarksCreate {
                parent: match details.get("parentId") {
                    None | Some(Value::Null) => None,
                    Some(parent) => Some(id_of(parent).ok_or("An id is a number as text.")?),
                },
                index: details.get("index").and_then(Value::as_i64),
                title,
                url,
            })
        }
        ("bookmarks", "update") => {
            let changes = arg(1);
            Ok(Call::BookmarksUpdate {
                id: id_of(arg(0)).ok_or("An id is a number as text.")?,
                title: changes
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                url: changes
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        }
        ("bookmarks", "move") => {
            let to = arg(1);
            Ok(Call::BookmarksMove {
                id: id_of(arg(0)).ok_or("An id is a number as text.")?,
                parent: match to.get("parentId") {
                    None | Some(Value::Null) => None,
                    Some(parent) => Some(id_of(parent).ok_or("An id is a number as text.")?),
                },
                index: to.get("index").and_then(Value::as_i64),
            })
        }
        ("bookmarks", "remove" | "removeTree") => Ok(Call::BookmarksRemove {
            id: id_of(arg(0)).ok_or("An id is a number as text.")?,
            tree: method == "removeTree",
        }),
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
pub fn answer(conn: &mut Connection, call: &Call) -> std::result::Result<Value, String> {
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
        Call::HistoryAdd { url, title } => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as i64);
            crate::history::record_visit(conn, url, title, now, crate::history::Transition::Link)
                .map_err(|error| error.to_string())?;
            Value::Null
        }
        Call::HistoryDeleteUrl { url } => {
            if let Some(found) =
                crate::history::find_url(conn, url).map_err(|error| error.to_string())?
            {
                crate::history::delete_url(conn, found.id).map_err(|error| error.to_string())?;
            }
            Value::Null
        }
        Call::HistoryDeleteRange { start_ms, end_ms } => {
            crate::history::delete_range(conn, *start_ms, *end_ms)
                .map_err(|error| error.to_string())?;
            Value::Null
        }
        Call::HistoryDeleteAll => {
            crate::history::clear(conn).map_err(|error| error.to_string())?;
            Value::Null
        }
        Call::BookmarksCreate {
            parent,
            index,
            title,
            url,
        } => {
            let words = |error: crate::bookmarks::BookmarkError| error.to_string();
            let id = crate::bookmarks::add(
                conn,
                parent.unwrap_or(crate::bookmarks::OTHER_ID),
                title,
                url.as_deref(),
                *index,
            )
            .map_err(words)?;
            node(&crate::bookmarks::get(conn, id).map_err(words)?)
        }
        Call::BookmarksUpdate { id, title, url } => {
            let words = |error: crate::bookmarks::BookmarkError| error.to_string();
            crate::bookmarks::update(conn, *id, title.as_deref(), url.as_deref()).map_err(words)?;
            node(&crate::bookmarks::get(conn, *id).map_err(words)?)
        }
        Call::BookmarksMove { id, parent, index } => {
            let words = |error: crate::bookmarks::BookmarkError| error.to_string();
            let parent = match parent {
                Some(parent) => *parent,
                None => crate::bookmarks::get(conn, *id)
                    .map_err(words)?
                    .parent_id
                    .ok_or("The root folders cannot be changed.")?,
            };
            crate::bookmarks::move_to(conn, *id, parent, *index).map_err(words)?;
            node(&crate::bookmarks::get(conn, *id).map_err(words)?)
        }
        Call::BookmarksRemove { id, tree } => {
            let words = |error: crate::bookmarks::BookmarkError| error.to_string();
            if !tree
                && !crate::bookmarks::children(conn, *id)
                    .map_err(words)?
                    .is_empty()
            {
                return Err(
                    "Can't remove non-empty folder (use recursive removal instead).".into(),
                );
            }
            crate::bookmarks::remove(conn, *id).map_err(words)?;
            Value::Null
        }
        Call::BookmarksSearch { query, url, title } => {
            // Without words, the address (when given) is what is looked for.
            let found = match (query.trim().is_empty(), url) {
                (true, Some(url)) => crate::bookmarks::find_by_url(conn, url),
                _ => crate::bookmarks::search(conn, query, MOST),
            }
            .map_err(|error| error.to_string())?;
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
        for (namespace, method) in [("history", "onVisited"), ("bookmarks", "import")] {
            assert!(parse(namespace, method, &[Value::Null])
                .unwrap_err()
                .contains("not supported"));
        }
    }

    #[test]
    fn history_and_bookmarks_are_answered_in_chrome_s_shape() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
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
            &mut conn,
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
            &mut conn,
            &Call::HistorySearch {
                text: "SHOP".into(),
                start_ms: Some(4000.0),
                end_ms: None,
                max: 10,
            },
        )
        .unwrap();
        assert_eq!(shop.as_array().unwrap().len(), 1);
        assert!(answer(&mut conn, &Call::TopSites).unwrap().is_array());
        assert_eq!(parse("topSites", "get", &[]), Ok(Call::TopSites));
        let tree = answer(&mut conn, &Call::BookmarksTree).unwrap();
        assert_eq!(tree[0]["id"], "0");
        assert!(tree[0]["children"]
            .as_array()
            .is_some_and(|roots| !roots.is_empty()));
        let first = tree[0]["children"][0]["id"].as_str().unwrap().to_string();
        let kids = answer(&mut conn, &Call::BookmarksChildren(first.parse().unwrap())).unwrap();
        assert!(kids.is_array());
        assert!(answer(&mut conn, &Call::BookmarksGet(vec![987_654])).is_err());
    }

    #[test]
    fn history_and_bookmarks_are_changed_and_a_wrong_change_is_refused() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let call = |method: &str, args: Value| {
            parse(
                if method.starts_with("bm.") {
                    "bookmarks"
                } else {
                    "history"
                },
                method.trim_start_matches("bm."),
                &[args],
            )
            .unwrap()
        };
        // History: a page added, found, deleted by address, then by range.
        let add = call(
            "addUrl",
            json!({"url": "https://a.example/x", "title": "A"}),
        );
        answer(&mut conn, &add).unwrap();
        let search = Call::HistorySearch {
            text: "a.example".into(),
            start_ms: None,
            end_ms: None,
            max: 10,
        };
        assert_eq!(
            answer(&mut conn, &search)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        answer(
            &mut conn,
            &call("deleteUrl", json!({"url": "https://a.example/x"})),
        )
        .unwrap();
        assert!(answer(&mut conn, &search)
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        answer(&mut conn, &add).unwrap();
        answer(
            &mut conn,
            &call("deleteRange", json!({"startTime": 0, "endTime": 1.0e15})),
        )
        .unwrap();
        assert!(answer(&mut conn, &search)
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        answer(&mut conn, &add).unwrap();
        answer(&mut conn, &Call::HistoryDeleteAll).unwrap();
        assert!(answer(&mut conn, &search)
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        assert!(parse("history", "addUrl", &[json!({"url": "javascript:1"})]).is_err());
        // Bookmarks: a folder, a bookmark in it, renamed, moved out, removed.
        let folder = answer(&mut conn, &call("bm.create", json!({"title": "F"}))).unwrap();
        assert_eq!(folder["parentId"], "2");
        assert!(folder.get("url").is_none());
        let made = answer(
            &mut conn,
            &call(
                "bm.create",
                json!({"parentId": folder["id"], "title": "B", "url": "https://b.example/"}),
            ),
        )
        .unwrap();
        assert_eq!(made["url"], "https://b.example/");
        assert_eq!(made["parentId"], folder["id"]);
        // Searched by its address alone, as Chrome allows.
        let by_url = parse(
            "bookmarks",
            "search",
            &[json!({"url": "https://b.example/"})],
        )
        .unwrap();
        assert_eq!(
            answer(&mut conn, &by_url)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let renamed = answer(
            &mut conn,
            &parse(
                "bookmarks",
                "update",
                &[made["id"].clone(), json!({"title": "B2"})],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(renamed["title"], "B2");
        assert_eq!(renamed["url"], "https://b.example/");
        let moved = answer(
            &mut conn,
            &parse(
                "bookmarks",
                "move",
                &[made["id"].clone(), json!({"parentId": "1"})],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(moved["parentId"], "1");
        // A folder with something in it is removed by removeTree only; the
        // roots and a script address are refused.
        let inner = answer(
            &mut conn,
            &call(
                "bm.create",
                json!({"parentId": folder["id"], "title": "C", "url": "https://c.example/"}),
            ),
        )
        .unwrap();
        let remove = parse("bookmarks", "remove", &[folder["id"].clone()]).unwrap();
        assert!(answer(&mut conn, &remove)
            .unwrap_err()
            .contains("non-empty"));
        let tree = parse("bookmarks", "removeTree", &[folder["id"].clone()]).unwrap();
        assert!(tree.changes_bookmarks());
        answer(&mut conn, &tree).unwrap();
        assert!(answer(
            &mut conn,
            &Call::BookmarksGet(vec![inner["id"].as_str().unwrap().parse().unwrap()])
        )
        .is_err());
        assert!(answer(
            &mut conn,
            &parse("bookmarks", "remove", &[json!("1")]).unwrap()
        )
        .is_err());
        assert!(answer(
            &mut conn,
            &call(
                "bm.create",
                json!({"title": "x", "url": "javascript:alert(1)"})
            )
        )
        .is_err());
    }
}
