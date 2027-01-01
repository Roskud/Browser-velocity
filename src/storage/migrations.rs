//! Schema migrations.
//!
//! Each database carries its schema version in `PRAGMA user_version`.
//! Migrations are append-only: never edit a released migration, add a new one.
//! Every migration runs inside its own transaction, so a failed upgrade leaves
//! the database at the last fully applied version.
//!
//! Each migration's transaction opens `IMMEDIATE` and re-reads the version
//! after that, not before: `global.db` (unlike a profile's own database) is
//! not behind the single-instance lock, so two processes - two profiles,
//! say, launched at nearly the same moment, both finding it not yet
//! migrated - can both reach [`migrate`] for it together. A plain `BEGIN
//! DEFERRED` (what [`Connection::transaction`] opens) only takes the write
//! lock at the first write, after the version was already read; the second
//! process's write would then wait behind the first's commit (the
//! `busy_timeout` every connection is opened with, see `configure` in
//! [`super`]) but still try to apply the very migration the first one just
//! did, failing on its own `CREATE TABLE`. Opening `IMMEDIATE` takes that
//! lock - and so its turn - before either process has read anything, so the
//! one that waits reads the version the other left behind, not a stale one.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, TransactionBehavior};

use super::{Error, Result};

/// One schema step. `version` values must be contiguous and start at 1.
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// A database kind: its identity (`PRAGMA application_id`) and its migrations.
/// The identity stops one kind of database from being opened as another.
pub struct Schema {
    pub name: &'static str,
    pub application_id: i32,
    pub migrations: &'static [Migration],
}

/// Whether `migrations`' versions are contiguous and start at 1. A `const
/// fn` so each schema's own migrations array (below) can be checked at
/// compile time, not only when `migrate` happens to run against it.
const fn migrations_are_contiguous_from_one(migrations: &[Migration]) -> bool {
    let mut i = 0;
    while i < migrations.len() {
        if migrations[i].version as usize != i + 1 {
            return false;
        }
        i += 1;
    }
    true
}

/// Per-profile database (`profiles/<id>/velocity.db`).
pub const PROFILE_SCHEMA: Schema = Schema {
    name: "profile",
    application_id: 0x5645_4C50, // "VELP"
    migrations: PROFILE_MIGRATIONS,
};

/// Installation-wide database (`global.db`).
pub const GLOBAL_SCHEMA: Schema = Schema {
    name: "global",
    application_id: 0x5645_4C47, // "VELG"
    migrations: GLOBAL_MIGRATIONS,
};

/// Schema of the per-profile database (`profiles/<id>/velocity.db`).
pub const PROFILE_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial profile schema",
        sql: r#"
CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE history_urls (
    id          INTEGER PRIMARY KEY,
    url         TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL DEFAULT '',
    host        TEXT NOT NULL DEFAULT '',
    -- Unicode-lowercased "url title", so substring search is case-insensitive
    -- for every script (SQLite's LIKE only folds ASCII).
    search_text TEXT NOT NULL DEFAULT '',
    visit_count INTEGER NOT NULL DEFAULT 0,
    typed_count INTEGER NOT NULL DEFAULT 0,
    last_visit  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX history_urls_last_visit ON history_urls(last_visit DESC);
CREATE INDEX history_urls_host ON history_urls(host);

CREATE TABLE history_visits (
    id         INTEGER PRIMARY KEY,
    url_id     INTEGER NOT NULL REFERENCES history_urls(id) ON DELETE CASCADE,
    visit_time INTEGER NOT NULL,
    transition INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX history_visits_time ON history_visits(visit_time DESC);
CREATE INDEX history_visits_url ON history_visits(url_id);

CREATE TABLE bookmarks (
    id         INTEGER PRIMARY KEY,
    parent_id  INTEGER REFERENCES bookmarks(id) ON DELETE CASCADE,
    position   INTEGER NOT NULL DEFAULT 0,
    is_folder  INTEGER NOT NULL DEFAULT 0,
    title      TEXT NOT NULL DEFAULT '',
    url        TEXT,
    search_text TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX bookmarks_parent ON bookmarks(parent_id, position);
CREATE INDEX bookmarks_url ON bookmarks(url);
INSERT INTO bookmarks (id, parent_id, position, is_folder, title, created_at)
    VALUES (1, NULL, 0, 1, 'Bookmarks bar', 0), (2, NULL, 1, 1, 'Other bookmarks', 0);

CREATE TABLE downloads (
    id             INTEGER PRIMARY KEY,
    url            TEXT NOT NULL,
    path           TEXT NOT NULL,
    mime           TEXT NOT NULL DEFAULT '',
    total_bytes    INTEGER NOT NULL DEFAULT -1,
    received_bytes INTEGER NOT NULL DEFAULT 0,
    state          TEXT NOT NULL,
    danger         TEXT NOT NULL DEFAULT 'safe',
    error          TEXT,
    started_at     INTEGER NOT NULL,
    ended_at       INTEGER
);
CREATE INDEX downloads_started ON downloads(started_at DESC);

CREATE TABLE sessions (
    kind       TEXT PRIMARY KEY,
    data       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE closed_tabs (
    id        INTEGER PRIMARY KEY,
    data      TEXT NOT NULL,
    closed_at INTEGER NOT NULL
);

CREATE TABLE proxies (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    scheme     TEXT NOT NULL,
    host       TEXT NOT NULL,
    port       INTEGER NOT NULL,
    username   TEXT,
    -- Password protected by the OS vault (DPAPI on Windows). Never plaintext.
    secret     BLOB,
    group_name TEXT NOT NULL DEFAULT '',
    favorite   INTEGER NOT NULL DEFAULT 0,
    notes      TEXT NOT NULL DEFAULT '',
    position   INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_check TEXT
);
CREATE INDEX proxies_group ON proxies(group_name, position);

CREATE TABLE proxy_checks (
    id         INTEGER PRIMARY KEY,
    proxy_id   INTEGER NOT NULL REFERENCES proxies(id) ON DELETE CASCADE,
    checked_at INTEGER NOT NULL,
    data       TEXT NOT NULL
);
CREATE INDEX proxy_checks_proxy ON proxy_checks(proxy_id, checked_at DESC);

CREATE TABLE proxy_rules (
    id       INTEGER PRIMARY KEY,
    position INTEGER NOT NULL DEFAULT 0,
    pattern  TEXT NOT NULL,
    action   TEXT NOT NULL,
    proxy_id INTEGER REFERENCES proxies(id) ON DELETE CASCADE,
    enabled  INTEGER NOT NULL DEFAULT 1,
    note     TEXT NOT NULL DEFAULT ''
);
CREATE INDEX proxy_rules_position ON proxy_rules(position);

CREATE TABLE site_permissions (
    origin     TEXT NOT NULL,
    kind       TEXT NOT NULL,
    decision   TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (origin, kind)
) WITHOUT ROWID;

CREATE TABLE site_settings (
    host  TEXT NOT NULL,
    key   TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (host, key)
) WITHOUT ROWID;

CREATE TABLE favicons (
    host       TEXT PRIMARY KEY,
    data       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE filter_lists (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    url        TEXT NOT NULL UNIQUE,
    enabled    INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER,
    rule_count INTEGER NOT NULL DEFAULT 0,
    license    TEXT NOT NULL DEFAULT ''
);
"#,
    },
    Migration {
        version: 2,
        name: "proxy ids are never reused",
        // A proxy's id names the separate cookie store of the tabs bound to
        // it. SQLite hands the highest rowid out again once its row is
        // deleted, which would give a new proxy the cookies of a deleted
        // one. From here on every id is explicit and higher than any id
        // ever used; inserts that do not follow the rule are refused.
        sql: r#"
CREATE TABLE proxy_ids (
    one  INTEGER PRIMARY KEY CHECK (one = 1),
    last INTEGER NOT NULL
);
INSERT INTO proxy_ids (one, last) VALUES (1, COALESCE((SELECT MAX(id) FROM proxies), 0));

CREATE TRIGGER proxies_ids_are_fresh BEFORE INSERT ON proxies
WHEN NEW.id IS NULL OR NEW.id <= (SELECT last FROM proxy_ids)
BEGIN
    SELECT RAISE(ABORT, 'proxy ids are never reused');
END;

CREATE TRIGGER proxies_remember_id AFTER INSERT ON proxies
BEGIN
    UPDATE proxy_ids SET last = NEW.id WHERE NEW.id > last;
END;
"#,
    },
    Migration {
        version: 3,
        name: "downloads started in a private window are marked",
        // A file downloaded in a private window stays on disk - the user
        // asked for it - but the record of it does not outlive the private
        // windows: it is removed when the last of them closes, and at the
        // next start in case the browser did not get to that.
        sql: r#"
ALTER TABLE downloads ADD COLUMN private INTEGER NOT NULL DEFAULT 0;
"#,
    },
    Migration {
        version: 4,
        name: "installed extensions",
        // What the user agreed to when an extension was installed is kept
        // with it (`assessment`), so that the list can say what each one may
        // do without reading its files again. The files are in
        // `extensions/<id>/<directory>` of the profile.
        sql: r#"
CREATE TABLE extensions (
    id               TEXT PRIMARY KEY,
    name             TEXT NOT NULL,
    version          TEXT NOT NULL,
    description      TEXT NOT NULL DEFAULT '',
    enabled          INTEGER NOT NULL DEFAULT 1,
    directory        TEXT NOT NULL,
    origin           TEXT NOT NULL,
    source           TEXT NOT NULL DEFAULT '',
    verified         INTEGER NOT NULL DEFAULT 0,
    manifest_version INTEGER NOT NULL,
    assessment       TEXT NOT NULL,
    options_page     TEXT,
    popup_page       TEXT,
    icon             TEXT,
    installed_at     INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 5,
        name: "extensions pinned to the toolbar",
        // Installed extensions are shown on the toolbar unless the user
        // unpins them - those installed before there was a toolbar for them
        // too, so that nobody has to look for them.
        sql: r#"
ALTER TABLE extensions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 1;
"#,
    },
    Migration {
        version: 6,
        name: "ё is searched as е",
        // History and bookmarks are searched in a text kept folded for it
        // (`history::fold`), which now also reads "ё" as "е"; what was kept
        // before is folded the same way.
        sql: r#"
UPDATE history_urls SET search_text = replace(search_text, 'ё', 'е') WHERE instr(search_text, 'ё') > 0;
UPDATE bookmarks SET search_text = replace(search_text, 'ё', 'е') WHERE instr(search_text, 'ё') > 0;
"#,
    },
    Migration {
        version: 7,
        name: "saved passwords",
        // Passwords imported from a browser's export. The site is kept as
        // scheme://host[:port]; the password only as the OS vault returned
        // it (DPAPI on Windows), never in plaintext.
        sql: r#"
CREATE TABLE saved_passwords (
    id         INTEGER PRIMARY KEY,
    site       TEXT NOT NULL,
    username   TEXT NOT NULL,
    -- Password protected by the OS vault. Never plaintext.
    secret     BLOB NOT NULL,
    created_ms INTEGER NOT NULL,
    UNIQUE (site, username)
);
"#,
    },
    Migration {
        version: 8,
        name: "hidden new-tab sites",
        // Removing a tile from the New Tab page hides only that host on the
        // New Tab page; it must never delete browsing history for the site.
        sql: r#"
CREATE TABLE newtab_hidden_sites (
    host TEXT PRIMARY KEY
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 9,
        name: "history ranked for the address bar and the new tab page",
        // The address bar looks through the most visited pages first
        // (`history::suggest`), in this order; the new tab page adds up
        // the visits of each site, which this index holds without the
        // table itself being read.
        sql: r#"
CREATE INDEX history_urls_rank ON history_urls((visit_count + typed_count * 2) DESC, last_visit DESC);
CREATE INDEX history_urls_site_rank ON history_urls(host, visit_count, typed_count, last_visit);
DROP INDEX history_urls_host;
"#,
    },
    Migration {
        version: 10,
        name: "manual new-tab sites and independent rule-proxy storage",
        // 1. Rules keep their own rows even if a referenced proxy is removed
        //    (ON DELETE SET NULL instead of ON DELETE CASCADE); disabled rules
        //    stay visible so the user can reassign or inspect them.
        // 2. Manual New Tab shortcuts live in `newtab_sites`, separate from
        //    browsing history so clearing history never touches them.
        sql: r#"
CREATE TABLE proxy_rules_v10 (
    id       INTEGER PRIMARY KEY,
    position INTEGER NOT NULL DEFAULT 0,
    pattern  TEXT NOT NULL,
    action   TEXT NOT NULL,
    proxy_id INTEGER REFERENCES proxies(id) ON DELETE SET NULL,
    enabled  INTEGER NOT NULL DEFAULT 1,
    note     TEXT NOT NULL DEFAULT ''
);
INSERT INTO proxy_rules_v10 (id, position, pattern, action, proxy_id, enabled, note)
SELECT id, position, pattern, action, proxy_id, enabled, note FROM proxy_rules;
DROP TABLE proxy_rules;
ALTER TABLE proxy_rules_v10 RENAME TO proxy_rules;
CREATE INDEX proxy_rules_position ON proxy_rules(position);

CREATE TABLE newtab_sites (
    id         INTEGER PRIMARY KEY,
    title      TEXT NOT NULL,
    url        TEXT NOT NULL,
    host       TEXT NOT NULL DEFAULT '',
    position   INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX newtab_sites_position ON newtab_sites(position, id);
"#,
    },
    Migration {
        version: 11,
        name: "proxies the user can switch off without deleting them",
        // A proxy switched off by the user stays in the list, with its
        // check history and the rules that name it; it only takes no
        // traffic until it is switched on again. That is a state of its
        // own, apart from "deleted" (no row), "temporarily down" (the
        // router's health, never stored) and "failed its check" (the
        // stored `last_check`).
        sql: r#"
ALTER TABLE proxies ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1;
"#,
    },
    Migration {
        version: 12,
        name: "VPN subscriptions that update themselves",
        // A subscription address is kept so that its keys can be fetched
        // again - when the browser starts and as often as the panel asks -
        // and updated in place: the same profiles, rules and favourites.
        // The address carries the access token, so it is stored only as
        // the OS vault returned it, like a proxy password. What the panel
        // last said about traffic and expiry is kept to be shown. Keys the
        // user deleted are remembered per subscription and not brought
        // back; keys the panel no longer lists are marked, never deleted
        // quietly.
        sql: r#"
CREATE TABLE proxy_subscriptions (
    id             INTEGER PRIMARY KEY,
    secret         BLOB NOT NULL,
    title          TEXT NOT NULL DEFAULT '',
    host           TEXT NOT NULL DEFAULT '',
    group_name     TEXT NOT NULL DEFAULT '',
    device         INTEGER NOT NULL DEFAULT 0,
    trusted        TEXT,
    allow_insecure INTEGER NOT NULL DEFAULT 0,
    auto_update    INTEGER NOT NULL DEFAULT 1,
    interval_hours INTEGER NOT NULL DEFAULT 1,
    upload         INTEGER,
    download       INTEGER,
    total          INTEGER,
    expire         INTEGER,
    updated_at     INTEGER,
    attempted_at   INTEGER,
    last_error     TEXT,
    created_at     INTEGER NOT NULL
);
ALTER TABLE proxies ADD COLUMN subscription_id INTEGER REFERENCES proxy_subscriptions(id) ON DELETE SET NULL;
ALTER TABLE proxies ADD COLUMN subscription_missing INTEGER NOT NULL DEFAULT 0;
CREATE INDEX proxies_subscription ON proxies(subscription_id);
CREATE TABLE proxy_subscription_dropped (
    subscription_id INTEGER NOT NULL REFERENCES proxy_subscriptions(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL,
    host            TEXT NOT NULL,
    port            INTEGER NOT NULL,
    PRIMARY KEY (subscription_id, kind, host, port)
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 13,
        name: "the network context a download was made in",
        // A download made in a tab bound to its own proxy is started again
        // ("Retry") in a tab of that same context - through that proxy -
        // and not by the default route; recorded downloads from before
        // this were made in the default context.
        sql: r#"
ALTER TABLE downloads ADD COLUMN context TEXT NOT NULL DEFAULT 'default';
"#,
    },
    Migration {
        version: 14,
        name: "the sites an extension may run on",
        // NULL: every site its manifest asks for; otherwise a JSON list of
        // the hosts the user chose.
        sql: r#"
ALTER TABLE extensions ADD COLUMN sites TEXT;
"#,
    },
    Migration {
        version: 15,
        name: "notes",
        // Text the user kept from pages ("To notes" of a selection), with
        // the page it came from.
        sql: r#"
CREATE TABLE notes (
    id         INTEGER PRIMARY KEY,
    text       TEXT NOT NULL,
    url        TEXT NOT NULL DEFAULT '',
    title      TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX notes_created ON notes (created_at DESC);
"#,
    },
    Migration {
        version: 16,
        name: "indexes for downloads and saved_passwords hot queries",
        // downloads::list runs on every progress update filtered by `private`
        // and ordered by (started_at DESC, id DESC); active_count and cleanup
        // filter by `state`; passwords::store::list/for_sites order by
        // (site, username COLLATE NOCASE, id).
        sql: r#"
CREATE INDEX downloads_private_started ON downloads(private, started_at DESC, id DESC);
CREATE INDEX downloads_state ON downloads(state);
CREATE INDEX saved_passwords_site ON saved_passwords(site, username COLLATE NOCASE, id);
"#,
    },
    Migration {
        version: 17,
        name: "never reuse site rule IDs after a confirmed deletion",
        sql: r#"
CREATE TABLE proxy_rules_v17 (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    position INTEGER NOT NULL DEFAULT 0,
    pattern  TEXT NOT NULL,
    action   TEXT NOT NULL,
    proxy_id INTEGER REFERENCES proxies(id) ON DELETE SET NULL,
    enabled  INTEGER NOT NULL DEFAULT 1,
    note     TEXT NOT NULL DEFAULT ''
);
INSERT INTO proxy_rules_v17 (id, position, pattern, action, proxy_id, enabled, note)
SELECT id, position, pattern, action, proxy_id, enabled, note FROM proxy_rules;
DROP TABLE proxy_rules;
ALTER TABLE proxy_rules_v17 RENAME TO proxy_rules;
CREATE INDEX proxy_rules_position ON proxy_rules(position);
"#,
    },
    Migration {
        version: 18,
        name: "provider-declared subscription pools and their local proxy IDs",
        sql: r#"
CREATE TABLE proxy_subscription_pools (
    subscription_id INTEGER NOT NULL REFERENCES proxy_subscriptions(id) ON DELETE CASCADE,
    pool_key TEXT NOT NULL,
    label TEXT NOT NULL,
    PRIMARY KEY (subscription_id, pool_key)
);
CREATE TABLE proxy_subscription_pool_members (
    subscription_id INTEGER NOT NULL,
    pool_key TEXT NOT NULL,
    proxy_id INTEGER NOT NULL REFERENCES proxies(id) ON DELETE CASCADE,
    PRIMARY KEY (subscription_id, pool_key, proxy_id),
    FOREIGN KEY (subscription_id, pool_key) REFERENCES proxy_subscription_pools(subscription_id, pool_key) ON DELETE CASCADE
);
CREATE INDEX proxy_subscription_pool_members_proxy ON proxy_subscription_pool_members(proxy_id);
"#,
    },
    Migration {
        version: 19,
        name: "site rules can target a subscription pool",
        sql: r#"
ALTER TABLE proxy_rules ADD COLUMN proxy_pool_subscription_id INTEGER
    REFERENCES proxy_subscriptions(id) ON DELETE SET NULL;
ALTER TABLE proxy_rules ADD COLUMN proxy_pool_code TEXT
    CHECK(proxy_pool_code IS NULL OR (proxy_id IS NULL AND action = 'proxy'));
CREATE INDEX proxy_rules_pool_source ON proxy_rules(proxy_pool_subscription_id)
    WHERE proxy_pool_subscription_id IS NOT NULL;

-- A stale picker must never select a newly created subscription that reused
-- a deleted ID. Allocate above the high-water mark without rebuilding any FK.
CREATE TABLE proxy_subscription_id_seq (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    highest INTEGER NOT NULL
);
INSERT INTO proxy_subscription_id_seq
    SELECT 1, COALESCE(MAX(id), 0) FROM proxy_subscriptions;
CREATE TRIGGER proxy_subscription_advances_id_seq AFTER INSERT ON proxy_subscriptions
BEGIN
    UPDATE proxy_subscription_id_seq SET highest = MAX(highest, NEW.id) WHERE singleton = 1;
END;
"#,
    },
    Migration {
        version: 20,
        name: "optional VLESS countries for transferred subscriptions",
        sql: "ALTER TABLE proxy_subscriptions ADD COLUMN vless_countries TEXT;",
    },
    Migration {
        version: 21,
        name: "never reuse download IDs after clearing finished downloads",
        // Downloads are referenced across UI views and async file-size
        // updates by ID. Track the high-water mark so clearing all finished
        // rows never hands an old ID to a new download.
        sql: r#"
CREATE TABLE download_id_seq (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    highest   INTEGER NOT NULL
);
INSERT INTO download_id_seq (singleton, highest)
    SELECT 1, COALESCE(MAX(id), 0) FROM downloads;
CREATE TRIGGER downloads_advances_id_seq AFTER INSERT ON downloads
BEGIN
    UPDATE download_id_seq SET highest = MAX(highest, NEW.id) WHERE singleton = 1;
END;
"#,
    },
    Migration {
        version: 22,
        name: "indexes for favicons, bookmarks, and history visit paging",
        // 1. startup_favicons orders by (updated_at DESC, host) LIMIT 400;
        //    without this index SQLite scans every base64 icon blob page.
        // 2. bookmarks::count and bookmarks::search filter is_folder = 0 and
        //    sort by created_at DESC; this partial index serves count as a
        //    covering scan and avoids temp B-tree sorting on common searches.
        // 3. history::query_visits pages by (visit_time DESC, id DESC); adding
        //    id DESC eliminates the temp B-tree for same-millisecond ties
        //    while keeping range deletes as covering index seeks.
        sql: r#"
CREATE INDEX favicons_updated ON favicons(updated_at DESC, host);
CREATE INDEX bookmarks_items_created ON bookmarks(created_at DESC) WHERE is_folder = 0;
DROP INDEX history_visits_time;
CREATE INDEX history_visits_time ON history_visits(visit_time DESC, id DESC);
"#,
    },
];

/// Schema of the installation-wide database (`global.db`).
pub const GLOBAL_MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "initial global schema",
    sql: r#"
CREATE TABLE profiles (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    color      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used  INTEGER NOT NULL DEFAULT 0,
    position   INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE global_settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE launches (
    id         INTEGER PRIMARY KEY,
    started_at INTEGER NOT NULL,
    version    TEXT NOT NULL,
    profile    TEXT NOT NULL DEFAULT '',
    data       TEXT NOT NULL
);
CREATE INDEX launches_started ON launches(started_at DESC);
"#,
}];

// Caught here, at compile time, rather than only each time `migrate` happens
// to run against one of these - which is every test and every real
// start-up, but a `debug_assert!` inside `migrate` itself still compiled to
// nothing in release regardless, and this project's own [profile.release]
// does not turn `debug-assertions` on.
const _: () = assert!(
    migrations_are_contiguous_from_one(PROFILE_MIGRATIONS),
    "PROFILE_MIGRATIONS: migration versions must be contiguous and start at 1"
);
const _: () = assert!(
    migrations_are_contiguous_from_one(GLOBAL_MIGRATIONS),
    "GLOBAL_MIGRATIONS: migration versions must be contiguous and start at 1"
);

/// Current schema version of a connection.
pub fn schema_version(conn: &Connection) -> Result<u32> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(version.max(0) as u32)
}

/// Writes a consistent snapshot of `conn` to `<db_path>.bak-v<version>` via
/// `VACUUM INTO` (using a temp file + rename). Skips if the target backup
/// already exists.
pub fn create_pre_migration_backup(
    conn: &Connection,
    db_path: &Path,
    from_version: u32,
) -> Result<PathBuf> {
    let mut backup_name = db_path.as_os_str().to_os_string();
    backup_name.push(format!(".bak-v{from_version}"));
    let backup = PathBuf::from(backup_name);
    let already_saved = || match backup.symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.len() != 0 => Ok(true),
        Ok(_) => Err(std::io::Error::other("invalid pre-migration backup file")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    };
    if already_saved()? {
        return Ok(backup);
    }
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp_name = backup.as_os_str().to_os_string();
    tmp_name.push(format!(".{}-{seq}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    // Reserve our own empty file. VACUUM INTO accepts an empty target.
    // Never truncate or remove another process's scratch file on failure.
    std::fs::File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        let path = tmp
            .to_str()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        conn.execute("VACUUM INTO ?1", [path])?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)?
            .sync_all()?;
        if already_saved()? {
            return Ok(());
        }
        if let Err(err) = std::fs::rename(&tmp, &backup) {
            if !already_saved()? {
                return Err(err.into());
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&tmp);
    result?;
    Ok(backup)
}

/// Brings `conn` up to the newest version of `schema`.
///
/// Returns the number of migrations that were applied. A database written by
/// a newer build (higher `user_version`) is refused instead of being opened
/// with a schema this build does not understand, and so is a database of a
/// different kind.
pub fn migrate(conn: &mut Connection, schema: &Schema) -> Result<u32> {
    migrate_with_backup(conn, schema, None)
}

/// Same as [`migrate`], but when `db_path` is provided and an existing
/// non-empty database (`user_version > 0`) has pending migrations, takes a
/// `<db_path>.bak-v<old>` snapshot before applying them.
pub fn migrate_with_backup(
    conn: &mut Connection,
    schema: &Schema,
    db_path: Option<&Path>,
) -> Result<u32> {
    let migrations = schema.migrations;
    // Not a debug_assert!: this project's release build does not turn
    // debug-assertions on, so that would never run in the binary users
    // get. The two schemas above are already checked at compile time; this
    // is the net for any schema a future caller passes without one.
    assert!(
        migrations_are_contiguous_from_one(migrations),
        "{}: migration versions must be contiguous and start at 1",
        schema.name
    );
    let latest = migrations.last().map(|m| m.version).unwrap_or(0);
    // Read and claim `application_id` / `user_version` inside `BEGIN IMMEDIATE`
    // so two processes opening a brand-new `global.db` serialize before
    // checking or writing the header.
    let current = {
        let claim = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = schema_version(&claim)?;
        let application_id: i32 = claim.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        if application_id == 0 && current == 0 {
            // Fresh file: claim it. PRAGMA does not accept bound parameters;
            // the value is a compile-time constant.
            claim.execute_batch(&format!(
                "PRAGMA application_id = {}",
                schema.application_id
            ))?;
        } else if application_id != schema.application_id {
            return Err(Error::WrongDatabase {
                expected: schema.name,
            });
        }
        if current > latest {
            return Err(Error::SchemaTooNew {
                found: current,
                supported: latest,
            });
        }
        claim.commit()?;
        current
    };
    if current > 0 && current < latest {
        if let Some(path) = db_path {
            // A failed backup is not evidence that the source DB is corrupt.
            // Retain lock errors for the bounded open retry, but never run a
            // schema upgrade after a failed write or sync.
            let backup = create_pre_migration_backup(conn, path, current).map_err(|err| {
                if super::is_database_busy(&err) || super::is_corruption_error(&err) {
                    err
                } else {
                    Error::Io(std::io::Error::other(format!(
                        "pre-migration backup failed: {err}"
                    )))
                }
            })?;
            tracing::info!(from = current, to = latest, backup = %backup.display(),
                "pre-migration database backup available");
        }
    }
    let mut applied = 0;
    for migration in migrations.iter().filter(|m| m.version > current) {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Read again now that this holds the write lock: a concurrent
        // process reading `current` at the same moment as this one may have
        // taken that lock first and already applied this migration (see the
        // module doc comment).
        if migration.version <= schema_version(&tx)? {
            tx.commit()?;
            continue;
        }
        tx.execute_batch(migration.sql)
            .map_err(|source| Error::Migration {
                version: migration.version,
                name: migration.name,
                source,
            })?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", migration.version))?;
        tx.commit()?;
        applied += 1;
        tracing::info!(
            version = migration.version,
            name = migration.name,
            "applied database migration"
        );
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_contiguous_from_one_checks_what_it_says() {
        const fn m(version: u32) -> Migration {
            Migration {
                version,
                name: "x",
                sql: "",
            }
        }
        assert!(migrations_are_contiguous_from_one(&[]));
        assert!(migrations_are_contiguous_from_one(&[m(1)]));
        assert!(migrations_are_contiguous_from_one(&[m(1), m(2), m(3)]));
        assert!(!migrations_are_contiguous_from_one(&[m(2)]));
        assert!(!migrations_are_contiguous_from_one(&[m(1), m(3)]));
        assert!(!migrations_are_contiguous_from_one(&[m(2), m(1)]));
    }

    #[test]
    #[should_panic(expected = "migration versions must be contiguous and start at 1")]
    fn migrate_refuses_a_schema_whose_versions_are_not_contiguous() {
        const fn m(version: u32) -> Migration {
            Migration {
                version,
                name: "x",
                sql: "SELECT 1;",
            }
        }
        static BROKEN: &[Migration] = &[m(1), m(3)];
        let broken = Schema {
            name: "broken",
            application_id: 1,
            migrations: BROKEN,
        };
        let mut conn = Connection::open_in_memory().unwrap();
        // The point of this test: this must panic (a real assert!, not a
        // debug_assert! that release builds would compile away) rather
        // than silently run version 3's SQL against a database that never
        // had version 2 applied.
        let _ = migrate(&mut conn, &broken);
    }

    #[test]
    fn upgrade_from_18_preserves_existing_rule_and_subscription_ids() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        let old = Schema {
            migrations: &PROFILE_MIGRATIONS[..18],
            ..PROFILE_SCHEMA
        };
        migrate(&mut conn, &old).unwrap();
        conn.execute_batch(
            "INSERT INTO proxy_subscriptions(id, secret, created_at) VALUES(17, x'00', 1);
             INSERT INTO proxy_rules(id, position, pattern, action, enabled, note)
             VALUES(11, 12, 'safe.example', 'block', 1, 'keep');",
        )
        .unwrap();
        assert_eq!(migrate(&mut conn, &PROFILE_SCHEMA).unwrap(), 4);
        let filter: Option<String> = conn
            .query_row(
                "SELECT vless_countries FROM proxy_subscriptions WHERE id=17",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(filter, None);
        let rule = crate::proxy::store::list_rules(&conn)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            (rule.id, rule.position, rule.note.as_str()),
            (11, 12, "keep")
        );
        assert_eq!(rule.proxy_pool, None);
        let highest: i64 = conn
            .query_row("SELECT highest FROM proxy_subscription_id_seq", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(highest, 17);
    }

    #[test]
    fn fresh_database_reaches_latest_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        let applied = migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        assert_eq!(applied as usize, PROFILE_MIGRATIONS.len());
        assert_eq!(
            schema_version(&conn).unwrap(),
            PROFILE_MIGRATIONS.last().unwrap().version
        );
        // Root bookmark folders are seeded by the schema.
        let roots: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM bookmarks WHERE parent_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(roots, 2);
    }

    #[test]
    fn two_processes_opening_the_same_fresh_file_both_finish_fully_migrated() {
        // What `global.db` can see in practice (unlike a profile's own
        // database, which the single-instance lock keeps to one process at
        // a time): two processes - two profiles launched close enough
        // together - both reach `migrate` for the same not-yet-migrated
        // file. A barrier lines both threads up at `open_connection` itself,
        // not merely "at some point during the test", so this reliably
        // exercises the race rather than happening to miss it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    crate::storage::open_connection(&path, &GLOBAL_SCHEMA)
                })
            })
            .collect();
        for run in runs {
            run.join().unwrap().unwrap();
        }
        let conn = Connection::open(&path).unwrap();
        assert_eq!(
            schema_version(&conn).unwrap(),
            GLOBAL_MIGRATIONS.last().unwrap().version
        );
    }

    /// History and bookmarks kept before "ё" was searched as "е" are found
    /// by "е" too once migrated.
    #[test]
    fn kept_search_text_reads_yo_as_ye_after_the_upgrade() {
        let mut conn = Connection::open_in_memory().unwrap();
        let five = Schema {
            name: PROFILE_SCHEMA.name,
            application_id: PROFILE_SCHEMA.application_id,
            migrations: &PROFILE_MIGRATIONS[..5],
        };
        migrate(&mut conn, &five).unwrap();
        conn.execute(
            "INSERT INTO history_urls (url, title, search_text) VALUES ('https://a.example/', 'Ёжик', 'https://a.example/ ёжик')",
            [],
        )
        .unwrap();
        migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        let text: String = conn
            .query_row("SELECT search_text FROM history_urls", [], |row| row.get(0))
            .unwrap();
        assert_eq!(text, "https://a.example/ ежик");
    }

    /// A database created before proxy ids became explicit keeps its
    /// proxies, and the next id continues after the highest one in use.
    #[test]
    fn version_1_profile_database_upgrades() {
        let mut conn = Connection::open_in_memory().unwrap();
        let first_only = Schema {
            name: PROFILE_SCHEMA.name,
            application_id: PROFILE_SCHEMA.application_id,
            migrations: &PROFILE_MIGRATIONS[..1],
        };
        migrate(&mut conn, &first_only).unwrap();
        assert_eq!(schema_version(&conn).unwrap(), 1);
        for name in ["one", "two", "three"] {
            conn.execute(
                "INSERT INTO proxies (name, scheme, host, port, created_at, updated_at)
                 VALUES (?1, 'http', 'p.example', 8080, 0, 0)",
                [name],
            )
            .unwrap();
        }
        let applied = migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        assert_eq!(applied as usize, PROFILE_MIGRATIONS.len() - 1);
        let (count, last): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM proxies), (SELECT last FROM proxy_ids)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((count, last), (3, 3));
    }

    /// Extensions installed before the toolbar showed them are pinned to it
    /// by the upgrade.
    #[test]
    fn version_4_extensions_are_pinned_by_the_upgrade() {
        let mut conn = Connection::open_in_memory().unwrap();
        let up_to_4 = Schema {
            name: PROFILE_SCHEMA.name,
            application_id: PROFILE_SCHEMA.application_id,
            migrations: &PROFILE_MIGRATIONS[..4],
        };
        migrate(&mut conn, &up_to_4).unwrap();
        conn.execute(
            "INSERT INTO extensions (id, name, version, enabled, directory, origin,
                 manifest_version, assessment, installed_at, updated_at)
             VALUES ('abcdefghijklmnopabcdefghijklmnop', 'One', '1.0', 1, '1.0-ab', 'crx', 3,
                 '{}', 0, 0)",
            [],
        )
        .unwrap();
        migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        let pinned: i64 = conn
            .query_row("SELECT pinned FROM extensions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(pinned, 1);
    }

    #[test]
    fn migrate_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        assert_eq!(migrate(&mut conn, &PROFILE_SCHEMA).unwrap(), 0);
        // A profile database is not a global database.
        assert!(matches!(
            migrate(&mut conn, &GLOBAL_SCHEMA),
            Err(Error::WrongDatabase { .. })
        ));
    }

    #[test]
    fn newer_database_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        conn.execute_batch("PRAGMA user_version = 9999").unwrap();
        match migrate(&mut conn, &PROFILE_SCHEMA) {
            Err(Error::SchemaTooNew { found, .. }) => assert_eq!(found, 9999),
            other => panic!("expected SchemaTooNew, got {other:?}"),
        }
    }

    #[test]
    fn failed_migration_rolls_back() {
        const BROKEN_STEPS: &[Migration] = &[
            Migration {
                version: 1,
                name: "ok",
                sql: "CREATE TABLE a (x INTEGER);",
            },
            Migration {
                version: 2,
                name: "broken",
                sql: "CREATE TABLE b (x INTEGER); THIS IS NOT SQL;",
            },
        ];
        const BROKEN: Schema = Schema {
            name: "broken",
            application_id: 42,
            migrations: BROKEN_STEPS,
        };
        let mut conn = Connection::open_in_memory().unwrap();
        assert!(matches!(
            migrate(&mut conn, &BROKEN),
            Err(Error::Migration { version: 2, .. })
        ));
        assert_eq!(schema_version(&conn).unwrap(), 1);
        // Table `b` from the failed step must not exist.
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 0);
    }

    #[test]
    fn foreign_sqlite_file_is_refused() {
        // Some other application's database (non-zero user_version, no id).
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (x); PRAGMA user_version = 1;")
            .unwrap();
        assert!(matches!(
            migrate(&mut conn, &PROFILE_SCHEMA),
            Err(Error::WrongDatabase { .. })
        ));
    }

    #[test]
    fn global_schema_applies() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &GLOBAL_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO profiles (id, name, color, created_at) VALUES ('p', 'P', '#fff', 1)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn hot_queries_use_migration_16_indexes_without_temp_sort() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        let plan = |sql: &str| -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let dl_list = plan(
            "SELECT id FROM downloads WHERE private = 0 ORDER BY started_at DESC, id DESC LIMIT 50",
        );
        assert!(dl_list.contains("downloads_private_started"), "{dl_list}");
        assert!(!dl_list.contains("TEMP B-TREE"), "{dl_list}");

        let dl_active =
            plan("SELECT COUNT(*) FROM downloads WHERE state IN ('in_progress', 'paused')");
        assert!(dl_active.contains("downloads_state"), "{dl_active}");

        let pw_site = plan(
            "SELECT id, site, username, created_ms FROM saved_passwords \
             WHERE site = 'https://a.example' ORDER BY username COLLATE NOCASE, id",
        );
        assert!(pw_site.contains("saved_passwords_site"), "{pw_site}");
        assert!(!pw_site.contains("TEMP B-TREE"), "{pw_site}");
    }

    #[test]
    fn pre_migration_backup_captures_previous_schema_version_and_data() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("velocity.db");
        let v1 = Schema {
            migrations: &PROFILE_MIGRATIONS[..1],
            ..PROFILE_SCHEMA
        };
        {
            let mut conn = crate::storage::open_connection(&db_path, &v1).unwrap();
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('keep', '\"yes\"')",
                [],
            )
            .unwrap();
            // Fresh DB creation must not create a backup for version 0.
            assert!(!dir.path().join("velocity.db.bak-v0").exists());
            let _ = &mut conn;
        }
        let upgraded = crate::storage::open_connection(&db_path, &PROFILE_SCHEMA).unwrap();
        assert_eq!(
            schema_version(&upgraded).unwrap(),
            PROFILE_MIGRATIONS.last().unwrap().version
        );
        let backup = dir.path().join("velocity.db.bak-v1");
        assert!(backup.is_file());
        assert!(!dir.path().join("velocity.db.bak-v1.tmp").exists());
        let backup_conn = Connection::open(&backup).unwrap();
        assert_eq!(schema_version(&backup_conn).unwrap(), 1);
        let value: String = backup_conn
            .query_row("SELECT value FROM settings WHERE key = 'keep'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(value, "\"yes\"");
    }

    #[test]
    fn version_21_download_id_seq_initializes_from_existing_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        let v20 = Schema {
            migrations: &PROFILE_MIGRATIONS[..20],
            ..PROFILE_SCHEMA
        };
        migrate(&mut conn, &v20).unwrap();
        conn.execute(
            "INSERT INTO downloads (id, url, path, state, started_at)
             VALUES (42, 'https://a.example/f', 'f', 'completed', 1)",
            [],
        )
        .unwrap();
        assert_eq!(migrate(&mut conn, &PROFILE_SCHEMA).unwrap(), 2);
        let highest: i64 = conn
            .query_row("SELECT highest FROM download_id_seq", [], |r| r.get(0))
            .unwrap();
        assert_eq!(highest, 42);
    }

    #[test]
    fn create_pre_migration_backup_skips_existing_and_cleans_tmp_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("velocity.db");
        let existing = dir.path().join("velocity.db.bak-v3");
        std::fs::write(&existing, b"keep-me").unwrap();
        let conn = Connection::open_in_memory().unwrap();
        let returned = create_pre_migration_backup(&conn, &db_path, 3).unwrap();
        assert_eq!(returned, existing);
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep-me");

        // Pointing at a missing parent directory fails VACUUM INTO without leaving `.tmp`.
        let missing_dir_db = dir.path().join("no_such_dir").join("velocity.db");
        assert!(create_pre_migration_backup(&conn, &missing_dir_db, 1).is_err());
        assert!(!dir
            .path()
            .join("no_such_dir")
            .join("velocity.db.bak-v1.tmp")
            .exists());
    }

    #[test]
    fn create_pre_migration_backup_handles_single_quote_in_directory_name() {
        let dir = tempfile::tempdir().unwrap();
        let quoted_dir = dir.path().join("O'Brien Profile");
        std::fs::create_dir_all(&quoted_dir).unwrap();
        let db_path = quoted_dir.join("velocity.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE t (v INT); INSERT INTO t VALUES (7);")
            .unwrap();
        let backup = create_pre_migration_backup(&conn, &db_path, 1).unwrap();
        assert!(backup.is_file());
        let backup_conn = Connection::open(&backup).unwrap();
        let v: i64 = backup_conn
            .query_row("SELECT v FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 7);
    }

    #[test]
    fn upgrading_from_intermediate_versions_preserves_existing_data() {
        for start_ver in [1usize, 10, 15, 20] {
            let mut conn = Connection::open_in_memory().unwrap();
            let partial = Schema {
                migrations: &PROFILE_MIGRATIONS[..start_ver],
                ..PROFILE_SCHEMA
            };
            migrate(&mut conn, &partial).unwrap();
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('k', '\"ok\"')",
                [],
            )
            .unwrap();
            if start_ver >= 1 {
                conn.execute(
                    "INSERT INTO proxies (id, name, scheme, host, port, created_at, updated_at)
                     VALUES (5, 'Main', 'http', '127.0.0.1', 8080, 1, 1)",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO proxy_rules (position, pattern, action, proxy_id)
                     VALUES (0, '*.example', 'proxy', 5)",
                    [],
                )
                .unwrap();
            }
            migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
            assert_eq!(
                schema_version(&conn).unwrap(),
                PROFILE_SCHEMA.migrations.last().unwrap().version
            );
            let setting: String = conn
                .query_row("SELECT value FROM settings WHERE key = 'k'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(setting, "\"ok\"");
            let rule_proxy: Option<i64> = conn
                .query_row(
                    "SELECT proxy_id FROM proxy_rules WHERE pattern = '*.example'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rule_proxy, Some(5));
        }
    }

    #[test]
    fn hot_queries_use_migration_22_indexes_without_temp_sort() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
        let plan = |sql: &str| -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let favicons = plan(
            "WITH recent AS MATERIALIZED (
                SELECT host, updated_at FROM favicons ORDER BY updated_at DESC, host LIMIT 400
             )
             SELECT r.host, f.data FROM recent r JOIN favicons f ON r.host = f.host
             ORDER BY r.updated_at DESC, r.host",
        );
        assert!(
            favicons.contains("COVERING INDEX favicons_updated"),
            "{favicons}"
        );
        assert!(!favicons.contains("TEMP B-TREE"), "{favicons}");

        let bm_count = plan("SELECT COUNT(*) FROM bookmarks WHERE is_folder = 0");
        assert!(
            bm_count.contains("COVERING INDEX bookmarks_items_created"),
            "{bm_count}"
        );

        let bm_search = plan(
            "SELECT id FROM bookmarks
             WHERE is_folder = 0 AND search_text LIKE '%abc%' ESCAPE '\\'
             ORDER BY created_at DESC LIMIT 50",
        );
        assert!(bm_search.contains("bookmarks_items_created"), "{bm_search}");
        assert!(!bm_search.contains("TEMP B-TREE"), "{bm_search}");

        let visits = plan(
            "SELECT v.id, u.url FROM history_visits v
             JOIN history_urls u ON u.id = v.url_id
             WHERE v.visit_time <= 999 AND (v.visit_time < 999 OR v.id < 999)
             ORDER BY v.visit_time DESC, v.id DESC LIMIT 100",
        );
        assert!(visits.contains("history_visits_time"), "{visits}");
        assert!(!visits.contains("TEMP B-TREE"), "{visits}");

        let del_range = plan(
            "DELETE FROM history_visits AS v
             WHERE v.visit_time >= 100 AND v.visit_time < 200 RETURNING url_id",
        );
        assert!(
            del_range.contains("COVERING INDEX history_visits_time"),
            "{del_range}"
        );
    }

    #[test]
    fn upgrade_from_21_builds_v22_indexes_and_preserves_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        let v21 = Schema {
            migrations: &PROFILE_MIGRATIONS[..21],
            ..PROFILE_SCHEMA
        };
        migrate(&mut conn, &v21).unwrap();
        conn.execute_batch(
            "INSERT INTO favicons (host, data, updated_at) VALUES ('a.example', 'icon', 10);
             INSERT INTO bookmarks (parent_id, position, is_folder, title, url, search_text, created_at)
                 VALUES (1, 0, 0, 'BM', 'https://a.example/', 'bm https://a.example/', 20);
             INSERT INTO history_urls (url, title, host, search_text, visit_count, typed_count, last_visit)
                 VALUES ('https://a.example/', 'A', 'a.example', 'https://a.example/ a', 1, 0, 30);
             INSERT INTO history_visits (url_id, visit_time, transition) VALUES (1, 30, 0);",
        )
        .unwrap();
        assert_eq!(migrate(&mut conn, &PROFILE_SCHEMA).unwrap(), 1);
        assert_eq!(schema_version(&conn).unwrap(), 22);
        let counts: (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM favicons),
                        (SELECT COUNT(*) FROM bookmarks WHERE is_folder = 0),
                        (SELECT COUNT(*) FROM history_visits)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, 1, 1));
    }

    #[test]
    fn migrate_from_every_profile_version_reaches_latest_with_valid_integrity() {
        let latest = PROFILE_MIGRATIONS.len();
        for start in 0..=latest {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
            if start > 0 {
                let partial = Schema {
                    migrations: &PROFILE_MIGRATIONS[..start],
                    ..PROFILE_SCHEMA
                };
                migrate(&mut conn, &partial).unwrap();
            }
            let applied = migrate(&mut conn, &PROFILE_SCHEMA).unwrap();
            assert_eq!(applied as usize, latest - start, "start={start}");
            assert_eq!(
                migrate(&mut conn, &PROFILE_SCHEMA).unwrap(),
                0,
                "idempotent start={start}"
            );
            assert_eq!(schema_version(&conn).unwrap(), latest as u32);
            let check: String = conn
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(check, "ok", "start={start}");
            let fk_errors: i64 = conn
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(fk_errors, 0, "start={start}");
        }
    }

    #[test]
    fn concurrent_upgrade_from_v1_applies_each_migration_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let v1 = Schema {
            migrations: &PROFILE_MIGRATIONS[..1],
            ..PROFILE_SCHEMA
        };
        {
            let conn = crate::storage::open_connection(&path, &v1).unwrap();
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('keep', '\"ok\"')",
                [],
            )
            .unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    crate::storage::open_connection(&path, &PROFILE_SCHEMA)
                })
            })
            .collect();
        for w in workers {
            let conn = w.join().unwrap().unwrap();
            assert_eq!(
                schema_version(&conn).unwrap(),
                PROFILE_MIGRATIONS.last().unwrap().version
            );
        }
        let conn = Connection::open(&path).unwrap();
        let kept: String = conn
            .query_row("SELECT value FROM settings WHERE key = 'keep'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kept, "\"ok\"");
        assert!(dir.path().join("velocity.db.bak-v1").is_file());
    }

    #[test]
    fn migrate_with_backup_skips_backup_for_fresh_and_current_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("current.db");
        let mut conn = Connection::open(&path).unwrap();
        let applied = migrate_with_backup(&mut conn, &PROFILE_SCHEMA, Some(&path)).unwrap();
        assert_eq!(applied as usize, PROFILE_MIGRATIONS.len());
        assert_eq!(
            migrate_with_backup(&mut conn, &PROFILE_SCHEMA, Some(&path)).unwrap(),
            0
        );
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".bak-v"))
            .collect();
        assert!(backups.is_empty());
    }

    #[test]
    fn create_pre_migration_backup_rejects_empty_existing_backup_file() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("velocity.db");
        let existing = dir.path().join("velocity.db.bak-v2");
        std::fs::write(&existing, b"").unwrap();
        let conn = Connection::open_in_memory().unwrap();
        assert!(create_pre_migration_backup(&conn, &db_path, 2).is_err());
    }

    #[test]
    fn migrate_with_backup_aborts_upgrade_when_backup_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA application_id = {}; PRAGMA user_version = 1;",
            PROFILE_SCHEMA.application_id
        ))
        .unwrap();
        // Empty pre-existing backup forces create_pre_migration_backup() to fail.
        std::fs::write(dir.path().join("velocity.db.bak-v1"), b"").unwrap();
        let err = migrate_with_backup(&mut conn, &PROFILE_SCHEMA, Some(&path)).unwrap_err();
        assert!(matches!(err, Error::Io(_)), "unexpected error: {err:?}");
        assert_eq!(schema_version(&conn).unwrap(), 1);
    }
}
