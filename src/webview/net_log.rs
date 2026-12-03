//! The engine's own record of its network activity (Chromium's net-log).
//!
//! The self-test asks the engine for it to see what the browser cannot see
//! from outside: above all, whether the engine looks up names itself while
//! every request is meant to go to a proxy (a DNS leak). Nothing else turns
//! it on: `Core::engine_net_log_dir` is set only by the self-test. The switch
//! changes nothing about what the engine sends, and the record it writes
//! leaves cookies and credentials out.

use std::{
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

/// Whether an event of this type is a name lookup made by the engine
/// itself (by the system's resolver or its own DNS client).
pub fn is_lookup(event_type: &str) -> bool {
    event_type.contains("HOST_RESOLVER") || event_type.starts_with("DNS_")
}

/// What a record says about some names.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// Events read.
    pub events: usize,
    /// For each name looked for, the types of the events that mention it.
    pub mentions: BTreeMap<String, BTreeSet<String>>,
}

impl Findings {
    /// The names the engine looked up itself.
    pub fn looked_up(&self) -> Vec<&str> {
        self.mentions
            .iter()
            .filter(|(_, types)| types.iter().any(|kind| is_lookup(kind)))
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
    let events_at = text.find("\"events\"").ok_or("the record has no events")?;
    let types = event_types(&text[..events_at])?;
    let events = &text[events_at..];
    let events = &events[events.find('[').ok_or("the record has no events")? + 1..];
    let mut findings = Findings {
        events: 0,
        mentions: names
            .iter()
            .map(|name| (name.to_string(), BTreeSet::new()))
            .collect(),
    };
    for line in events.lines() {
        let line = line.trim().trim_end_matches(',');
        if !line.starts_with('{') {
            continue;
        }
        // Only an event that mentions a name is worth parsing; a record
        // holds many thousands of events.
        let matching: Vec<&str> = names
            .iter()
            .copied()
            .filter(|name| line.contains(name))
            .collect();
        if matching.is_empty() {
            findings.events += 1;
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        findings.events += 1;
        let kind = event["type"]
            .as_u64()
            .and_then(|number| types.get(&number))
            .cloned()
            .unwrap_or_else(|| format!("type {}", event["type"]));
        for name in matching {
            if let Some(types) = findings.mentions.get_mut(name) {
                types.insert(kind.clone());
            }
        }
    }
    Ok(findings)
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
        r#"{"constants":{"clientInfo":{"name":"Microsoft Edge WebView2"},"logEventTypes":{"HOST_RESOLVER_MANAGER_REQUEST":4,"URL_REQUEST_START_JOB":120,"DNS_TRANSACTION":31,"HTTP_STREAM_JOB":140},"logSourceType":{"URL_REQUEST":1}},"#,
        "\n\"events\": [\n",
        r#"{"params":{"host":"127.0.0.1:61234"},"phase":1,"source":{"id":1,"type":7},"time":"1","type":4},"#,
        "\n",
        r#"{"params":{"url":"http://site.invalid/page"},"phase":1,"source":{"id":2,"type":1},"time":"2","type":120},"#,
        "\n",
        r#"{"params":{"host":"leak.invalid:80"},"phase":1,"source":{"id":3,"type":7},"time":"3","type":4},"#,
        "\n",
        r#"{"params":{"hostname":"leak.invalid"},"phase":1,"source":{"id":4,"type":9},"time":"4","type":31},"#,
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
            ],
        )
        .unwrap();
        assert_eq!(findings.events, 5);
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
        assert_eq!(findings.looked_up(), ["leak.invalid"]);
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
}
