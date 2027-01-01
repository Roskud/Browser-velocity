//! Ready-made domain preset catalog and deduplication rules for the Proxy Manager.
//!
//! Centralizes the service preset lists, Gemini companion hosts, and canonical
//! site-key matching in Rust so the UI never maintains a divergent copy.

use serde::Serialize;
use serde_json::{json, Value};

use crate::proxy::rules;

/// Shared Google/Gemini hosts offered for explicit opt-in when a rule already
/// includes `gemini.google.com`.
pub const GEMINI_SHARED: &[&str] = &[
    "www.google.com",
    "accounts.google.com",
    "www.gstatic.com",
    "ssl.gstatic.com",
    "waa-pa.clients6.google.com",
    "ogads-pa.clients6.google.com",
    "push.clients6.google.com",
    "content.googleapis.com",
];

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_key: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub combined: bool,
    pub domains: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PresetGroup {
    pub id: &'static str,
    pub presets: Vec<Preset>,
}

/// Normalizes a single domain entry for deduplication (case, whitespace, final dot).
pub fn site_key(site: &str) -> String {
    let trimmed = site.trim();
    let stripped = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if stripped.is_ascii() {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_lowercase()
    }
}

/// Splits a rule text into non-empty trimmed entries on newline, comma or semicolon.
pub fn split_sites(text: &str) -> Vec<&str> {
    text.split(['\n', ',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Returns domains without duplicates, keeping first occurrence order.
pub fn unique_domains<'a>(sites: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for site in sites {
        let trimmed = site.trim();
        let key = site_key(trimmed);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(trimmed);
    }
    out
}

/// Returns the missing companion `=host` rules for Gemini when `text` already
/// targets `gemini.google.com`, or `None` otherwise.
pub fn gemini_shared_hosts(text: &str) -> Option<Vec<String>> {
    let present: std::collections::HashSet<String> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(site_key)
        .filter(|s| !s.is_empty())
        .collect();
    if !present.contains("gemini.google.com") {
        return None;
    }
    Some(
        GEMINI_SHARED
            .iter()
            .filter(|host| !present.contains(**host) && !present.contains(&format!("={}", **host)))
            .map(|host| format!("={host}"))
            .collect(),
    )
}

/// Returns the full ordered catalog of proxy preset groups.
pub fn catalog() -> Vec<PresetGroup> {
    let ai_presets = vec![
        Preset {
            id: "chatgpt",
            name: "ChatGPT",
            name_key: None,
            detail: Some("OpenAI"),
            combined: false,
            domains: vec![
                "chatgpt.com",
                "openai.com",
                "oaistatic.com",
                "oaiusercontent.com",
                "livekit.cloud",
            ],
        },
        Preset {
            id: "gemini",
            name: "Gemini",
            name_key: None,
            detail: Some("Google"),
            combined: false,
            domains: vec![
                "gemini.google.com",
                "aistudio.google.com",
                "generativelanguage.googleapis.com",
                "proactivebackend-pa.googleapis.com",
                "alkalimakersuite-pa.clients6.google.com",
                "aisandbox-pa.googleapis.com",
                "ai.google.dev",
                "robinfrontend-pa.googleapis.com",
                "geller-pa.googleapis.com",
                "waa-pa.clients6.google.com",
                "jnn-pa.googleapis.com",
                "alkali-pa.clients6.google.com",
                "webchannel-alkalimakersuite-pa.clients6.google.com",
                "signaler-pa.clients6.google.com",
                "ogads-pa.clients6.google.com",
                "peoplestack-pa.clients6.google.com",
                "assistant-s3-pa.googleapis.com",
                "bard.google.com",
                "makersuite.google.com",
                "gemini.google",
                "deepmind.google",
                "labs.google",
                "notebooklm.google",
                "notebooklm.google.com",
                "jules.google.com",
            ],
        },
        Preset {
            id: "claude",
            name: "Claude",
            name_key: None,
            detail: Some("Anthropic"),
            combined: false,
            domains: vec!["claude.ai", "claude.com", "anthropic.com"],
        },
        Preset {
            id: "grok",
            name: "Grok",
            name_key: None,
            detail: Some("xAI"),
            combined: false,
            domains: vec!["grok.com", "x.ai"],
        },
        Preset {
            id: "perplexity",
            name: "Perplexity",
            name_key: None,
            detail: None,
            combined: false,
            domains: vec!["perplexity.ai", "pplx.ai"],
        },
        Preset {
            id: "midjourney",
            name: "Midjourney",
            name_key: None,
            detail: None,
            combined: false,
            domains: vec!["midjourney.com"],
        },
        Preset {
            id: "suno",
            name: "Suno",
            name_key: None,
            detail: None,
            combined: false,
            domains: vec!["suno.com", "suno.ai"],
        },
        Preset {
            id: "elevenlabs",
            name: "ElevenLabs",
            name_key: None,
            detail: None,
            combined: false,
            domains: vec!["elevenlabs.io"],
        },
        Preset {
            id: "devai",
            name: "Cursor / Copilot",
            name_key: Some("pm.preset.devai"),
            detail: None,
            combined: false,
            domains: vec![
                "cursor.com",
                "cursor.sh",
                "api.githubcopilot.com",
                "copilot.github.com",
            ],
        },
    ];
    let ai_all = unique_domains(ai_presets.iter().flat_map(|p| p.domains.iter().copied()));
    let mut ai_group = ai_presets;
    ai_group.push(Preset {
        id: "ai-all",
        name: "All AI",
        name_key: Some("pm.preset.ai_all"),
        detail: None,
        combined: true,
        domains: ai_all,
    });

    vec![
        PresetGroup {
            id: "video",
            presets: vec![Preset {
                id: "youtube",
                name: "YouTube",
                name_key: None,
                detail: None,
                combined: false,
                domains: vec![
                    "youtube.com",
                    "youtu.be",
                    "yt.be",
                    "ytimg.com",
                    "googlevideo.com",
                    "ggpht.com",
                    "youtube-nocookie.com",
                    "youtubei.googleapis.com",
                ],
            }],
        },
        PresetGroup {
            id: "ai",
            presets: ai_group,
        },
        PresetGroup {
            id: "social",
            presets: vec![
                Preset {
                    id: "telegram",
                    name: "Telegram",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec![
                        "t.me",
                        "telegram.org",
                        "telegram.me",
                        "telegra.ph",
                        "telesco.pe",
                        "tg.dev",
                        "tdesktop.com",
                    ],
                },
                Preset {
                    id: "discord",
                    name: "Discord",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec![
                        "discord.com",
                        "discordapp.com",
                        "discordapp.net",
                        "discord.gg",
                        "discord.media",
                        "discordcdn.com",
                    ],
                },
                Preset {
                    id: "instagram",
                    name: "Instagram & Threads",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec![
                        "instagram.com",
                        "cdninstagram.com",
                        "ig.me",
                        "threads.net",
                        "threads.com",
                    ],
                },
                Preset {
                    id: "facebook",
                    name: "Facebook",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["facebook.com", "fb.com", "fbcdn.net"],
                },
                Preset {
                    id: "x",
                    name: "X (Twitter)",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["x.com", "twitter.com", "twimg.com", "t.co"],
                },
                Preset {
                    id: "linkedin",
                    name: "LinkedIn",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["linkedin.com", "licdn.com"],
                },
                Preset {
                    id: "viber",
                    name: "Viber",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["viber.com"],
                },
                Preset {
                    id: "signal",
                    name: "Signal",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["signal.org"],
                },
            ],
        },
        PresetGroup {
            id: "media",
            presets: vec![
                Preset {
                    id: "spotify",
                    name: "Spotify",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["spotify.com", "scdn.co", "spotifycdn.com"],
                },
                Preset {
                    id: "soundcloud",
                    name: "SoundCloud",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["soundcloud.com", "sndcdn.com"],
                },
                Preset {
                    id: "patreon",
                    name: "Patreon",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["patreon.com", "patreonusercontent.com"],
                },
            ],
        },
        PresetGroup {
            id: "work",
            presets: vec![
                Preset {
                    id: "figma",
                    name: "Figma",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["figma.com"],
                },
                Preset {
                    id: "canva",
                    name: "Canva",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["canva.com", "canva.dev"],
                },
                Preset {
                    id: "notion",
                    name: "Notion",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["notion.so", "notion.site"],
                },
                Preset {
                    id: "miro",
                    name: "Miro",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["miro.com"],
                },
                Preset {
                    id: "speedtest",
                    name: "Speedtest",
                    name_key: None,
                    detail: None,
                    combined: false,
                    domains: vec!["speedtest.net", "ooklaserver.net"],
                },
                Preset {
                    id: "cloudflare",
                    name: "Cloudflare",
                    name_key: Some("pm.preset.cloudflare"),
                    detail: None,
                    combined: false,
                    domains: vec!["challenges.cloudflare.com"],
                },
            ],
        },
    ]
}

/// JSON payload returned by `proxy.presets`.
pub fn catalog_payload() -> Value {
    json!({
        "groups": catalog(),
        "gemini_shared": GEMINI_SHARED,
    })
}

/// Merges canonicalized patterns for the requested preset IDs, validating each
/// domain through `rules::parse_patterns`.
pub fn merge_ids(ids: &[String]) -> Vec<String> {
    let all: Vec<Preset> = catalog().into_iter().flat_map(|g| g.presets).collect();
    let mut domains = Vec::new();
    for id in ids {
        if let Some(preset) = all.iter().find(|p| p.id == id.as_str()) {
            domains.extend(preset.domains.iter().copied());
        }
    }
    let text = unique_domains(domains).join("\n");
    rules::parse_patterns(&text)
        .map(|patterns| patterns.into_iter().map(|p| p.canonical()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_domains_parse_cleanly_and_dedup_ai_all() {
        for group in catalog() {
            for preset in group.presets {
                let text = preset.domains.join("\n");
                let parsed = rules::parse_patterns(&text).unwrap_or_else(|err| {
                    panic!("preset '{}' failed parse_patterns: {err}", preset.id)
                });
                assert!(!parsed.is_empty(), "preset '{}' is empty", preset.id);
                let unique = unique_domains(preset.domains.iter().copied());
                assert_eq!(
                    unique.len(),
                    preset.domains.len(),
                    "preset '{}' has duplicate entries",
                    preset.id
                );
            }
        }
    }

    #[test]
    fn gemini_shared_hosts_detects_missing_exact_entries() {
        assert_eq!(gemini_shared_hosts("example.com"), None);
        let missing = gemini_shared_hosts("gemini.google.com\n=www.google.com").unwrap();
        assert!(!missing.iter().any(|h| h == "=www.google.com"));
        assert!(missing.iter().any(|h| h == "=accounts.google.com"));
    }

    #[test]
    fn merge_ids_combines_unique_canonical_domains() {
        let merged = merge_ids(&["claude".into(), "claude".into(), "grok".into()]);
        assert_eq!(
            merged,
            vec![
                "claude.ai",
                "claude.com",
                "anthropic.com",
                "grok.com",
                "x.ai"
            ]
        );
    }
}
