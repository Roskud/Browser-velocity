//! The engine's own record of its network activity (Chromium's net-log).
//!
//! The self-test asks the engine for it to see what the browser cannot see
//! from outside: above all, whether the engine looks up names itself while
//! every request is meant to go to a proxy (a DNS leak). Nothing else turns
//! it on: `Core::engine_net_log_dir` is set only by the self-test. The switch
//! changes nothing about what the engine sends, and the record it writes
//! leaves cookies and credentials out.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

use serde_json::Value;

/// Where the record of a network context goes, in `dir`.
pub fn file_for(dir: &Path, context: &str) -> PathBuf {
    let name: String = context
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    dir.join(format!("netlog-{name}.json"))
}

/// The engine argument that writes the record to `file`.
pub fn switch(file: &Path) -> String {
    format!("--log-net-log=\"{}\"", file.display())
}

/// Whether an event of this type belongs to a name lookup by the engine
/// itself: a request to its resolver, however it is answered.
pub fn is_lookup(event_type: &str) -> bool {
    event_type.contains("HOST_RESOLVER") || event_type.starts_with("DNS_")
}

/// Whether an event of this type shows a lookup going beyond this
/// computer: a resolver job (the cache and the HOSTS file are consulted
/// before one is made) - by the engine's own DNS client, the system's
/// resolver or multicast DNS - or a DNS transaction itself. A request
/// answered without one never left the computer.
pub fn is_network_lookup(event_type: &str) -> bool {
    event_type.starts_with("DNS_")
        || event_type.starts_with("HOST_RESOLVER_MANAGER_JOB")
        || event_type.starts_with("HOST_RESOLVER_IMPL_JOB")
        || event_type.contains("SYSTEM_TASK")
        || event_type.contains("DNS_TASK")
        || event_type.contains("MDNS")
}

/// What a record says about some names.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// Events read.
    pub events: usize,
    /// For each name looked for, the types of the events that mention it.
    pub mentions: BTreeMap<String, BTreeSet<String>>,
    /// For each name the engine asked its resolver about, the first events
    /// of those lookups in the record's own words - what was asked, of what
    /// kind, and how it ended - for a report that has to say what happened.
    pub lookups: BTreeMap<String, Vec<String>>,
    /// The names whose lookups went beyond this computer.
    pub network: BTreeSet<String>,
}

/// How many events of the lookups of one name are kept.
const LOOKUP_EVENTS_KEPT: usize = 8;
/// How much of an event's parameters is kept.
const PARAMS_KEPT: usize = 260;

impl Findings {
    /// The names the engine looked up itself, beyond this computer.
    pub fn looked_up(&self) -> Vec<&str> {
        self.network.iter().map(String::as_str).collect()
    }

    /// The names the engine asked its resolver about and had answered on
    /// this computer (its cache, the HOSTS file), or not at all.
    pub fn asked_locally(&self) -> Vec<&str> {
        self.mentions
            .iter()
            .filter(|(name, types)| {
                !self.network.contains(*name) && types.iter().any(|kind| is_lookup(kind))
            })
            .map(|(name, _)| name.as_str())
            .collect()
    }

    pub fn mentioned(&self, name: &str) -> bool {
        self.mentions
            .get(name)
            .is_some_and(|types| !types.is_empty())
    }
}

/// Reads a record as the engine writes it: the constants first (among them
/// the names of the event types, which events give as numbers), then the
/// events, one per line, each followed by a comma. The engine writes the
/// record while it runs, so it ends anywhere: a last line cut short is
/// left out.
pub fn read(text: &str, names: &[&str]) -> Result<Findings, String> {
    let events_at = text
        .find("\"events\":")
        .or_else(|| text.find("\"events\""))
        .ok_or("the record has no events")?;
    let types = event_types(&text[..events_at])?;
    let events = &text[events_at..];
    let events = &events[events.find('[').ok_or("the record has no events")? + 1..];
    let mut findings = Findings {
        events: 0,
        mentions: names
            .iter()
            .map(|name| (name.to_string(), BTreeSet::new()))
            .collect(),
        lookups: BTreeMap::new(),
        network: BTreeSet::new(),
    };
    // The sources (lookups) whose events tell what became of a name.
    let mut sources: HashMap<u64, Vec<&str>> = HashMap::new();
    let mut matching: Vec<&str> = Vec::new();
    for line in events.lines() {
        let line = line.trim().trim_end_matches(',');
        if !line.starts_with('{') {
            continue;
        }
        // Only an event that mentions a name is worth parsing; a record
        // holds many thousands of events.
        matching.clear();
        for &name in names {
            if line.contains(name) {
                matching.push(name);
            }
        }
        if matching.is_empty() {
            findings.events += 1;
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        findings.events += 1;
        let kind: Cow<'_, str> = event["type"]
            .as_u64()
            .and_then(|number| types.get(&number))
            .map(|name| Cow::Borrowed(name.as_str()))
            .unwrap_or_else(|| Cow::Owned(format!("type {}", event["type"])));
        if is_network_lookup(&kind) {
            findings
                .network
                .extend(matching.iter().map(|name| name.to_string()));
        }
        if is_lookup(&kind) {
            if let Some(source) = event["source"]["id"].as_u64() {
                let entry = sources.entry(source).or_default();
                for &name in &matching {
                    if !entry.contains(&name) {
                        entry.push(name);
                    }
                }
            }
        }
        for &name in &matching {
            if let Some(types) = findings.mentions.get_mut(name) {
                if !types.contains(kind.as_ref()) {
                    types.insert(kind.as_ref().to_owned());
                }
            }
        }
    }
    if sources.is_empty() {
        return Ok(findings);
    }
    // Then the lookup events of those sources, also the ones that do not
    // repeat the name (how a lookup ended).
    for line in events.lines() {
        let line = line.trim().trim_end_matches(',');
        if !line.starts_with('{') || !line.contains("\"source\"") {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(named) = event["source"]["id"]
            .as_u64()
            .and_then(|id| sources.get(&id))
        else {
            continue;
        };
        let kind: Cow<'_, str> = event["type"]
            .as_u64()
            .and_then(|number| types.get(&number))
            .map(|name| Cow::Borrowed(name.as_str()))
            .unwrap_or_else(|| Cow::Owned(format!("type {}", event["type"])));
        if !is_lookup(&kind) {
            continue;
        }
        // A request that waits for a resolver job says so in its own
        // source, without repeating the name.
        if is_network_lookup(&kind) {
            findings
                .network
                .extend(named.iter().map(|name| name.to_string()));
        }
        let described = describe(&kind, &event);
        for &name in named {
            let kept = findings.lookups.entry(name.to_string()).or_default();
            if kept.len() < LOOKUP_EVENTS_KEPT {
                kept.push(described.clone());
            }
        }
    }
    Ok(findings)
}

/// An event in a few words: its type, whether it begins or ends something,
/// and its parameters, cut short.
fn describe(kind: &str, event: &Value) -> String {
    let phase = match event["phase"].as_u64() {
        Some(1) => " begin",
        Some(2) => " end",
        _ => "",
    };
    let mut params = event
        .get("params")
        .map(Value::to_string)
        .unwrap_or_default();
    if params.len() > PARAMS_KEPT {
        let mut cut = PARAMS_KEPT;
        while !params.is_char_boundary(cut) {
            cut -= 1;
        }
        params.truncate(cut);
        params.push_str("...");
    }
    format!("{kind}{phase} {params}")
}

/// The names of the event types, by number, from the record's constants.
fn event_types(constants: &str) -> Result<HashMap<u64, String>, String> {
    const KEY: &str = "\"logEventTypes\":";
    let start = constants
        .find(KEY)
        .ok_or("the record does not name its event types")?
        + KEY.len();
    let names = serde_json::Deserializer::from_str(&constants[start..])
        .into_iter::<serde_json::Map<String, Value>>()
        .next()
        .ok_or("the record does not name its event types")?
        .map_err(|err| format!("the names of the event types cannot be read: {err}"))?;
    Ok(names
        .into_iter()
        .filter_map(|(name, number)| number.as_u64().map(|number| (number, name)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record as the engine starts writing it, cut short in its last
    /// event.
    const RECORD: &str = concat!(
        r#"{"constants":{"clientInfo":{"name":"Microsoft Edge WebView2"},"logEventTypes":{"HOST_RESOLVER_MANAGER_REQUEST":4,"HOST_RESOLVER_MANAGER_JOB_ATTACH":6,"URL_REQUEST_START_JOB":120,"DNS_TRANSACTION":31,"HTTP_STREAM_JOB":140},"logSourceType":{"URL_REQUEST":1}},"#,
        "\n\"events\": [\n",
        r#"{"params":{"host":"127.0.0.1:61234"},"phase":1,"source":{"id":1,"type":7},"time":"1","type":4},"#,
        "\n",
        r#"{"params":{"url":"http://site.invalid/page"},"phase":1,"source":{"id":2,"type":1},"time":"2","type":120},"#,
        "\n",
        r#"{"params":{"host":"leak.invalid:80"},"phase":1,"source":{"id":3,"type":7},"time":"3","type":4},"#,
        "\n",
        r#"{"params":{"hostname":"leak.invalid"},"phase":1,"source":{"id":4,"type":9},"time":"4","type":31},"#,
        "\n",
        r#"{"params":{"net_error":-105},"phase":2,"source":{"id":3,"type":7},"time":"6","type":4},"#,
        "\n",
        r#"{"params":{"host":"local.invalid:80"},"phase":1,"source":{"id":6,"type":7},"time":"7","type":4},"#,
        "\n",
        r#"{"params":{"net_error":0},"phase":2,"source":{"id":6,"type":7},"time":"8","type":4},"#,
        "\n",
        r#"{"params":{"host":"attached.invalid:443"},"phase":1,"source":{"id":7,"type":7},"time":"9","type":4},"#,
        "\n",
        r#"{"params":{"source_dependency":{"id":8,"type":10}},"phase":0,"source":{"id":7,"type":7},"time":"10","type":6},"#,
        "\n",
        r#"{"params":{"url":"http://image.invalid/pixel"},"phase":1,"source":{"id":5,"type":1},"time":"5","type":120},"#,
        "\n",
        r#"{"params":{"url":"http://image.invalid/pix"#,
    );

    #[test]
    fn a_lookup_is_told_from_a_request_through_the_proxy() {
        let findings = read(
            RECORD,
            &[
                "site.invalid/page",
                "leak.invalid",
                "image.invalid",
                "quiet.invalid",
                "local.invalid",
                "attached.invalid",
            ],
        )
        .unwrap();
        assert_eq!(findings.events, 10);
        assert_eq!(
            findings.mentions["leak.invalid"],
            BTreeSet::from([
                "HOST_RESOLVER_MANAGER_REQUEST".into(),
                "DNS_TRANSACTION".into()
            ])
        );
        assert_eq!(
            findings.mentions["image.invalid"],
            BTreeSet::from(["URL_REQUEST_START_JOB".into()])
        );
        assert!(findings.mentioned("site.invalid/page"));
        assert!(!findings.mentioned("quiet.invalid"));
        // A DNS transaction, and a request waiting for a resolver job, went
        // beyond the computer; a request answered at once did not.
        assert_eq!(findings.looked_up(), ["attached.invalid", "leak.invalid"]);
        assert_eq!(findings.asked_locally(), ["local.invalid"]);
        // What the lookups were, in the record's order, and how the one
        // that ended, ended: the end of a lookup does not repeat the name.
        assert_eq!(
            findings.lookups["leak.invalid"],
            [
                r#"HOST_RESOLVER_MANAGER_REQUEST begin {"host":"leak.invalid:80"}"#,
                r#"DNS_TRANSACTION begin {"hostname":"leak.invalid"}"#,
                r#"HOST_RESOLVER_MANAGER_REQUEST end {"net_error":-105}"#,
            ]
        );
        assert!(!findings.lookups.contains_key("image.invalid"));
    }

    #[test]
    fn long_parameters_are_cut_short_on_a_character() {
        let params = "ж".repeat(PARAMS_KEPT);
        let event = serde_json::json!({ "params": { "host": params }, "phase": 1, "type": 4 });
        let described = describe("HOST_RESOLVER_MANAGER_REQUEST", &event);
        assert!(described.ends_with("..."));
        assert!(described.len() < PARAMS_KEPT + 60);
    }

    #[test]
    fn a_record_without_its_constants_or_events_is_not_read_as_clean() {
        assert!(read("", &["a.invalid"]).is_err());
        assert!(read("{\"constants\":{}},\n\"events\": [\n", &["a.invalid"]).is_err());
        assert!(read(r#"{"constants":{"logEventTypes":{"A":1}}}"#, &["a.invalid"]).is_err());
    }

    #[test]
    fn an_unknown_event_type_is_kept_by_its_number() {
        let record = concat!(
            r#"{"constants":{"logEventTypes":{"A":1}},"#,
            "\n\"events\": [\n",
            r#"{"params":{"host":"x.invalid"},"type":77},"#,
            "\n"
        );
        let findings = read(record, &["x.invalid"]).unwrap();
        assert_eq!(
            findings.mentions["x.invalid"],
            BTreeSet::from(["type 77".into()])
        );
        assert!(findings.looked_up().is_empty());
    }

    #[test]
    fn lookups_are_known_by_their_type() {
        for kind in [
            "HOST_RESOLVER_MANAGER_REQUEST",
            "HOST_RESOLVER_MANAGER_JOB",
            "HOST_RESOLVER_SYSTEM_TASK",
            "HOST_RESOLVER_IMPL_REQUEST",
            "DNS_TRANSACTION",
            "DNS_TRANSACTION_ATTEMPT",
        ] {
            assert!(is_lookup(kind), "{kind}");
        }
        for kind in [
            "URL_REQUEST_START_JOB",
            "HTTP_STREAM_JOB",
            "PROXY_RESOLUTION_SERVICE",
            "SOCKET_POOL_CONNECT_JOB",
        ] {
            assert!(!is_lookup(kind), "{kind}");
        }
        // What goes beyond the computer, and what is answered on it.
        for kind in [
            "HOST_RESOLVER_MANAGER_JOB",
            "HOST_RESOLVER_MANAGER_JOB_ATTACH",
            "HOST_RESOLVER_MANAGER_DNS_TASK",
            "HOST_RESOLVER_SYSTEM_TASK",
            "HOST_RESOLVER_MANAGER_MDNS_TASK",
            "DNS_TRANSACTION_QUERY",
        ] {
            assert!(is_network_lookup(kind), "{kind}");
        }
        for kind in [
            "HOST_RESOLVER_MANAGER_REQUEST",
            "HOST_RESOLVER_MANAGER_CACHE_HIT",
            "HOST_RESOLVER_MANAGER_HOSTS_HIT",
        ] {
            assert!(is_lookup(kind) && !is_network_lookup(kind), "{kind}");
        }
    }

    #[test]
    fn the_file_of_a_context_has_a_name_windows_accepts() {
        let file = file_for(Path::new("dir"), "proxy:12");
        assert_eq!(file, Path::new("dir").join("netlog-proxy-12.json"));
        assert_eq!(
            switch(Path::new("C:\\a b\\x.json")),
            "--log-net-log=\"C:\\a b\\x.json\""
        );
    }

    #[test]
    fn read_ignores_events_word_in_constants_and_caps_lookup_events() {
        let mut record = String::from(concat!(
            r#"{"constants":{"note":"contains \"events\" text","logEventTypes":{"HOST_RESOLVER_MANAGER_REQUEST":4}},"#,
            "\n\"events\": [\n",
        ));
        for i in 0..(LOOKUP_EVENTS_KEPT + 4) {
            record.push_str(&format!(
                r#"{{"params":{{"host":"a.invalid:{i}"}},"phase":1,"source":{{"id":9,"type":7}},"type":4}},"#
            ));
            record.push('\n');
        }
        // Malformed line mentioning name is skipped without incrementing events.
        record.push_str(r#"{"params":{"host":"a.invalid""#);
        record.push('\n');
        let findings = read(&record, &["a.invalid"]).unwrap();
        assert_eq!(findings.events, LOOKUP_EVENTS_KEPT + 4);
        assert_eq!(findings.lookups["a.invalid"].len(), LOOKUP_EVENTS_KEPT);
        assert_eq!(findings.asked_locally(), ["a.invalid"]);
    }
}
