//! Persistence of proxy profiles, routing rules and check history.
//!
//! Passwords never reach SQLite in readable form: the `secret` column holds
//! only what the OS vault returned (DPAPI on Windows), and nothing in this
//! module logs or returns a password except [`upstream`], which hands it to
//! the code that opens connections.
//!
//! The secret of a VLESS profile is its whole link - the user id and the
//! keys are in it - kept the same way. The row itself holds only the
//! server's address.

use rusqlite::{params, Connection, OptionalExtension, Row};

use super::{
    model::{CheckResult, PasswordChange, ProxyDraft, ProxyKind, ProxyProfile, Reliability},
    rules::{RuleAction, RulePool, SiteRule},
    upstream::{Credentials, Upstream},
};
use crate::{
    security::{Secret, SecretVault, VaultError},
    storage::{now_ms, Error, Result},
};

/// Checks kept per proxy.
pub const CHECK_HISTORY: i64 = 50;
/// Checks the reliability figure is computed from.
pub const RELIABILITY_WINDOW: i64 = 20;
/// Upper bound on stored proxies (a pasted list can be large; the UI and the
/// rotation pool stay responsive well beyond this).
pub const MAX_PROXIES: i64 = 20_000;
pub const MAX_RULES: i64 = 2_000;
/// Keep the regression fixture above the old interpolation boundary.
#[cfg(test)]
const SQL_CHUNK: usize = 500;

const COLUMNS: &str = "id, name, scheme, host, port, username, secret IS NOT NULL, group_name, \
                       favorite, notes, position, created_at, updated_at, last_check, enabled, \
                       subscription_id, subscription_missing";

fn profile_from(row: &Row<'_>) -> rusqlite::Result<ProxyProfile> {
    let scheme: String = row.get(2)?;
    let last_check = row
        .get_ref(13)?
        .as_str()
        .ok()
        .and_then(|text| serde_json::from_str(text).ok());
    Ok(ProxyProfile {
        id: row.get(0)?,
        name: row.get(1)?,
        // Unknown schemes cannot be stored through this module; treat a
        // foreign value as plain HTTP rather than failing the whole list.
        kind: ProxyKind::parse(&scheme).unwrap_or_default(),
        host: row.get(3)?,
        port: row.get::<_, i64>(4)?.clamp(0, 65535) as u16,
        username: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        has_password: row.get(6)?,
        group: row.get(7)?,
        favorite: row.get(8)?,
        notes: row.get(9)?,
        position: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
        last_check,
        reliability: Reliability::default(),
        detail: String::new(),
        enabled: row.get(14)?,
        subscription_id: row.get(15)?,
        subscription_missing: row.get(16)?,
    })
}

// Keep the window by (time, ID), even for malformed rows. An unreadable
// observation counts as neither success nor failure. CASE short-circuits
// before json_type so one invalid document cannot abort the entire list.
const CHECK_SCORE: &str = "CASE WHEN typeof(data) = 'text' AND json_valid(data)
    THEN CASE json_type(data, '$.ok') WHEN 'true' THEN 1 WHEN 'false' THEN 0 END END";

fn fill_reliability(conn: &Connection, profiles: &mut [ProxyProfile]) -> Result<()> {
    if profiles.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT proxy_id, COALESCE(SUM(score), 0), COUNT(score) FROM (
             SELECT proxy_id, {CHECK_SCORE} AS score FROM (
                 SELECT proxy_id, data,
                        ROW_NUMBER() OVER (PARTITION BY proxy_id ORDER BY checked_at DESC, id DESC) AS n
                 FROM proxy_checks
             ) WHERE n <= ?1
         ) GROUP BY proxy_id"
    ))?;
    let rows = stmt.query_map([RELIABILITY_WINDOW], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            Reliability {
                ok: row.get(1)?,
                total: row.get(2)?,
            },
        ))
    })?;
    let by_id = rows.collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
    for profile in profiles {
        if let Some(reliability) = by_id.get(&profile.id) {
            profile.reliability = *reliability;
        }
    }
    Ok(())
}

/// All proxies in display order.
pub fn list(conn: &Connection) -> Result<Vec<ProxyProfile>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM proxies ORDER BY position, id"
    ))?;
    let mut profiles = stmt
        .query_map([], profile_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    fill_reliability(conn, &mut profiles)?;
    Ok(profiles)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<ProxyProfile>> {
    let Some(mut profile) = conn
        .prepare_cached(&format!("SELECT {COLUMNS} FROM proxies WHERE id = ?1"))?
        .query_row([id], profile_from)
        .optional()?
    else {
        return Ok(None);
    };
    // Use proxy_checks_proxy for the selected row instead of ranking all
    // checks of all subscriptions on each single-profile operation.
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {CHECK_SCORE} FROM (
             SELECT data FROM proxy_checks WHERE proxy_id = ?1
             ORDER BY checked_at DESC, id DESC LIMIT ?2
         )"
    ))?;
    let mut rows = stmt.query(params![id, RELIABILITY_WINDOW])?;
    while let Some(row) = rows.next()? {
        if let Some(ok) = row.get::<_, Option<bool>>(0)? {
            profile.reliability.total += 1;
            profile.reliability.ok += u32::from(ok);
        }
    }
    Ok(Some(profile))
}

pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM proxies", [], |row| row.get(0))?)
}

fn vault_error(err: VaultError) -> Error {
    Error::Invalid(err.to_string())
}

fn protect(vault: &dyn SecretVault, password: &PasswordChange) -> Result<Option<Vec<u8>>> {
    match password {
        PasswordChange::Set(secret) => vault.protect(secret).map(Some).map_err(vault_error),
        PasswordChange::Keep | PasswordChange::Clear => Ok(None),
    }
}

fn next_position(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(position), 0) + 1 FROM proxies",
        [],
        |row| row.get(0),
    )?)
}

/// Is there already a proxy with this kind, address and user name?
pub fn find_identity(
    conn: &Connection,
    kind: ProxyKind,
    host: &str,
    port: u16,
    username: &str,
) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT id FROM proxies
             WHERE scheme = ?1 AND host = ?2 AND port = ?3 AND COALESCE(username, '') = ?4
             LIMIT 1",
        )?
        .query_row(params![kind.as_str(), host, port, username], |row| {
            row.get(0)
        })
        .optional()?)
}

/// Stores a new proxy at `position` and returns its id. Caller checks
/// [`MAX_PROXIES`] so bulk paths can count once.
fn insert_at(
    conn: &Connection,
    vault: &dyn SecretVault,
    draft: &ProxyDraft,
    position: i64,
) -> Result<i64> {
    let secret = protect(vault, &draft.password)?;
    let now = now_ms();
    // The id is explicit and higher than any id ever used: it names the
    // separate storage of tabs bound to this proxy, which a later proxy must
    // not inherit (the schema refuses anything else).
    conn.prepare_cached(
        "INSERT INTO proxies (id, name, scheme, host, port, username, secret, group_name,
                              favorite, notes, position, created_at, updated_at)
         VALUES ((SELECT last + 1 FROM proxy_ids), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                 ?11, ?11)",
    )?
    .execute(params![
        draft.name,
        draft.kind.as_str(),
        draft.host,
        draft.port,
        (!draft.username.is_empty()).then_some(&draft.username),
        secret,
        draft.group,
        draft.favorite,
        draft.notes,
        position,
        now,
    ])?;
    Ok(conn.last_insert_rowid())
}

/// Stores a new proxy and returns its id.
pub fn insert(conn: &Connection, vault: &dyn SecretVault, draft: &ProxyDraft) -> Result<i64> {
    if count(conn)? >= MAX_PROXIES {
        return Err(Error::Invalid(format!(
            "the proxy list is full ({MAX_PROXIES} entries)"
        )));
    }
    insert_at(conn, vault, draft, next_position(conn)?)
}

/// Updates a proxy. Returns false if it does not exist.
pub fn update(
    conn: &mut Connection,
    vault: &dyn SecretVault,
    id: i64,
    draft: &ProxyDraft,
) -> Result<bool> {
    let secret = protect(vault, &draft.password)?;
    let username = (!draft.username.is_empty()).then_some(&draft.username);
    // Both statements commit together: a crash between them must never
    // leave the row's columns changed with its secret stale, or the other
    // way around.
    let tx = conn.transaction()?;
    let changed = tx
        .prepare_cached(
            "UPDATE proxies SET name = ?2, scheme = ?3, host = ?4, port = ?5, username = ?6,
                                group_name = ?7, favorite = ?8, notes = ?9, updated_at = ?10
             WHERE id = ?1",
        )?
        .execute(params![
            id,
            draft.name,
            draft.kind.as_str(),
            draft.host,
            draft.port,
            username,
            draft.group,
            draft.favorite,
            draft.notes,
            now_ms(),
        ])?;
    if changed == 0 {
        return Ok(false);
    }
    match &draft.password {
        PasswordChange::Keep => {
            // A password without a user name is meaningless; drop it with
            // the name. (The secret of a VLESS profile is its link, which
            // has no user name beside it.)
            if username.is_none() && !draft.kind.is_key() {
                tx.execute("UPDATE proxies SET secret = NULL WHERE id = ?1", [id])?;
            }
        }
        PasswordChange::Clear => {
            tx.execute("UPDATE proxies SET secret = NULL WHERE id = ?1", [id])?;
        }
        PasswordChange::Set(_) => {
            tx.execute(
                "UPDATE proxies SET secret = ?2 WHERE id = ?1",
                params![id, secret],
            )?;
        }
    }
    tx.commit()?;
    Ok(true)
}

// A single bound array keeps the SQL stable and makes each group update
// atomic even when the selection exceeds SQLite's parameter limit.
fn id_list(ids: &[i64]) -> Result<String> {
    serde_json::to_string(ids).map_err(|err| Error::Invalid(err.to_string()))
}

/// What should happen to a rule whose assigned proxy is being deleted.
#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuleResolutionAction {
    Proxy,
    Direct,
    Disable,
}

#[derive(serde::Deserialize, Clone, Debug)]
pub struct RuleResolution {
    pub rule_id: i64,
    pub action: RuleResolutionAction,
    #[serde(default)]
    pub proxy_id: Option<i64>,
}

/// Deletes proxies while preserving rules that used them: applies any explicit
/// `resolutions` (reassigning to a surviving proxy, switching explicitly to
/// direct, or disabling), and disables any remaining referencing rules with
/// `proxy_id = NULL` instead of cascading or silently changing to direct.
pub fn delete_with_resolution(
    conn: &Connection,
    ids: &[i64],
    resolutions: &[RuleResolution],
) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let deleted_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
    let resolution_by_rule: std::collections::HashMap<i64, &RuleResolution> =
        resolutions.iter().map(|r| (r.rule_id, r)).collect();
    let tx = conn.unchecked_transaction()?;
    let selection = id_list(ids)?;
    let affected = {
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM proxy_rules WHERE proxy_id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = stmt.query_map([&selection], |row| row.get::<_, i64>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    {
        let mut disable =
            tx.prepare_cached("UPDATE proxy_rules SET enabled = 0, proxy_id = NULL WHERE id = ?1")?;
        let mut set_direct = tx.prepare_cached(
            "UPDATE proxy_rules SET action = 'direct', proxy_id = NULL WHERE id = ?1",
        )?;
        let mut reassign =
            tx.prepare_cached("UPDATE proxy_rules SET proxy_id = ?2 WHERE id = ?1")?;
        let mut proxy_exists =
            tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM proxies WHERE id = ?1)")?;
        for rule_id in affected {
            match resolution_by_rule.get(&rule_id).copied() {
                Some(r) if r.action == RuleResolutionAction::Proxy => {
                    let Some(next_id) = r.proxy_id.filter(|id| !deleted_set.contains(id)) else {
                        disable.execute([rule_id])?;
                        continue;
                    };
                    let exists: bool = proxy_exists.query_row([next_id], |row| row.get(0))?;
                    if exists {
                        reassign.execute(params![rule_id, next_id])?;
                    } else {
                        disable.execute([rule_id])?;
                    }
                }
                Some(r) if r.action == RuleResolutionAction::Direct => {
                    set_direct.execute([rule_id])?;
                }
                _ => {
                    disable.execute([rule_id])?;
                }
            }
        }
    }

    // A key of a subscription is not brought back by its next update.
    super::subscriptions::remember_dropped(&tx, ids)?;
    let deleted = tx
        .prepare_cached("DELETE FROM proxies WHERE id IN (SELECT value FROM json_each(?1))")?
        .execute([selection])?;
    tx.commit()?;
    Ok(deleted)
}

/// Deletes proxies (their check history goes with them, and rules that used them
/// are disabled rather than deleted). Returns how many existed.
pub fn delete(conn: &Connection, ids: &[i64]) -> Result<usize> {
    delete_with_resolution(conn, ids, &[])
}

/// Switches proxies on or off (see `ProxyProfile::enabled`). Returns how
/// many exist. Nothing else about them changes: the rules that name them,
/// their place, group and history stay as they are.
pub fn set_enabled(conn: &Connection, ids: &[i64], enabled: bool) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut stmt = conn.prepare_cached(
        "UPDATE proxies SET enabled = ?1 WHERE id IN (SELECT value FROM json_each(?2))",
    )?;
    Ok(stmt.execute(params![enabled, id_list(ids)?])?)
}

pub fn set_favorite(conn: &Connection, ids: &[i64], favorite: bool) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let now = now_ms();
    let mut stmt = conn.prepare_cached(
        "UPDATE proxies SET favorite = ?1, updated_at = ?2
         WHERE id IN (SELECT value FROM json_each(?3))",
    )?;
    Ok(stmt.execute(params![favorite, now, id_list(ids)?])?)
}

pub fn set_group(conn: &Connection, ids: &[i64], group: &str) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let group: String = group.trim().chars().take(super::model::MAX_GROUP).collect();
    let now = now_ms();
    let mut stmt = conn.prepare_cached(
        "UPDATE proxies SET group_name = ?1, updated_at = ?2
         WHERE id IN (SELECT value FROM json_each(?3))",
    )?;
    Ok(stmt.execute(params![group, now, id_list(ids)?])?)
}

/// Names of the groups in use, sorted.
pub fn groups(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT group_name FROM proxies WHERE group_name <> '' ORDER BY group_name COLLATE NOCASE",
    )?;
    let names = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(names)
}

/// Moves a proxy to `index` in the display order.
pub fn move_to(conn: &mut Connection, id: i64, index: usize) -> Result<()> {
    let tx = conn.transaction()?;
    let mut rows: Vec<(i64, i64)> = tx
        .prepare("SELECT id, position FROM proxies ORDER BY position, id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let Some(from) = rows.iter().position(|(candidate, _)| *candidate == id) else {
        return Ok(());
    };
    let to = index.min(rows.len() - 1);
    if to == from {
        return Ok(());
    }
    let dense = rows
        .iter()
        .enumerate()
        .all(|(i, (_, position))| *position == i as i64 + 1);
    let moved = rows.remove(from);
    rows.insert(to, moved);
    // Splicing one id into a new slot only changes the position of the
    // rows strictly between where it was and where it landed when positions
    // are contiguous. Gaps from deletions require renumbering once so
    // moving one row never collides with or reorders its neighbors.
    let (lo, hi) = if dense {
        (from.min(to), from.max(to))
    } else {
        (0, rows.len() - 1)
    };
    {
        let mut stmt = tx.prepare("UPDATE proxies SET position = ?2 WHERE id = ?1")?;
        for (offset, (moved_id, position)) in rows[lo..=hi].iter().enumerate() {
            let target = (lo + offset) as i64 + 1;
            if *position != target {
                stmt.execute(params![moved_id, target])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Result of storing an imported list.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct ImportOutcome {
    pub added: usize,
    /// Entries that already existed (same kind, address and user name).
    pub existing: usize,
    /// Ids of the added proxies.
    pub ids: Vec<i64>,
}

/// Stores validated drafts in one transaction, skipping proxies that exist.
pub fn import(
    conn: &mut Connection,
    vault: &dyn SecretVault,
    drafts: &[ProxyDraft],
) -> Result<ImportOutcome> {
    if drafts.is_empty() {
        return Ok(ImportOutcome::default());
    }
    let tx = conn.transaction()?;
    let mut existing = std::collections::HashSet::new();
    {
        let mut stmt =
            tx.prepare_cached("SELECT scheme, host, port, COALESCE(username, '') FROM proxies")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?.clamp(0, 65535) as u16,
                row.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            existing.insert(row?);
        }
    }
    let mut total = existing.len() as i64;
    let mut next_pos = next_position(&tx)?;
    let mut outcome = ImportOutcome::default();
    for draft in drafts {
        let key = (
            draft.kind.as_str().to_string(),
            draft.host.clone(),
            draft.port,
            draft.username.clone(),
        );
        if !existing.insert(key) {
            outcome.existing += 1;
            continue;
        }
        if total >= MAX_PROXIES {
            return Err(Error::Invalid(format!(
                "the proxy list is full ({MAX_PROXIES} entries)"
            )));
        }
        outcome.ids.push(insert_at(&tx, vault, draft, next_pos)?);
        next_pos += 1;
        total += 1;
        outcome.added += 1;
    }
    tx.commit()?;
    Ok(outcome)
}

/// Result of storing VPN keys.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct KeysOutcome {
    pub added: usize,
    /// Keys for a server that already had a profile, whose key was replaced.
    pub updated: usize,
    /// Keys that were stored already, unchanged.
    pub existing: usize,
    /// Ids of the added and updated profiles.
    pub ids: Vec<i64>,
    /// Ids of every profile the keys went to: added, updated and those
    /// that already had the same key.
    pub all_ids: Vec<i64>,
}

/// Manually pasted keys never take ownership of a subscription's profiles.
pub fn save_keys(
    conn: &mut Connection,
    vault: &dyn SecretVault,
    keys: &[super::keys::ServerKey],
    group: &str,
) -> Result<KeysOutcome> {
    let tx = conn.transaction()?;
    let outcome = save_keys_in(
        &tx,
        vault,
        &keys.iter().collect::<Vec<_>>(),
        group,
        None,
        None,
    )?;
    tx.commit()?;
    Ok(outcome)
}

pub(super) fn key_name(key: &super::keys::ServerKey) -> String {
    if key.name().is_empty() {
        super::model::format_endpoint(key.host(), key.port())
    } else {
        key.name().chars().take(super::model::MAX_NAME).collect()
    }
}

/// A host and port can serve many independent profiles. Reserve exact
/// matches before any updates, even when the server reordered the list.
/// Never guess which of several unrelated profiles should inherit a rule.
pub(super) fn save_keys_in(
    tx: &rusqlite::Transaction<'_>,
    vault: &dyn SecretVault,
    keys: &[&super::keys::ServerKey],
    group: &str,
    subscription: Option<i64>,
    mut pool_routes: Option<&mut std::collections::HashMap<[u8; 32], i64>>,
) -> Result<KeysOutcome> {
    use std::collections::{HashMap, HashSet};
    struct Candidate {
        id: i64,
        name: String,
        link: Option<Secret>,
    }
    let group: String = group.trim().chars().take(super::model::MAX_GROUP).collect();
    let mut outcome = KeysOutcome::default();
    let mut links = Vec::new();
    let mut positions = HashMap::<_, Vec<usize>>::new();
    let mut seen = HashSet::new();
    for &key in keys {
        let link = Secret::new(key.link());
        // Only a transient digest is needed to collapse exact duplicate lines.
        let digest = ring::digest::digest(&ring::digest::SHA256, link.expose().as_bytes());
        let mut fingerprint = [0u8; 32];
        fingerprint.copy_from_slice(digest.as_ref());
        // VLESS stores the label in the profile, outside its canonical URL.
        // One subscription can intentionally label the same route twice.
        let name = key_name(key);
        if !seen.insert((fingerprint, name.clone())) {
            outcome.existing += 1;
            continue;
        }
        let endpoint = (
            key.kind().as_str().to_string(),
            key.host().to_string(),
            key.port(),
        );
        positions.entry(endpoint).or_default().push(links.len());
        links.push((key, link, name));
    }
    let mut existing = HashMap::<_, Vec<Candidate>>::new();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT id,scheme,host,port,name,secret FROM proxies
            WHERE subscription_id IS ?1 AND scheme IN ('vless','hysteria2') ORDER BY id",
        )?;
        let mut rows = stmt.query([subscription])?;
        while let Some(row) = rows.next()? {
            let endpoint = (
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?.clamp(0, 65535) as u16,
            );
            if !positions.contains_key(&endpoint) {
                continue;
            }
            let link = row
                .get::<_, Option<Vec<u8>>>(5)?
                .and_then(|blob| vault.unprotect(&blob).ok());
            existing.entry(endpoint).or_default().push(Candidate {
                id: row.get(0)?,
                name: row.get(4)?,
                link,
            });
        }
    }
    let mut matches = vec![None; links.len()];
    for (endpoint, indices) in positions {
        let Some(rows) = existing.remove(&endpoint) else {
            continue;
        };
        let single = rows.len() == 1 && indices.len() == 1;
        let mut taken = vec![false; rows.len()];
        #[derive(Default)]
        struct Bucket {
            live: usize,
            positions: Vec<usize>,
        }
        let mut by_link_name: HashMap<(&[u8], &str), Bucket> = HashMap::new();
        let mut by_link: HashMap<&[u8], Bucket> = HashMap::new();
        let mut by_name: HashMap<&str, Bucket> = HashMap::new();
        for (pos, row) in rows.iter().enumerate() {
            if let Some(link) = row.link.as_ref() {
                let bytes = link.expose().as_bytes();
                let ln = by_link_name.entry((bytes, row.name.as_str())).or_default();
                ln.live += 1;
                ln.positions.push(pos);
                let l = by_link.entry(bytes).or_default();
                l.live += 1;
                l.positions.push(pos);
            }
            let n = by_name.entry(row.name.as_str()).or_default();
            n.live += 1;
            n.positions.push(pos);
        }
        fn mark_taken<'a>(
            rows: &'a [Candidate],
            pos: usize,
            taken: &mut [bool],
            by_link_name: &mut HashMap<(&'a [u8], &'a str), Bucket>,
            by_link: &mut HashMap<&'a [u8], Bucket>,
            by_name: &mut HashMap<&'a str, Bucket>,
        ) {
            taken[pos] = true;
            let row = &rows[pos];
            if let Some(link) = row.link.as_ref() {
                let bytes = link.expose().as_bytes();
                if let Some(entry) = by_link_name.get_mut(&(bytes, row.name.as_str())) {
                    entry.live = entry.live.saturating_sub(1);
                }
                if let Some(entry) = by_link.get_mut(bytes) {
                    entry.live = entry.live.saturating_sub(1);
                }
            }
            if let Some(entry) = by_name.get_mut(row.name.as_str()) {
                entry.live = entry.live.saturating_sub(1);
            }
        }
        // A labelled match has priority over the same URL under another
        // label. Still accept an unambiguous exact URL after a local rename.
        for require_label in [true, false] {
            for &i in &indices {
                if matches[i].is_some() {
                    continue;
                }
                let bytes = links[i].1.expose().as_bytes();
                let found = if require_label {
                    by_link_name
                        .get(&(bytes, links[i].2.as_str()))
                        .filter(|bucket| bucket.live == 1)
                        .and_then(|bucket| {
                            bucket.positions.iter().copied().find(|&pos| !taken[pos])
                        })
                } else {
                    by_link
                        .get(bytes)
                        .filter(|bucket| bucket.live == 1)
                        .and_then(|bucket| {
                            bucket.positions.iter().copied().find(|&pos| !taken[pos])
                        })
                };
                if let Some(pos) = found {
                    mark_taken(
                        &rows,
                        pos,
                        &mut taken,
                        &mut by_link_name,
                        &mut by_link,
                        &mut by_name,
                    );
                    matches[i] = Some((rows[pos].id, true));
                }
            }
        }
        for i in indices {
            if matches[i].is_some() {
                continue;
            }
            let found = if single {
                (!taken[0]).then_some(0)
            } else {
                by_name
                    .get(links[i].2.as_str())
                    .filter(|bucket| bucket.live == 1)
                    .and_then(|bucket| bucket.positions.iter().copied().find(|&pos| !taken[pos]))
            };
            if let Some(pos) = found {
                mark_taken(
                    &rows,
                    pos,
                    &mut taken,
                    &mut by_link_name,
                    &mut by_link,
                    &mut by_name,
                );
                matches[i] = Some((rows[pos].id, false));
            }
        }
    }
    let mut total = count(tx)?;
    let mut next_pos = next_position(tx)?;
    for ((key, secret, name), matched) in links.into_iter().zip(matches) {
        let unchanged = matches!(matched, Some((_, true)));
        let route = pool_routes
            .as_ref()
            .map(|_| super::subformat::route_fingerprint(secret.expose()));
        let id = match matched {
            Some((id, true)) => {
                outcome.existing += 1;
                id
            }
            Some((id, false)) => {
                let blob = vault.protect(&secret).map_err(vault_error)?;
                tx.prepare_cached(
                    "UPDATE proxies SET secret=?2, updated_at=?3, last_check=NULL,
                     name=COALESCE(?4,name) WHERE id=?1",
                )?
                .execute(params![
                    id,
                    blob,
                    now_ms(),
                    (!key.name().is_empty()).then_some(name)
                ])?;
                outcome.updated += 1;
                id
            }
            None => {
                if total >= MAX_PROXIES {
                    return Err(Error::Invalid(format!(
                        "the proxy list is full ({MAX_PROXIES} entries)"
                    )));
                }
                let draft = ProxyDraft {
                    name,
                    kind: key.kind(),
                    host: key.host().to_string(),
                    port: key.port(),
                    username: String::new(),
                    password: PasswordChange::Set(secret),
                    group: group.clone(),
                    favorite: false,
                    notes: String::new(),
                };
                outcome.added += 1;
                let id = insert_at(tx, vault, &draft, next_pos)?;
                next_pos += 1;
                total += 1;
                id
            }
        };
        if !unchanged {
            outcome.ids.push(id);
        }
        outcome.all_ids.push(id);
        if let (Some(routes), Some(route)) = (pool_routes.as_deref_mut(), route) {
            routes
                .entry(route)
                .and_modify(|previous| *previous = (*previous).min(id))
                .or_insert(id);
        }
    }
    Ok(outcome)
}

/// Why a stored proxy cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// The stored password cannot be decrypted here (another Windows user or
    /// another machine); it has to be entered again.
    SecretUnavailable,
}

fn upstream_from(
    vault: &dyn SecretVault,
    profile: &ProxyProfile,
    secret: Option<Vec<u8>>,
) -> std::result::Result<Upstream, Unusable> {
    if profile.kind.is_key() {
        // The link was read, and anything it asked consent for agreed to,
        // when it was added. A link that cannot be read any more - by the
        // vault, or by this version - leaves the profile unusable rather
        // than usable some other way.
        let link = secret
            .and_then(|blob| vault.unprotect(&blob).ok())
            .ok_or(Unusable::SecretUnavailable)?;
        let key = match profile.kind {
            ProxyKind::Hysteria2 => super::hysteria2::link::parse(link.expose(), true)
                .ok()
                .map(super::keys::ServerKey::Hysteria2),
            _ => super::vless::link::parse(link.expose(), true)
                .ok()
                .map(super::keys::ServerKey::Vless),
        }
        .ok_or(Unusable::SecretUnavailable)?;
        let (host, port) = (key.host().to_string(), key.port());
        let (vless, hysteria2) = match key {
            super::keys::ServerKey::Vless(config) => (Some(std::sync::Arc::new(config)), None),
            super::keys::ServerKey::Hysteria2(config) => (None, Some(std::sync::Arc::new(config))),
        };
        return Ok(Upstream {
            id: profile.id,
            name: profile.name.clone(),
            kind: profile.kind,
            host,
            port,
            credentials: None,
            vless,
            hysteria2,
        });
    }
    let credentials = if profile.username.is_empty() {
        None
    } else {
        let password = match secret {
            Some(blob) => vault
                .unprotect(&blob)
                .map_err(|_| Unusable::SecretUnavailable)?,
            None => Secret::default(),
        };
        Some(Credentials {
            username: profile.username.clone(),
            password,
        })
    };
    Ok(Upstream {
        id: profile.id,
        name: profile.name.clone(),
        kind: profile.kind,
        host: profile.host.clone(),
        port: profile.port,
        credentials,
        vless: None,
        hysteria2: None,
    })
}

/// Read just the requested manual profile and its password, without
/// computing reliability over the full checks table for each selection.
pub(super) fn portable_profile(
    conn: &Connection,
    vault: &dyn SecretVault,
    id: i64,
) -> Result<(ProxyProfile, Secret)> {
    let (profile, blob) = conn
        .prepare_cached(&format!(
            "SELECT {COLUMNS}, secret AS export_secret FROM proxies
         WHERE id = ?1 AND subscription_id IS NULL AND scheme IN ('http','https','socks5')"
        ))?
        .query_row([id], |row| {
            Ok((
                profile_from(row)?,
                row.get::<_, Option<Vec<u8>>>("export_secret")?,
            ))
        })?;
    let password = blob
        .as_deref()
        .map(|bytes| vault.unprotect(bytes))
        .transpose()
        .map_err(vault_error)?
        .unwrap_or_default();
    Ok((profile, password))
}

/// Everything needed to connect through proxy `id`, including its password.
pub fn upstream(
    conn: &Connection,
    vault: &dyn SecretVault,
    id: i64,
) -> Result<Option<std::result::Result<Upstream, Unusable>>> {
    let Some(profile) = get(conn, id)? else {
        return Ok(None);
    };
    let secret: Option<Vec<u8>> =
        conn.query_row("SELECT secret FROM proxies WHERE id = ?1", [id], |row| {
            row.get(0)
        })?;
    Ok(Some(upstream_from(vault, &profile, secret)))
}

/// All proxies ready for use, with the ones whose password cannot be read.
pub fn upstreams(
    conn: &Connection,
    vault: &dyn SecretVault,
) -> Result<Vec<(ProxyProfile, std::result::Result<Upstream, Unusable>)>> {
    let profiles = list(conn)?;
    let mut secrets = std::collections::HashMap::new();
    {
        let mut stmt =
            conn.prepare_cached("SELECT id, secret FROM proxies WHERE secret IS NOT NULL")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        for row in rows {
            let (id, blob) = row?;
            secrets.insert(id, blob);
        }
    }
    Ok(profiles
        .into_iter()
        .map(|mut profile| {
            let usable = upstream_from(vault, &profile, secrets.remove(&profile.id));
            let summary = match &usable {
                Ok(Upstream {
                    vless: Some(config),
                    ..
                }) => Some(config.summary()),
                Ok(Upstream {
                    hysteria2: Some(config),
                    ..
                }) => Some(config.summary()),
                _ => None,
            };
            if let Some(summary) = summary {
                profile.detail = summary;
            }
            (profile, usable)
        })
        .collect())
}

/// Stores the result of a check and trims the history.
pub fn record_check(conn: &Connection, id: i64, result: &CheckResult) -> Result<()> {
    let data = serde_json::to_string(result).map_err(|err| Error::Invalid(err.to_string()))?;
    // Works both on the DB worker and inside an existing transaction.
    conn.execute_batch("SAVEPOINT velocity_record_check")?;
    let outcome = write_check(conn, id, result.checked_at, &data).and_then(|()| {
        conn.execute_batch("RELEASE velocity_record_check")?;
        Ok(())
    });
    if outcome.is_err() {
        let _ =
            conn.execute_batch("ROLLBACK TO velocity_record_check; RELEASE velocity_record_check");
    }
    outcome
}

fn write_check(conn: &Connection, id: i64, checked_at: i64, data: &str) -> Result<()> {
    let updated = conn
        .prepare_cached("UPDATE proxies SET last_check = ?2 WHERE id = ?1")?
        .execute(params![id, data])?;
    if updated == 0 {
        // The proxy was deleted while it was being checked.
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO proxy_checks (proxy_id, checked_at, data) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![id, checked_at, data])?;
    conn.prepare_cached(
        "DELETE FROM proxy_checks WHERE proxy_id = ?1 AND id IN (
             SELECT id FROM proxy_checks WHERE proxy_id = ?1
             ORDER BY checked_at DESC, id DESC LIMIT -1 OFFSET ?2)",
    )?
    .execute(params![id, CHECK_HISTORY])?;
    Ok(())
}

/// Recent checks of a proxy, newest first.
pub fn checks(conn: &Connection, id: i64, limit: i64) -> Result<Vec<CheckResult>> {
    let mut stmt = conn.prepare_cached(
        "SELECT data FROM proxy_checks WHERE proxy_id = ?1
         ORDER BY checked_at DESC, id DESC LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![id, limit.clamp(1, CHECK_HISTORY)])?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        let Ok(text) = row.get_ref(0)?.as_str() else {
            continue;
        };
        if let Ok(result) = serde_json::from_str(text) {
            results.push(result);
        }
    }
    Ok(results)
}

// ------------------------------------------------------------------ rules --

fn rule_from(row: &Row<'_>) -> rusqlite::Result<SiteRule> {
    let action: String = row.get(3)?;
    let source: Option<i64> = row.get(7)?;
    let code: Option<String> = row.get(8)?;
    Ok(SiteRule {
        id: row.get(0)?,
        position: row.get(1)?,
        pattern: row.get(2)?,
        action: RuleAction::parse(&action).unwrap_or(RuleAction::Block),
        proxy_id: row.get(4)?,
        proxy_pool: code.map(|code| RulePool {
            subscription_id: source.unwrap_or(0),
            code,
        }),
        enabled: row.get(5)?,
        note: row.get(6)?,
    })
}

/// Rules in evaluation order.
pub fn list_rules(conn: &Connection) -> Result<Vec<SiteRule>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, position, pattern, action, proxy_id, enabled, note,
                proxy_pool_subscription_id, proxy_pool_code
         FROM proxy_rules ORDER BY position, id",
    )?;
    let rules = stmt
        .query_map([], rule_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rules)
}

/// Input for creating or changing a rule.
#[derive(serde::Deserialize, Clone, Debug)]
pub struct RuleInput {
    pub pattern: String,
    pub action: RuleAction,
    #[serde(default)]
    pub proxy_id: Option<i64>,
    #[serde(default)]
    pub proxy_pool: Option<RulePool>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub note: String,
}

const MAX_RULE_NOTE: usize = 200;

/// Built-in presets supply one domain per line. Keep the first occurrence
/// across chunk boundaries, and leave the normal rule editor's limit intact.
pub fn split_preset(input: &RuleInput) -> std::result::Result<Vec<RuleInput>, RuleError> {
    use super::rules::{Pattern, PatternError, MAX_PATTERNS_PER_RULE};
    let mut seen = std::collections::HashSet::new();
    let mut sites = Vec::new();
    for line in input
        .pattern
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let site = Pattern::parse(line)?.canonical();
        if seen.insert(site.clone()) {
            if sites.len() >= MAX_RULES as usize * MAX_PATTERNS_PER_RULE {
                return Err(RuleError::TooMany);
            }
            sites.push(site);
        }
    }
    if sites.is_empty() {
        return Err(PatternError::Empty.into());
    }
    let parts = sites.chunks(MAX_PATTERNS_PER_RULE);
    let total = parts.len();
    let name: String = input
        .note
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_RULE_NOTE + 1)
        .collect();
    Ok(parts
        .enumerate()
        .map(|(index, part)| {
            let suffix = if total > 1 {
                format!(" ({}/{total})", index + 1)
            } else {
                String::new()
            };
            // The suffix is ASCII. The label may contain Cyrillic or emoji.
            let limit = MAX_RULE_NOTE - suffix.len();
            let note = if let Some((end, _)) = name
                .char_indices()
                .nth(limit - 1)
                .filter(|_| name.chars().count() > limit)
            {
                let prefix = &name[..end];
                let label = prefix.rsplit_once(", ").map_or(prefix, |(whole, _)| whole);
                format!("{}…{suffix}", label.trim_end())
            } else {
                format!("{name}{suffix}")
            };
            RuleInput {
                pattern: part.join("\n"),
                action: input.action,
                proxy_id: input.proxy_id,
                proxy_pool: input.proxy_pool.clone(),
                enabled: input.enabled,
                note,
            }
        })
        .collect())
}

fn enabled_by_default() -> bool {
    true
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error("{0}")]
    Pattern(#[from] super::rules::PatternError),
    #[error("choose the proxy this rule should use")]
    MissingProxy,
    #[error("the chosen proxy does not exist")]
    UnknownProxy,
    #[error("there are too many rules")]
    TooMany,
}

impl RuleError {
    pub fn code(&self) -> &'static str {
        match self {
            RuleError::Pattern(_) => "bad_pattern",
            RuleError::MissingProxy => "missing_proxy",
            RuleError::UnknownProxy => "unknown_proxy",
            RuleError::TooMany => "too_many",
        }
    }
}

// Only accept country groups that actually exist in this subscription.
// The same parser drives the manager, switcher and live routing.
fn rule_group_exists(conn: &Connection, pool: &RulePool) -> Result<bool> {
    if pool.code.starts_with("pool:") {
        return Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM proxy_subscription_pools
              WHERE subscription_id = ?1 AND pool_key = ?2)",
            params![pool.subscription_id, pool.code],
            |row| row.get(0),
        )?);
    }
    if pool.code.len() != 2 || !pool.code.bytes().all(|c| c.is_ascii_uppercase()) {
        return Ok(false);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT name FROM proxies WHERE subscription_id = ?1 AND enabled = 1 AND subscription_missing = 0",
    )?;
    let mut rows = stmt.query([pool.subscription_id])?;
    while let Some(row) = rows.next()? {
        if super::service::region(&row.get::<_, String>(0)?).as_deref() == Some(pool.code.as_str())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A validated rule: canonical pattern text, a proxy only where the action
/// uses one, and a cleaned note.
type ValidRule = (String, Option<i64>, Option<RulePool>, String);

fn validate_rule(
    conn: &Connection,
    input: &RuleInput,
    existing: Option<i64>,
) -> Result<std::result::Result<ValidRule, RuleError>> {
    let pattern = match super::rules::parse_patterns(&input.pattern) {
        Ok(patterns) => patterns.join("\n"),
        Err(err) => return Ok(Err(err.into())),
    };
    let (proxy_id, proxy_pool) = match input.action {
        RuleAction::Proxy => match (input.proxy_id, &input.proxy_pool) {
            (Some(_), Some(_)) => return Ok(Err(RuleError::UnknownProxy)),
            (None, Some(pool)) => {
                let found = rule_group_exists(conn, pool)?;
                // A disappeared/deleted pool never becomes a concrete proxy
                // just because a note or the enabled flag was edited.
                if !found {
                    let retained: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM proxy_rules
                         WHERE id = ?1 AND COALESCE(proxy_pool_subscription_id, 0) = ?2
                         AND proxy_pool_code = ?3)",
                        params![existing, pool.subscription_id, pool.code],
                        |row| row.get(0),
                    )?;
                    if !retained {
                        return Ok(Err(RuleError::UnknownProxy));
                    }
                }
                (None, Some(pool.clone()))
            }
            (None, None) => return Ok(Err(RuleError::MissingProxy)),
            (Some(id), None) => {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM proxies WHERE id = ?1)",
                    [id],
                    |row| row.get(0),
                )?;
                if !exists {
                    return Ok(Err(RuleError::UnknownProxy));
                }
                (Some(id), None)
            }
        },
        RuleAction::Direct | RuleAction::Block => (None, None),
    };
    let note: String = input
        .note
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_RULE_NOTE)
        .collect();
    Ok(Ok((pattern, proxy_id, proxy_pool, note)))
}

pub fn insert_rule(
    conn: &Connection,
    input: &RuleInput,
) -> Result<std::result::Result<i64, RuleError>> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM proxy_rules", [], |row| row.get(0))?;
    if total >= MAX_RULES {
        return Ok(Err(RuleError::TooMany));
    }
    let position: i64 = conn.query_row(
        "SELECT COALESCE(MAX(position), 0) + 1 FROM proxy_rules",
        [],
        |row| row.get(0),
    )?;
    insert_rule_at(conn, input, position)
}

/// A preset selection is one edit. Roll back earlier rows on either a
/// validation failure or a database error, even at the rule limit.
pub fn insert_rules(
    conn: &mut Connection,
    inputs: &[RuleInput],
) -> Result<std::result::Result<(), RuleError>> {
    let tx = conn.transaction()?;
    let (total, last): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(MAX(position), 0) FROM proxy_rules",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if inputs.len() as i64 > MAX_RULES - total {
        return Ok(Err(RuleError::TooMany));
    }
    for (offset, input) in inputs.iter().enumerate() {
        if let Err(err) = insert_rule_at(&tx, input, last + offset as i64 + 1)? {
            return Ok(Err(err));
        }
    }
    tx.commit()?;
    Ok(Ok(()))
}

fn insert_rule_at(
    conn: &Connection,
    input: &RuleInput,
    position: i64,
) -> Result<std::result::Result<i64, RuleError>> {
    let (pattern, proxy_id, pool, note) = match validate_rule(conn, input, None)? {
        Ok(valid) => valid,
        Err(err) => return Ok(Err(err)),
    };
    conn.prepare_cached(
        "INSERT INTO proxy_rules (position, pattern, action, proxy_id, enabled, note,
             proxy_pool_subscription_id, proxy_pool_code)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![
        position,
        pattern,
        input.action.as_str(),
        proxy_id,
        input.enabled,
        note,
        pool.as_ref().map(|pool| pool.subscription_id),
        pool.as_ref().map(|pool| pool.code.as_str())
    ])?;
    Ok(Ok(conn.last_insert_rowid()))
}

/// Returns `Ok(false)` if the rule does not exist.
pub fn update_rule(
    conn: &Connection,
    id: i64,
    input: &RuleInput,
) -> Result<std::result::Result<bool, RuleError>> {
    let (pattern, proxy_id, pool, note) = match validate_rule(conn, input, Some(id))? {
        Ok(valid) => valid,
        Err(err) => return Ok(Err(err)),
    };
    let changed = conn
        .prepare_cached(
            "UPDATE proxy_rules SET pattern = ?2, action = ?3, proxy_id = ?4, enabled = ?5, note = ?6,
                proxy_pool_subscription_id = ?7, proxy_pool_code = ?8
             WHERE id = ?1",
        )?
        .execute(params![
            id,
            pattern,
            input.action.as_str(),
            proxy_id,
            input.enabled,
            note,
            pool.as_ref().map(|pool| pool.subscription_id).filter(|id| *id != 0),
            pool.as_ref().map(|pool| pool.code.as_str())
        ])?;
    Ok(Ok(changed > 0))
}

pub fn delete_rule(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute("DELETE FROM proxy_rules WHERE id = ?1", [id])? > 0)
}

/// Deletes only the confirmed snapshot of IDs, never rules added since then.
pub fn delete_rules(conn: &mut Connection, ids: &[i64]) -> Result<usize> {
    let tx = conn.transaction()?;
    let mut deleted = 0;
    {
        let mut stmt = tx.prepare_cached("DELETE FROM proxy_rules WHERE id = ?1")?;
        for id in ids {
            deleted += stmt.execute([id])?;
        }
    }
    tx.commit()?;
    Ok(deleted)
}

/// Moves a rule to `index` in the evaluation order.
pub fn move_rule(conn: &mut Connection, id: i64, index: usize) -> Result<()> {
    let tx = conn.transaction()?;
    let mut rows: Vec<(i64, i64)> = tx
        .prepare("SELECT id, position FROM proxy_rules ORDER BY position, id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let Some(from) = rows.iter().position(|(candidate, _)| *candidate == id) else {
        return Ok(());
    };
    let to = index.min(rows.len() - 1);
    if to == from {
        return Ok(());
    }
    let dense = rows
        .iter()
        .enumerate()
        .all(|(i, (_, position))| *position == i as i64 + 1);
    let moved = rows.remove(from);
    rows.insert(to, moved);
    // Splicing one id into a new slot only changes the position of the
    // rows strictly between where it was and where it landed, not the
    // whole table - which matters once there are many thousands of rows.
    // Older and deleted rules can leave gaps. Renumber once before relying on
    // the dense shortcut so moving one row does not reorder its neighbors.
    let (lo, hi) = if dense {
        (from.min(to), from.max(to))
    } else {
        (0, rows.len() - 1)
    };
    {
        let mut stmt = tx.prepare("UPDATE proxy_rules SET position = ?2 WHERE id = ?1")?;
        for (offset, (moved_id, position)) in rows[lo..=hi].iter().enumerate() {
            let target = (lo + offset) as i64 + 1;
            if *position != target {
                stmt.execute(params![moved_id, target])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Sends `site` (a pattern for a domain or an address) through a proxy with
/// a rule of its own at the top of the list - so that no broader rule above
/// it decides for the site - or, without a proxy, takes it out of the rules
/// that name it. Returns how many rules changed.
pub fn route_site(
    conn: &mut Connection,
    site: &str,
    proxy_id: Option<i64>,
) -> Result<std::result::Result<usize, RuleError>> {
    let existing = list_rules(conn)?;
    let Some(proxy_id) = proxy_id else {
        let tx = conn.transaction()?;
        let mut changed = 0;
        for rule in &existing {
            let patterns: Vec<&str> = super::rules::rule_patterns(&rule.pattern).collect();
            if !patterns.contains(&site) {
                continue;
            }
            let rest: Vec<&str> = patterns.into_iter().filter(|p| *p != site).collect();
            if rest.is_empty() {
                delete_rule(&tx, rule.id)?;
            } else {
                let input = RuleInput {
                    pattern: rest.join("\n"),
                    action: rule.action,
                    proxy_id: rule.proxy_id,
                    proxy_pool: rule.proxy_pool.clone(),
                    enabled: rule.enabled,
                    note: rule.note.clone(),
                };
                if let Err(err) = update_rule(&tx, rule.id, &input)? {
                    return Ok(Err(err));
                }
            }
            changed += 1;
        }
        tx.commit()?;
        return Ok(Ok(changed));
    };
    save_site_target(conn, site, &existing, Some(proxy_id), None)
}

pub fn route_site_pool(
    conn: &mut Connection,
    site: &str,
    pool: RulePool,
) -> Result<std::result::Result<usize, RuleError>> {
    let existing = list_rules(conn)?;
    save_site_target(conn, site, &existing, None, Some(pool))
}

fn save_site_target(
    conn: &mut Connection,
    site: &str,
    existing: &[SiteRule],
    proxy_id: Option<i64>,
    proxy_pool: Option<RulePool>,
) -> Result<std::result::Result<usize, RuleError>> {
    let input = RuleInput {
        pattern: site.to_string(),
        action: RuleAction::Proxy,
        proxy_id,
        proxy_pool,
        enabled: true,
        note: String::new(),
    };
    // A rule for this site alone is changed rather than repeated.
    let own = existing.iter().find(|rule| {
        let mut patterns = super::rules::rule_patterns(&rule.pattern);
        patterns.next() == Some(site) && patterns.next().is_none()
    });
    let id = match own {
        Some(rule) => {
            let input = RuleInput {
                note: rule.note.clone(),
                ..input
            };
            if let Err(err) = update_rule(conn, rule.id, &input)? {
                return Ok(Err(err));
            }
            rule.id
        }
        None => match insert_rule(conn, &input)? {
            Ok(id) => id,
            Err(err) => return Ok(Err(err)),
        },
    };
    move_rule(conn, id, 0)?;
    Ok(Ok(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        proxy::model::{CheckStatus, ProxyInput},
        security::vault::MemoryVault,
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    fn db() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    fn draft(host: &str, port: u32, user: &str, password: Option<&str>) -> ProxyDraft {
        ProxyInput {
            kind: Some(ProxyKind::Socks5),
            host: host.into(),
            port,
            username: user.into(),
            password: password.map(str::to_string),
            ..ProxyInput::default()
        }
        .validate()
        .unwrap()
    }

    /// A proxy's id names the separate cookie store of the tabs bound to
    /// it, so a new proxy must never get the id of a deleted one.
    #[test]
    fn ids_of_deleted_proxies_are_not_given_out_again() {
        let conn = db();
        let vault = MemoryVault::default();
        let first = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let second = insert(&conn, &vault, &draft("b.example", 1080, "", None)).unwrap();
        assert!(second > first);
        // The newest one goes away - the case in which SQLite on its own
        // would hand the same rowid out again.
        assert_eq!(delete(&conn, &[second]).unwrap(), 1);
        let third = insert(&conn, &vault, &draft("c.example", 1080, "", None)).unwrap();
        assert!(third > second, "id {second} was reused");
        // Even with every proxy deleted.
        assert_eq!(delete(&conn, &[first, third]).unwrap(), 2);
        let fourth = insert(&conn, &vault, &draft("d.example", 1080, "", None)).unwrap();
        assert!(fourth > third);
        // The schema itself refuses an insert that would reuse an id or
        // leave the choice to SQLite.
        for sql in [
            "INSERT INTO proxies (name, scheme, host, port, created_at, updated_at)
             VALUES ('x', 'http', 'x.example', 1, 0, 0)",
            "INSERT INTO proxies (id, name, scheme, host, port, created_at, updated_at)
             VALUES (1, 'x', 'http', 'x.example', 1, 0, 0)",
        ] {
            let err = conn.execute(sql, []).unwrap_err().to_string();
            assert!(err.contains("never reused"), "{err}");
        }
    }

    fn check(ok: bool, at: i64) -> CheckResult {
        CheckResult {
            checked_at: at,
            ok,
            status: if ok {
                CheckStatus::Ok
            } else {
                CheckStatus::Timeout
            },
            connect_ms: ok.then_some(40),
            tunnel_ms: ok.then_some(90),
            latency_ms: ok.then_some(120),
            total_ms: 300,
            external_ip: ok.then(|| "203.0.113.9".to_string()),
            country: ok.then(|| "NL".to_string()),
            source: ok.then(|| "check.example".to_string()),
            error: (!ok).then(|| "no answer".to_string()),
        }
    }

    #[test]
    fn insert_list_get() {
        let conn = db();
        let vault = MemoryVault::new();
        let a = insert(
            &conn,
            &vault,
            &draft("a.example", 1080, "alice", Some("pw")),
        )
        .unwrap();
        let b = insert(&conn, &vault, &draft("b.example", 1081, "", None)).unwrap();
        let all = list(&conn).unwrap();
        assert_eq!(all.iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(all[0].name, "a.example:1080");
        assert!(all[0].has_password);
        assert_eq!(all[0].username, "alice");
        assert!(!all[1].has_password);
        assert_eq!(all[1].username, "");
        assert_eq!(get(&conn, b).unwrap().unwrap().host, "b.example");
        assert!(get(&conn, 999).unwrap().is_none());
        assert_eq!(count(&conn).unwrap(), 2);
    }

    #[test]
    fn find_identity_matches_the_same_kind_host_port_and_username_only() {
        let conn = db();
        let vault = MemoryVault::new();
        let a = insert(
            &conn,
            &vault,
            &draft("a.example", 1080, "alice", Some("pw")),
        )
        .unwrap();
        insert(&conn, &vault, &draft("b.example", 1080, "", None)).unwrap();

        assert_eq!(
            find_identity(&conn, ProxyKind::Socks5, "a.example", 1080, "alice").unwrap(),
            Some(a)
        );
        // Any one field different from the stored identity: no match.
        assert_eq!(
            find_identity(&conn, ProxyKind::Http, "a.example", 1080, "alice").unwrap(),
            None
        );
        assert_eq!(
            find_identity(&conn, ProxyKind::Socks5, "a.example", 1081, "alice").unwrap(),
            None
        );
        assert_eq!(
            find_identity(&conn, ProxyKind::Socks5, "a.example", 1080, "bob").unwrap(),
            None
        );
        // An empty username is stored as NULL, not "" - the lookup's own
        // COALESCE must still treat them as the same identity.
        assert!(
            find_identity(&conn, ProxyKind::Socks5, "b.example", 1080, "")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn password_is_not_stored_in_readable_form() {
        let conn = db();
        let vault = MemoryVault::new();
        let password = "Tr0ub4dor&3-unique-marker";
        let id = insert(
            &conn,
            &vault,
            &draft("a.example", 1080, "alice", Some(password)),
        )
        .unwrap();

        // Nothing in any column of any table contains the password.
        let blob: Vec<u8> = conn
            .query_row("SELECT secret FROM proxies WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!blob
            .windows(password.len())
            .any(|window| window == password.as_bytes()));
        let dump: String = conn
            .query_row(
                "SELECT name || scheme || host || COALESCE(username, '') || notes || group_name
                 FROM proxies WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!dump.contains(password));
        // The UI-facing profile never carries it either.
        let profile = get(&conn, id).unwrap().unwrap();
        assert!(!serde_json::to_string(&profile).unwrap().contains(password));
        // It is recoverable only through the vault.
        let up = upstream(&conn, &vault, id).unwrap().unwrap().unwrap();
        assert_eq!(up.credentials.unwrap().password.expose(), password);
    }

    #[test]
    fn update_keeps_clears_and_replaces_the_password() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let id = insert(
            &conn,
            &vault,
            &draft("a.example", 1080, "alice", Some("one")),
        )
        .unwrap();
        let password = |conn: &Connection| {
            upstream(conn, &vault, id)
                .unwrap()
                .unwrap()
                .unwrap()
                .credentials
                .map(|c| c.password.expose().to_string())
        };

        // Keep: editing other fields leaves the password alone.
        let mut keep = draft("renamed.example", 1085, "alice", None);
        keep.name = "Renamed".into();
        assert!(update(&mut conn, &vault, id, &keep).unwrap());
        assert_eq!(password(&conn).as_deref(), Some("one"));
        let profile = get(&conn, id).unwrap().unwrap();
        assert_eq!((profile.name.as_str(), profile.port), ("Renamed", 1085));

        // Set.
        assert!(update(
            &mut conn,
            &vault,
            id,
            &draft("renamed.example", 1085, "alice", Some("two"))
        )
        .unwrap());
        assert_eq!(password(&conn).as_deref(), Some("two"));

        // Clear.
        assert!(update(
            &mut conn,
            &vault,
            id,
            &draft("renamed.example", 1085, "alice", Some(""))
        )
        .unwrap());
        assert_eq!(password(&conn).as_deref(), Some(""));
        assert!(!get(&conn, id).unwrap().unwrap().has_password);

        // Removing the user name removes the password with it.
        assert!(update(
            &mut conn,
            &vault,
            id,
            &draft("renamed.example", 1085, "alice", Some("three"))
        )
        .unwrap());
        assert!(update(
            &mut conn,
            &vault,
            id,
            &draft("renamed.example", 1085, "", None)
        )
        .unwrap());
        assert!(!get(&conn, id).unwrap().unwrap().has_password);
        assert_eq!(password(&conn), None);

        assert!(!update(&mut conn, &vault, 999, &keep).unwrap());
    }

    #[test]
    fn a_password_from_another_vault_is_reported_not_guessed() {
        let conn = db();
        let id = insert(
            &conn,
            &MemoryVault::new(),
            &draft("a.example", 1080, "alice", Some("pw")),
        )
        .unwrap();
        // A different vault instance stands for another user or machine.
        let other = MemoryVault::new();
        assert_eq!(
            upstream(&conn, &other, id).unwrap().unwrap(),
            Err(Unusable::SecretUnavailable)
        );
        let all = upstreams(&conn, &other).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].1, Err(Unusable::SecretUnavailable));
    }

    #[test]
    fn delete_favorite_group_and_order() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let ids: Vec<i64> = (0..4)
            .map(|i| {
                insert(
                    &conn,
                    &vault,
                    &draft(&format!("h{i}.example"), 1080, "", None),
                )
                .unwrap()
            })
            .collect();
        assert_eq!(set_favorite(&conn, &ids[..2], true).unwrap(), 2);
        assert_eq!(set_group(&conn, &ids[1..3], " EU ").unwrap(), 2);
        let all = list(&conn).unwrap();
        assert_eq!(
            all.iter().map(|p| p.favorite).collect::<Vec<_>>(),
            vec![true, true, false, false]
        );
        assert_eq!(
            all.iter().map(|p| p.group.as_str()).collect::<Vec<_>>(),
            vec!["", "EU", "EU", ""]
        );
        assert_eq!(groups(&conn).unwrap(), vec!["EU"]);

        move_to(&mut conn, ids[3], 0).unwrap();
        move_to(&mut conn, ids[0], 99).unwrap();
        assert_eq!(
            list(&conn)
                .unwrap()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![ids[3], ids[1], ids[2], ids[0]]
        );

        assert_eq!(delete(&conn, &[ids[1], ids[2], 999]).unwrap(), 2);
        assert_eq!(count(&conn).unwrap(), 2);
        assert_eq!(delete(&conn, &[]).unwrap(), 0);
    }

    #[test]
    fn import_skips_existing_proxies() {
        let mut conn = db();
        let vault = MemoryVault::new();
        insert(
            &conn,
            &vault,
            &draft("a.example", 1080, "alice", Some("pw")),
        )
        .unwrap();
        let drafts = vec![
            draft("a.example", 1080, "alice", Some("other")),
            draft("a.example", 1080, "bob", Some("pw")),
            draft("b.example", 1080, "", None),
        ];
        let outcome = import(&mut conn, &vault, &drafts).unwrap();
        assert_eq!((outcome.added, outcome.existing), (2, 1));
        assert_eq!(outcome.ids.len(), 2);
        assert_eq!(count(&conn).unwrap(), 3);
        // Importing the same list again adds nothing.
        let again = import(&mut conn, &vault, &drafts).unwrap();
        assert_eq!((again.added, again.existing), (0, 3));
    }

    #[test]
    fn malformed_checks_are_isolated_and_failed_history_inserts_roll_back() {
        let conn = db();
        let vault = MemoryVault::new();
        let id = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        record_check(&conn, id, &check(true, 1)).unwrap();
        conn.execute(
            "INSERT INTO proxy_checks(proxy_id, checked_at, data) VALUES (?1, 2, '{')",
            [id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proxy_checks(proxy_id, checked_at, data) VALUES (?1, 3, x'ff')",
            [id],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_history BEFORE INSERT ON proxy_checks
                            BEGIN SELECT RAISE(ABORT, 'no space'); END;",
        )
        .unwrap();
        assert!(record_check(&conn, id, &check(false, 4)).is_err());
        assert!(conn.is_autocommit());
        let profile = get(&conn, id).unwrap().unwrap();
        assert_eq!(profile.last_check.unwrap().checked_at, 1);
        assert_eq!(profile.reliability, Reliability { ok: 1, total: 1 });
        assert_eq!(list(&conn).unwrap()[0].reliability, profile.reliability);
        assert_eq!(checks(&conn, id, 10).unwrap().len(), 1);
    }

    #[test]
    fn checks_history_and_reliability() {
        let conn = db();
        let vault = MemoryVault::new();
        let id = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let other = insert(&conn, &vault, &draft("b.example", 1080, "", None)).unwrap();
        assert_eq!(get(&conn, id).unwrap().unwrap().reliability.percent(), None);

        // 30 checks: every fourth fails. Only the last 20 count.
        for i in 0..30 {
            record_check(&conn, id, &check(i % 4 != 0, 1_000 + i)).unwrap();
        }
        let profile = get(&conn, id).unwrap().unwrap();
        assert_eq!(profile.reliability, Reliability { ok: 15, total: 20 });
        assert_eq!(profile.last_check.as_ref().unwrap().checked_at, 1_029);
        assert!(profile.last_check.unwrap().ok);
        // The other proxy is unaffected.
        assert_eq!(get(&conn, other).unwrap().unwrap().reliability.total, 0);

        let history = checks(&conn, id, 5).unwrap();
        assert_eq!(
            history.iter().map(|c| c.checked_at).collect::<Vec<_>>(),
            vec![1_029, 1_028, 1_027, 1_026, 1_025]
        );

        // History is bounded.
        for i in 30..120 {
            record_check(&conn, id, &check(true, 1_000 + i)).unwrap();
        }
        let stored: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_checks WHERE proxy_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, CHECK_HISTORY);

        // Deleting the proxy removes its history; a late result is ignored.
        delete(&conn, &[id]).unwrap();
        record_check(&conn, id, &check(true, 9_999)).unwrap();
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM proxy_checks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, 0);
    }

    fn rule(pattern: &str, action: RuleAction, proxy_id: Option<i64>) -> RuleInput {
        RuleInput {
            pattern: pattern.into(),
            action,
            proxy_id,
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        }
    }

    #[test]
    fn merged_preset_numbers_long_labels_and_keeps_each_site_once() {
        let mut conn = db();
        let mut input = rule("", RuleAction::Block, None);
        input.pattern = (0..98)
            .map(|i| format!("s{i}.example"))
            .collect::<Vec<_>>()
            .join("\n");
        input.pattern.push_str("\nS0.EXAMPLE");
        input.note = "Сайт🌐, ".repeat(45);
        let parts = split_preset(&input).unwrap();
        insert_rules(&mut conn, &parts).unwrap().unwrap();
        let rows = list_rules(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.pattern.lines().count(), [64, 34][i]);
            assert_eq!(row.action, RuleAction::Block);
            assert!(row.note.chars().count() <= MAX_RULE_NOTE);
            assert!(row.note.ends_with(&format!("… ({}/2)", i + 1)));
        }
        assert_eq!(rows[1].pattern.lines().next(), Some("s64.example"));
        input.pattern.push_str("\nnot a host");
        assert!(split_preset(&input).is_err());
    }

    #[test]
    fn a_pool_rule_keeps_its_identity_across_refresh_but_not_across_subscriptions() {
        let mut conn = db();
        let code = format!("pool:{}", "a".repeat(64));
        conn.execute(
            "INSERT INTO proxy_subscriptions (id, secret, created_at) VALUES (7, x'00', 1)",
            [],
        )
        .unwrap();
        let add_pool = |conn: &Connection| {
            conn.execute(
                "INSERT INTO proxy_subscription_pools VALUES (7, ?1, 'AI')",
                [&code],
            )
            .unwrap();
        };
        add_pool(&conn);
        let pool = RulePool {
            subscription_id: 7,
            code: code.clone(),
        };
        let mut input = rule("one.example two.example", RuleAction::Proxy, None);
        input.proxy_pool = Some(pool.clone());
        let id = insert_rule(&conn, &input).unwrap().unwrap();

        // A refresh replaces the groups themselves. Even while this group
        // is missing, editing the rule must not replace its target.
        conn.execute("DELETE FROM proxy_subscription_pools", [])
            .unwrap();
        assert!(update_rule(&conn, id, &input).unwrap().unwrap());
        assert_eq!(list_rules(&conn).unwrap()[0].proxy_pool, Some(pool.clone()));
        add_pool(&conn);
        assert_eq!(route_site(&mut conn, "one.example", None).unwrap(), Ok(1));
        let stored = list_rules(&conn).unwrap().pop().unwrap();
        assert_eq!(stored.pattern, "two.example");
        assert_eq!(stored.proxy_pool, Some(pool));

        conn.execute("DELETE FROM proxy_subscriptions WHERE id=7", [])
            .unwrap();
        let deleted = list_rules(&conn).unwrap().pop().unwrap();
        assert!(deleted.enabled);
        assert_eq!(deleted.action, RuleAction::Proxy);
        assert_eq!(deleted.proxy_id, None);
        assert_eq!(deleted.proxy_pool.as_ref().unwrap().subscription_id, 0);
        // Even manual reuse cannot retarget the existing database row.
        conn.execute(
            "INSERT INTO proxy_subscriptions (id, secret, created_at) VALUES (7, x'01', 2)",
            [],
        )
        .unwrap();
        add_pool(&conn);
        input.proxy_pool = deleted.proxy_pool.clone();
        input.pattern = deleted.pattern;
        assert!(update_rule(&conn, id, &input).unwrap().unwrap());
        assert_eq!(list_rules(&conn).unwrap()[0].proxy_pool, deleted.proxy_pool);
        assert_eq!(
            insert_rule(&conn, &input).unwrap(),
            Err(RuleError::UnknownProxy)
        );
    }

    #[test]
    fn bulk_rule_delete_keeps_the_snapshot_ids_and_rule_priority_safe() {
        let mut conn = db();
        let ids: Vec<_> = (0..6)
            .map(|n| {
                insert_rule(
                    &conn,
                    &rule(&format!("site{n}.example"), RuleAction::Direct, None),
                )
                .unwrap()
                .unwrap()
            })
            .collect();
        assert_eq!(
            delete_rules(&mut conn, &[ids[0], ids[1], ids[1], i64::MAX]).unwrap(),
            2
        );
        move_rule(&mut conn, ids[5], 2).unwrap();
        let remaining: Vec<_> = list_rules(&conn).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(remaining, [ids[2], ids[3], ids[5], ids[4]]);

        assert_eq!(delete_rules(&mut conn, &remaining).unwrap(), 4);
        let new_id = insert_rule(&conn, &rule("new.example", RuleAction::Block, None))
            .unwrap()
            .unwrap();
        assert!(new_id > ids[5]);
        assert_eq!(delete_rules(&mut conn, &remaining).unwrap(), 0);
        assert_eq!(list_rules(&conn).unwrap()[0].id, new_id);
    }

    #[test]
    fn bulk_rule_delete_rolls_back_if_one_row_fails() {
        let mut conn = db();
        let first = insert_rule(&conn, &rule("first.example", RuleAction::Direct, None))
            .unwrap()
            .unwrap();
        let second = insert_rule(&conn, &rule("second.example", RuleAction::Block, None))
            .unwrap()
            .unwrap();
        conn.execute_batch("CREATE TEMP TRIGGER fail_second BEFORE DELETE ON proxy_rules WHEN OLD.pattern = 'second.example' BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
        assert!(delete_rules(&mut conn, &[first, second]).is_err());
        assert_eq!(list_rules(&conn).unwrap().len(), 2);
    }

    #[test]
    fn preset_batch_preserves_order_and_rolls_back_invalid_tail() {
        let mut conn = db();
        let direct = |name| rule(name, RuleAction::Direct, None);
        insert_rule(&conn, &direct("existing.org"))
            .unwrap()
            .unwrap();
        let invalid = rule("second.org", RuleAction::Proxy, Some(99));
        assert_eq!(
            insert_rules(&mut conn, &[direct("first.org"), invalid]).unwrap(),
            Err(RuleError::UnknownProxy)
        );
        assert_eq!(list_rules(&conn).unwrap().len(), 1);
        let full: Vec<_> = (0..MAX_RULES).map(|_| direct("full.org")).collect();
        assert_eq!(
            insert_rules(&mut conn, &full).unwrap(),
            Err(RuleError::TooMany)
        );
        insert_rules(&mut conn, &[direct("FIRST.org"), direct("second.org")])
            .unwrap()
            .unwrap();
        let rows = list_rules(&conn).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.pattern.as_str()).collect::<Vec<_>>(),
            ["existing.org", "first.org", "second.org"]
        );
    }

    #[test]
    fn a_rule_can_list_several_domains() {
        let conn = db();
        let id = insert_rule(
            &conn,
            &rule(
                "youtube.com, *.googlevideo.com\nyoutu.be",
                RuleAction::Block,
                None,
            ),
        )
        .unwrap()
        .unwrap();
        // Stored canonical, one per line, deduped.
        let stored = list_rules(&conn).unwrap();
        assert_eq!(
            stored[0].pattern,
            "youtube.com\n*.googlevideo.com\nyoutu.be"
        );
        // One bad entry rejects the whole list, leaving the rule unchanged.
        let outcome = update_rule(
            &conn,
            id,
            &rule("youtube.com\nnot a host", RuleAction::Block, None),
        )
        .unwrap();
        assert!(outcome.is_err());
        assert_eq!(
            list_rules(&conn).unwrap()[0].pattern,
            "youtube.com\n*.googlevideo.com\nyoutu.be"
        );
    }

    #[test]
    fn a_site_is_sent_through_a_proxy_and_taken_back_out() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let first = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let second = insert(&conn, &vault, &draft("b.example", 1080, "", None)).unwrap();
        // A broader rule that would decide for the site, and a rule that
        // lists the site among others.
        insert_rule(&conn, &rule("*.com", RuleAction::Direct, None))
            .unwrap()
            .unwrap();
        let shared = insert_rule(
            &conn,
            &rule("github.com\nyoutube.com", RuleAction::Proxy, Some(first)),
        )
        .unwrap()
        .unwrap();
        let shown = |conn: &Connection| -> Vec<(String, RuleAction, Option<i64>)> {
            list_rules(conn)
                .unwrap()
                .into_iter()
                .map(|r| (r.pattern, r.action, r.proxy_id))
                .collect()
        };

        // The site gets a rule of its own, first in the list.
        assert_eq!(
            route_site(&mut conn, "github.com", Some(second)).unwrap(),
            Ok(1)
        );
        assert_eq!(
            shown(&conn)[0],
            ("github.com".to_string(), RuleAction::Proxy, Some(second))
        );
        // Asked again with another proxy, the same rule changes.
        assert_eq!(
            route_site(&mut conn, "github.com", Some(first)).unwrap(),
            Ok(1)
        );
        assert_eq!(shown(&conn).len(), 3);
        assert_eq!(
            shown(&conn)[0],
            ("github.com".to_string(), RuleAction::Proxy, Some(first))
        );

        // Taken out: its own rule goes, the shared one keeps the others.
        assert_eq!(route_site(&mut conn, "github.com", None).unwrap(), Ok(2));
        assert_eq!(
            shown(&conn),
            vec![
                ("*.com".to_string(), RuleAction::Direct, None),
                ("youtube.com".to_string(), RuleAction::Proxy, Some(first)),
            ]
        );
        assert!(list_rules(&conn).unwrap().iter().any(|r| r.id == shared));
        // Nothing names it any more.
        assert_eq!(route_site(&mut conn, "github.com", None).unwrap(), Ok(0));
        // A proxy that does not exist is refused.
        assert_eq!(
            route_site(&mut conn, "github.com", Some(9999)).unwrap(),
            Err(RuleError::UnknownProxy)
        );
    }

    #[test]
    fn rules_crud_and_validation() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let proxy = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();

        let first = insert_rule(
            &conn,
            &rule("HTTPS://Example.com/x", RuleAction::Proxy, Some(proxy)),
        )
        .unwrap()
        .unwrap();
        let second = insert_rule(
            &conn,
            &rule("192.168.1.9/16", RuleAction::Direct, Some(proxy)),
        )
        .unwrap()
        .unwrap();
        let third = insert_rule(&conn, &rule("*.ads.example", RuleAction::Block, None))
            .unwrap()
            .unwrap();
        let rules = list_rules(&conn).unwrap();
        // Patterns are stored in canonical form; a proxy is kept only where
        // the action uses it.
        assert_eq!(
            rules
                .iter()
                .map(|r| (r.pattern.as_str(), r.action, r.proxy_id))
                .collect::<Vec<_>>(),
            vec![
                ("example.com", RuleAction::Proxy, Some(proxy)),
                ("192.168.0.0/16", RuleAction::Direct, None),
                ("*.ads.example", RuleAction::Block, None),
            ]
        );

        assert_eq!(
            insert_rule(&conn, &rule("not a host", RuleAction::Direct, None)).unwrap(),
            Err(RuleError::Pattern(
                super::super::rules::PatternError::Invalid("not a host".into())
            ))
        );
        assert_eq!(
            insert_rule(&conn, &rule("example.org", RuleAction::Proxy, None)).unwrap(),
            Err(RuleError::MissingProxy)
        );
        assert_eq!(
            insert_rule(&conn, &rule("example.org", RuleAction::Proxy, Some(777))).unwrap(),
            Err(RuleError::UnknownProxy)
        );

        move_rule(&mut conn, third, 0).unwrap();
        assert_eq!(
            list_rules(&conn)
                .unwrap()
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec![third, first, second]
        );

        let mut changed = rule("example.net", RuleAction::Block, None);
        changed.enabled = false;
        changed.note = "  noisy\n ".into();
        assert_eq!(update_rule(&conn, first, &changed).unwrap(), Ok(true));
        let updated = list_rules(&conn)
            .unwrap()
            .into_iter()
            .find(|r| r.id == first)
            .unwrap();
        assert_eq!(
            (
                updated.pattern.as_str(),
                updated.enabled,
                updated.note.as_str()
            ),
            ("example.net", false, "noisy")
        );
        assert_eq!(update_rule(&conn, 999, &changed).unwrap(), Ok(false));

        assert!(delete_rule(&conn, second).unwrap());
        assert!(!delete_rule(&conn, second).unwrap());
    }

    #[test]
    fn deleting_a_rule_never_touches_its_proxy_or_the_other_rules() {
        // Scenario C: a proxy, two rules that use it, one deleted.
        let conn = db();
        let vault = MemoryVault::new();
        let proxy = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let gone = insert_rule(&conn, &rule("one.example", RuleAction::Proxy, Some(proxy)))
            .unwrap()
            .unwrap();
        let kept = insert_rule(&conn, &rule("two.example", RuleAction::Proxy, Some(proxy)))
            .unwrap()
            .unwrap();
        assert!(delete_rule(&conn, gone).unwrap());
        // The proxy is still in the list, as it was.
        let proxies = list(&conn).unwrap();
        assert_eq!(proxies.len(), 1);
        assert_eq!(proxies[0].id, proxy);
        assert!(proxies[0].enabled);
        // The other rule still sends its site through it.
        let rules = list_rules(&conn).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            (rules[0].id, rules[0].proxy_id, rules[0].enabled),
            (kept, Some(proxy), true)
        );
        // Deleting a rule that is not there deletes nothing else either.
        assert!(!delete_rule(&conn, gone).unwrap());
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn switching_a_proxy_off_keeps_it_and_its_rules() {
        let conn = db();
        let vault = MemoryVault::new();
        let a = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let b = insert(&conn, &vault, &draft("b.example", 1080, "", None)).unwrap();
        let ruled = insert_rule(&conn, &rule("one.example", RuleAction::Proxy, Some(a)))
            .unwrap()
            .unwrap();
        // A new proxy starts switched on.
        assert!(list(&conn).unwrap().iter().all(|p| p.enabled));
        assert_eq!(set_enabled(&conn, &[a, 9_999], false).unwrap(), 1);
        let proxies = list(&conn).unwrap();
        assert!(!proxies.iter().find(|p| p.id == a).unwrap().enabled);
        assert!(proxies.iter().find(|p| p.id == b).unwrap().enabled);
        // Nothing about the rule changes: it still names the proxy, and is
        // as on as it was - it simply routes nothing until the proxy is on.
        let rules = list_rules(&conn).unwrap();
        let rule = rules.iter().find(|r| r.id == ruled).unwrap();
        assert_eq!((rule.proxy_id, rule.enabled), (Some(a), true));
        assert_eq!(set_enabled(&conn, &[a], true).unwrap(), 1);
        assert!(list(&conn).unwrap().iter().all(|p| p.enabled));
        assert_eq!(set_enabled(&conn, &[], false).unwrap(), 0);
    }

    #[test]
    fn deleting_every_proxy_without_choices_disables_the_rules_and_keeps_them() {
        // Scenario D without alternatives: nothing is chosen, so the rules
        // are kept, switched off, and name no proxy - never quietly direct.
        let conn = db();
        let vault = MemoryVault::new();
        let only = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let one = insert_rule(&conn, &rule("one.example", RuleAction::Proxy, Some(only)))
            .unwrap()
            .unwrap();
        let blocked = insert_rule(&conn, &rule("ads.example", RuleAction::Block, None))
            .unwrap()
            .unwrap();
        assert_eq!(delete(&conn, &[only]).unwrap(), 1);
        assert!(list(&conn).unwrap().is_empty());
        let rules = list_rules(&conn).unwrap();
        assert_eq!(rules.len(), 2);
        let one = rules.iter().find(|r| r.id == one).unwrap();
        assert_eq!(
            (one.action, one.proxy_id, one.enabled),
            (RuleAction::Proxy, None, false)
        );
        // A rule that used no proxy is untouched.
        let blocked = rules.iter().find(|r| r.id == blocked).unwrap();
        assert_eq!((blocked.action, blocked.enabled), (RuleAction::Block, true));
    }

    #[test]
    fn deleting_a_proxy_disables_rules_by_default_and_supports_resolution() {
        let conn = db();
        let vault = MemoryVault::new();
        let p1 = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        let p2 = insert(&conn, &vault, &draft("b.example", 1080, "", None)).unwrap();
        let r_disable = insert_rule(&conn, &rule("one.example", RuleAction::Proxy, Some(p1)))
            .unwrap()
            .unwrap();
        let r_reassign = insert_rule(&conn, &rule("two.example", RuleAction::Proxy, Some(p1)))
            .unwrap()
            .unwrap();
        let r_direct = insert_rule(&conn, &rule("three.example", RuleAction::Proxy, Some(p1)))
            .unwrap()
            .unwrap();
        let r_other = insert_rule(&conn, &rule("four.example", RuleAction::Direct, None))
            .unwrap()
            .unwrap();

        // Deleting one rule must never delete its proxy or sibling rules.
        assert!(delete_rule(&conn, r_other).unwrap());
        assert_eq!(list(&conn).unwrap().len(), 2);

        delete_with_resolution(
            &conn,
            &[p1],
            &[
                RuleResolution {
                    rule_id: r_reassign,
                    action: RuleResolutionAction::Proxy,
                    proxy_id: Some(p2),
                },
                RuleResolution {
                    rule_id: r_direct,
                    action: RuleResolutionAction::Direct,
                    proxy_id: None,
                },
            ],
        )
        .unwrap();

        let rules = list_rules(&conn).unwrap();
        assert_eq!(rules.len(), 3);
        let one = rules.iter().find(|r| r.id == r_disable).unwrap();
        assert_eq!(
            (one.action, one.proxy_id, one.enabled),
            (RuleAction::Proxy, None, false)
        );
        let two = rules.iter().find(|r| r.id == r_reassign).unwrap();
        assert_eq!(
            (two.action, two.proxy_id, two.enabled),
            (RuleAction::Proxy, Some(p2), true)
        );
        let three = rules.iter().find(|r| r.id == r_direct).unwrap();
        assert_eq!(
            (three.action, three.proxy_id, three.enabled),
            (RuleAction::Direct, None, true)
        );

        // Deleting p2 via default `delete` preserves `two.example` as disabled rather than deleting it.
        delete(&conn, &[p2]).unwrap();
        let rules = list_rules(&conn).unwrap();
        assert_eq!(rules.len(), 3);
        let two = rules.iter().find(|r| r.id == r_reassign).unwrap();
        assert!(!two.enabled);
        assert_eq!(two.proxy_id, None);
    }
    const KEY_ID: &str = "b831381d-6324-4d53-ad4f-8cda48b30811";
    const KEY_PBK: &str = "Z84J2IelR9ch3k8VtlVhhs5ycBUlXA7wHBWcBrjqnAw";

    fn key(host: &str, sid: &str, name: &str) -> crate::proxy::keys::ServerKey {
        crate::proxy::keys::ServerKey::Vless(
            crate::proxy::vless::link::parse(
                &format!("vless://{KEY_ID}@{host}:443?security=reality&pbk={KEY_PBK}&sni=www.example.com&sid={sid}&flow=xtls-rprx-vision#{name}"),
                false,
            )
            .unwrap(),
        )
    }

    #[test]
    fn a_vpn_key_is_stored_as_a_profile_whose_secret_is_the_link() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let outcome = save_keys(
            &mut conn,
            &vault,
            &[
                key("198.51.100.1", "6ba85179", "Frankfurt"),
                key("198.51.100.2", "", ""),
            ],
            " VPN ",
        )
        .unwrap();
        assert_eq!(
            (outcome.added, outcome.updated, outcome.existing),
            (2, 0, 0)
        );
        let profiles = list(&conn).unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].kind, ProxyKind::Vless);
        assert_eq!(profiles[0].name, "Frankfurt");
        assert_eq!(profiles[0].host, "198.51.100.1");
        assert_eq!(profiles[0].port, 443);
        assert_eq!(profiles[0].group, "VPN");
        assert!(profiles[0].has_password);
        assert!(profiles[0].username.is_empty());
        // A key without a name is listed by its address.
        assert_eq!(profiles[1].name, "198.51.100.2:443");

        // Nothing of the key is readable in the database: neither the user
        // id nor the server's key.
        let row: String = conn
            .query_row(
                "SELECT group_concat(name || '|' || host || '|' || COALESCE(username, '') || '|' || notes || '|' || hex(secret), '|') FROM proxies",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let hex = |text: &str| -> String { text.bytes().map(|b| format!("{b:02X}")).collect() };
        for secret in [KEY_ID, KEY_PBK, "6ba85179"] {
            assert!(!row.contains(secret), "{secret} is in the row");
            assert!(
                !row.contains(&hex(secret)),
                "{secret} is in the stored secret"
            );
        }

        // What connects is read back from the vault.
        let usable = upstreams(&conn, &vault).unwrap();
        let (profile, upstream) = &usable[0];
        let upstream = upstream.as_ref().unwrap();
        assert_eq!(profile.detail, "REALITY + Vision");
        assert_eq!(upstream.kind, ProxyKind::Vless);
        assert!(upstream.credentials.is_none());
        let config = upstream.vless.as_ref().unwrap();
        assert_eq!(crate::proxy::vless::link::format_id(&config.id), KEY_ID);
        assert_eq!(config.host, "198.51.100.1");
        // Another vault (another Windows user, another machine) cannot.
        let elsewhere = upstreams(&conn, &MemoryVault::new()).unwrap();
        assert_eq!(elsewhere[0].1, Err(Unusable::SecretUnavailable));
    }

    #[test]
    fn a_key_for_a_known_server_replaces_its_key() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let first = key("198.51.100.1", "6ba85179", "Frankfurt");
        let id = save_keys(&mut conn, &vault, std::slice::from_ref(&first), "")
            .unwrap()
            .ids[0];

        // The same key again changes nothing.
        let again = save_keys(&mut conn, &vault, &[first], "").unwrap();
        assert_eq!((again.added, again.updated, again.existing), (0, 0, 1));
        assert!(again.ids.is_empty());

        // The server's current key (a subscription fetched again).
        let renewed = key("198.51.100.1", "aabbccdd", "Frankfurt 2");
        let outcome = save_keys(&mut conn, &vault, &[renewed], "").unwrap();
        assert_eq!(
            (outcome.added, outcome.updated, outcome.existing),
            (0, 1, 0)
        );
        assert_eq!(outcome.ids, vec![id]);
        assert_eq!(count(&conn).unwrap(), 1);
        assert_eq!(get(&conn, id).unwrap().unwrap().name, "Frankfurt 2");
        let upstream = upstream(&conn, &vault, id).unwrap().unwrap().unwrap();
        let crate::proxy::vless::Security::Reality { short_id, .. } =
            &upstream.vless.as_ref().unwrap().security
        else {
            panic!("not REALITY");
        };
        assert_eq!(&short_id[..4], &[0xaa, 0xbb, 0xcc, 0xdd]);
    }

    #[test]
    fn editing_how_a_key_is_listed_keeps_the_key() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let id = save_keys(&mut conn, &vault, &[key("198.51.100.1", "", "A")], "")
            .unwrap()
            .ids[0];
        // What the edit form sends: a new name and group, no password.
        let edited = ProxyDraft {
            name: "Home VPN".into(),
            kind: ProxyKind::Vless,
            host: "198.51.100.1".into(),
            port: 443,
            username: String::new(),
            password: PasswordChange::Keep,
            group: "Private".into(),
            favorite: true,
            notes: "mine".into(),
        };
        assert!(update(&mut conn, &vault, id, &edited).unwrap());
        let profile = get(&conn, id).unwrap().unwrap();
        assert_eq!(
            (profile.name.as_str(), profile.group.as_str()),
            ("Home VPN", "Private")
        );
        assert!(profile.has_password, "the key was dropped");
        assert!(upstream(&conn, &vault, id).unwrap().unwrap().is_ok());
    }

    #[test]
    fn move_to_handles_sparse_positions_without_reordering_neighbors() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let ids: Vec<i64> = (0..5)
            .map(|i| {
                insert(
                    &conn,
                    &vault,
                    &draft(&format!("s{i}.example"), 1080, "", None),
                )
                .unwrap()
            })
            .collect();
        // Introduce gaps like deleted rows leave behind.
        for (i, id) in ids.iter().enumerate() {
            conn.execute(
                "UPDATE proxies SET position = ?2 WHERE id = ?1",
                params![id, (i as i64 + 1) * 10],
            )
            .unwrap();
        }
        move_to(&mut conn, ids[3], 1).unwrap();
        let ordered: Vec<i64> = list(&conn).unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(ordered, vec![ids[0], ids[3], ids[1], ids[2], ids[4]]);
    }

    #[test]
    fn bulk_import_set_flags_and_delete_scale_past_sql_chunk() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let total = SQL_CHUNK + 200;
        let mut drafts: Vec<ProxyDraft> = (0..total)
            .map(|i| draft(&format!("p{i}.example"), 1080, "", None))
            .collect();
        // Include an in-batch duplicate to verify import deduplicates without extra SQL.
        drafts.push(draft("p0.example", 1080, "", None));
        let imported = import(&mut conn, &vault, &drafts).unwrap();
        assert_eq!(imported.added, total);
        assert_eq!(imported.existing, 1);
        assert_eq!(imported.ids.len(), total);

        assert_eq!(set_enabled(&conn, &imported.ids, false).unwrap(), total);
        assert_eq!(set_favorite(&conn, &imported.ids, true).unwrap(), total);
        assert_eq!(set_group(&conn, &imported.ids, " Bulk ").unwrap(), total);

        // Rules resolved during bulk delete: reassign, direct, disable, and self-target.
        let survivor = imported.ids[total - 1];
        let r_reassign = insert_rule(
            &conn,
            &RuleInput {
                pattern: "r1.example".into(),
                action: RuleAction::Proxy,
                proxy_id: Some(imported.ids[0]),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();
        let r_direct = insert_rule(
            &conn,
            &RuleInput {
                pattern: "r2.example".into(),
                action: RuleAction::Proxy,
                proxy_id: Some(imported.ids[1]),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();
        let r_self = insert_rule(
            &conn,
            &RuleInput {
                pattern: "r3.example".into(),
                action: RuleAction::Proxy,
                proxy_id: Some(imported.ids[2]),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();
        let deleting = &imported.ids[..total - 1];
        let resolutions = vec![
            RuleResolution {
                rule_id: r_reassign,
                action: RuleResolutionAction::Proxy,
                proxy_id: Some(survivor),
            },
            RuleResolution {
                rule_id: r_direct,
                action: RuleResolutionAction::Direct,
                proxy_id: None,
            },
            RuleResolution {
                rule_id: r_self,
                action: RuleResolutionAction::Proxy,
                proxy_id: Some(imported.ids[0]),
            },
        ];
        assert_eq!(
            delete_with_resolution(&conn, deleting, &resolutions).unwrap(),
            total - 1
        );
        assert_eq!(count(&conn).unwrap(), 1);
        let rules = list_rules(&conn).unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[0].proxy_id, Some(survivor));
        assert!(rules[0].enabled);
        assert_eq!(rules[1].action, RuleAction::Direct);
        assert_eq!(rules[1].proxy_id, None);
        assert!(!rules[2].enabled);
        assert_eq!(rules[2].proxy_id, None);
    }

    #[test]
    fn record_check_prunes_to_check_history_keeping_newest_ties() {
        let conn = db();
        let vault = MemoryVault::new();
        let id = insert(&conn, &vault, &draft("h.example", 1080, "", None)).unwrap();
        for i in 0..(CHECK_HISTORY + 15) {
            record_check(&conn, id, &check(i % 2 == 0, 1000)).unwrap();
        }
        let stored: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_checks WHERE proxy_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, CHECK_HISTORY);
        let newest = checks(&conn, id, CHECK_HISTORY).unwrap();
        assert_eq!(newest.len() as i64, CHECK_HISTORY);
    }

    #[test]
    fn route_site_removal_is_atomic_on_trigger_failure() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let p = insert(&conn, &vault, &draft("a.example", 1080, "", None)).unwrap();
        insert_rule(
            &conn,
            &RuleInput {
                pattern: "target.example".into(),
                action: RuleAction::Proxy,
                proxy_id: Some(p),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();
        insert_rule(
            &conn,
            &RuleInput {
                pattern: "target.example\nkeep.example".into(),
                action: RuleAction::Proxy,
                proxy_id: Some(p),
                proxy_pool: None,
                enabled: true,
                note: String::new(),
            },
        )
        .unwrap()
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_rule_update BEFORE UPDATE ON proxy_rules
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(route_site(&mut conn, "target.example", None).is_err());
        assert_eq!(list_rules(&conn).unwrap().len(), 2);
    }
}
