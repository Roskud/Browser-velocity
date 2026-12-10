//! Reader view: the article of the page in a calm layout over it
//! (`reader.js`). F9 or the main menu opens it, and closes it again.

/// What the page answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Opened,
    Closed,
    /// No article was found on the page.
    NoArticle,
}

/// The words of the view, in the interface's language.
fn strings(language: &str) -> serde_json::Value {
    let words: [&str; 7] = match language {
        "ru" => [
            "Режим чтения",
            "Мельче",
            "Крупнее",
            "Светлая",
            "Сепия",
            "Тёмная",
            "Закрыть (Esc)",
        ],
        "uk" => [
            "Режим читання",
            "Дрібніше",
            "Більше",
            "Світла",
            "Сепія",
            "Темна",
            "Закрити (Esc)",
        ],
        _ => [
            "Reader view",
            "Smaller",
            "Larger",
            "Light",
            "Sepia",
            "Dark",
            "Close (Esc)",
        ],
    };
    let minutes = match language {
        "ru" => "{n} мин чтения",
        "uk" => "{n} хв читання",
        _ => "{n} min read",
    };
    serde_json::json!({
        "title": words[0], "smaller": words[1], "larger": words[2],
        "light": words[3], "sepia": words[4], "dark": words[5], "close": words[6],
        "minutes": minutes,
    })
}

/// The script that opens (or, run again, closes) the reader view.
pub fn script(language: &str) -> String {
    SCRIPT.replace("__READER_STRINGS__", &strings(language).to_string())
}

const SCRIPT: &str = include_str!("reader.js");

/// Reads the page's answer (the JSON of a string, or the string itself).
pub fn outcome(answer: &str) -> Outcome {
    let word = serde_json::from_str::<String>(answer).unwrap_or_else(|_| answer.to_string());
    match word.as_str() {
        "opened" => Outcome::Opened,
        "closed" => Outcome::Closed,
        _ => Outcome::NoArticle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_are_put_in_as_json_in_the_interfaces_language() {
        let ru = script("ru");
        assert!(!ru.contains("__READER_STRINGS__"));
        assert!(ru.contains("\"title\":\"Режим чтения\""));
        assert!(script("en").contains("\"minutes\":\"{n} min read\""));
        // An unknown language reads in English.
        assert!(script("de").contains("Reader view"));
    }

    #[test]
    fn the_answer_is_read_as_the_engine_hands_it_over() {
        assert_eq!(outcome("\"opened\""), Outcome::Opened);
        assert_eq!(outcome("closed"), Outcome::Closed);
        assert_eq!(outcome("\"none\""), Outcome::NoArticle);
        assert_eq!(outcome(""), Outcome::NoArticle);
    }
}
