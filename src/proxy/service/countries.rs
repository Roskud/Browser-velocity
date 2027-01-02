//! Country labels belong to the subscription, not to the check service.
//! Never join different subscriptions, or infer a location from a host name.
use super::*;
use crate::proxy::config::CountryKey;

pub(crate) fn region(name: &str) -> Option<String> {
    // JSON labels may contain URL-encoded flags even after parsing the link.
    let decoded = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
    let name = decoded.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '⚡' | 'Ⓐ' | 'ⓐ' | '🅰' | '\u{fe0f}')
    });
    // A flag in front of a service-specific profile is not permission
    // to send ordinary browsing through an AI, torrent or mobile plan.
    let lower = name.to_lowercase();
    if [
        "сервер для",
        "автовыбор",
        "автовибір",
        "auto select",
        "auto-select",
        "youtube",
        "torrent",
        "торрент",
        "lte ",
        "мост",
        "bridge",
        "ai server",
    ]
    .iter()
    .any(|label| lower.contains(label))
    {
        return None;
    }
    // A provider can prefix a flag with its brand or a location number.
    // Do not mistake a second flag in a relay chain for the exit country.
    if let Some((offset, a)) = name.char_indices().find(|(_, c)| ('🇦'..='🇿').contains(c)) {
        let b = name[offset + a.len_utf8()..].chars().next()?;
        if !('🇦'..='🇿').contains(&b) {
            return None;
        }
        let code: String = [a, b]
            .into_iter()
            .map(|c| (b'A' + (c as u32 - '🇦' as u32) as u8) as char)
            .collect();
        return (!matches!(code.as_str(), "EU" | "UN")).then_some(code);
    }
    let trimmed = name.trim_start_matches('[');
    let prefix = trimmed.split(|c: char| !c.is_alphabetic()).next()?;
    let delimited = trimmed
        .as_bytes()
        .get(prefix.len())
        .is_some_and(|b| matches!(b, b'-' | b'_' | b']' | b'0'..=b'9'));
    let upper = prefix.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "DE" | "FR"
            | "FI"
            | "NL"
            | "GB"
            | "US"
            | "SE"
            | "EE"
            | "PL"
            | "TR"
            | "AE"
            | "RU"
            | "UA"
            | "IN"
            | "JP"
            | "KZ"
            | "KR"
            | "SG"
            | "CA"
            | "CH"
            | "AT"
            | "IT"
            | "ES"
            | "CZ"
            | "LV"
            | "LT"
            | "RO"
            | "NO"
            | "DK"
            | "AU"
            | "BR"
            | "HK"
            | "TW"
            | "IL"
            | "PT"
    ) && (prefix == upper || delimited)
    {
        return Some(upper);
    }
    let first = name
        .split(|c: char| !c.is_alphabetic())
        .next()?
        .to_lowercase();
    let code = match first.as_str() {
        "германия" | "німеччина" | "germany" | "deutschland" => "DE",
        "франция" | "франція" | "france" => "FR",
        "нидерланды" | "нідерланди" | "netherlands" => "NL",
        "финляндия" | "фінляндія" | "finland" => "FI",
        "эстония" | "естонія" | "estonia" => "EE",
        "швеция" | "швеція" | "sweden" => "SE",
        "оаэ" | "дубай" | "dubai" | "uae" => "AE",
        "англия" | "великобритания" | "британія" | "england" => "GB",
        "сша" | "америка" | "usa" => "US",
        "индия" | "індія" | "india" => "IN",
        "япония" | "японія" | "japan" => "JP",
        "польша" | "польща" | "poland" => "PL",
        "казахстан" | "kazakhstan" => "KZ",
        "россия" | "росія" | "russia" => "RU",
        "сингапур" | "сінгапур" | "singapore" => "SG",
        "турция" | "туреччина" | "turkey" => "TR",
        "канада" | "canada" => "CA",
        "италия" | "італія" | "italy" => "IT",
        "испания" | "іспанія" | "spain" => "ES",
        "швейцария" | "швейцарія" | "switzerland" => "CH",
        "австрия" | "австрія" | "austria" => "AT",
        "украина" | "україна" | "ukraine" => "UA",
        "чехия" | "чехія" | "czechia" => "CZ",
        "латвия" | "латвія" | "latvia" => "LV",
        "литва" | "lithuania" => "LT",
        "израиль" | "ізраїль" | "israel" => "IL",
        "норвегия" | "норвегія" | "norway" => "NO",
        "дания" | "данія" | "denmark" => "DK",
        "бразилия" | "бразилія" | "brazil" => "BR",
        "австралия" | "австралія" | "australia" => "AU",
        "румыния" | "румунія" | "romania" => "RO",
        "португалия" | "португалія" | "portugal" => "PT",
        "тайвань" | "taiwan" => "TW",
        "гонконг" => "HK",
        "hong" if lower.starts_with("hong kong") => "HK",
        "south" if lower.starts_with("south korea") => "KR",
        "південна" if lower.starts_with("південна корея") => "KR",
        "южная" if lower.starts_with("южная корея") => "KR",
        "united" if lower.starts_with("united states") => "US",
        "united" if lower.starts_with("united kingdom") => "GB",
        _ => return None,
    };
    Some(code.to_owned())
}

fn rank(p: &ProxyProfile, down: &[i64]) -> (u8, u32) {
    let check = p.last_check.as_ref();
    let health = if down.binary_search(&p.id).is_ok() {
        3
    } else {
        match check {
            Some(c) if c.ok => 0,
            None => 1,
            Some(_) => 2,
        }
    };
    (health, check.and_then(|c| c.latency_ms).unwrap_or(u32::MAX))
}

fn sort_members(members: &mut [&ProxyProfile], down: &[i64]) {
    if down.is_empty() {
        members.sort_by_key(|p| rank(p, down));
    } else {
        members.sort_by_cached_key(|p| rank(p, down));
    }
}

/// Membership follows the full manager snapshot's group order. Members
/// retain configuration order so equal latencies keep the same winner.
#[derive(Default)]
pub(super) struct GroupIndex {
    groups: Vec<Vec<i64>>,
    by_profile: HashMap<i64, Vec<usize>>,
}

impl GroupIndex {
    fn push(&mut self, members: &[&ProxyProfile]) {
        let group = self.groups.len();
        self.groups.push(
            members
                .iter()
                .map(|p| {
                    self.by_profile.entry(p.id).or_default().push(group);
                    p.id
                })
                .collect(),
        );
    }
}

impl ProxyService {
    /// Coalesce any number of completed checks into one update per affected
    /// country or provider pool. Never send membership lists on this path.
    pub fn group_updates(&self, revision: u64, ids: &[i64]) -> Value {
        let Some(index) = self
            .groups
            .get()
            .filter(|_| revision == self.manager_revision())
        else {
            return json!({"stale":true});
        };
        let affected: std::collections::BTreeSet<_> = ids
            .iter()
            .filter_map(|id| index.by_profile.get(id))
            .flatten()
            .copied()
            .collect();
        if affected.is_empty() {
            return json!({"updates":[]});
        }
        let down = self.shared.router.down_ids();
        let updates: Vec<_> = affected
            .into_iter()
            .map(|at| {
                let ids = &index.groups[at];
                let best = ids
                    .iter()
                    .filter_map(|&id| self.profile(id))
                    .min_by_key(|p| rank(p, &down));
                let ms = best
                    .filter(|p| down.binary_search(&p.id).is_err())
                    .and_then(|p| p.last_check.as_ref())
                    .filter(|c| c.ok)
                    .and_then(|c| c.latency_ms);
                json!({"at":at,"id":best.map(|p|p.id),"ms":ms,
                "checking":ids.iter().any(|id|self.checking.contains(id))})
            })
            .collect();
        json!({"updates":updates})
    }

    // Only structural membership is cached. Health, availability and
    // subscription identity must be checked against the current service.
    fn region_members(&self) -> &manager::RegionMembers {
        self.manager.regions.get_or_init(|| {
            let mut regions = std::collections::BTreeMap::new();
            for (at, p) in self.profiles.iter().enumerate() {
                if let Some(sub) = p.subscription_id {
                    if let Some(code) = region(&p.name) {
                        regions.entry((sub, code)).or_insert_with(Vec::new).push(at);
                    }
                }
            }
            regions
        })
    }

    fn country_candidate(&self, p: &ProxyProfile) -> bool {
        p.enabled && !p.subscription_missing && !self.unusable.contains(&p.id)
    }

    fn subscription_matches_key(&self, key: &CountryKey) -> bool {
        self.subscriptions
            .iter()
            .find(|sub| sub.id == key.0)
            .is_some_and(|sub| sub.created_at == key.2)
            || (self.subscriptions.is_empty() && key.2 == 0)
    }

    fn find_pool(
        &self,
        subscription: i64,
        key: &str,
    ) -> Option<&crate::proxy::subscriptions::SavedPool> {
        self.subscription_pools
            .iter()
            .find(|pool| pool.subscription == subscription && pool.key == key)
    }

    pub(super) fn rule_pool_ids(
        &self,
        pool: &crate::proxy::rules::RulePool,
        down: &[i64],
    ) -> Vec<i64> {
        if pool.subscription_id <= 0 {
            return Vec::new();
        }
        let Some(subscription) = self
            .subscriptions
            .iter()
            .find(|subscription| subscription.id == pool.subscription_id)
        else {
            return Vec::new();
        };
        self.ranked_ids(
            &(subscription.id, pool.code.clone(), subscription.created_at),
            down,
        )
    }

    /// Applying one route needs neither labels nor rankings from other subscriptions.
    pub fn country_ids(&self, key: &CountryKey) -> Vec<i64> {
        self.ranked_ids(key, &self.shared.router.down_ids())
    }

    pub(super) fn ranked_ids(&self, key: &CountryKey, down: &[i64]) -> Vec<i64> {
        if !self.subscription_matches_key(key) {
            return Vec::new();
        }
        let mut members: Vec<_> = if key.1.starts_with("pool:") {
            let Some(pool) = self.find_pool(key.0, &key.1) else {
                return Vec::new();
            };
            pool.members
                .iter()
                .filter_map(|&id| self.profile(id))
                .filter(|p| p.subscription_id == Some(key.0) && self.country_candidate(p))
                .map(|p| (rank(p, down), p.id))
                .collect()
        } else {
            self.region_members()
                .get(&(key.0, key.1.clone()))
                .into_iter()
                .flatten()
                .map(|&at| &self.profiles[at])
                .filter(|p| self.country_candidate(p))
                .map(|p| (rank(p, down), p.id))
                .collect()
        };
        members.sort_by_key(|item| item.0);
        members.into_iter().map(|(_, id)| id).collect()
    }

    pub(super) fn country_state(
        &self,
        settings: &Settings,
        status: &router::Status,
        quick: bool,
    ) -> (Vec<Value>, HashSet<i64>) {
        let subs: HashMap<_, _> = self
            .subscriptions
            .iter()
            .map(|s| {
                let title = if s.title.is_empty() {
                    &s.host
                } else {
                    &s.title
                };
                (s.id, (s.created_at, title.as_str()))
            })
            .collect();
        let mut groups = std::collections::BTreeMap::<CountryKey, Vec<_>>::new();
        for ((sub, code), indices) in self.region_members() {
            let members: Vec<_> = indices
                .iter()
                .map(|&i| &self.profiles[i])
                .filter(|p| self.country_candidate(p))
                .collect();
            if !members.is_empty() {
                groups.insert(
                    (*sub, code.clone(), subs.get(sub).map_or(0, |s| s.0)),
                    members,
                );
            }
        }

        let mut index = (!quick && self.groups.get().is_none()).then(GroupIndex::default);
        if !quick {
            for members in groups.values_mut() {
                if let Some(index) = &mut index {
                    index.push(members);
                }
                sort_members(members, &status.down);
            }
        }

        // Two indexes replace a scan through all rows for every label in both UIs.
        let title = |sub: i64| subs.get(&sub).map(|s| s.1).filter(|s| !s.is_empty());
        let mut by_code = HashMap::new();
        let mut by_title = HashMap::new();
        for (sub, code, _) in groups.keys() {
            *by_code.entry(code).or_insert(0) += 1;
            *by_title.entry((code, title(*sub))).or_insert(0) += 1;
        }
        let mut grouped = HashSet::new();
        let mut rows = Vec::with_capacity(groups.len());
        for (key, members) in &groups {
            let selected = settings.proxy_mode == ProxyMode::Fixed
                && settings.proxy_auto_country.as_ref() == Some(key);
            // The popup only needs the winner. Keep stable ties in both views.
            let best = if quick {
                let Some(best) = members
                    .iter()
                    .copied()
                    .min_by_key(|p| rank(p, &status.down))
                else {
                    continue;
                };
                best
            } else {
                let Some(&best) = members.first() else {
                    continue;
                };
                best
            };
            let display = if selected {
                members
                    .iter()
                    .copied()
                    .find(|p| Some(p.id) == status.current)
            } else {
                Some(best)
            };
            let ms = display
                .filter(|p| status.down.binary_search(&p.id).is_err())
                .and_then(|p| p.last_check.as_ref())
                .filter(|c| c.ok)
                .and_then(|c| c.latency_ms);
            let title = title(key.0);
            let suffix = (by_code[&key.1] > 1).then(|| match title {
                Some(name) if by_title[&(&key.1, title)] == 1 => name.to_owned(),
                _ => format!("#{}", key.0),
            });
            let mut row = json!({"country":key,"id":best.id,"title":title,"suffix":suffix,
                "count":members.len(),"selected":selected,
                "checking":members.iter().any(|p|self.checking.contains(&p.id)),"ms":ms});
            if quick {
                grouped.extend(members.iter().map(|p| p.id));
            } else {
                row["ids"] = members.iter().map(|p| Value::from(p.id)).collect();
            }
            rows.push(row);
        }
        for pool in &self.subscription_pools {
            let Some(&(created, title)) = subs.get(&pool.subscription) else {
                continue;
            };
            let key = (pool.subscription, pool.key.clone(), created);
            let mut members: Vec<_> = pool
                .members
                .iter()
                .filter_map(|&id| self.profile(id))
                .filter(|p| {
                    p.subscription_id == Some(pool.subscription) && self.country_candidate(p)
                })
                .collect();
            if let Some(index) = &mut index {
                index.push(&members);
            }
            let best = if quick {
                members
                    .iter()
                    .copied()
                    .min_by_key(|p| rank(p, &status.down))
            } else {
                sort_members(&mut members, &status.down);
                members.first().copied()
            };
            let selected = settings.proxy_mode == ProxyMode::Fixed
                && settings.proxy_auto_country.as_ref() == Some(&key);
            let display = if selected {
                members
                    .iter()
                    .copied()
                    .find(|p| Some(p.id) == status.current)
            } else {
                best
            };
            let ms = display
                .filter(|p| status.down.binary_search(&p.id).is_err())
                .and_then(|p| p.last_check.as_ref())
                .filter(|c| c.ok)
                .and_then(|c| c.latency_ms);
            let name = if pool.label.is_empty() || pool.label.contains("://") {
                "Automatic proxy"
            } else {
                &pool.label
            };
            let mut row = json!({"country":key,"provider_pool":true,"pool_name":name,
                "pool_target":{"subscription_id":pool.subscription,"code":pool.key},
                "id":best.map(|p|p.id),"title":title,"suffix":title,"count":members.len(),"selected":selected,
                "checking":members.iter().any(|p|self.checking.contains(&p.id)),"ms":ms});
            if quick {
                grouped.extend(members.iter().map(|p| p.id));
            } else {
                row["ids"] = members.iter().map(|p| Value::from(p.id)).collect();
            }
            rows.push(row);
        }
        if let Some(index) = index {
            let _ = self.groups.set(index);
        }
        (rows, grouped)
    }

    /// Re-evaluate only after the selected country's probes have finished.
    /// A manual choice made while they ran always wins.
    pub fn finish_country_check(&mut self, settings: &Settings, id: i64) {
        if settings.proxy_mode != ProxyMode::Fixed {
            return;
        }
        let Some(key) = &settings.proxy_auto_country else {
            return;
        };
        if !self.subscription_matches_key(key) {
            return;
        }
        let is_pool = key.1.starts_with("pool:");
        let has_id = if is_pool {
            let Some(pool) = self.find_pool(key.0, &key.1) else {
                return;
            };
            pool.members.binary_search(&id).is_ok()
                && !self
                    .checking
                    .iter()
                    .any(|cid| pool.members.binary_search(cid).is_ok())
        } else {
            let members = self.region_members();
            let Some(indices) = members.get(&(key.0, key.1.clone())) else {
                return;
            };
            let is_member = |target: i64| {
                indices
                    .iter()
                    .any(|&at| self.profiles.get(at).is_some_and(|p| p.id == target))
            };
            is_member(id) && !self.checking.iter().any(|&cid| is_member(cid))
        };
        if has_id {
            self.apply_settings(settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn country_labels_do_not_depend_on_the_provider() {
        assert_eq!(region("🇩🇪 Ⓐ Германия ⚡ route").as_deref(), Some("DE"));
        assert_eq!(region("Германия · Сервер 45").as_deref(), Some("DE"));
        assert_eq!(region("Node 5 | 🇯🇵 Japan").as_deref(), Some("JP"));
        assert_eq!(
            region("%F0%9F%87%AF%F0%9F%87%B5 Tokyo").as_deref(),
            Some("JP")
        );
        assert_eq!(region("DE-04").as_deref(), Some("DE"));
        assert_eq!(region("[DE] 04").as_deref(), Some("DE"));
        assert_eq!(region("de-01").as_deref(), Some("DE"));
        assert_eq!(region("[gb] London").as_deref(), Some("GB"));
        assert_eq!(region("nl_ams").as_deref(), Some("NL"));
        assert_eq!(region("us2").as_deref(), Some("US"));
        // Lowercase prose words that happen to match ISO codes must not trigger.
        assert_eq!(region("no limit"), None);
        assert_eq!(region("in europe"), None);
        assert_eq!(region("it server"), None);
        assert_eq!(region("🇳🇱 Сервер для торрентов"), None);
        assert_eq!(region("server-45"), None);
        assert_eq!(region("Germany 3").as_deref(), Some("DE"));
        assert_eq!(region("🇪🇺 Автовыбор 🇩🇪"), None);
        assert_eq!(region("Сервер для ИИ 🇩🇪"), None);
        assert_eq!(region("🏳️ LTE 1"), None);
        assert_eq!(region("🇪🇺 Europe"), None);
        assert_eq!(region("🇺🇳 Global"), None);
        assert_eq!(region("🇩🇪"), Some("DE".into()));
        assert_eq!(region("франция-1").as_deref(), Some("FR"));
        assert_eq!(region("United Kingdom London").as_deref(), Some("GB"));
    }
}
