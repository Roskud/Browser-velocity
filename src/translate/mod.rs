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
        parse_engine_json(answer)
    }
}

/// Parses a value returned by a script that `JSON.stringify`s its result:
/// either a JSON string containing the encoded value (as CEF/WebView2 return
/// it) or the JSON value directly (as engines that unwrap it return it),
/// without building an intermediate `serde_json::Value` tree.
fn parse_engine_json<T: serde::de::DeserializeOwned>(answer: &str) -> Option<T> {
    let trimmed = answer.trim_start();
    if trimmed.starts_with('"') {
        let inner: String = serde_json::from_str(trimmed).ok()?;
        serde_json::from_str(&inner).ok()
    } else {
        serde_json::from_str(trimmed).ok()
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

/// Whether `offer` should be shown given the user's `never_languages` list.
/// Matches by normalized primary language tag (e.g. `"en-US"` matches `"en"`).
pub fn should_offer(offer: &Offer, never_languages: &[String]) -> bool {
    let Some(from) = offer.from.as_deref().and_then(primary_language) else {
        return true;
    };
    !never_languages
        .iter()
        .filter_map(|lang| primary_language(lang))
        .any(|lang| lang == from)
}

/// Collects the page's own translatable text, each run tagged (so the
/// answer that comes back for it can be put back exactly where it came
/// from) and cached (so going back to the original needs no second trip to
/// the page, let alone the network). Answers the JSON array of the
/// *distinct* texts to translate, each trimmed of the space around it.
///
/// - Skips `<script>`, `<style>`, form fields, editable text, code
///   (`<code>`, `<pre>`, `<kbd>`, `<samp>`, `<var>`), and anything marked
///   `translate="no"` or with the class `notranslate` - the opt-outs real
///   Chromium's own translator honours.
/// - Skips runs without a single letter (numbers, prices, punctuation,
///   symbols): nothing to translate, and every one would cost a request.
/// - The same text met again (a menu entry, a button repeated on every
///   card) is sent once and put back everywhere it stood.
/// - At most `MAX` distinct texts: a page with more has the rest left as it
///   is, rather than the requests growing without bound.
///
/// Follows an open shadow root the same way it follows the light DOM - a
/// `TreeWalker` on its own stops at the shadow boundary, so a page built
/// of web components (an increasingly ordinary way to build one, not an
/// edge case) would otherwise answer as if it had no text at all. A closed
/// shadow root is not followed: `element.shadowRoot` reads `null` for one,
/// by the same design that keeps it from any other outside script.
pub const COLLECT_SCRIPT: &str = r#"(() => {
  const previous = window.__velocityTranslate;
  if (previous && previous.observer) previous.observer.disconnect();
  const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEXTAREA', 'INPUT', 'SELECT', 'OPTION', 'TITLE',
    'CODE', 'PRE', 'KBD', 'SAMP', 'VAR']);
  const MAX = 2500;
  const LETTER = /\p{L}/u;
  const state = {
    entries: [], byNode: new WeakMap(), observed: new WeakSet(), index: new Map(), texts: [], translations: [],
    dirty: false, stopped: false, observer: null,
  };
  const observe = (root) => {
    if (!root || !state.observer || state.observed.has(root)) return;
    state.observed.add(root);
    state.observer.observe(root, { childList: true, subtree: true, characterData: true });
  };
  const isBad = (el) => {
    for (; el; el = el.parentElement) {
      if (SKIP.has(el.tagName) || el.isContentEditable || el.getAttribute('translate') === 'no' ||
          (el.classList && el.classList.contains('notranslate'))) {
        return true;
      }
    }
    return false;
  };
  // Adds the text runs of `root` not met before; the distinct texts not met
  // before go to `fresh`, in the order of their numbers.
  state.collect = (root, fresh) => {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
    let node;
    while ((node = walker.nextNode())) {
      if (node.nodeType === Node.ELEMENT_NODE) {
        if (node.shadowRoot && !isBad(node)) {
          observe(node.shadowRoot);
          state.collect(node.shadowRoot, fresh);
        }
        continue;
      }
      if (state.byNode.has(node)) continue;
      const original = node.nodeValue;
      const text = original ? original.trim() : '';
      if (!text || !LETTER.test(text)) continue;
      if (isBad(node.parentElement)) continue;
      let at = state.index.get(text);
      if (at === undefined) {
        if (state.texts.length >= MAX) continue;
        at = state.texts.length;
        state.index.set(text, at);
        state.texts.push(text);
        fresh.push(text);
      }
      const entry = { node, original, at, applied: null };
      state.byNode.set(node, entry);
      state.entries.push(entry);
    }
  };
  // Puts every translation there is into every run of its text, with the
  // space that was around the run.
  state.apply = () => {
    for (const entry of state.entries) {
      const translated = state.translations[entry.at];
      if (typeof translated !== 'string' || !entry.node.isConnected) continue;
      const lead = entry.original.match(/^\s*/)[0];
      const trail = entry.original.slice(lead.length).match(/\s*$/)[0];
      const value = lead + translated + trail;
      entry.applied = value;
      if (entry.node.nodeValue !== value) entry.node.nodeValue = value;
    }
  };
  // Text added later, or a run the page itself rewrote, is translated too
  // (see FOLLOW_SCRIPT): noted here, read when the browser asks.
  state.observer = new MutationObserver((records) => {
    for (const record of records) {
      if (record.type === 'characterData') {
        const entry = state.byNode.get(record.target);
        const now = record.target.nodeValue;
        if (entry) {
          if (now === entry.applied || now === entry.original) continue;
          state.byNode.delete(record.target);
          entry.node = document.createTextNode('');
        } else {
          // A number or placeholder may become translatable without any
          // change to the collection of DOM nodes.
          if (!now || !LETTER.test(now) || isBad(record.target.parentElement)) continue;
        }
      }
      state.dirty = true;
    }
  });
  observe(document.documentElement);
  window.__velocityTranslate = state;
  const fresh = [];
  state.collect(document.body || document.documentElement, fresh);
  return JSON.stringify(fresh);
})()"#;

/// Collects what was added to a translated page since it was last asked
/// (new messages of a chat, the next screen of an endless list, a run the
/// page rewrote), and puts in at once the texts already translated. Answers
/// `{"start": n, "texts": [...]}` - the distinct texts never met before,
/// numbered from `n` - or `start: -1` when nothing changed or the page has
/// no translation going.
pub const FOLLOW_SCRIPT: &str = r#"(() => {
  const state = window.__velocityTranslate;
  if (!state || state.stopped || !state.collect || !state.dirty) return JSON.stringify({ start: -1, texts: [] });
  state.dirty = false;
  if (state.entries.length > 20000) state.entries = state.entries.filter((entry) => entry.node.isConnected);
  const start = state.texts.length;
  const fresh = [];
  state.collect(document.body || document.documentElement, fresh);
  state.apply();
  return JSON.stringify({ start, texts: fresh });
})()"#;

/// Reads what [`COLLECT_SCRIPT`] answered: the texts to translate. The
/// engine hands back the JSON of the value the script returned - and the
/// script returns a string (the JSON of the texts), so that is a JSON
/// string holding the JSON array; an engine that unwraps it gives the array
/// itself. Both are read; anything else, or no text at all, is `None`.
pub fn parse_collected(answer: &str) -> Option<Vec<String>> {
    // The texts themselves are bounded by `MAX`; this is far above them.
    if answer.len() > 16 * 1024 * 1024 {
        return None;
    }
    parse_engine_json::<Vec<String>>(answer).filter(|texts| !texts.is_empty())
}

/// Puts each translation [`COLLECT_SCRIPT`] (or [`FOLLOW_SCRIPT`]) asked for
/// back everywhere its text stood, with the space that was around it there
/// (`"Hello "` before a link stays apart from it: `"Привет "`).
/// `translations` are those of the texts numbered from `start`; one not
/// translated (yet) is `None` and its text is left as it is. `{json}` is a
/// safe literal, never page content: it comes only from this module's own
/// parsing of the translator's answer.
pub fn apply_script(start: usize, translations: &[Option<String>]) -> String {
    let json = serde_json::to_string(translations).unwrap_or_else(|_| "[]".into());
    format!(
        r#"(() => {{
  const state = window.__velocityTranslate;
  if (!state || state.stopped || !state.apply) return;
  const translations = {json};
  for (let i = 0; i < translations.length; i++) {{
    if (typeof translations[i] === 'string') state.translations[{start} + i] = translations[i];
  }}
  state.apply();
}})()"#
    )
}

/// The page's own text again: every run still showing the translation put
/// there gets back the text it had (a run the page has changed since is
/// left as the page made it), and nothing more is followed.
pub const RESTORE_SCRIPT: &str = r#"(() => {
  const state = window.__velocityTranslate;
  if (!state) return;
  state.stopped = true;
  if (state.observer) state.observer.disconnect();
  for (const entry of state.entries) {
    if (entry.node.isConnected && entry.applied !== null && entry.node.nodeValue === entry.applied) {
      entry.node.nodeValue = entry.original;
    }
  }
  window.__velocityTranslate = null;
})()"#;

/// Reads what [`FOLLOW_SCRIPT`] answered: the number of the first new text
/// and the new texts, or `None` when there is nothing new to translate.
pub fn parse_followed(answer: &str) -> Option<(usize, Vec<String>)> {
    #[derive(serde::Deserialize)]
    struct Followed {
        start: i64,
        texts: Vec<String>,
    }
    if answer.len() > 16 * 1024 * 1024 {
        return None;
    }
    let followed: Followed = parse_engine_json(answer)?;
    let start = usize::try_from(followed.start).ok()?;
    (!followed.texts.is_empty()).then_some((start, followed.texts))
}

/// Google's translator for ordinary text, the one real Chromium's own
/// in-page translator also calls, no key needed. Reached the same way any
/// other request the browser itself makes is - through its own routing, so
/// a mandatory proxy holds for it exactly as for a page load.
const TRANSLATE_API: &str = "https://translate.googleapis.com/translate_a/single";

/// Separates the texts asked for in one request narrowly enough that no
/// real page's own text is ever mistaken for it: a control character
/// rendered text does not contain. Matched only against what the
/// translator echoes back as the text asked for - never against its own
/// translation of it, which it is free to translate too (confirmed against
/// the real service: it does, sometimes).
const SPLIT_MARKER: &str = "\u{1}VELOCITY-SPLIT\u{1}";

/// At most this many texts, or this many bytes of them, go in one request -
/// comfortably under what a real request of either shape has carried.
pub const MAX_BATCH_TEXTS: usize = 50;
pub const MAX_BATCH_BYTES: usize = 3000;

/// Approximate length of `text` once encoded as an `application/x-www-form-urlencoded`
/// query value (`q=...`). Non-ASCII UTF-8 bytes expand 3x (`%XX`), so sizing
/// batches by encoded length avoids HTTP 414 URI Too Long on Cyrillic/CJK/Arabic pages.
fn encoded_query_len(text: &str) -> usize {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*' | b' ') {
                1
            } else {
                3
            }
        })
        .sum()
}

/// Prefix that fits one translation request, preserving UTF-8 boundaries.
/// Prefer a nearby word boundary so the translated fragment ends cleanly.
pub fn selection_prefix(text: &str) -> (&str, bool) {
    let mut bytes = 0;
    let mut word_end = 0;
    for (index, ch) in text.char_indices() {
        let mut buf = [0; 4];
        bytes += encoded_query_len(ch.encode_utf8(&mut buf));
        if bytes > MAX_BATCH_BYTES {
            let end = if word_end > 0 && index - word_end <= 128 {
                word_end
            } else {
                index
            };
            return (text[..end].trim_end(), true);
        }
        if ch.is_whitespace() {
            word_end = index;
        }
    }
    (text, false)
}

#[cfg(test)]
#[test]
fn selection_is_bounded_by_encoded_bytes_and_keeps_paragraphs() {
    let short = "Привет!\nКак дела? 🌍";
    assert_eq!(selection_prefix(short), (short, false));
    let long = short.repeat(200);
    let (prefix, shortened) = selection_prefix(&long);
    assert!(shortened && long.starts_with(prefix));
    assert!(prefix.contains('\n'));
    assert!(encoded_query_len(prefix) <= MAX_BATCH_BYTES);
    assert!(prefix.len() < MAX_BATCH_BYTES / 2);
}

/// Splits `texts` into runs of indices for [`translate_batch_url`], each
/// under both limits above (an empty list makes no runs). A caller zips a
/// batch's own answer back to `texts[run]`, in order.
pub fn batches(texts: &[String]) -> Vec<std::ops::Range<usize>> {
    let sep_len = encoded_query_len("\n") * 2 + encoded_query_len(SPLIT_MARKER);
    let mut out = Vec::new();
    let mut start = 0;
    let mut count = 0usize;
    let mut bytes = 0usize;
    for (i, text) in texts.iter().enumerate() {
        let text_len = encoded_query_len(text);
        if count > 0 && (count >= MAX_BATCH_TEXTS || bytes + sep_len + text_len > MAX_BATCH_BYTES) {
            out.push(start..i);
            start = i;
            count = 0;
            bytes = 0;
        }
        if count > 0 {
            bytes += sep_len;
        }
        bytes += text_len;
        count += 1;
    }
    if count > 0 {
        out.push(start..texts.len());
    }
    out
}

/// The address that asks the translator for `texts` (joined by
/// [`SPLIT_MARKER`]), from `from` (or whatever it finds) into `to`.
pub fn translate_batch_url(texts: &[String], from: Option<&str>, to: &str) -> Option<url::Url> {
    if texts.is_empty() {
        return None;
    }
    let to = primary_language(to)?;
    let from = from
        .and_then(primary_language)
        .unwrap_or_else(|| "auto".into());
    // Strip any stray U+0001 from page text so no page string can forge a split marker.
    let sep = format!("\n{SPLIT_MARKER}\n");
    let mut joined = String::new();
    for (i, text) in texts.iter().enumerate() {
        if i > 0 {
            joined.push_str(&sep);
        }
        if text.contains('\u{1}') {
            joined.push_str(&text.replace('\u{1}', ""));
        } else {
            joined.push_str(text);
        }
    }
    let mut address = url::Url::parse(TRANSLATE_API).ok()?;
    address
        .query_pairs_mut()
        .append_pair("client", "gtx")
        .append_pair("sl", &from)
        .append_pair("tl", &to)
        .append_pair("dt", "t")
        .append_pair("q", &joined);
    Some(address)
}

/// Reads the translator's own nested-array answer as `(translated,
/// original)` pairs, in the order they came. Skips trailing `[null, null, ...]`
/// transliteration metadata entries that Google appends for Cyrillic/CJK/Arabic.
fn parse_segments(answer: &[u8]) -> Option<Vec<(String, String)>> {
    let value: serde_json::Value = serde_json::from_slice(answer).ok()?;
    let segments = value.get(0)?.as_array()?;
    let mut out = Vec::with_capacity(segments.len());
    for segment in segments {
        let pair = segment.as_array()?;
        match (pair.first(), pair.get(1)) {
            (Some(t), Some(o)) if t.is_null() && o.is_null() => continue,
            (Some(t), Some(o)) => {
                out.push((t.as_str()?.to_string(), o.as_str()?.to_string()));
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Splits one request's answer back into one translation per text that was
/// asked for. A text of more than one sentence can come back as more than
/// one segment - rejoined here up to the next [`SPLIT_MARKER`] segment the
/// translator echoed back untouched. `None` if the answer could not be
/// read, did not come back to exactly `count` texts once split, or has a
/// blank translation. The caller leaves that batch untranslated instead
/// of risking a translation under the wrong text or erasing an original.
pub fn split_translated_batch(answer: &[u8], count: usize) -> Option<Vec<String>> {
    if count == 0 {
        return None;
    }
    let segments = parse_segments(answer)?;
    if count == 1 {
        let joined: String = segments.iter().map(|(t, _)| t.as_str()).collect();
        let text = joined.trim();
        return (!text.is_empty()).then(|| vec![text.to_string()]);
    }
    // Count markers even for the usual standalone-segment path. A reply
    // can contain the right number of standalone separators and still
    // carry an extra one inside a text segment.
    let orig_markers: usize = segments
        .iter()
        .map(|(_, original)| original.matches(SPLIT_MARKER).count())
        .sum();
    if orig_markers != count - 1 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    let mut current = String::new();
    for (translated, original) in &segments {
        if original.trim() == SPLIT_MARKER {
            out.push(std::mem::take(&mut current).trim().to_string());
        } else {
            current.push_str(translated);
        }
    }
    out.push(current.trim().to_string());
    if out.len() == count {
        return out
            .iter()
            .all(|text| !text.is_empty() && !text.contains(SPLIT_MARKER))
            .then_some(out);
    }
    // Google sometimes merges a short text and the adjacent SPLIT_MARKER into
    // one segment. Only recover when both the echoed originals and the
    // translations carry the exact `count - 1` untouched markers.
    let full_translated: String = segments.iter().map(|(t, _)| t.as_str()).collect();
    let pieces: Vec<String> = full_translated
        .split(SPLIT_MARKER)
        .map(|part| part.trim().to_string())
        .collect();
    (pieces.len() == count && pieces.iter().all(|text| !text.is_empty())).then_some(pieces)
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
    fn the_collected_texts_are_read_as_the_engine_hands_them_over() {
        let texts = vec!["Hello".to_string(), "Привет, \"мир\"".to_string()];
        let returned = serde_json::to_string(&texts).unwrap();
        // WebView2's answer: the JSON of the string the script returned.
        let answered = serde_json::to_string(&returned).unwrap();
        assert_eq!(parse_collected(&answered), Some(texts.clone()));
        // An engine that unwraps it.
        assert_eq!(parse_collected(&returned), Some(texts));
        for odd in [
            "",
            "null",
            "42",
            "\"[]\"",
            "[]",
            "\"not json\"",
            "[1,2]",
            "{}",
        ] {
            assert_eq!(parse_collected(odd), None, "{odd}");
        }
    }

    #[test]
    fn what_follows_a_translation_is_read_as_the_engine_hands_it_over() {
        let inner = r#"{"start":12,"texts":["New message","Ещё"]}"#;
        let answered = serde_json::to_string(inner).unwrap();
        let wanted = Some((12, vec!["New message".to_string(), "Ещё".to_string()]));
        assert_eq!(parse_followed(&answered), wanted);
        assert_eq!(parse_followed(inner), wanted);
        for nothing in [
            r#""{\"start\":-1,\"texts\":[]}""#,
            r#""{\"start\":3,\"texts\":[]}""#,
            "",
            "null",
            "[]",
        ] {
            assert_eq!(parse_followed(nothing), None, "{nothing}");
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
    fn the_translator_is_asked_through_the_browser_s_own_routing() {
        let texts = vec!["Hello".to_string(), "World".to_string()];
        let address = translate_batch_url(&texts, Some("en"), "ru").unwrap();
        assert_eq!(address.host_str(), Some("translate.googleapis.com"));
        let query: std::collections::HashMap<String, String> = address
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(query.get("client").map(String::as_str), Some("gtx"));
        assert_eq!(query.get("sl").map(String::as_str), Some("en"));
        assert_eq!(query.get("tl").map(String::as_str), Some("ru"));
        assert_eq!(query.get("dt").map(String::as_str), Some("t"));
        assert_eq!(
            query.get("q").map(String::as_str),
            Some("Hello\n\u{1}VELOCITY-SPLIT\u{1}\nWorld")
        );
        assert!(translate_batch_url(&texts, None, "ru-RU")
            .unwrap()
            .query_pairs()
            .any(|(k, v)| k == "sl" && v == "auto"));
        assert_eq!(translate_batch_url(&[], Some("en"), "ru"), None);
        assert_eq!(translate_batch_url(&texts, None, "not a language"), None);
    }

    #[test]
    fn texts_are_split_into_batches_under_either_limit() {
        let short: Vec<String> = (0..3).map(|i| format!("text {i}")).collect();
        assert_eq!(batches(&short), vec![0..3]);
        assert_eq!(
            batches(&[] as &[String]),
            Vec::<std::ops::Range<usize>>::new()
        );
        // One run right at MAX_BATCH_TEXTS stays whole; one more starts a
        // second batch.
        let exactly_max: Vec<String> = (0..MAX_BATCH_TEXTS).map(|i| format!("{i}")).collect();
        assert_eq!(batches(&exactly_max), vec![0..MAX_BATCH_TEXTS]);
        let one_more: Vec<String> = (0..=MAX_BATCH_TEXTS).map(|i| format!("{i}")).collect();
        assert_eq!(
            batches(&one_more),
            vec![0..MAX_BATCH_TEXTS, MAX_BATCH_TEXTS..MAX_BATCH_TEXTS + 1]
        );
        // One text alone over the byte limit still gets its own batch
        // (never split mid-text) rather than looping forever.
        let huge = vec!["x".repeat(MAX_BATCH_BYTES * 2)];
        assert_eq!(batches(&huge), vec![0..1]);
    }

    #[test]
    fn a_real_answer_with_an_untranslated_marker_is_split_back_correctly() {
        // Captured verbatim from the real service: three texts joined by
        // SPLIT_MARKER, which the translator itself translated in the
        // answer (into Russian) - still matched correctly, since only the
        // echoed original is ever compared against it.
        let answer = r#"[[["С возвращением\n","Welcome back\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["РАЗДЕЛЕНИЕ СКОРОСТИ\n","\u0001VELOCITY-SPLIT\u0001\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["Войти\n","Sign in\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["РАЗДЕЛЕНИЕ СКОРОСТИ\n","\u0001VELOCITY-SPLIT\u0001\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["Ваш аккаунт","Your account",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"]]]]],null,"en",null,null,null,null,[]]"#.as_bytes();
        let translated = split_translated_batch(answer, 3).unwrap();
        assert_eq!(
            translated,
            ["С возвращением", "Войти", "Ваш аккаунт"]
                .map(str::to_string)
                .to_vec()
        );
    }

    #[test]
    fn a_text_of_several_sentences_comes_back_as_one_translation() {
        // Captured verbatim from the real service (its own "§§§" probe
        // marker substituted for this module's real one): the first and
        // third of three texts are each split into several sentences by
        // the translator itself, with no marker between them - every
        // sentence up to the next marker segment belongs to one answer.
        let answer = r#"[[["Добро пожаловать на наш сайт. ","Welcome to our site. ",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"]]]],["Мы надеемся, что вам понравится ваше пребывание здесь сегодня.\n","We hope you enjoy your stay here today.\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["\u0001VELOCITY-SPLIT\u0001\n","\u0001VELOCITY-SPLIT\u0001\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["Войти\n","Sign in\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["\u0001VELOCITY-SPLIT\u0001\n","\u0001VELOCITY-SPLIT\u0001\n",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"],true]]],["Это гораздо более длинный абзац, состоящий из нескольких предложений. ","This is a much longer paragraph with several sentences. ",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"]]]],["Это говорит о многом. ","It talks about many things. ",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"]]]],["Вот третье предложение на всякий случай.","Here is a third sentence for good measure.",null,null,3,null,null,[[]],[[["8e6adaf1f9ae06bcb9663531e5521abb","en_ru_2023q1.md"]]]]],null,"en",null,null,null,null,[]]"#.as_bytes();
        let translated = split_translated_batch(answer, 3).unwrap();
        assert_eq!(
            translated[0],
            "Добро пожаловать на наш сайт. Мы надеемся, что вам понравится ваше пребывание здесь сегодня."
        );
        assert_eq!(translated[1], "Войти");
        assert_eq!(
            translated[2],
            "Это гораздо более длинный абзац, состоящий из нескольких предложений. Это говорит о многом. Вот третье предложение на всякий случай."
        );
    }

    #[test]
    fn an_answer_with_the_wrong_number_of_texts_is_not_guessed_at() {
        // Only one text answered for, although two were asked.
        let answer =
            r#"[[["Привет","Hello",null,null,3]]],null,"en",null,null,null,null,[]]"#.as_bytes();
        assert_eq!(split_translated_batch(answer, 2), None);
        assert_eq!(split_translated_batch(b"not json", 1), None);
        assert_eq!(split_translated_batch(b"{}", 1), None);
    }

    #[test]
    fn an_extra_marker_does_not_slip_through_the_standalone_separator_path() {
        let extra_echo = r#"[[["Привет","Hello\u0001VELOCITY-SPLIT\u0001extra"],["separator","\u0001VELOCITY-SPLIT\u0001"],["Мир","World"]]]"#;
        let extra_translation = r#"[[["Привет\u0001VELOCITY-SPLIT\u0001","Hello"],["separator","\u0001VELOCITY-SPLIT\u0001"],["Мир","World"]]]"#;
        for answer in [extra_echo, extra_translation] {
            assert_eq!(split_translated_batch(answer.as_bytes(), 2), None);
        }
    }

    #[test]
    fn a_blank_translation_does_not_replace_the_original() {
        // The provider may echo the original but supply no translated text.
        // Selection then shows the existing error instead of a blank success.
        let selection = r#"[[[" \n\t","Selected text"]]]"#;
        assert_eq!(split_translated_batch(selection.as_bytes(), 1), None);

        // A missing second translation in a page batch leaves the source
        // text alone, including when the marker was merged into a segment.
        let separate =
            r#"[[["Привет","Hello"],["marker","\u0001VELOCITY-SPLIT\u0001"],[" ","World"]]]"#;
        let merged =
            r#"[[["Привет\u0001VELOCITY-SPLIT\u0001 ","Hello\u0001VELOCITY-SPLIT\u0001World"]]]"#;
        for answer in [separate, merged] {
            assert_eq!(split_translated_batch(answer.as_bytes(), 2), None);
        }
    }

    #[test]
    fn trailing_transliteration_entries_do_not_drop_the_batch() {
        // Google appends `[null, null, transliteration, source_translit]` for
        // CJK, Cyrillic and Arabic answers.
        let answer = r#"[[["Привет\n","Hello\n",null,null,10],["\u0001VELOCITY-SPLIT\u0001\n","\u0001VELOCITY-SPLIT\u0001\n",null,null,10],["Мир","World",null,null,10],[null,null,"Privet\nMir",null]],null,"en"]"#.as_bytes();
        assert_eq!(
            split_translated_batch(answer, 2),
            Some(vec!["Привет".to_string(), "Мир".to_string()])
        );
        // An array with only null metadata entries still fails cleanly.
        let only_meta = r#"[[[null,null,"Privet",null]],null,"en"]"#.as_bytes();
        assert_eq!(split_translated_batch(only_meta, 1), None);
    }

    #[test]
    fn non_latin_batches_stay_within_url_encoded_budget() {
        // 300 Cyrillic chars = 600 UTF-8 bytes, but ~1800 bytes once percent-encoded.
        let cyrillic = vec!["Приветмир ".repeat(30); 4];
        let runs = batches(&cyrillic);
        assert!(
            runs.len() >= 2,
            "expected encoded-length splitting for Cyrillic texts, got {runs:?}"
        );
        for run in runs {
            let url = translate_batch_url(&cyrillic[run], Some("ru"), "en").unwrap();
            assert!(
                url.as_str().len() <= MAX_BATCH_BYTES + 256,
                "batch URL too long: {} bytes",
                url.as_str().len()
            );
        }
    }

    #[test]
    fn the_collect_script_also_looks_inside_an_open_shadow_root() {
        // The JS itself is only checked for shape here; that it actually
        // behaves this way in a real document - finding light-DOM and
        // (nested) open-shadow-DOM text, skipping a closed shadow root and
        // one under `translate="no"` - was checked against a real
        // Chromium, not assumed.
        assert!(COLLECT_SCRIPT.contains("node.shadowRoot"));
        assert!(COLLECT_SCRIPT.contains("SHOW_ELEMENT"));
    }

    #[test]
    fn the_apply_script_embeds_translations_as_a_safe_json_literal() {
        let translations = vec![
            Some("</script>".to_string()),
            None,
            Some("say \"hi\"\\n".to_string()),
        ];
        let script = apply_script(7, &translations);
        let expected_json = serde_json::to_string(&translations).unwrap();
        assert!(
            script.contains(&format!("const translations = {expected_json};")),
            "{script}"
        );
    }

    #[test]
    fn should_offer_respects_never_languages_across_region_tags() {
        let en = Offer {
            from: Some("en".to_string()),
        };
        assert!(!should_offer(&en, &["en-US".to_string()]));
        assert!(should_offer(&en, &["de".to_string()]));
        assert!(should_offer(&Offer { from: None }, &["en".to_string()]));
    }

    #[test]
    fn split_recovers_merged_marker_segments_and_strips_forged_markers() {
        // Short menu labels merged by Google into a single segment containing SPLIT_MARKER.
        let merged = r#"[[["Главная\n\u0001VELOCITY-SPLIT\u0001\nО нас","Home\n\u0001VELOCITY-SPLIT\u0001\nAbout",null,null,10]],null,"en"]"#.as_bytes();
        assert_eq!(
            split_translated_batch(merged, 2),
            Some(vec!["Главная".to_string(), "О нас".to_string()])
        );
        // If Google translated the marker inside a merged segment, still refuse rather than misalign.
        let mangled = r#"[[["Главная\nСКОРОСТЬ-РАЗДЕЛ\nО нас","Home\n\u0001VELOCITY-SPLIT\u0001\nAbout",null,null,10]],null,"en"]"#.as_bytes();
        assert_eq!(split_translated_batch(mangled, 2), None);
        // Forged U+0001 characters in page text are stripped before joining.
        let url = translate_batch_url(
            &[format!("Hello {SPLIT_MARKER} world"), "Bye".to_string()],
            Some("en"),
            "ru",
        )
        .unwrap();
        let q = url
            .query_pairs()
            .find(|(k, _)| k == "q")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(q.matches(SPLIT_MARKER).count(), 1);
        assert!(COLLECT_SCRIPT.contains("observe(node.shadowRoot)"));
    }
}
