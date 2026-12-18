//! Country labels belong to the subscription, not to the check service.
//! Never join different subscriptions, or infer a location from a host name.
use super::*;
use crate::proxy::config::CountryKey;

fn region(name: &str) -> Option<String> {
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
    let prefix = name
        .trim_start_matches('[')
        .split(|c: char| !c.is_alphabetic())
        .next()?;
    if matches!(
        prefix,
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
    ) {
        return Some(prefix.into());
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
        "южная" if lower.starts_with("южная корея") => "KR",
        "united" if lower.starts_with("united states") => "US",
        "united" if lower.starts_with("united kingdom") => "GB",
        _ => return None,
    };
    Some(code.to_owned())
}

impl ProxyService {
    fn country_groups(
        &self,
        down: &[i64],
    ) -> std::collections::BTreeMap<CountryKey, Vec<&ProxyProfile>> {
        let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
        let created: HashMap<_, _> = self
            .subscriptions
            .iter()
            .map(|sub| (sub.id, sub.created_at))
            .collect();
        for p in &self.profiles {
            let Some(sub) = p.subscription_id else {
                continue;
            };
            if !p.enabled || p.subscription_missing || self.unusable.contains(&p.id) {
                continue;
            }
            let Some(code) = region(&p.name) else {
                continue;
            };
            groups
                .entry((sub, code, created.get(&sub).copied().unwrap_or_default()))
                .or_default()
                .push(p);
        }
        for members in groups.values_mut() {
            members.sort_by_key(|p| {
                let check = p.last_check.as_ref();
                let rank = if down.binary_search(&p.id).is_ok() {
                    3
                } else {
                    match check {
                        Some(c) if c.ok => 0,
                        None => 1,
                        Some(_) => 2,
                    }
                };
                (rank, check.and_then(|c| c.latency_ms).unwrap_or(u32::MAX))
            });
        }
        groups
    }

    pub fn country_ids(&self, key: &CountryKey) -> Vec<i64> {
        self.country_groups(&self.shared.router.status().down)
            .remove(key)
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.id)
            .collect()
    }

    pub(super) fn country_state(
        &self,
        settings: &Settings,
        status: &router::Status,
        quick: bool,
    ) -> (Vec<Value>, HashSet<i64>) {
        let mut grouped = HashSet::new();
        let mut rows = Vec::new();
        for (key, members) in self.country_groups(&status.down) {
            let selected = settings.proxy_mode == ProxyMode::Fixed
                && settings.proxy_auto_country.as_ref() == Some(&key);
            let best = members[0];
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
            let ids: Vec<_> = members.iter().map(|p| p.id).collect();
            grouped.extend(&ids);
            let title = self.subscriptions.iter().find(|s| s.id == key.0).map(|s| {
                if s.title.is_empty() {
                    &s.host
                } else {
                    &s.title
                }
            });
            let mut row = json!({"country":key,"id":best.id,"title":title,"count":ids.len(),"selected":selected,
                "checking":ids.iter().any(|id|self.checking.contains(id)),"ms":ms});
            if !quick {
                row["ids"] = json!(ids);
            }
            rows.push(row);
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
        let belongs = |p: &ProxyProfile| {
            p.subscription_id == Some(key.0) && region(&p.name).as_ref() == Some(&key.1)
        };
        if self.profile(id).is_some_and(belongs)
            && !self
                .profiles
                .iter()
                .any(|p| self.checking.contains(&p.id) && belongs(p))
        {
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
        assert_eq!(region("🇳🇱 Сервер для торрентов"), None);
        assert_eq!(region("server-45"), None);
        assert_eq!(region("Germany 3").as_deref(), Some("DE"));
        assert_eq!(region("🇪🇺 Автовыбор 🇩🇪"), None);
        assert_eq!(region("Сервер для ИИ 🇩🇪"), None);
        assert_eq!(region("🏳️ LTE 1"), None);
    }
}
