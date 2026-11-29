//! Offering to translate a page that is not in the user's language.
//!
//! WebView2 has no translator of its own. Velocity finds out what language a
//! page is in - what the page declares, checked against the letters of its
//! text - and, if that is not the language the user reads, offers to
//! translate it. The translation is Google Translate's translation of
//! websites: the page is opened through it, which sends its address to
//! Google, so nothing happens until the user asks for it.

use serde::Deserialize;

/// Run in the page once it has loaded: what it declares and how many letters
/// of each script a sample of its text has. It reads and returns, nothing
/// more; the page can make it say anything, so the answer is only ever used
/// to decide whether to offer a translation.
pub const DETECT_SCRIPT: &str = r#"(() => {
  const root = document.documentElement;
  const lang = String((root && root.getAttribute("lang")) || "").slice(0, 32);
  const body = document.body;
  const text = body ? String(body.innerText || "").slice(0, 6000) : "";
  let cyrillic = 0, latin = 0, other = 0;
  for (const ch of text) {
    if (/[\u0400-\u04FF]/.test(ch)) cyrillic++;
    else if (/[A-Za-z\u00C0-\u024F]/.test(ch)) latin++;
    else if (/\p{L}/u.test(ch)) other++;
  }
  return JSON.stringify({ lang, cyrillic, latin, other });
})()"#;

/// Fewer letters than this say too little about a page.
const MIN_LETTERS: u32 = 60;
/// The most a detection answer may weigh, in bytes.
const MAX_ANSWER: usize = 4096;

/// What [`DETECT_SCRIPT`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PageText {
    pub lang: String,
    pub cyrillic: u32,
    pub latin: u32,
    pub other: u32,
}

impl PageText {
    /// Reads the engine's answer: the JSON of the string the script
    /// returned (or, from engines that unwrap it, that string itself).
    pub fn parse(answer: &str) -> Option<PageText> {
        if answer.len() > MAX_ANSWER {
            return None;
        }
        let inner = match serde_json::from_str::<serde_json::Value>(answer).ok()? {
            serde_json::Value::String(text) => text,
            serde_json::Value::Object(_) => answer.to_string(),
            _ => return None,
        };
        serde_json::from_str(&inner).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Cyrillic,
    Latin,
    Other,
}

/// The script a language is written in, for the languages whose script is
/// one of the three told apart.
fn script_of(lang: &str) -> Option<Script> {
    const CYRILLIC: &[&str] = &["ru", "uk", "be", "bg", "mk", "kk", "ky", "tg", "mn", "sr"];
    const LATIN: &[&str] = &[
        "en", "de", "fr", "es", "it", "pt", "nl", "pl", "cs", "sk", "sl", "hr", "bs", "ro", "hu",
        "sv", "da", "no", "nb", "nn", "fi", "et", "lv", "lt", "tr", "az", "uz", "id", "ms", "vi",
        "ca", "eu", "gl", "ga", "cy", "is", "sq", "af", "sw", "tl", "fil", "mt", "lb", "eo",
    ];
    const OTHER: &[&str] = &[
        "zh", "ja", "ko", "ar", "he", "fa", "ur", "hi", "bn", "th", "el", "ka", "hy", "ta", "te",
        "ml", "kn", "mr", "gu", "pa", "si", "my", "km", "lo", "am", "ne",
    ];
    if CYRILLIC.contains(&lang) {
        Some(Script::Cyrillic)
    } else if LATIN.contains(&lang) {
        Some(Script::Latin)
    } else if OTHER.contains(&lang) {
        Some(Script::Other)
    } else {
        None
    }
}

/// The script most of the text is in, if the text says enough.
fn dominant(page: &PageText) -> Option<Script> {
    let total = page.cyrillic as u64 + page.latin as u64 + page.other as u64;
    if total < MIN_LETTERS as u64 {
        return None;
    }
    let most = |count: u32| count as u64 * 10 >= total * 6;
    if most(page.cyrillic) {
        Some(Script::Cyrillic)
    } else if most(page.latin) {
        Some(Script::Latin)
    } else if most(page.other) {
        Some(Script::Other)
    } else {
        None
    }
}

/// The language of a tag such as "en-US" or "pt_BR": its first part, in
/// lower case, if it is one (two or three letters).
pub fn primary_language(tag: &str) -> Option<String> {
    let first = tag.trim().split(['-', '_']).next()?.to_ascii_lowercase();
    let first = match first.as_str() {
        // Old codes some pages still use.
        "iw" => "he".to_string(),
        "in" => "id".to_string(),
        _ => first,
    };
    ((2..=3).contains(&first.len()) && first.bytes().all(|b| b.is_ascii_lowercase()))
        .then_some(first)
}

/// A translation worth offering: from the page's language, when it is
/// known, into the user's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub from: Option<String>,
}

/// Should a translation of the page be offered to someone who reads `user`?
///
/// What a page declares is taken unless its own text contradicts it (pages
/// in Russian that say "en" exist). A page that declares nothing is offered
/// when its letters are of another script than the user's language: in the
/// same script nothing tells two languages apart, and an offer in the
/// user's own language would be noise.
pub fn offer(page: &PageText, user: &str) -> Option<Offer> {
    let script = dominant(page)?;
    let user = primary_language(user)?;
    let declared = primary_language(&page.lang)
        .filter(|lang| script_of(lang).is_none_or(|written| written == script));
    match declared {
        Some(lang) if lang == user => None,
        Some(lang) => Some(Offer { from: Some(lang) }),
        None => match script_of(&user) {
            Some(written) if written == script => None,
            _ => Some(Offer { from: None }),
        },
    }
}

/// The host Google Translate shows translated websites under.
const TRANSLATED_SUFFIX: &str = ".translate.goog";

/// Where `url` is shown translated into `to` (from `from`, or whatever
/// language Google finds). Only web pages, and not one already translated.
pub fn translate_url(url: &str, from: Option<&str>, to: &str) -> Option<String> {
    let page = url::Url::parse(url).ok()?;
    if !matches!(page.scheme(), "http" | "https") || page.host_str().is_none() || is_translated(url)
    {
        return None;
    }
    let to = primary_language(to)?;
    let from = from
        .and_then(primary_language)
        .unwrap_or_else(|| "auto".into());
    let mut address = url::Url::parse("https://translate.google.com/translate").ok()?;
    address
        .query_pairs_mut()
        .append_pair("sl", &from)
        .append_pair("tl", &to)
        .append_pair("hl", &to)
        .append_pair("u", url);
    Some(address.into())
}

/// Is `url` a page as Google Translate shows it translated?
pub fn is_translated(url: &str) -> bool {
    url::Url::parse(url).ok().is_some_and(|page| {
        page.scheme() == "https"
            && page
                .host_str()
                .is_some_and(|host| host.to_ascii_lowercase().ends_with(TRANSLATED_SUFFIX))
    })
}

/// The page a translated one is a translation of.
///
/// Google writes the original host into its own: every "-" doubled and every
/// "." made a "-" ("my-site.example.com" is "my--site-example-com"), and
/// adds parameters of its own, all named "_x_tr_...".
pub fn original_url(url: &str) -> Option<String> {
    let page = url::Url::parse(url).ok()?;
    if !is_translated(url) {
        return None;
    }
    let host = page.host_str()?.to_ascii_lowercase();
    let encoded = host.strip_suffix(TRANSLATED_SUFFIX)?;
    let mut original = String::with_capacity(encoded.len());
    let mut chars = encoded.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '-' {
            if chars.peek() == Some(&'-') {
                chars.next();
                original.push('-');
            } else {
                original.push('.');
            }
        } else {
            original.push(ch);
        }
    }
    if original.is_empty() || original.starts_with('.') || original.ends_with('.') {
        return None;
    }
    let mut scheme = "https".to_string();
    let mut kept = Vec::new();
    for (key, value) in page.query_pairs() {
        if key == "_x_tr_sch" {
            if value == "http" {
                scheme = "http".into();
            }
        } else if !key.starts_with("_x_tr_") {
            kept.push((key.into_owned(), value.into_owned()));
        }
    }
    let mut back = url::Url::parse(&format!("{scheme}://{original}")).ok()?;
    back.set_path(page.path());
    if !kept.is_empty() {
        back.query_pairs_mut().extend_pairs(kept);
    }
    back.set_fragment(page.fragment());
    Some(back.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lang: &str, cyrillic: u32, latin: u32, other: u32) -> PageText {
        PageText {
            lang: lang.into(),
            cyrillic,
            latin,
            other,
        }
    }

    #[test]
    fn what_the_engine_answers_is_read_with_care() {
        let inner = r#"{"lang":"en-US","cyrillic":0,"latin":900,"other":3}"#;
        let answered = serde_json::to_string(inner).unwrap();
        assert_eq!(PageText::parse(&answered), Some(text("en-US", 0, 900, 3)));
        assert_eq!(PageText::parse(inner), Some(text("en-US", 0, 900, 3)));
        for odd in ["", "null", "42", "\"not json\"", "[1,2]", &"x".repeat(5000)] {
            assert_eq!(PageText::parse(odd), None, "{odd}");
        }
    }

    #[test]
    fn languages_of_tags() {
        assert_eq!(primary_language("en-US").as_deref(), Some("en"));
        assert_eq!(primary_language(" pt_BR ").as_deref(), Some("pt"));
        assert_eq!(primary_language("RU").as_deref(), Some("ru"));
        assert_eq!(primary_language("fil").as_deref(), Some("fil"));
        assert_eq!(primary_language("iw").as_deref(), Some("he"));
        for odd in ["", "e", "english", "x1", "-en", "<b>"] {
            assert_eq!(primary_language(odd), None, "{odd}");
        }
    }

    #[test]
    fn a_translation_is_offered_for_pages_in_another_language() {
        // An English page to a Russian reader, declared or not.
        assert_eq!(
            offer(&text("en", 0, 2000, 0), "ru"),
            Some(Offer {
                from: Some("en".into())
            })
        );
        assert_eq!(
            offer(&text("", 0, 2000, 0), "ru"),
            Some(Offer { from: None })
        );
        assert_eq!(
            offer(&text("de-DE", 5, 2000, 0), "ru"),
            Some(Offer {
                from: Some("de".into())
            })
        );
        // A Ukrainian page that says so.
        assert_eq!(
            offer(&text("uk", 2000, 40, 0), "ru"),
            Some(Offer {
                from: Some("uk".into())
            })
        );
        // A Japanese page to a Russian reader.
        assert_eq!(
            offer(&text("ja", 0, 50, 1500), "ru-RU"),
            Some(Offer {
                from: Some("ja".into())
            })
        );
        // A Russian page to an English reader, even one that says nothing.
        assert_eq!(
            offer(&text("", 3000, 100, 0), "en"),
            Some(Offer { from: None })
        );
    }

    #[test]
    fn no_translation_is_offered_without_a_reason() {
        // The reader's own language.
        assert_eq!(offer(&text("ru", 3000, 200, 0), "ru"), None);
        assert_eq!(offer(&text("en-GB", 0, 3000, 0), "en-US"), None);
        // A Russian page that claims to be English (a common slip).
        assert_eq!(offer(&text("en", 3000, 200, 0), "ru"), None);
        // A page that declares nothing, in the reader's own script.
        assert_eq!(offer(&text("", 3000, 100, 0), "ru"), None);
        assert_eq!(offer(&text("", 0, 3000, 0), "en"), None);
        // Too little text, or text of mixed scripts.
        assert_eq!(offer(&text("en", 0, 20, 0), "ru"), None);
        assert_eq!(offer(&text("", 900, 900, 0), "ru"), None);
        // A reader whose language is not one.
        assert_eq!(offer(&text("en", 0, 2000, 0), ""), None);
    }

    #[test]
    fn pages_are_translated_through_google_translate() {
        let address =
            translate_url("https://github.com/a/b?tab=readme#top", Some("en"), "ru").unwrap();
        let parsed = url::Url::parse(&address).unwrap();
        assert_eq!(parsed.host_str(), Some("translate.google.com"));
        let query: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            query,
            [
                ("sl".into(), "en".into()),
                ("tl".into(), "ru".into()),
                ("hl".into(), "ru".into()),
                ("u".into(), "https://github.com/a/b?tab=readme#top".into()),
            ]
        );
        assert!(translate_url("https://example.com/", None, "ru-RU")
            .unwrap()
            .contains("sl=auto&tl=ru"));
        for (url, to) in [
            ("velocity://settings", "ru"),
            ("file:///C:/x.html", "ru"),
            ("https://github-com.translate.goog/a?_x_tr_tl=ru", "ru"),
            ("https://example.com/", "russian"),
            ("not a url", "ru"),
        ] {
            assert_eq!(translate_url(url, None, to), None, "{url}");
        }
    }

    #[test]
    fn the_original_of_a_translated_page() {
        assert!(is_translated("https://github-com.translate.goog/a/b"));
        assert!(!is_translated("https://github.com/a/b"));
        assert!(!is_translated("https://translate.goog.example/a"));
        assert_eq!(
            original_url("https://github-com.translate.goog/a/b?tab=readme&_x_tr_sl=auto&_x_tr_tl=ru&_x_tr_hl=ru#top")
                .as_deref(),
            Some("https://github.com/a/b?tab=readme#top")
        );
        assert_eq!(
            original_url("https://my--site-example-com.translate.goog/?_x_tr_sch=http&_x_tr_tl=ru")
                .as_deref(),
            Some("http://my-site.example.com/")
        );
        assert_eq!(original_url("https://github.com/a"), None);
        assert_eq!(original_url("https://-x.translate.goog/"), None);
    }
}
