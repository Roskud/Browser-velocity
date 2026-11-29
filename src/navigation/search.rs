//! Search engines.

use serde::Serialize;

use crate::settings::Settings;

/// A search engine: `template` contains `%s` where the encoded query goes.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct SearchEngine {
    pub id: String,
    pub name: String,
    pub template: String,
}

struct Builtin {
    id: &'static str,
    name: &'static str,
    template: &'static str,
}

const BUILTINS: &[Builtin] = &[
    Builtin {
        id: "duckduckgo",
        name: "DuckDuckGo",
        template: "https://duckduckgo.com/?q=%s",
    },
    Builtin {
        id: "google",
        name: "Google",
        template: "https://www.google.com/search?q=%s",
    },
    Builtin {
        id: "bing",
        name: "Bing",
        template: "https://www.bing.com/search?q=%s",
    },
    Builtin {
        id: "yandex",
        name: "Yandex",
        template: "https://yandex.ru/search/?text=%s",
    },
    Builtin {
        id: "brave",
        name: "Brave Search",
        template: "https://search.brave.com/search?q=%s",
    },
    Builtin {
        id: "startpage",
        name: "Startpage",
        template: "https://www.startpage.com/sp/search?query=%s",
    },
    Builtin {
        id: "ecosia",
        name: "Ecosia",
        template: "https://www.ecosia.org/search?q=%s",
    },
];

/// Ids of the built-in engines, in menu order.
pub const BUILTIN_ENGINES: &[&str] = &[
    "duckduckgo",
    "google",
    "bing",
    "yandex",
    "brave",
    "startpage",
    "ecosia",
];

impl SearchEngine {
    pub fn builtin(id: &str) -> Option<SearchEngine> {
        BUILTINS.iter().find(|b| b.id == id).map(|b| SearchEngine {
            id: b.id.into(),
            name: b.name.into(),
            template: b.template.into(),
        })
    }

    pub fn all_builtin() -> Vec<SearchEngine> {
        BUILTINS
            .iter()
            .map(|b| SearchEngine {
                id: b.id.into(),
                name: b.name.into(),
                template: b.template.into(),
            })
            .collect()
    }

    /// The engine selected in `settings`, falling back to the default engine
    /// if the stored choice is unusable.
    pub fn from_settings(settings: &Settings) -> SearchEngine {
        if settings.search_engine == "custom" && settings.custom_search_url.contains("%s") {
            return SearchEngine {
                id: "custom".into(),
                name: crate::navigation::host_of(&settings.custom_search_url.replace("%s", "q")),
                template: settings.custom_search_url.clone(),
            };
        }
        SearchEngine::builtin(&settings.search_engine)
            .or_else(|| SearchEngine::builtin(BUILTIN_ENGINES[0]))
            .expect("default search engine exists")
    }

    /// URL of the results page for `query`.
    pub fn search_url(&self, query: &str) -> String {
        let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
        self.template.replace("%s", &encoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_ids_match_table() {
        assert_eq!(BUILTIN_ENGINES.len(), BUILTINS.len());
        for id in BUILTIN_ENGINES {
            let engine = SearchEngine::builtin(id).unwrap();
            assert!(engine.template.starts_with("https://"));
            assert_eq!(engine.template.matches("%s").count(), 1);
        }
    }

    #[test]
    fn query_is_encoded() {
        let engine = SearchEngine::builtin("duckduckgo").unwrap();
        assert_eq!(
            engine.search_url("rust & webview2 = ♥"),
            "https://duckduckgo.com/?q=rust+%26+webview2+%3D+%E2%99%A5"
        );
        assert_eq!(
            engine.search_url("a#b?c/d"),
            "https://duckduckgo.com/?q=a%23b%3Fc%2Fd"
        );
    }

    #[test]
    fn custom_engine_from_settings() {
        let mut settings = Settings::default();
        assert_eq!(SearchEngine::from_settings(&settings).id, "duckduckgo");
        settings.custom_search_url = "https://search.example/?query=%s".into();
        settings.search_engine = "custom".into();
        let engine = SearchEngine::from_settings(&settings);
        assert_eq!(engine.id, "custom");
        assert_eq!(engine.name, "search.example");
        assert_eq!(
            engine.search_url("x y"),
            "https://search.example/?query=x+y"
        );
        settings.search_engine = "does-not-exist".into();
        assert_eq!(SearchEngine::from_settings(&settings).id, "duckduckgo");
    }
}
