//! VPN subscriptions that keep their keys up to date.
//!
//! A subscription is an address whose answer is a list of keys (see
//! [`super::vless::subscription`] for how it is fetched). Panels change that
//! list - new servers, new keys for the same server - and expect clients to
//! fetch it again: when they start and as often as the panel's
//! `profile-update-interval` says. So the address is kept, and each fresh
//! list is applied to the profiles the subscription already has:
//!
//! * a key for a server that already has a profile updates that profile in
//!   place - its id, its rules, its favourite mark and its on/off state
//!   stay what they were ([`store::save_keys`]);
//! * a complete refresh retires absent servers without adding them to the
//!   user's exclusions. Partial responses cannot prove absence. Imports
//!   retain the legacy missing markers until a successful refresh;
//! * a key the user deleted is remembered per subscription and not brought
//!   back by the next fetch;
//! * an answer without a single usable key changes nothing: a panel that
//!   is down for a moment must not make every key look gone.
//!
//! The address carries the access token: it is stored only as the OS vault
//! returned it, like a proxy password, and never goes to the UI.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::{
    keys::ServerKey, store, subformat::ObservedXrayPool, vless::subscription::SubscriptionMeta,
};
use crate::{
    security::{Secret, SecretVault},
    storage::{Error, Result},
};

/// How often a subscription is fetched again when its panel does not say.
pub const DEFAULT_INTERVAL_HOURS: u32 = 1;
/// After a failed fetch the next automatic one waits at least this long.
pub const RETRY_AFTER_MS: i64 = 10 * 60 * 1000;
/// At start, a subscription fetched more recently than this is not fetched
/// again.
pub const FRESH_AT_START_MS: i64 = 5 * 60 * 1000;
/// Subscriptions kept at most (each is a separate fetch).
pub const MAX_SUBSCRIPTIONS: i64 = 64;
/// Minimum and maximum automatic update interval (hours).
const MIN_INTERVAL_HOURS: u32 = 1;
const MAX_INTERVAL_HOURS: u32 = 24 * 31;
/// Maximum ids interpolated per SQL `IN (...)` clause to stay well within
/// Keep the regression fixture above the old interpolation boundary.
#[cfg(test)]
const SQL_CHUNK: usize = 500;

fn id_list(ids: &[i64]) -> Result<String> {
    serde_json::to_string(ids).map_err(|err| Error::Invalid(err.to_string()))
}

/// A subscription as the UI sees it: everything but its address.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Subscription {
    pub id: i64,
    /// What the panel calls it (`profile-title`); may be empty.
    pub title: String,
    /// The host of its address (the address itself is secret).
    pub host: String,
    pub group: String,
    pub auto_update: bool,
    pub interval_hours: u32,
    /// Bytes sent and received so far, and the allowance (0: unlimited), as
    /// the panel last said (`subscription-userinfo`).
    pub upload: Option<u64>,
    pub download: Option<u64>,
    pub total: Option<u64>,
    /// When it runs out, in seconds since the epoch (0 or none: never).
    pub expire: Option<u64>,
    /// The last successful fetch, and the last attempt (milliseconds).
    pub updated_at: Option<i64>,
    pub attempted_at: Option<i64>,
    /// Code of the last failure, cleared by the next success.
    pub last_error: Option<String>,
    pub created_at: i64,
    /// Profiles that came from it, and how many of those its last list
    /// no longer had.
    pub keys: u32,
    pub vless_countries: Option<Vec<String>>,
    pub missing: u32,
}

/// What it takes to fetch a subscription again.
#[derive(PartialEq, Eq)]
pub struct Source {
    pub id: i64,
    pub url: Secret,
    /// The user let the fetch say which device this is.
    pub device: bool,
    /// A certificate the user chose to accept for the address's host.
    pub trusted: Option<String>,
    /// The user's consent to keys that switch off certificate checks.
    pub allow_insecure: bool,
    pub group: String,
}

/// A subscription as it is added: from the dialog that fetched it.
pub struct NewSubscription<'a> {
    pub url: &'a str,
    pub device: bool,
    pub trusted: Option<&'a str>,
    pub allow_insecure: bool,
    pub group: &'a str,
}

/// What applying a fetched list did.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The parser reached its key limit before the end of the list.
    pub truncated: bool,
    pub added: usize,
    pub updated: usize,
    pub existing: usize,
    /// Profiles of the subscription its list no longer has.
    pub missing: u32,
    /// Keys left out: unusable, or needing a consent not given.
    pub rejected: usize,
    /// Keys the user deleted earlier, which stay deleted.
    pub dropped: usize,
    /// Ids of the profiles added or updated.
    pub ids: Vec<i64>,
}

fn vault_error(err: crate::security::VaultError) -> Error {
    Error::Invalid(err.to_string())
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default()
}

fn clean_title(title: Option<&str>) -> Option<String> {
    let clean: String = title?
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .to_string();
    (!clean.is_empty()).then_some(clean)
}

/// The subscription with this address, if it is kept (each stored address
/// is decrypted to be compared: there are few).
pub fn find(conn: &Connection, vault: &dyn SecretVault, url: &str) -> Result<Option<i64>> {
    let mut stmt = conn.prepare_cached("SELECT id, secret FROM proxy_subscriptions")?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, blob) in rows {
        if vault
            .unprotect(&blob)
            .is_ok_and(|stored| stored.expose() == url)
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn with_savepoint<T>(conn: &Connection, name: &str, body: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch(&format!("SAVEPOINT {name}"))?;
    match body() {
        Ok(value) => {
            conn.execute_batch(&format!("RELEASE SAVEPOINT {name}"))?;
            Ok(value)
        }
        Err(err) => {
            let _ = conn.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name}"
            ));
            Err(err)
        }
    }
}

/// Keeps a subscription the user added: a new one, or the same address
/// again, whose settings then become those given now. Returns its id.
pub fn remember(
    conn: &Connection,
    vault: &dyn SecretVault,
    new: &NewSubscription<'_>,
    now: i64,
) -> Result<i64> {
    let group: String = new
        .group
        .trim()
        .chars()
        .take(super::model::MAX_GROUP)
        .collect();
    if let Some(id) = find(conn, vault, new.url)? {
        with_savepoint(conn, "proxy_sub_remember", || {
            conn.execute(
                "UPDATE proxy_subscriptions
                 SET device = ?2, trusted = ?3, allow_insecure = ?4,
                     group_name = CASE WHEN ?5 <> '' THEN ?5 ELSE group_name END
                 WHERE id = ?1",
                params![id, new.device, new.trusted, new.allow_insecure, group],
            )?;
            // Added again by hand: whatever was in it is wanted again.
            conn.execute(
                "DELETE FROM proxy_subscription_dropped WHERE subscription_id = ?1",
                [id],
            )?;
            Ok(())
        })?;
        return Ok(id);
    }
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM proxy_subscriptions", [], |row| {
        row.get(0)
    })?;
    if count >= MAX_SUBSCRIPTIONS {
        return Err(Error::Invalid("too many subscriptions".into()));
    }
    let blob = vault
        .protect(&Secret::new(new.url.to_string()))
        .map_err(vault_error)?;
    conn.execute(
        "INSERT INTO proxy_subscriptions
             (id, secret, host, group_name, device, trusted, allow_insecure, interval_hours, created_at)
         VALUES ((SELECT highest + 1 FROM proxy_subscription_id_seq WHERE singleton = 1),
                 ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            blob,
            host_of(new.url),
            group,
            new.device,
            new.trusted,
            new.allow_insecure,
            DEFAULT_INTERVAL_HOURS,
            now
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// What is needed to fetch subscription `id` again.
pub fn source(conn: &Connection, vault: &dyn SecretVault, id: i64) -> Result<Option<Source>> {
    let row = conn
        .query_row(
            "SELECT secret, device, trusted, allow_insecure, group_name
             FROM proxy_subscriptions WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((blob, device, trusted, allow_insecure, group)) = row else {
        return Ok(None);
    };
    let url = vault.unprotect(&blob).map_err(vault_error)?;
    Ok(Some(Source {
        id,
        url,
        device,
        trusted,
        allow_insecure,
        group,
    }))
}

/// A deleted SQLite row id can be reused before the network response
/// arrives. Recheck the address and consent on the database worker.
pub fn source_is_current(
    conn: &Connection,
    vault: &dyn SecretVault,
    expected: &Source,
) -> Result<bool> {
    Ok(source(conn, vault, expected.id)?.as_ref() == Some(expected))
}

/// Every subscription, the oldest first.
pub fn list(conn: &Connection) -> Result<Vec<Subscription>> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.title, s.host, s.group_name, s.auto_update, s.interval_hours,
                s.upload, s.download, s.total, s.expire, s.updated_at, s.attempted_at,
                s.last_error, s.created_at,
                COALESCE(c.total, 0), COALESCE(c.missing, 0), s.vless_countries
         FROM proxy_subscriptions s
         LEFT JOIN (
             SELECT subscription_id,
                    COUNT(*) AS total,
                    SUM(CASE WHEN subscription_missing = 1 THEN 1 ELSE 0 END) AS missing
             FROM proxies
             WHERE subscription_id IS NOT NULL
             GROUP BY subscription_id
         ) c ON c.subscription_id = s.id
         ORDER BY s.created_at, s.id",
    )?;
    let rows = stmt.query_map([], |row| {
        let number = |index: usize| -> rusqlite::Result<Option<u64>> {
            Ok(row.get::<_, Option<i64>>(index)?.map(|n| n.max(0) as u64))
        };
        Ok(Subscription {
            id: row.get(0)?,
            title: row.get(1)?,
            host: row.get(2)?,
            group: row.get(3)?,
            auto_update: row.get(4)?,
            interval_hours: row
                .get::<_, i64>(5)?
                .clamp(i64::from(MIN_INTERVAL_HOURS), i64::from(MAX_INTERVAL_HOURS))
                as u32,
            upload: number(6)?,
            download: number(7)?,
            total: number(8)?,
            expire: number(9)?,
            updated_at: row.get(10)?,
            attempted_at: row.get(11)?,
            last_error: row.get(12)?,
            created_at: row.get(13)?,
            keys: row.get::<_, i64>(14)?.max(0) as u32,
            vless_countries: row
                .get::<_, Option<String>>(16)?
                .map(|codes| codes.split(',').map(str::to_owned).collect()),
            missing: row.get::<_, i64>(15)?.max(0) as u32,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Subscriptions to fetch now: those that update themselves, whose
/// interval has passed since the last success, and that did not fail a
/// moment ago. `at_start`: the browser just started - every subscription
/// not fetched in the last few minutes is due.
pub fn due(conn: &Connection, now: i64, at_start: bool) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM proxy_subscriptions
         WHERE auto_update = 1
           AND (updated_at IS NULL
                OR updated_at > ?1
                OR updated_at + (CASE WHEN ?2 THEN ?3
                                 ELSE MAX(?5, MIN(interval_hours, ?6)) * 3600000 END) <= ?1)
           AND (attempted_at IS NULL
                OR attempted_at > ?1
                OR attempted_at + ?4 <= ?1
                OR ?2)
         ORDER BY id",
    )?;
    let rows = stmt.query_map(
        params![
            now,
            at_start,
            FRESH_AT_START_MS,
            RETRY_AFTER_MS,
            i64::from(MIN_INTERVAL_HOURS),
            i64::from(MAX_INTERVAL_HOURS)
        ],
        |row| row.get(0),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Notes an attempt, before the fetch, so that a fetch that never comes
/// back is not started again at once.
pub fn record_attempt(conn: &Connection, id: i64, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE proxy_subscriptions SET attempted_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

/// Notes a failed fetch (by its code); what was known stays.
pub fn record_failure(conn: &Connection, id: i64, code: &str, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE proxy_subscriptions SET attempted_at = ?2, last_error = ?3 WHERE id = ?1",
        params![id, now, code],
    )?;
    Ok(())
}

/// Notes what a successful fetch said about the subscription.
pub fn record_success(conn: &Connection, id: i64, meta: &SubscriptionMeta, now: i64) -> Result<()> {
    let as_i64 = |n: Option<u64>| n.map(|n| n.min(i64::MAX as u64) as i64);
    let interval = meta
        .update_hours
        .map(|h| h.clamp(MIN_INTERVAL_HOURS, MAX_INTERVAL_HOURS));
    conn.execute(
        "UPDATE proxy_subscriptions
         SET title = COALESCE(?2, title),
             upload = ?3, download = ?4, total = ?5, expire = ?6,
             interval_hours = COALESCE(?7, interval_hours),
             updated_at = ?8, attempted_at = ?8, last_error = NULL
         WHERE id = ?1",
        params![
            id,
            clean_title(meta.title.as_deref()),
            as_i64(meta.upload),
            as_i64(meta.download),
            as_i64(meta.total),
            as_i64(meta.expire),
            interval,
            now
        ],
    )?;
    Ok(())
}

/// Switches the automatic updates of a subscription on or off.
pub fn set_auto_update(conn: &Connection, id: i64, on: bool) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE proxy_subscriptions SET auto_update = ?2 WHERE id = ?1",
        params![id, on],
    )? > 0)
}

/// Forgets a subscription. Its keys stay, as keys of no subscription
/// (deleting them is the user's separate choice).
pub fn delete(conn: &Connection, vault: &dyn SecretVault, id: i64) -> Result<bool> {
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT secret FROM proxy_subscriptions WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(blob) = blob else {
        return Ok(false);
    };
    let deleted = with_savepoint(conn, "proxy_sub_delete", || {
        conn.execute(
            "UPDATE proxies SET subscription_missing = 0 WHERE subscription_id = ?1",
            [id],
        )?;
        Ok(conn.execute("DELETE FROM proxy_subscriptions WHERE id = ?1", [id])? > 0)
    })?;
    vault.forget(&blob);
    Ok(deleted)
}

/// Remembers, for the subscriptions they came from, the keys of profiles
/// about to be deleted: the next fetch does not bring them back.
pub fn remember_dropped(conn: &Connection, proxy_ids: &[i64]) -> Result<()> {
    if proxy_ids.is_empty() {
        return Ok(());
    }
    let selection = id_list(proxy_ids)?;
    conn.prepare_cached(
        "INSERT OR IGNORE INTO proxy_subscription_dropped (subscription_id, kind, host, port)
             SELECT p.subscription_id,
               CASE WHEN EXISTS (SELECT 1 FROM proxies sibling
                 WHERE sibling.subscription_id=p.subscription_id AND sibling.scheme=p.scheme
                   AND sibling.host=p.host AND sibling.port=p.port AND sibling.id<>p.id)
               THEN p.scheme || ':' || p.name ELSE p.scheme END,
               p.host, p.port FROM proxies p
             WHERE p.id IN (SELECT value FROM json_each(?1)) AND p.subscription_id IS NOT NULL",
    )?
    .execute([selection])?;
    Ok(())
}

fn dropped(conn: &Connection, id: i64) -> Result<HashSet<(String, String, u16)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT kind, host, port FROM proxy_subscription_dropped WHERE subscription_id = ?1",
    )?;
    let rows = stmt.query_map([id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?.clamp(0, 65535) as u16,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Applies the keys of a fetched list to subscription `id` (see the module
/// documentation). `keys` are the usable keys of the list, `rejected` how
/// many of its keys were not. A list without a usable key changes nothing
/// and is reported as `Err("no_keys")`.
#[allow(clippy::too_many_arguments)]
pub fn apply(
    conn: &mut Connection,
    vault: &dyn SecretVault,
    id: i64,
    keys: &[ServerKey],
    rejected: usize,
    meta: &SubscriptionMeta,
    group: &str,
    now: i64,
) -> Result<std::result::Result<Applied, &'static str>> {
    apply_with_pools(
        conn,
        vault,
        id,
        keys,
        rejected,
        meta,
        group,
        now,
        Feed::Complete(None),
    )
}

/// A prefix is useful for updates, but cannot prove a profile is absent or
/// describe the complete membership of a provider pool.
pub enum Feed<'a> {
    Complete(Option<&'a [ObservedXrayPool]>),
    /// The saved source was fetched and verified, not a local import.
    Refresh(Option<&'a [ObservedXrayPool]>),
    Truncated,
}

/// Refreshes profile rows and resolves provider groups to this subscription's
/// actual saved IDs; an unavailable group response preserves existing groups.
#[allow(clippy::too_many_arguments)]
pub fn apply_with_pools(
    conn: &mut Connection,
    vault: &dyn SecretVault,
    id: i64,
    keys: &[ServerKey],
    rejected: usize,
    meta: &SubscriptionMeta,
    group: &str,
    now: i64,
    feed: Feed<'_>,
) -> Result<std::result::Result<Applied, &'static str>> {
    if keys.is_empty() {
        record_failure(conn, id, "no_keys", now)?;
        return Ok(Err("no_keys"));
    }
    // A refresh may finish after the user has deleted the subscription.
    // Key writes and membership changes must commit together.
    let tx = conn.transaction()?;
    let Some(selection) = tx
        .query_row(
            "SELECT vless_countries FROM proxy_subscriptions WHERE id=?1",
            [id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
    else {
        return Ok(Err("not_found"));
    };
    // Match the same provider label as the picker, before storing any
    // credentials. A missing country must never expand to the full feed.
    let countries = selection
        .as_ref()
        .map(|list| list.split(',').collect::<HashSet<_>>());
    let mut wanted: Vec<_> = keys
        .iter()
        .filter(|key| {
            countries.as_ref().is_none_or(|codes| {
                matches!(key, ServerKey::Vless(_))
                    && super::service::region(&store::key_name(key))
                        .is_some_and(|code| codes.contains(code.as_str()))
            })
        })
        .collect();
    if wanted.is_empty() {
        record_failure(&tx, id, "no_countries", now)?;
        tx.commit()?;
        return Ok(Err("no_countries"));
    }
    let count = wanted.len();
    let dropped = dropped(&tx, id)?;
    if !dropped.is_empty() {
        wanted.retain(|key| {
            let scheme = key.kind().as_str();
            let mut endpoint = (scheme.to_owned(), key.host().to_owned(), key.port());
            if dropped.contains(&endpoint) {
                return false;
            }
            // Shared endpoints can have exclusions scoped to a named profile.
            endpoint.0.push(':');
            endpoint.0.push_str(&store::key_name(key));
            !dropped.contains(&endpoint)
        });
    }
    let truncated = matches!(feed, Feed::Truncated);
    let refresh = matches!(feed, Feed::Refresh(_));
    let pools = match feed {
        // A partial response must not shrink a saved group even if some
        // of its members did parse and can be individually refreshed.
        Feed::Refresh(_) if rejected != 0 => None,
        Feed::Complete(pools) | Feed::Refresh(pools) => pools,
        Feed::Truncated => None,
    };
    let mut pool_routes = HashMap::new();
    let outcome = store::save_keys_in(
        &tx,
        vault,
        &wanted,
        group,
        Some(id),
        pools.map(|_| &mut pool_routes),
    )?;
    let selection = id_list(&outcome.all_ids)?;
    if !outcome.all_ids.is_empty() {
        tx.prepare_cached(
            "UPDATE proxies SET subscription_id = ?1, subscription_missing = 0
             WHERE (subscription_id IS NOT ?1 OR subscription_missing IS NOT 0)
             AND id IN (SELECT value FROM json_each(?2))",
        )?
        .execute(params![id, selection])?;
    }
    let complete_refresh = refresh && rejected == 0 && !outcome.all_ids.is_empty();
    let missing = if complete_refresh {
        // The membership update, cleanup and success timestamp commit together.
        // Foreign keys clear concrete rule targets (which still block) and
        // remove obsolete pool members. Never record a user exclusion here.
        tx.execute(
            "DELETE FROM proxies WHERE subscription_id = ?1
             AND id NOT IN (SELECT value FROM json_each(?2))",
            params![id, selection],
        )? as u32
    } else if truncated || refresh {
        0
    } else {
        let kept: HashSet<i64> = outcome.all_ids.iter().copied().collect();
        let mut to_mark = Vec::new();
        let mut missing = 0u32;
        {
            let mut stmt = tx.prepare_cached(
                "SELECT id, subscription_missing FROM proxies WHERE subscription_id = ?1",
            )?;
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                let pid: i64 = row.get(0)?;
                if !kept.contains(&pid) {
                    // Report every missing key, but only write transitions.
                    missing = missing.saturating_add(1);
                    if row.get::<_, i64>(1)? != 1 {
                        to_mark.push(pid);
                    }
                }
            }
        }
        if !to_mark.is_empty() {
            let selection = id_list(&to_mark)?;
            tx.prepare_cached(
                "UPDATE proxies SET subscription_missing = 1
                 WHERE id IN (SELECT value FROM json_each(?1))",
            )?
            .execute([selection])?;
        }
        missing
    };
    if let Some(pools) = pools {
        // Provider pools may include endpoints outside a country selection.
        // Never import a partial auto pool under its original label.
        if countries.is_none() {
            replace_pools(&tx, id, pools, &pool_routes)?;
        }
    }
    if complete_refresh {
        tx.execute(
            "DELETE FROM proxy_subscription_pools WHERE subscription_id = ?1
             AND NOT EXISTS (SELECT 1 FROM proxy_subscription_pool_members AS member
             WHERE member.subscription_id = ?1 AND member.pool_key = proxy_subscription_pools.pool_key)",
            [id],
        )?;
    }
    record_success(&tx, id, meta, now)?;
    tx.commit()?;
    Ok(Ok(Applied {
        truncated,
        added: outcome.added,
        updated: outcome.updated,
        existing: outcome.existing,
        missing,
        rejected,
        dropped: count - wanted.len(),
        ids: outcome.ids,
    }))
}

fn replace_pools(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    pools: &[ObservedXrayPool],
    routes: &HashMap<[u8; 32], i64>,
) -> Result<()> {
    // A flat refresh must not erase the groups the user relies on.
    if pools.is_empty() {
        return Ok(());
    }
    let mut remarks_counts: HashMap<&str, usize> = HashMap::new();
    for pool in pools {
        if !pool.remarks.is_empty() {
            *remarks_counts.entry(pool.remarks.as_str()).or_insert(0) += 1;
        }
    }
    let mut delete_pool = tx.prepare_cached(
        "DELETE FROM proxy_subscription_pools WHERE subscription_id=?1 AND pool_key=?2",
    )?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO proxy_subscription_pools(subscription_id,pool_key,label) VALUES (?1,?2,?3)",
    )?;
    let mut member = tx.prepare_cached("INSERT OR IGNORE INTO proxy_subscription_pool_members(subscription_id,pool_key,proxy_id) VALUES (?1,?2,?3)")?;
    for pool in pools {
        // Skip only an individual unmatched pool instead of aborting all pools.
        if !pool.routes.iter().any(|route| routes.contains_key(route)) {
            continue;
        }
        let identity = format!("{}:{}{}", pool.remarks.len(), pool.remarks, pool.tag);
        let digest = ring::digest::digest(&ring::digest::SHA256, identity.as_bytes());
        let key = format!(
            "pool:{}",
            digest
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let label = if pool.remarks.is_empty() {
            pool.tag.clone()
        } else if remarks_counts
            .get(pool.remarks.as_str())
            .copied()
            .unwrap_or(0)
            > 1
        {
            format!("{} · {}", pool.remarks, pool.tag)
        } else {
            pool.remarks.clone()
        };
        let label: String = label
            .chars()
            .filter(|ch| !ch.is_control())
            .take(120)
            .collect();
        delete_pool.execute(params![id, key])?;
        insert.execute(params![id, key, label])?;
        for proxy in pool.routes.iter().filter_map(|route| routes.get(route)) {
            member.execute(params![id, key, proxy])?;
        }
    }
    Ok(())
}

pub struct SavedPool {
    pub subscription: i64,
    pub key: String,
    pub label: String,
    pub members: Vec<i64>,
}

/// Saved labels and IDs only: no links or route fingerprints reach the UI.
pub fn list_pools(conn: &Connection) -> Result<Vec<SavedPool>> {
    let mut statement = conn.prepare_cached(
        "SELECT pool.subscription_id,pool.pool_key,pool.label,proxies.id
         FROM proxy_subscription_pools pool
         LEFT JOIN proxy_subscription_pool_members members USING (subscription_id,pool_key)
         LEFT JOIN proxies ON proxies.id=members.proxy_id AND proxies.subscription_id=pool.subscription_id
         ORDER BY pool.subscription_id,pool.pool_key,proxies.id",
    )?;
    let mut rows = statement.query([])?;
    let mut result = BTreeMap::<(i64, String), SavedPool>::new();
    while let Some(row) = rows.next()? {
        let subscription = row.get(0)?;
        let key: String = row.get(1)?;
        let pool = match result.entry((subscription, key.clone())) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(SavedPool {
                subscription,
                key,
                label: row.get(2)?,
                members: Vec::new(),
            }),
        };
        if let Some(id) = row.get::<_, Option<i64>>(3)? {
            pool.members.push(id);
        }
    }
    Ok(result.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        proxy::{keys, store},
        security::vault::MemoryVault,
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    const URL: &str = "https://panel.example/sub/secret-token";

    fn vless(host: &str, port: u16, id: &str, name: &str) -> String {
        format!(
            "vless://{id}@{host}:{port}?encryption=none&security=tls&sni={host}&type=tcp#{name}"
        )
    }

    fn read(text: &str) -> Vec<ServerKey> {
        keys::read(text, false)
            .into_iter()
            .filter_map(|key| key.outcome.ok())
            .collect()
    }

    fn meta(expire: u64) -> SubscriptionMeta {
        SubscriptionMeta {
            title: Some("3ALUPA VPN".into()),
            upload: Some(10),
            download: Some(271_795_136),
            total: Some(0),
            expire: Some(expire),
            update_hours: Some(2),
        }
    }

    const UUID_A: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const UUID_B: &str = "c831381d-6324-4d53-ad4f-8cda48b30812";

    fn new<'a>() -> NewSubscription<'a> {
        NewSubscription {
            url: URL,
            device: true,
            trusted: None,
            allow_insecure: false,
            group: "VPN",
        }
    }

    #[test]
    fn the_address_is_kept_secret_and_found_again() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        // Not stored in the clear anywhere.
        let stored: Vec<u8> = conn
            .query_row(
                "SELECT secret FROM proxy_subscriptions WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!String::from_utf8_lossy(&stored).contains("secret-token"));
        // The UI sees its host, never the address.
        let listed = list(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].host, "panel.example");
        assert!(!serde_json::to_string(&listed)
            .unwrap()
            .contains("secret-token"));
        // The same address again is the same subscription.
        assert_eq!(remember(&conn, &vault, &new(), 2).unwrap(), id);
        assert_eq!(list(&conn).unwrap().len(), 1);
        let source = source(&conn, &vault, id).unwrap().unwrap();
        assert_eq!(source.url.expose(), URL);
        assert!(source.device);
        assert_eq!(source.group, "VPN");
    }

    #[test]
    fn a_shared_endpoint_keeps_distinct_profiles_rules_and_subscription_owners() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let sub = remember(&conn, &vault, &new(), 1).unwrap();
        let other = remember(
            &conn,
            &vault,
            &NewSubscription {
                url: "https://other.example/sub",
                ..new()
            },
            1,
        )
        .unwrap();
        let server = |uuid, name| vless("shared.example", 443, uuid, name);
        let first = server(UUID_A, "One");
        let second = server(UUID_B, "Two");
        let update = |conn: &mut Connection, id, lines: &[&str]| {
            apply(
                conn,
                &vault,
                id,
                &read(&lines.join("\n")),
                0,
                &meta(100),
                "VPN",
                2,
            )
            .unwrap()
            .unwrap()
        };
        let report = update(&mut conn, sub, &[&first, &second, &first]);
        assert_eq!((report.added, report.updated, report.existing), (2, 0, 1));
        let id = |conn: &Connection, name: &str| {
            store::list(conn)
                .unwrap()
                .into_iter()
                .find(|p| p.subscription_id == Some(sub) && p.name == name)
                .unwrap()
                .id
        };
        let one = id(&conn, "One");
        let two = id(&conn, "Two");
        store::insert_rule(
            &conn,
            &store::RuleInput {
                pattern: "video.example".into(),
                action: crate::proxy::rules::RuleAction::Proxy,
                proxy_id: Some(two),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(update(&mut conn, other, &[&first]).added, 1);
        assert_eq!(update(&mut conn, sub, &[&second, &first]).existing, 2);
        let renewed = server(UUID_A, "Two");
        let report = update(&mut conn, sub, &[&renewed, &first]);
        assert_eq!((report.updated, report.existing), (1, 1));
        assert_eq!(id(&conn, "One"), one);
        assert_eq!(id(&conn, "Two"), two);
        store::delete(&conn, &[one]).unwrap();
        let report = update(&mut conn, sub, &[&first, &renewed]);
        assert_eq!((report.dropped, report.existing, report.missing), (1, 1, 0));
        assert!(delete(&conn, &vault, sub).unwrap());
        assert_eq!(store::list(&conn).unwrap().len(), 2);
        assert_eq!(
            store::get(&conn, two).unwrap().unwrap().subscription_id,
            None
        );
        let rules = store::list_rules(&conn).unwrap();
        assert!(rules[0].enabled);
        assert_eq!(rules[0].proxy_id, Some(two));
    }

    #[test]
    fn deleted_subscription_cannot_refresh_another_source_even_if_an_id_is_reused() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let old = source(&conn, &vault, id).unwrap().unwrap();
        assert!(source_is_current(&conn, &vault, &old).unwrap());
        delete(&conn, &vault, id).unwrap();
        assert!(!source_is_current(&conn, &vault, &old).unwrap());
        let next = remember(
            &conn,
            &vault,
            &NewSubscription {
                url: "https://another.example/list",
                ..new()
            },
            2,
        )
        .unwrap();
        assert!(next > id, "normal insertion must not reuse ids");
        conn.execute(
            "UPDATE proxy_subscriptions SET id = ?1 WHERE id = ?2",
            [id, next],
        )
        .unwrap();
        assert!(!source_is_current(&conn, &vault, &old).unwrap());
    }

    #[test]
    fn late_refresh_and_failed_membership_write_leave_no_orphan_keys() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let keys = read(&vless("test.example", 443, UUID_A, "test"));
        conn.execute_batch(
            "CREATE TRIGGER reject_membership BEFORE UPDATE OF subscription_id ON proxies
            BEGIN SELECT RAISE(ABORT,'test failure'); END;",
        )
        .unwrap();
        assert!(apply(&mut conn, &vault, id, &keys, 0, &meta(100), "VPN", 2).is_err());
        assert_eq!(store::count(&conn).unwrap(), 0);
        delete(&conn, &vault, id).unwrap();
        assert_eq!(
            apply(&mut conn, &vault, id, &keys, 0, &meta(100), "VPN", 3)
                .unwrap()
                .unwrap_err(),
            "not_found"
        );
        assert_eq!(store::count(&conn).unwrap(), 0);
    }

    #[test]
    fn only_a_complete_refresh_prunes_and_a_returning_server_is_not_excluded() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let first = read(&format!(
            "{}\n{}",
            vless("a.example", 443, UUID_A, "Germany"),
            vless("b.example", 443, UUID_A, "Netherlands")
        ));
        let refresh = |conn: &mut Connection, keys: &[ServerKey], rejected| {
            apply_with_pools(
                conn,
                &vault,
                id,
                keys,
                rejected,
                &meta(100),
                "VPN",
                20,
                Feed::Refresh(None),
            )
        };
        refresh(&mut conn, &first, 0).unwrap().unwrap();
        let old = store::list(&conn)
            .unwrap()
            .into_iter()
            .find(|p| p.name == "Netherlands")
            .unwrap()
            .id;
        store::route_site(&mut conn, "work.example", Some(old))
            .unwrap()
            .unwrap();
        let pool = crate::proxy::rules::RulePool {
            subscription_id: id,
            code: "DE".into(),
        };
        store::route_site_pool(&mut conn, "docs.example", pool.clone())
            .unwrap()
            .unwrap();
        assert!(store::route_site_pool(
            &mut conn,
            "other.example",
            crate::proxy::rules::RulePool {
                subscription_id: id + 1,
                code: "DE".into()
            }
        )
        .unwrap()
        .is_err());
        assert!(refresh(&mut conn, &[], 0).unwrap().is_err());
        refresh(&mut conn, &first[..1], 1).unwrap().unwrap();
        assert!(
            !store::get(&conn, old)
                .unwrap()
                .unwrap()
                .subscription_missing
        );
        conn.execute(
            "UPDATE proxies SET subscription_missing=1 WHERE id=?1",
            [old],
        )
        .unwrap();
        conn.execute_batch("CREATE TRIGGER reject_cleanup BEFORE DELETE ON proxies BEGIN SELECT RAISE(ABORT, 'disk error'); END;").unwrap();
        assert!(refresh(&mut conn, &first[..1], 0).is_err());
        assert!(store::get(&conn, old).unwrap().is_some());
        conn.execute_batch("DROP TRIGGER reject_cleanup").unwrap();
        assert_eq!(
            refresh(&mut conn, &first[..1], 0).unwrap().unwrap().missing,
            1
        );
        assert!(store::get(&conn, old).unwrap().is_none());
        let rules = store::list_rules(&conn).unwrap();
        assert_eq!(rules[0].proxy_pool.as_ref(), Some(&pool));
        assert!(rules[1].enabled && rules[1].proxy_id.is_none());
        assert_eq!(refresh(&mut conn, &first, 0).unwrap().unwrap().added, 1);
        assert_eq!(store::list(&conn).unwrap().len(), 2);
    }

    #[test]
    fn a_fresh_list_updates_keys_in_place_and_marks_the_ones_gone() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let first = read(&format!(
            "{}\n{}",
            vless("a.example", 443, UUID_A, "Germany"),
            vless("b.example", 443, UUID_A, "Netherlands")
        ));
        let applied = apply(&mut conn, &vault, id, &first, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        assert_eq!((applied.added, applied.missing), (2, 0));
        let profiles = store::list(&conn).unwrap();
        assert!(profiles.iter().all(|p| p.subscription_id == Some(id)));
        let germany = profiles.iter().find(|p| p.name == "Germany").unwrap().id;
        // A rule and a favourite on a key: kept through the updates.
        store::set_favorite(&conn, &[germany], true).unwrap();
        store::insert_rule(
            &conn,
            &store::RuleInput {
                pattern: "video.example".into(),
                action: crate::proxy::rules::RuleAction::Proxy,
                proxy_id: Some(germany),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();

        // The panel gives Germany a new key and drops the Netherlands.
        let second = read(&vless("a.example", 443, UUID_B, "Germany"));
        let applied = apply(&mut conn, &vault, id, &second, 0, &meta(200), "VPN", 20)
            .unwrap()
            .unwrap();
        assert_eq!((applied.added, applied.updated, applied.missing), (0, 1, 1));
        let profiles = store::list(&conn).unwrap();
        assert_eq!(profiles.len(), 2, "nothing is deleted quietly");
        let germany_now = profiles.iter().find(|p| p.name == "Germany").unwrap();
        assert_eq!(germany_now.id, germany);
        assert!(germany_now.favorite);
        assert!(!germany_now.subscription_missing);
        assert!(
            profiles
                .iter()
                .find(|p| p.name == "Netherlands")
                .unwrap()
                .subscription_missing
        );
        // The rule still names the same profile, whose key is the new one.
        let rules = store::list_rules(&conn).unwrap();
        assert_eq!(rules[0].proxy_id, Some(germany));
        let link = store::upstreams(&conn, &vault)
            .unwrap()
            .into_iter()
            .find(|(p, _)| p.id == germany)
            .unwrap()
            .1
            .unwrap();
        // (UUID_B begins with c8.)
        assert_eq!(link.vless.unwrap().id[0], 0xc8);

        // What the panel said is kept for the UI.
        let listed = &list(&conn).unwrap()[0];
        assert_eq!(listed.title, "3ALUPA VPN");
        assert_eq!(listed.expire, Some(200));
        assert_eq!(listed.total, Some(0));
        assert_eq!(listed.interval_hours, 2);
        assert_eq!((listed.keys, listed.missing), (2, 1));
        assert_eq!(listed.updated_at, Some(20));
        assert_eq!(listed.last_error, None);
    }

    #[test]
    fn an_empty_answer_changes_nothing() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let keys = read(&vless("a.example", 443, UUID_A, "Germany"));
        apply(&mut conn, &vault, id, &keys, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        assert_eq!(
            apply(&mut conn, &vault, id, &[], 3, &meta(100), "VPN", 20).unwrap(),
            Err("no_keys")
        );
        let listed = &list(&conn).unwrap()[0];
        assert_eq!((listed.keys, listed.missing), (1, 0));
        assert_eq!(listed.updated_at, Some(10));
        assert_eq!(listed.last_error.as_deref(), Some("no_keys"));
    }

    #[test]
    fn a_key_the_user_deleted_stays_deleted() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let both = read(&format!(
            "{}\n{}",
            vless("a.example", 443, UUID_A, "Germany"),
            vless("b.example", 443, UUID_A, "Netherlands")
        ));
        apply(&mut conn, &vault, id, &both, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        let netherlands = store::list(&conn)
            .unwrap()
            .into_iter()
            .find(|p| p.name == "Netherlands")
            .unwrap()
            .id;
        store::delete(&conn, &[netherlands]).unwrap();
        let applied = apply(&mut conn, &vault, id, &both, 0, &meta(100), "VPN", 20)
            .unwrap()
            .unwrap();
        assert_eq!((applied.added, applied.dropped), (0, 1));
        assert_eq!(store::list(&conn).unwrap().len(), 1);
        // Added again by hand, it is wanted again.
        remember(&conn, &vault, &new(), 30).unwrap();
        let applied = apply(&mut conn, &vault, id, &both, 0, &meta(100), "VPN", 40)
            .unwrap()
            .unwrap();
        assert_eq!((applied.added, applied.dropped), (1, 0));
    }

    #[test]
    fn what_is_due_follows_the_interval_the_start_and_failures() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 0).unwrap();
        // Never fetched: due.
        assert_eq!(due(&conn, 1_000, false).unwrap(), vec![id]);
        let hour = 3_600_000;
        record_success(&conn, id, &SubscriptionMeta::default(), 10 * hour).unwrap();
        assert!(due(&conn, 10 * hour + hour / 2, false).unwrap().is_empty());
        assert_eq!(due(&conn, 11 * hour, false).unwrap(), vec![id]);
        // At start: anything not fetched in the last few minutes.
        assert_eq!(due(&conn, 10 * hour + 6 * 60_000, true).unwrap(), vec![id]);
        assert!(due(&conn, 10 * hour + 60_000, true).unwrap().is_empty());
        // A failure a moment ago is not retried at once...
        record_failure(&conn, id, "timeout", 11 * hour).unwrap();
        assert!(due(&conn, 11 * hour + 60_000, false).unwrap().is_empty());
        assert_eq!(
            due(&conn, 11 * hour + RETRY_AFTER_MS, false).unwrap(),
            vec![id]
        );
        // ...and one switched off is not fetched by itself at all.
        set_auto_update(&conn, id, false).unwrap();
        assert!(due(&conn, 20 * hour, false).unwrap().is_empty());
        assert!(due(&conn, 20 * hour, true).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_panel_is_fetched_again_and_what_it_says_is_kept() {
        // A panel as Remnawave or Marzban answers: the list, and in its
        // headers the allowance, the expiry and how often to come back.
        use crate::proxy::{
            testkit::{HttpOrigin, OriginBehavior},
            upstream::TlsSettings,
            vless::subscription::fetch_with_meta,
        };
        let body = format!(
            "{}\n{}",
            vless("a.example", 443, UUID_A, "Germany"),
            vless("b.example", 443, UUID_A, "Netherlands")
        );
        let mut behavior = OriginBehavior::text(&body);
        behavior.headers = vec![
            (
                "subscription-userinfo".into(),
                "upload=1024; download=271795136; total=0; expire=1796473286".into(),
            ),
            ("profile-update-interval".into(), "3".into()),
            ("profile-title".into(), "base64:M0FMVVBBIFZQTg==".into()),
        ];
        let (origin, roots) = HttpOrigin::start_tls(behavior, "localhost").await;
        let address =
            url::Url::parse(&format!("https://localhost:{}/sub/token", origin.port())).unwrap();
        let tls = TlsSettings::with_roots(roots).unwrap();
        let fetched = fetch_with_meta(&address, None, &tls, None, None)
            .await
            .unwrap();
        assert_eq!(fetched.meta.update_hours, Some(3));

        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let url = address.to_string();
        let id = remember(
            &conn,
            &vault,
            &NewSubscription {
                url: &url,
                device: false,
                trusted: None,
                allow_insecure: false,
                group: "",
            },
            1,
        )
        .unwrap();
        let keys = read(&fetched.text);
        let applied = apply(&mut conn, &vault, id, &keys, 0, &fetched.meta, "", 5)
            .unwrap()
            .unwrap();
        assert_eq!(applied.added, 2);
        let listed = &list(&conn).unwrap()[0];
        assert_eq!(listed.title, "3ALUPA VPN");
        assert_eq!(
            (listed.upload, listed.download),
            (Some(1024), Some(271_795_136))
        );
        // 0: unlimited.
        assert_eq!(listed.total, Some(0));
        assert_eq!(listed.expire, Some(1_796_473_286));
        assert_eq!(listed.interval_hours, 3);
        assert_eq!(listed.host, "localhost");
        // Due again only once its own interval has passed.
        assert!(due(&conn, 5 + 2 * 3_600_000, false).unwrap().is_empty());
        assert_eq!(due(&conn, 5 + 3 * 3_600_000, false).unwrap(), vec![id]);
    }

    #[test]
    fn provider_pools_keep_aliases_and_survive_a_flat_refresh() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let batch = read(
            &[
                vless("shared.example", 443, UUID_A, "Legacy saved"),
                vless("shared.example", 443, UUID_A, "Second alias"),
                vless("shared.example", 443, UUID_B, "Different credentials"),
                vless("ai.example", 443, UUID_A, "AI"),
                vless("eu.example", 443, UUID_A, "EU"),
            ]
            .join("\n"),
        );
        apply(&mut conn, &vault, id, &batch, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        let proxy_id = |conn: &Connection, label: &str| -> i64 {
            conn.query_row("SELECT id FROM proxies WHERE name=?1", [label], |row| {
                row.get(0)
            })
            .unwrap()
        };
        let member_ids = |conn: &Connection, label: &str| -> Vec<i64> {
            conn.prepare("SELECT m.proxy_id FROM proxy_subscription_pools p JOIN proxy_subscription_pool_members m USING (subscription_id,pool_key) WHERE p.subscription_id=?1 AND p.label=?2 ORDER BY m.proxy_id")
                .unwrap().query_map(params![id, label], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
        };
        let fingerprint = |i: usize| super::super::subformat::route_fingerprint(&batch[i].link());
        let pools = [
            ObservedXrayPool {
                remarks: "Server for AI".into(),
                tag: "pool-ai".into(),
                routes: vec![fingerprint(0), fingerprint(3)],
            },
            ObservedXrayPool {
                remarks: "EU Auto".into(),
                tag: "pool-eu".into(),
                routes: vec![fingerprint(1), fingerprint(4)],
            },
        ];
        let shared = proxy_id(&conn, "Legacy saved");
        let other_uuid = proxy_id(&conn, "Different credentials");
        let applied = apply_with_pools(
            &mut conn,
            &vault,
            id,
            &batch,
            0,
            &meta(100),
            "VPN",
            15,
            Feed::Complete(Some(&pools)),
        )
        .unwrap()
        .unwrap();
        assert_eq!((applied.added, applied.updated, applied.missing), (0, 0, 0));
        assert_eq!(
            member_ids(&conn, "Server for AI"),
            [shared, proxy_id(&conn, "AI")]
        );
        assert_eq!(
            member_ids(&conn, "EU Auto"),
            [shared, proxy_id(&conn, "EU")]
        );
        assert!(!member_ids(&conn, "EU Auto").contains(&other_uuid));
        apply_with_pools(
            &mut conn,
            &vault,
            id,
            &batch[..1],
            1,
            &meta(100),
            "VPN",
            16,
            Feed::Refresh(Some(&pools)),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            member_ids(&conn, "Server for AI"),
            [shared, proxy_id(&conn, "AI")]
        );
        apply(&mut conn, &vault, id, &batch, 0, &meta(100), "VPN", 20)
            .unwrap()
            .unwrap();
        assert_eq!(
            member_ids(&conn, "Server for AI"),
            [shared, proxy_id(&conn, "AI")]
        );
        assert_eq!(proxy_id(&conn, "Legacy saved"), shared);
    }

    #[test]
    fn replace_pools_updates_matched_pools_when_another_pool_is_unmatched() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let batch = read(&vless("ai.example", 443, UUID_A, "AI"));
        apply(&mut conn, &vault, id, &batch, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        let fp = super::super::subformat::route_fingerprint(&batch[0].link());
        let pools = [
            ObservedXrayPool {
                remarks: "Server for AI".into(),
                tag: "pool-ai".into(),
                routes: vec![fp],
            },
            ObservedXrayPool {
                remarks: "Empty".into(),
                tag: "pool-empty".into(),
                routes: vec![[9u8; 32]],
            },
        ];
        apply_with_pools(
            &mut conn,
            &vault,
            id,
            &batch,
            0,
            &meta(100),
            "VPN",
            15,
            Feed::Complete(Some(&pools)),
        )
        .unwrap()
        .unwrap();
        let saved = list_pools(&conn).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].label, "Server for AI");
        assert_eq!(saved[0].members.len(), 1);
    }

    #[test]
    fn forgetting_a_subscription_keeps_its_keys() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let keys = read(&vless("a.example", 443, UUID_A, "Germany"));
        apply(&mut conn, &vault, id, &keys, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        assert!(delete(&conn, &vault, id).unwrap());
        assert!(list(&conn).unwrap().is_empty());
        let profiles = store::list(&conn).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].subscription_id, None);
        assert!(!delete(&conn, &vault, id).unwrap());
    }

    #[test]
    fn feed_cut_at_the_key_limit_does_not_retire_unseen_profiles() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let last = vless("tail.example", 443, UUID_B, "Last");
        apply(&mut conn, &vault, id, &read(&last), 0, &meta(100), "VPN", 2)
            .unwrap()
            .unwrap();
        let first = vless("first.example", 443, UUID_A, "First");
        let text = format!(
            "{first}\n{}{last}",
            "unsupported://node\n".repeat(keys::MAX_KEYS - 1)
        );
        let parsed = keys::read_limited(&text, false);
        assert!(parsed.truncated);
        let accepted: Vec<_> = parsed
            .keys
            .into_iter()
            .filter_map(|k| k.outcome.ok())
            .collect();
        let report = apply_with_pools(
            &mut conn,
            &vault,
            id,
            &accepted,
            keys::MAX_KEYS - 1,
            &meta(101),
            "VPN",
            3,
            Feed::Truncated,
        )
        .unwrap()
        .unwrap();
        assert!(report.truncated);
        assert_eq!(report.added, 1);
        assert_eq!(report.missing, 0);
        let profiles = store::list(&conn).unwrap();
        assert_eq!(profiles.len(), 2);
        assert!(profiles.iter().all(|p| !p.subscription_missing));
        let full = apply(&mut conn, &vault, id, &accepted, 0, &meta(102), "VPN", 4)
            .unwrap()
            .unwrap();
        assert_eq!(full.missing, 1);
    }

    #[test]
    fn interval_clamping_and_backward_clock_skew_keep_updates_scheduled() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 0).unwrap();
        let hour = 3_600_000i64;

        // Extreme interval values are clamped on write.
        let zero = SubscriptionMeta {
            update_hours: Some(0),
            ..SubscriptionMeta::default()
        };
        record_success(&conn, id, &zero, 10 * hour).unwrap();
        assert_eq!(list(&conn).unwrap()[0].interval_hours, MIN_INTERVAL_HOURS);
        assert!(due(&conn, 10 * hour + hour / 2, false).unwrap().is_empty());
        assert_eq!(due(&conn, 11 * hour, false).unwrap(), vec![id]);

        let huge = SubscriptionMeta {
            update_hours: Some(99_999),
            ..SubscriptionMeta::default()
        };
        record_success(&conn, id, &huge, 10 * hour).unwrap();
        assert_eq!(list(&conn).unwrap()[0].interval_hours, MAX_INTERVAL_HOURS);

        // Even if SQLite holds a corrupted 0 interval, due() clamps it to >= 1h.
        conn.execute(
            "UPDATE proxy_subscriptions SET interval_hours = 0 WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert!(due(&conn, 10 * hour + 1_000, false).unwrap().is_empty());
        assert_eq!(due(&conn, 11 * hour, false).unwrap(), vec![id]);

        // If the system clock jumps behind updated_at/attempted_at, the subscription
        // becomes due instead of stalling until wall time catches up.
        assert_eq!(due(&conn, 5 * hour, false).unwrap(), vec![id]);
        record_failure(&conn, id, "timeout", 12 * hour).unwrap();
        assert_eq!(due(&conn, 5 * hour, false).unwrap(), vec![id]);
    }

    #[test]
    fn large_subscription_chunking_and_rollback_preserve_existing_keys() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();

        let total = SQL_CHUNK + 120;
        let text: String = (0..total)
            .map(|i| vless(&format!("n{i}.example"), 443, UUID_A, &format!("Node {i}")))
            .collect::<Vec<_>>()
            .join("\n");
        let keys = read(&text);
        assert_eq!(keys.len(), total);
        let first = apply(&mut conn, &vault, id, &keys, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        assert_eq!((first.added, first.missing), (total, 0));

        // Retaining only 50 keys marks >SQL_CHUNK missing cleanly across chunks.
        let second = apply(&mut conn, &vault, id, &keys[..50], 0, &meta(200), "VPN", 20)
            .unwrap()
            .unwrap();
        assert_eq!(second.missing, (total - 50) as u32);
        assert_eq!(store::count(&conn).unwrap(), total as i64);

        // If country filter matches nothing, existing keys and updated_at stay intact.
        conn.execute(
            "UPDATE proxy_subscriptions SET vless_countries = 'ZZ' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert_eq!(
            apply(&mut conn, &vault, id, &keys[..50], 0, &meta(300), "VPN", 30).unwrap(),
            Err("no_countries")
        );
        let sub = &list(&conn).unwrap()[0];
        assert_eq!(sub.updated_at, Some(20));
        assert_eq!(sub.last_error.as_deref(), Some("no_countries"));

        // If record_success fails inside the transaction, the whole apply rolls back.
        conn.execute(
            "UPDATE proxy_subscriptions SET vless_countries = NULL WHERE id = ?1",
            [id],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_record_success BEFORE UPDATE OF updated_at ON proxy_subscriptions
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        let extra = read(&vless("new.example", 443, UUID_B, "New"));
        assert!(apply(&mut conn, &vault, id, &extra, 0, &meta(400), "VPN", 40).is_err());
        assert_eq!(store::count(&conn).unwrap(), total as i64);
        assert_eq!(list(&conn).unwrap()[0].updated_at, Some(20));
    }

    #[test]
    fn delete_and_remember_roll_back_atomically_on_trigger_failure() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        let keys = read(&vless("a.example", 443, UUID_A, "A"));
        apply(&mut conn, &vault, id, &keys, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        let pid = store::list(&conn).unwrap()[0].id;
        // Mark the key missing, then simulate DELETE failure on proxy_subscriptions.
        conn.execute(
            "UPDATE proxies SET subscription_missing = 1 WHERE id = ?1",
            [pid],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_sub_delete BEFORE DELETE ON proxy_subscriptions
             BEGIN SELECT RAISE(ABORT, 'simulated delete failure'); END;",
        )
        .unwrap();
        assert!(delete(&conn, &vault, id).is_err());
        assert_eq!(list(&conn).unwrap().len(), 1);
        assert!(
            store::get(&conn, pid)
                .unwrap()
                .unwrap()
                .subscription_missing
        );
        assert!(source(&conn, &vault, id).unwrap().is_some());

        // Simulate dropped-table failure during re-add (remember).
        conn.execute(
            "INSERT INTO proxy_subscription_dropped (subscription_id, kind, host, port) VALUES (?1, 'vless', 'a.example', 443)",
            [id],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_drop_clear BEFORE DELETE ON proxy_subscription_dropped
             BEGIN SELECT RAISE(ABORT, 'simulated drop clear failure'); END;",
        )
        .unwrap();
        let changed = NewSubscription {
            device: false,
            group: "Other",
            ..new()
        };
        assert!(remember(&conn, &vault, &changed, 2).is_err());
        let after = source(&conn, &vault, id).unwrap().unwrap();
        assert!(after.device);
        assert_eq!(after.group, "VPN");
    }

    #[test]
    fn list_counts_match_across_two_thousand_profiles() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let s1 = remember(&conn, &vault, &new(), 1).unwrap();
        let s2 = remember(
            &conn,
            &vault,
            &NewSubscription {
                url: "https://panel2.example/sub",
                ..new()
            },
            2,
        )
        .unwrap();
        let s_empty = remember(
            &conn,
            &vault,
            &NewSubscription {
                url: "https://empty.example/sub",
                ..new()
            },
            3,
        )
        .unwrap();
        let text1: String = (0..1200)
            .map(|i| vless(&format!("a{i}.example"), 443, UUID_A, &format!("A{i}")))
            .collect::<Vec<_>>()
            .join("\n");
        let text2: String = (0..800)
            .map(|i| vless(&format!("b{i}.example"), 443, UUID_B, &format!("B{i}")))
            .collect::<Vec<_>>()
            .join("\n");
        let keys1 = read(&text1);
        let keys2 = read(&text2);
        apply(&mut conn, &vault, s1, &keys1, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        apply(&mut conn, &vault, s2, &keys2, 0, &meta(100), "VPN", 10)
            .unwrap()
            .unwrap();
        apply(
            &mut conn,
            &vault,
            s1,
            &keys1[..800],
            0,
            &meta(100),
            "VPN",
            20,
        )
        .unwrap()
        .unwrap();
        let listed = list(&conn).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(
            (listed[0].id, listed[0].keys, listed[0].missing),
            (s1, 1000, 200)
        );
        assert_eq!(
            (listed[1].id, listed[1].keys, listed[1].missing),
            (s2, 800, 0)
        );
        assert_eq!(
            (listed[2].id, listed[2].keys, listed[2].missing),
            (s_empty, 0, 0)
        );
    }

    #[test]
    fn json_each_bulk_updates_and_remember_dropped_across_varied_sizes() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let id = remember(&conn, &vault, &new(), 1).unwrap();
        remember_dropped(&conn, &[]).unwrap();

        // Varied batch sizes (1, 7, SQL_CHUNK + 15) reuse the same cached SQL cleanly.
        let total = SQL_CHUNK + 15;
        let text: String = (0..total)
            .map(|i| vless(&format!("j{i}.example"), 443, UUID_A, &format!("J{i}")))
            .collect::<Vec<_>>()
            .join("\n");
        let keys = read(&text);
        for size in [1usize, 7, total] {
            let applied = apply_with_pools(
                &mut conn,
                &vault,
                id,
                &keys[..size],
                0,
                &meta(100),
                "VPN",
                size as i64,
                Feed::Complete(Some(&[])),
            )
            .unwrap()
            .unwrap();
            assert_eq!(applied.missing, 0);
        }

        // Shrink to 3 keys, then restore all keys (clearing subscription_missing via json_each).
        let shrunk = apply(&mut conn, &vault, id, &keys[..3], 0, &meta(200), "VPN", 600)
            .unwrap()
            .unwrap();
        assert_eq!(shrunk.missing, (total - 3) as u32);
        let restored = apply(&mut conn, &vault, id, &keys, 0, &meta(300), "VPN", 700)
            .unwrap()
            .unwrap();
        assert_eq!(restored.missing, 0);

        // remember_dropped handles >SQL_CHUNK IDs in a single bound json_each statement
        // and prevents those keys from returning on the next apply.
        let all_ids: Vec<i64> = store::list(&conn)
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(all_ids.len(), total);
        remember_dropped(&conn, &all_ids[..total - 2]).unwrap();
        let json_ids = id_list(&all_ids[..total - 2]).unwrap();
        conn.execute(
            "DELETE FROM proxies WHERE id IN (SELECT value FROM json_each(?1))",
            [json_ids],
        )
        .unwrap();
        assert_eq!(store::count(&conn).unwrap(), 2);
        let reapplied = apply(&mut conn, &vault, id, &keys, 0, &meta(400), "VPN", 800)
            .unwrap()
            .unwrap();
        assert_eq!(reapplied.added, 0);
        assert_eq!(store::count(&conn).unwrap(), 2);
        assert_eq!(dropped(&conn, id).unwrap().len(), total - 2);
    }
}
