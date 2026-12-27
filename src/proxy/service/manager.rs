//! Manager-only indexes and projections. Only index display fields, excluding passwords and raw keys.
use super::*;
use std::sync::OnceLock;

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

    /// Build the stable favorites-first order once per profile reload.
    /// The original profile order remains available for drag and drop.
    pub fn filtered_ids(&self, text: &str, group: &str, favorites: bool) -> Vec<i64> {
        if text.contains('\0') {
            return Vec::new();
        }
        let needle = text.trim().to_lowercase();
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
        rows.iter()
            .map(|row| (&self.profiles[row.index], &row.text))
            .take_while(|(p, _)| !favorites || p.favorite)
            .filter(|(p, haystack)| {
                (group.is_empty() || p.group == group)
                    && (needle.is_empty() || haystack.contains(&needle))
            })
            .map(|(p, _)| p.id)
            .collect()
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
