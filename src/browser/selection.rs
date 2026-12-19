//! Text selected on websites is untrusted. Classify it once, without network
//! access, before the popup opens. Do not send the result back to the page.
use crate::navigation::parse_web_url;
use serde::Serialize;

pub fn link(text: &str) -> Option<String> {
    let mut value = text.trim();
    if value.is_empty()
        || value.encode_utf16().take(2049).count() > 2048
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    // Trim sentence punctuation but leave e.g. Wikipedia's /wiki/C_(language).
    let mut extra = value
        .matches(')')
        .count()
        .saturating_sub(value.matches('(').count());
    loop {
        value = value.trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '»', '"', '\'']);
        if extra == 0 || !value.ends_with(')') {
            break;
        }
        value = &value[..value.len() - 1];
        extra -= 1;
    }
    let scheme = value
        .split_once("://")
        .is_some_and(|(s, _)| s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http"));
    let url = if scheme {
        parse_web_url(value)?
    } else {
        // Reject other schemes, including strings a URL parser might
        // reinterpret as credentials or a port.
        if value.split(['/', '?', '#']).next()?.contains(':') {
            return None;
        }
        parse_web_url(&format!("https://{value}"))?
    };
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let (domain, tld) = host.rsplit_once('.')?;
    if !domain.split('.').all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) || !(tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
        || tld.starts_with("xn--"))
    {
        return None;
    }
    if !scheme
        && !host.starts_with("www.")
        && url.path() == "/"
        && url.query().is_none()
        && !matches!(
            tld,
            "com"
                | "org"
                | "net"
                | "ru"
                | "ua"
                | "by"
                | "kz"
                | "io"
                | "dev"
                | "app"
                | "ai"
                | "me"
                | "co"
                | "uk"
                | "de"
                | "fr"
                | "info"
                | "edu"
                | "gov"
                | "tv"
                | "xn--p1ai"
                | "xn--p1acf"
        )
    {
        return None;
    }
    Some(url.into())
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Money {
    amount: f64,
    currency: &'static str,
}

fn currency(name: &str) -> Option<&'static str> {
    Some(match name.trim().to_lowercase().as_str() {
        "$" | "us$" | "usd" | "доллар" | "доллара" | "долларов" | "dollar" | "dollars" | "бакс"
        | "баксов" => "USD",
        "€" | "eur" | "euro" | "euros" | "евро" => "EUR",
        "£" | "gbp" | "pound" | "pounds" | "фунт стерлингов" | "фунтов стерлингов" => {
            "GBP"
        }
        "₽" | "rub" | "руб" | "руб." | "рубль" | "рубля" | "рублей" | "р." | "rouble"
        | "roubles" | "ruble" | "rubles" => "RUB",
        "₴" | "uah" | "грн" | "грн." | "гривна" | "гривны" | "гривен" | "гривня" | "гривні"
        | "гривень" | "hryvnia" => "UAH",
        "₸" | "kzt" | "тенге" | "tenge" => "KZT",
        "byn" | "бел. руб." | "бел. руб" | "белорусских рублей" => {
            "BYN"
        }
        "¥" | "cny" | "rmb" | "yuan" | "юань" | "юаня" | "юаней" => "CNY",
        "₺" | "try" | "лира" | "лиры" | "лир" | "lira" => "TRY",
        "zł" | "pln" | "злотый" | "злотых" | "zloty" => "PLN",
        _ => return None,
    })
}

pub fn money(text: &str) -> Option<Money> {
    let text = text.trim();
    if text.encode_utf16().take(61).count() > 60 {
        return None;
    }
    let first = text.find(|c: char| c.is_ascii_digit())?;
    let end = text.rfind(|c: char| c.is_ascii_digit())? + 1;
    let currency = if first == 0 {
        currency(&text[end..])?
    } else if end == text.len() {
        currency(&text[..first])?
    } else {
        return None;
    };
    // A single comma with three trailing digits is a thousands separator.
    // For two different separators the last marks the decimal fraction.
    let raw = &text[first..end];
    let dots = raw.matches('.').count();
    let commas = raw.matches(',').count();
    let decimal = match (dots, commas) {
        (1, 0) => Some('.'),
        (0, 1) if raw.rsplit(',').next()?.len() != 3 => Some(','),
        (1.., 1..) => raw
            .rsplit_once([',', '.'])
            .map(|(prefix, _)| raw.as_bytes()[prefix.len()] as char),
        _ => None,
    };
    let (integer, fraction) = match decimal {
        Some(mark) => raw.rsplit_once(mark)?,
        None => (raw, ""),
    };
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut digits = String::new();
    for (i, group) in integer
        .split(|c: char| matches!(c, '.' | ',' | '\'') || c.is_whitespace())
        .enumerate()
    {
        if (i > 0 && group.len() != 3) || !group.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.push_str(group);
    }
    if !fraction.is_empty() {
        digits.push('.');
        digits.push_str(fraction);
    }
    let amount = digits.parse::<f64>().ok()?;
    (amount > 0. && amount.is_finite()).then_some(Money { amount, currency })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_addresses() {
        for (text, expected) in [
            ("https://a.example/x", "https://a.example/x"),
            ("www.example.com", "https://www.example.com/"),
            ("example.com/path?q=1", "https://example.com/path?q=1"),
            ("github.com", "https://github.com/"),
            ("пример.рф", "https://xn--e1afmkfd.xn--p1ai/"),
            ("example.com.", "https://example.com/"),
            (
                "https://example.com/wiki/C_(language).",
                "https://example.com/wiki/C_(language)",
            ),
            ("https://example.com/a).", "https://example.com/a"),
        ] {
            assert_eq!(link(text).as_deref(), Some(expected), "{text}");
        }
        for text in [
            "e.g",
            "file.txt",
            "1.5",
            "v2.0",
            "hello world",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "(see example.com)",
            "",
            "name@example.com",
            "https://x:y@example.com",
            "https://127.0.0.1/",
            "file:///tmp/foo",
            "https://user@example.com/",
        ] {
            assert_eq!(link(text), None, "{text}");
        }
    }

    #[test]
    fn localized_prices() {
        for (text, amount, code) in [
            ("$100", 100., "USD"),
            ("100 USD", 100., "USD"),
            ("50 €", 50., "EUR"),
            ("€ 1,234.50", 1234.5, "EUR"),
            ("1 000 руб.", 1000., "RUB"),
            ("1 000 ₽", 1000., "RUB"),
            ("200 грн", 200., "UAH"),
            ("¥3000", 3000., "CNY"),
            ("12.5 Euro", 12.5, "EUR"),
            ("1.234,56 €", 1234.56, "EUR"),
            ("1\u{202f}234,50 ₽", 1234.5, "RUB"),
            ("1,234 US$", 1234., "USD"),
            ("55 бел. руб.", 55., "BYN"),
            ("12 300 ₸", 12300., "KZT"),
            ("100 zł", 100., "PLN"),
            ("£3.50", 3.5, "GBP"),
            ("₺18", 18., "TRY"),
        ] {
            assert_eq!(
                money(text),
                Some(Money {
                    amount,
                    currency: code
                }),
                "{text}"
            );
        }
        for text in [
            "5 km", "100", "$", "USD", "100 XYZ", "-5 $", "$1 2", "$1,2,3", "$1e6", "0 USD",
            "£2.3.4",
        ] {
            assert_eq!(money(text), None, "{text}");
        }
    }
}
