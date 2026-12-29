//! Manager-only indexes and projections. Only index display fields, excluding passwords and raw keys.
use super::*;
use std::{
    collections::{BTreeMap, VecDeque},
    hash::{BuildHasher, Hash, Hasher, RandomState},
    sync::OnceLock,
};

// One bounded cache per service. Tokens are comparison hints only, never
// permission to read a profile. No passwords, keys or row bodies retained.
struct Baseline {
    token: u64,
    fields: HashMap<String, u64>,
    rows: HashMap<i64, (u64, u8)>,
    order: Vec<i64>,
}

pub(super) type RegionMembers = BTreeMap<(i64, String), Vec<usize>>;

struct FilterCache {
    text: String,
    group: String,
    favorites: bool,
    ids: Arc<[i64]>,
}

/// The indexed manager consumes the editable fields and non-default
/// status values. Avoid constructing a full serde tree just to remove keys.
pub(super) fn profile_row(p: &ProxyProfile) -> Value {
    let mut row = json!({
        "id":p.id, "name":p.name, "kind":p.kind, "host":p.host, "port":p.port,
        "group":p.group, "username":p.username, "notes":p.notes,
        "favorite":p.favorite, "enabled":p.enabled,
    });
    if p.has_password {
        row["has_password"] = true.into();
    }
    if !p.detail.is_empty() {
        row["detail"] = p.detail.as_str().into();
    }
    if let Some(id) = p.subscription_id {
        row["subscription_id"] = id.into();
    }
    if p.subscription_missing {
        row["subscription_missing"] = true.into();
    }
    if let Some(check) = &p.last_check {
        row["last_check"] = json!(check);
    }
    if let Some(percent) = p.reliability.percent() {
        row["reliability"] = json!(p.reliability);
        row["reliability_percent"] = percent.into();
    }
    row
}

#[derive(Default)]
pub(super) struct Manager {
    revision: u64,
    search: OnceLock<Vec<SearchRow>>,
    next_batch: u64,
    pub(super) regions: OnceLock<RegionMembers>,
    counts: OnceLock<BTreeMap<String, usize>>,
    filtered: Mutex<Option<FilterCache>>,
    default_ids: OnceLock<Arc<[i64]>>,
    hash: RandomState,
    token: u64,
    bases: VecDeque<Baseline>,
    pending: HashMap<i64, u64>,
    batches: HashMap<u64, Batch>,
}

struct SearchRow {
    index: usize,
    text: String,
}

impl SearchRow {
    fn new(index: usize, profile: &ProxyProfile) -> Self {
        // Keep field boundaries so a query cannot straddle the name and host.
        let text = format!(
            "{}\0{}\0{}\0{}\0{}\0{}\0{}",
            profile.name,
            profile.host,
            profile.port,
            profile.group,
            profile.username,
            profile.kind.as_str(),
            profile.notes
        )
        .to_lowercase();
        Self { index, text }
    }
}

#[derive(Default)]
struct Batch {
    total: usize,
    ok: usize,
    unreachable: usize,
    failed: usize,
    retry: Vec<i64>,
    service_error: bool,
}

impl Batch {
    fn done(&self) -> usize {
        self.ok + self.unreachable + self.failed
    }
}

impl Manager {
    pub(super) fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.search.take();
        self.counts.take();
        self.default_ids.take();
        self.regions.take();
        self.filtered = Mutex::default();
    }

    fn detach_pending(&mut self, id: i64) {
        let Some(old_token) = self.pending.remove(&id) else {
            return;
        };
        if let Some(batch) = self.batches.get_mut(&old_token) {
            batch.total = batch.total.saturating_sub(1);
            if batch.total == 0 || batch.done() >= batch.total {
                self.batches.remove(&old_token);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn pending_and_batch_counts(&self) -> (usize, usize) {
        (self.pending.len(), self.batches.len())
    }

    pub(super) fn complete(&mut self, id: i64, result: &CheckResult) -> Option<Value> {
        let token = self.pending.remove(&id)?;
        let batch = self.batches.get_mut(&token)?;
        if result.ok {
            batch.ok += 1;
        } else {
            batch.retry.push(id);
            if matches!(
                result.status,
                CheckStatus::DnsFailure
                    | CheckStatus::Refused
                    | CheckStatus::Unreachable
                    | CheckStatus::Timeout
            ) {
                batch.unreachable += 1;
            } else {
                batch.failed += 1;
            }
            batch.service_error |= matches!(
                result.status,
                CheckStatus::Timeout
                    | CheckStatus::TargetUnreachable
                    | CheckStatus::TargetBlocked
                    | CheckStatus::BadResponse
            );
        }
        let done = batch.done();
        let mut progress = json!({"token":token, "total":batch.total, "done":done,
            "ok":batch.ok, "unreachable":batch.unreachable, "failed":batch.failed});
        if done >= batch.total {
            progress["retry"] = json!(batch.retry);
            progress["service_error"] = batch.service_error.into();
            self.batches.remove(&token);
        }
        Some(progress)
    }
}

impl ProxyService {
    pub fn manager_revision(&self) -> u64 {
        self.manager.revision
    }

    pub(super) fn group_counts(&self) -> &BTreeMap<String, usize> {
        self.manager.counts.get_or_init(|| {
            let mut counts = BTreeMap::<String, usize>::new();
            for p in &self.profiles {
                if p.group.is_empty() {
                    continue;
                }
                if let Some(n) = counts.get_mut(&p.group) {
                    *n += 1;
                } else {
                    counts.insert(p.group.clone(), 1);
                }
            }
            counts
        })
    }

    /// The search revision deliberately excludes health. A separate wire
    /// token covers dynamic fields, rule changes and changes of order.
    pub fn manager_delta(&mut self, mut state: Value, base: Option<u64>) -> Value {
        let m = &mut self.manager;
        m.token = (m.token % 9_007_199_254_740_991) + 1;
        let mut next = Baseline {
            token: m.token,
            fields: HashMap::new(),
            rows: HashMap::with_capacity(self.profiles.len()),
            order: Vec::with_capacity(self.profiles.len()),
        };
        let old = m.bases.iter().find(|b| Some(b.token) == base);
        let mut rows = state["proxies"].take();
        let mut flags = Vec::new();
        if let Some(entries) = rows.as_array_mut() {
            entries.retain(|row| {
                let Some(id) = row["id"].as_i64() else {
                    return true;
                };
                // Keep common bulk changes independent of names, credentials
                // hints, long notes, check history and safety descriptions.
                let Some(fields) = row.as_object() else {
                    return true;
                };
                let mut hasher = m.hash.build_hasher();
                let mut bits = 0u8;
                for (key, value) in fields {
                    let bit = match key.as_str() {
                        "enabled" => 1,
                        "favorite" => 2,
                        "checking" => 4,
                        "down" => 8,
                        _ => {
                            (key, value).hash(&mut hasher);
                            continue;
                        }
                    };
                    if value.as_bool() == Some(true) {
                        bits |= bit;
                    }
                }
                let digest = hasher.finish();
                next.order.push(id);
                next.rows.insert(id, (digest, bits));
                if let Some(&(prev, previous_bits)) = old.and_then(|b| b.rows.get(&id)) {
                    if prev == digest {
                        if bits != previous_bits {
                            flags.push((id, bits));
                        }
                        return false;
                    }
                }
                true
            });
        }
        if let Some(fields) = state.as_object_mut() {
            fields.remove("proxies");
            fields.retain(|key, value| {
                let hash = m.hash.hash_one(&*value);
                next.fields.insert(key.clone(), hash);
                old.is_none_or(|b| b.fields.get(key) != Some(&hash))
            });
        }
        if let Some(previous) = old {
            if previous.order != next.order {
                if next.order.len() < previous.order.len()
                    && previous
                        .order
                        .iter()
                        .filter(|id| next.rows.contains_key(*id))
                        .eq(next.order.iter())
                {
                    state["removed"] = Value::Array(
                        previous
                            .order
                            .iter()
                            .filter(|id| !next.rows.contains_key(*id))
                            .copied()
                            .map(Value::from)
                            .collect(),
                    );
                } else {
                    state["order"] = json!(next.order);
                }
            }
            if !flags.is_empty() {
                state["flags"] = json!(flags);
            }
            state["base"] = previous.token.into();
            state["upsert"] = rows;
        } else {
            state["proxies"] = rows;
        }
        state["wire"] = 1.into();
        state["token"] = next.token.into();
        if m.bases.len() >= 4 {
            m.bases.pop_front();
        }
        m.bases.push_back(next);
        state
    }

    /// Build the stable favorites-first order once per profile reload.
    /// The original profile order remains available for drag and drop.
    pub fn filtered_ids(&self, text: &str, group: &str, favorites: bool) -> Vec<i64> {
        self.matching_ids(text, group, favorites).to_vec()
    }

    pub fn matching_ids(&self, text: &str, group: &str, favorites: bool) -> Arc<[i64]> {
        if text.contains('\0') {
            return Arc::default();
        }
        let needle = text.trim().to_lowercase();
        let unfiltered = needle.is_empty() && group.is_empty() && !favorites;
        if unfiltered {
            if let Some(ids) = self.manager.default_ids.get() {
                return Arc::clone(ids);
            }
        }
        let mut cache = self
            .manager
            .filtered
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache
            .as_ref()
            .filter(|c| c.text == needle && c.group == group && c.favorites == favorites)
        {
            return Arc::clone(&hit.ids);
        }
        let rows = self.manager.search.get_or_init(|| {
            let mut rows = Vec::with_capacity(self.profiles.len());
            let mut others = Vec::new();
            for (i, p) in self.profiles.iter().enumerate() {
                let row = SearchRow::new(i, p);
                if p.favorite {
                    rows.push(row);
                } else {
                    others.push(row);
                }
            }
            rows.extend(others);
            rows
        });
        let ids: Arc<[i64]> = rows
            .iter()
            .map(|row| (&self.profiles[row.index], &row.text))
            .take_while(|(p, _)| !favorites || p.favorite)
            .filter(|(p, haystack)| {
                (group.is_empty() || p.group == group)
                    && (needle.is_empty() || haystack.contains(&needle))
            })
            .map(|(p, _)| p.id)
            .collect();
        if unfiltered {
            let _ = self.manager.default_ids.set(Arc::clone(&ids));
        } else if needle.len().saturating_add(group.len()) <= 4096 {
            *cache = Some(FilterCache {
                text: needle,
                group: group.to_owned(),
                favorites,
                ids: Arc::clone(&ids),
            });
        }
        ids
    }

    /// check() normally excludes duplicate and in-flight IDs, but track_checks
    /// still deduplicates and detaches any prior batch entry so no batch can
    /// ever stay stranded with `done < total`.
    pub fn track_checks(&mut self, started: &[i64]) -> Option<u64> {
        let mut seen = HashSet::with_capacity(started.len());
        let unique: Vec<i64> = started
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect();
        if unique.is_empty() {
            return None;
        }
        self.manager.next_batch = self.manager.next_batch.wrapping_add(1);
        if self.manager.next_batch == 0 {
            self.manager.next_batch = 1;
        }
        let token = self.manager.next_batch;
        for &id in &unique {
            self.manager.detach_pending(id);
            self.manager.pending.insert(id, token);
        }
        self.manager.batches.insert(
            token,
            Batch {
                total: unique.len(),
                ..Batch::default()
            },
        );
        Some(token)
    }
}
