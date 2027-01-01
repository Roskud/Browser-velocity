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

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Conversion {
    pub value: f64,
    pub unit: &'static str,
    pub symbol: &'static str,
}

// ------------------------------------------------------ math evaluator --

const MAX_EXPRESSION: usize = 200;
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq)]
enum MathTok<'a> {
    Num(f64, bool),
    Fn(&'a str),
    Op(char),
    LParen,
    RParen,
}

fn is_word_start(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '_' | 'π' | 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё')
}

fn is_word_cont(c: char) -> bool {
    is_word_start(c) || c.is_ascii_digit()
}

fn not_math(source: &str) -> bool {
    let bytes = source.as_bytes();
    // Date: 2024-01-15, 15/01/2024, 15.01.2024
    if let Some(sep_pos) = source.find(['-', '/', '.']) {
        let sep = bytes[sep_pos] as char;
        let parts: Vec<&str> = source.split(sep).collect();
        if parts.len() == 3
            && (1..=4).contains(&parts[0].len())
            && (1..=2).contains(&parts[1].len())
            && (1..=4).contains(&parts[2].len())
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
    }
    // Phone number: +..., (999)..., or 123-45-67
    if source.chars().all(|c| {
        c.is_ascii_digit() || c.is_whitespace() || matches!(c, '+' | '(' | ')' | '-' | '–')
    }) {
        let has_plus = source.starts_with('+');
        let has_paren_digits = {
            let mut in_p = false;
            let mut count = 0usize;
            let mut found = false;
            for c in source.chars() {
                if c == '(' {
                    in_p = true;
                    count = 0;
                } else if c == ')' {
                    if in_p && count >= 3 {
                        found = true;
                    }
                    in_p = false;
                } else if in_p {
                    if c.is_ascii_digit() {
                        count += 1;
                    } else {
                        in_p = false;
                    }
                }
            }
            found
        };
        let has_double_dash = {
            let mut segs = source.split(['-', '–']);
            let mut digit_runs = 0usize;
            let mut prev_digit = false;
            let mut found = false;
            if let Some(first) = segs.next() {
                prev_digit = first.bytes().last().is_some_and(|b| b.is_ascii_digit());
                for seg in segs {
                    let starts = seg.bytes().next().is_some_and(|b| b.is_ascii_digit());
                    let all_digits = !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit());
                    if prev_digit && starts {
                        digit_runs += 1;
                        if digit_runs >= 2 {
                            found = true;
                            break;
                        }
                    } else {
                        digit_runs = 0;
                    }
                    prev_digit =
                        all_digits || seg.bytes().last().is_some_and(|b| b.is_ascii_digit());
                }
            }
            found
        };
        if has_plus || has_paren_digits || has_double_dash {
            return true;
        }
    }
    // Plain range of integers: 1990-2000, 10 - 20
    let mut parts = source.split(['-', '–']).map(str::trim);
    let first = parts.next();
    let rest: Vec<&str> = parts.collect();
    if !rest.is_empty()
        && first.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && rest
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    false
}

fn is_math_func(name: &str) -> bool {
    matches!(
        name,
        "sqrt"
            | "cbrt"
            | "abs"
            | "round"
            | "floor"
            | "ceil"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "ln"
            | "log"
            | "lg"
            | "log2"
            | "exp"
    )
}

fn apply_math_func(name: &str, arg: f64) -> f64 {
    match name {
        "sqrt" => arg.sqrt(),
        "cbrt" => arg.cbrt(),
        "abs" => arg.abs(),
        "round" => arg.round(),
        "floor" => arg.floor(),
        "ceil" => arg.ceil(),
        "sin" => arg.sin(),
        "cos" => arg.cos(),
        "tan" => arg.tan(),
        "asin" => arg.asin(),
        "acos" => arg.acos(),
        "atan" => arg.atan(),
        "ln" => arg.ln(),
        "log" | "lg" => arg.log10(),
        "log2" => arg.log2(),
        "exp" => arg.exp(),
        _ => f64::NAN,
    }
}

fn tokenize_math(text: &str) -> Option<Vec<MathTok<'_>>> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut at = 0usize;
    while at < text.len() {
        let rest = &text[at..];
        let ch = rest.chars().next()?;
        if ch.is_whitespace() || ch == '\u{00a0}' || ch == '\u{202f}' {
            at += ch.len_utf8();
            continue;
        }
        // Number: digits with optional decimal point/comma and exponent
        if ch.is_ascii_digit()
            || (matches!(ch, '.' | ',') && rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
        {
            let start = at;
            while at < text.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            if at < text.len()
                && matches!(bytes[at], b'.' | b',')
                && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
            {
                at += 1;
                while at < text.len() && bytes[at].is_ascii_digit() {
                    at += 1;
                }
            }
            if at < text.len() && matches!(bytes[at], b'e' | b'E') {
                let exp_start = at;
                at += 1;
                if at < text.len() && matches!(bytes[at], b'+' | b'-') {
                    at += 1;
                }
                let digits_start = at;
                while at < text.len() && bytes[at].is_ascii_digit() {
                    at += 1;
                }
                if at == digits_start {
                    at = exp_start;
                }
            }
            let num_str = text[start..at].replace(',', ".");
            let value = num_str.parse::<f64>().ok()?;
            if !value.is_finite() {
                return None;
            }
            tokens.push(MathTok::Num(value, false));
            continue;
        }
        if is_word_start(ch) {
            let start = at;
            at += ch.len_utf8();
            while at < text.len() {
                let next = text[at..].chars().next()?;
                if is_word_cont(next) {
                    at += next.len_utf8();
                } else {
                    break;
                }
            }
            let lower = text[start..at].to_lowercase();
            match lower.as_str() {
                "of" | "от" => tokens.push(MathTok::Op('*')),
                "pi" | "π" => tokens.push(MathTok::Num(std::f64::consts::PI, true)),
                "e" => tokens.push(MathTok::Num(std::f64::consts::E, true)),
                _ if is_math_func(&lower) => {
                    // Store canonical static slice
                    let static_name = match lower.as_str() {
                        "sqrt" => "sqrt",
                        "cbrt" => "cbrt",
                        "abs" => "abs",
                        "round" => "round",
                        "floor" => "floor",
                        "ceil" => "ceil",
                        "sin" => "sin",
                        "cos" => "cos",
                        "tan" => "tan",
                        "asin" => "asin",
                        "acos" => "acos",
                        "atan" => "atan",
                        "ln" => "ln",
                        "log" => "log",
                        "lg" => "lg",
                        "log2" => "log2",
                        "exp" => "exp",
                        _ => return None,
                    };
                    tokens.push(MathTok::Fn(static_name));
                }
                _ => return None,
            }
            continue;
        }
        if ch == '*' && bytes.get(at + 1) == Some(&b'*') {
            tokens.push(MathTok::Op('^'));
            at += 2;
            continue;
        }
        match ch {
            '(' => tokens.push(MathTok::LParen),
            ')' => tokens.push(MathTok::RParen),
            '+' | '-' | '*' | '/' | '^' | '%' => tokens.push(MathTok::Op(ch)),
            '×' | '·' | '∙' => tokens.push(MathTok::Op('*')),
            '÷' => tokens.push(MathTok::Op('/')),
            '−' | '–' => tokens.push(MathTok::Op('-')),
            _ => return None,
        }
        at += ch.len_utf8();
    }
    Some(tokens)
}

struct MathParser<'a> {
    tokens: &'a [MathTok<'a>],
    at: usize,
    depth: usize,
    last_percent: bool,
}

impl<'a> MathParser<'a> {
    fn peek(&self) -> Option<MathTok<'a>> {
        self.tokens.get(self.at).copied()
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let out = f(self);
        self.depth -= 1;
        out
    }

    fn atom(&mut self) -> Option<f64> {
        self.deeper(|p| {
            let tok = *p.tokens.get(p.at)?;
            p.at += 1;
            match tok {
                MathTok::Num(v, _) => Some(v),
                MathTok::Fn(name) => {
                    let arg = if matches!(p.peek(), Some(MathTok::LParen)) {
                        p.atom()?
                    } else {
                        p.unary()?
                    };
                    Some(apply_math_func(name, arg))
                }
                MathTok::LParen => {
                    let v = p.sum()?;
                    if !matches!(p.peek(), Some(MathTok::RParen)) {
                        return None;
                    }
                    p.at += 1;
                    Some(v)
                }
                _ => None,
            }
        })
    }

    fn postfix(&mut self) -> Option<f64> {
        let mut v = self.atom()?;
        while matches!(self.peek(), Some(MathTok::Op('%'))) {
            self.at += 1;
            v /= 100.0;
            self.last_percent = true;
        }
        Some(v)
    }

    fn unary(&mut self) -> Option<f64> {
        self.deeper(|p| match p.peek() {
            Some(MathTok::Op(op @ ('-' | '+'))) => {
                p.at += 1;
                let v = p.unary()?;
                Some(if op == '-' { -v } else { v })
            }
            _ => p.power(),
        })
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.postfix()?;
        if matches!(self.peek(), Some(MathTok::Op('^'))) {
            self.at += 1;
            return self.deeper(|p| Some(base.powf(p.unary()?)));
        }
        Some(base)
    }

    fn implicit_product(before: Option<MathTok<'a>>, next: Option<MathTok<'a>>) -> bool {
        matches!(
            (before, next),
            (
                Some(MathTok::Num(_, false)),
                Some(MathTok::LParen | MathTok::Fn(_) | MathTok::Num(_, true))
            ) | (Some(MathTok::RParen), Some(MathTok::LParen))
        )
    }

    fn product(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        loop {
            match self.peek() {
                Some(MathTok::Op(op @ ('*' | '/'))) => {
                    self.at += 1;
                    let r = self.unary()?;
                    v = if op == '*' { v * r } else { v / r };
                }
                next => {
                    let before = self
                        .at
                        .checked_sub(1)
                        .and_then(|i| self.tokens.get(i).copied());
                    if Self::implicit_product(before, next) {
                        v *= self.unary()?;
                    } else {
                        return Some(v);
                    }
                }
            }
        }
    }

    fn sum(&mut self) -> Option<f64> {
        self.deeper(|p| {
            let mut v = p.product()?;
            loop {
                match p.peek() {
                    Some(MathTok::Op(op @ ('+' | '-'))) => {
                        p.at += 1;
                        p.last_percent = false;
                        let r = p.product()?;
                        let amount = if p.last_percent { v * r } else { r };
                        p.last_percent = false;
                        v = if op == '+' { v + amount } else { v - amount };
                    }
                    _ => return Some(v),
                }
            }
        })
    }
}

/// Evaluates an arithmetic expression from untrusted selected text without eval.
/// Returns `None` for plain numbers, dates, phone numbers, ranges or invalid input.
pub fn evaluate(text: &str) -> Option<f64> {
    let source = text.trim().trim_end_matches(|c: char| c.is_whitespace());
    let source = source.strip_suffix('=').map_or(source, str::trim_end);
    if source.is_empty() || source.encode_utf16().take(MAX_EXPRESSION + 1).count() > MAX_EXPRESSION
    {
        return None;
    }
    if not_math(source) {
        return None;
    }
    let tokens = tokenize_math(source)?;
    if tokens.is_empty() {
        return None;
    }
    let mut operators = 0usize;
    let mut numbers = 0usize;
    let mut has_constant = false;
    for tok in &tokens {
        match tok {
            MathTok::Op(_) | MathTok::Fn(_) => operators += 1,
            MathTok::Num(_, constant) => {
                numbers += 1;
                if *constant {
                    has_constant = true;
                }
            }
            _ => {}
        }
    }
    if (operators == 0 && !has_constant) || numbers == 0 {
        return None;
    }
    let mut parser = MathParser {
        tokens: &tokens,
        at: 0,
        depth: 0,
        last_percent: false,
    };
    let value = parser.sum()?;
    if parser.at != tokens.len() || !value.is_finite() {
        return None;
    }
    Some(if value == 0.0 { 0.0 } else { value })
}

// ------------------------------------------------------ unit converter --

fn parse_general_number(text: &str) -> Option<f64> {
    let mut value = String::with_capacity(text.len());
    for c in text.trim().chars() {
        if !c.is_whitespace() && !matches!(c, '\u{00a0}' | '\u{202f}' | '\'') {
            value.push(c);
        }
    }
    if value.is_empty() {
        return None;
    }
    let body = value.strip_prefix(['+', '-']).unwrap_or(value.as_str());
    let sign = if value.starts_with('-') { "-" } else { "" };
    if body.is_empty()
        || !body
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }
    if matches!(body, "." | ",") {
        return None;
    }
    let dots = body.matches('.').count();
    let commas = body.matches(',').count();
    let normalized = if dots > 0 && commas > 0 {
        if body.rfind('.') > body.rfind(',') {
            body.replace(',', "")
        } else {
            body.replace('.', "").replace(',', ".")
        }
    } else if commas > 0 {
        if commas == 1 && !body.rsplit(',').next().is_some_and(|tail| tail.len() == 3) {
            body.replace(',', ".")
        } else {
            body.replace(',', "")
        }
    } else if dots > 1 {
        body.replace('.', "")
    } else {
        body.to_string()
    };
    let parsed = format!("{sign}{normalized}").parse::<f64>().ok()?;
    parsed.is_finite().then_some(parsed)
}

#[derive(Clone, Copy)]
struct UnitDef {
    id: &'static str,
    kind: &'static str,
    factor: f64,
    symbol: &'static str,
    names: &'static [&'static str],
    to: &'static [&'static str],
}

const UNITS: &[UnitDef] = &[
    // length (base: metre)
    UnitDef {
        id: "mm",
        kind: "length",
        factor: 0.001,
        symbol: "mm",
        names: &[
            "mm",
            "мм",
            "millimeter",
            "millimeters",
            "millimetre",
            "millimetres",
            "миллиметр",
            "миллиметра",
            "миллиметров",
        ],
        to: &["in"],
    },
    UnitDef {
        id: "cm",
        kind: "length",
        factor: 0.01,
        symbol: "cm",
        names: &[
            "cm",
            "см",
            "centimeter",
            "centimeters",
            "centimetre",
            "centimetres",
            "сантиметр",
            "сантиметра",
            "сантиметров",
        ],
        to: &["in", "ft"],
    },
    UnitDef {
        id: "m",
        kind: "length",
        factor: 1.0,
        symbol: "m",
        names: &[
            "m",
            "м",
            "meter",
            "meters",
            "metre",
            "metres",
            "метр",
            "метра",
            "метров",
        ],
        to: &["ft", "yd"],
    },
    UnitDef {
        id: "km",
        kind: "length",
        factor: 1000.0,
        symbol: "km",
        names: &[
            "km",
            "км",
            "kilometer",
            "kilometers",
            "kilometre",
            "kilometres",
            "километр",
            "километра",
            "километров",
        ],
        to: &["mi"],
    },
    UnitDef {
        id: "in",
        kind: "length",
        factor: 0.0254,
        symbol: "in",
        names: &["in", "inch", "inches", "″", "\"", "дюйм", "дюйма", "дюймов"],
        to: &["cm"],
    },
    UnitDef {
        id: "ft",
        kind: "length",
        factor: 0.3048,
        symbol: "ft",
        names: &["ft", "foot", "feet", "′", "'", "фут", "фута", "футов"],
        to: &["m", "cm"],
    },
    UnitDef {
        id: "yd",
        kind: "length",
        factor: 0.9144,
        symbol: "yd",
        names: &["yd", "yard", "yards", "ярд", "ярда", "ярдов"],
        to: &["m"],
    },
    UnitDef {
        id: "mi",
        kind: "length",
        factor: 1609.344,
        symbol: "mi",
        names: &["mi", "mile", "miles", "миля", "мили", "миль"],
        to: &["km"],
    },
    UnitDef {
        id: "nmi",
        kind: "length",
        factor: 1852.0,
        symbol: "nmi",
        names: &[
            "nmi",
            "nautical mile",
            "nautical miles",
            "морская миля",
            "морских миль",
        ],
        to: &["km"],
    },
    // mass (base: kilogram)
    UnitDef {
        id: "mg",
        kind: "mass",
        factor: 1e-6,
        symbol: "mg",
        names: &[
            "mg",
            "мг",
            "milligram",
            "milligrams",
            "миллиграмм",
            "миллиграмма",
            "миллиграммов",
        ],
        to: &["g"],
    },
    UnitDef {
        id: "g",
        kind: "mass",
        factor: 0.001,
        symbol: "g",
        names: &["g", "г", "gram", "grams", "грамм", "грамма", "граммов"],
        to: &["oz"],
    },
    UnitDef {
        id: "kg",
        kind: "mass",
        factor: 1.0,
        symbol: "kg",
        names: &[
            "kg",
            "кг",
            "kilogram",
            "kilograms",
            "килограмм",
            "килограмма",
            "килограммов",
        ],
        to: &["lb"],
    },
    UnitDef {
        id: "t",
        kind: "mass",
        factor: 1000.0,
        symbol: "t",
        names: &["t", "т", "tonne", "tonnes", "тонна", "тонны", "тонн"],
        to: &["lb"],
    },
    UnitDef {
        id: "oz",
        kind: "mass",
        factor: 0.028349523125,
        symbol: "oz",
        names: &["oz", "ounce", "ounces", "унция", "унции", "унций"],
        to: &["g"],
    },
    UnitDef {
        id: "lb",
        kind: "mass",
        factor: 0.45359237,
        symbol: "lb",
        names: &["lb", "lbs", "pound", "pounds", "фунт", "фунта", "фунтов"],
        to: &["kg"],
    },
    UnitDef {
        id: "st",
        kind: "mass",
        factor: 6.35029318,
        symbol: "st",
        names: &["st", "stone", "stones"],
        to: &["kg"],
    },
    // temperature (base: kelvin; factor unused)
    UnitDef {
        id: "C",
        kind: "temperature",
        factor: 1.0,
        symbol: "°C",
        names: &[
            "°c",
            "℃",
            "°с",
            "celsius",
            "градус цельсия",
            "градусов цельсия",
            "градуса цельсия",
            "градусов по цельсию",
            "градуса по цельсию",
        ],
        to: &["F"],
    },
    UnitDef {
        id: "F",
        kind: "temperature",
        factor: 1.0,
        symbol: "°F",
        names: &[
            "°f",
            "℉",
            "fahrenheit",
            "градусов по фаренгейту",
            "градуса по фаренгейту",
        ],
        to: &["C"],
    },
    UnitDef {
        id: "K",
        kind: "temperature",
        factor: 1.0,
        symbol: "K",
        names: &["kelvin", "kelvins", "кельвин", "кельвинов", "кельвина"],
        to: &["C"],
    },
    // digital data (base: byte; KB = 1024 bytes)
    UnitDef {
        id: "B",
        kind: "data",
        factor: 1.0,
        symbol: "B",
        names: &["b", "byte", "bytes", "байт", "байта", "байтов", "б"],
        to: &["KB"],
    },
    UnitDef {
        id: "KB",
        kind: "data",
        factor: 1024.0,
        symbol: "KB",
        names: &[
            "kb",
            "kib",
            "кб",
            "кбайт",
            "килобайт",
            "килобайта",
            "килобайтов",
        ],
        to: &["B", "MB"],
    },
    UnitDef {
        id: "MB",
        kind: "data",
        factor: 1024.0 * 1024.0,
        symbol: "MB",
        names: &[
            "mb",
            "mib",
            "мб",
            "мбайт",
            "мегабайт",
            "мегабайта",
            "мегабайтов",
        ],
        to: &["KB", "GB"],
    },
    UnitDef {
        id: "GB",
        kind: "data",
        factor: 1024.0 * 1024.0 * 1024.0,
        symbol: "GB",
        names: &[
            "gb",
            "gib",
            "гб",
            "гбайт",
            "гигабайт",
            "гигабайта",
            "гигабайтов",
        ],
        to: &["MB", "TB"],
    },
    UnitDef {
        id: "TB",
        kind: "data",
        factor: 1024.0 * 1024.0 * 1024.0 * 1024.0,
        symbol: "TB",
        names: &[
            "tb",
            "tib",
            "тб",
            "тбайт",
            "терабайт",
            "терабайта",
            "терабайтов",
        ],
        to: &["GB"],
    },
    // time (base: second)
    UnitDef {
        id: "ms",
        kind: "time",
        factor: 0.001,
        symbol: "ms",
        names: &[
            "ms",
            "мс",
            "millisecond",
            "milliseconds",
            "миллисекунда",
            "миллисекунды",
            "миллисекунд",
        ],
        to: &["s"],
    },
    UnitDef {
        id: "s",
        kind: "time",
        factor: 1.0,
        symbol: "s",
        names: &[
            "s",
            "sec",
            "secs",
            "second",
            "seconds",
            "с",
            "сек",
            "секунда",
            "секунды",
            "секунд",
        ],
        to: &["min", "ms"],
    },
    UnitDef {
        id: "min",
        kind: "time",
        factor: 60.0,
        symbol: "min",
        names: &[
            "min",
            "mins",
            "minute",
            "minutes",
            "мин",
            "минута",
            "минуты",
            "минут",
        ],
        to: &["h", "s"],
    },
    UnitDef {
        id: "h",
        kind: "time",
        factor: 3600.0,
        symbol: "h",
        names: &[
            "h",
            "hr",
            "hrs",
            "hour",
            "hours",
            "ч",
            "час",
            "часа",
            "часов",
        ],
        to: &["min", "d"],
    },
    UnitDef {
        id: "d",
        kind: "time",
        factor: 86400.0,
        symbol: "d",
        names: &[
            "d",
            "day",
            "days",
            "дн",
            "день",
            "дня",
            "дней",
            "сутки",
            "суток",
        ],
        to: &["h", "wk"],
    },
    UnitDef {
        id: "wk",
        kind: "time",
        factor: 604800.0,
        symbol: "wk",
        names: &["wk", "week", "weeks", "нед", "неделя", "недели", "недель"],
        to: &["d"],
    },
    // speed (base: m/s)
    UnitDef {
        id: "km/h",
        kind: "speed",
        factor: 1.0 / 3.6,
        symbol: "km/h",
        names: &["km/h", "kmh", "kph", "км/ч"],
        to: &["mph", "m/s"],
    },
    UnitDef {
        id: "mph",
        kind: "speed",
        factor: 0.44704,
        symbol: "mph",
        names: &["mph", "mi/h", "миль/ч"],
        to: &["km/h"],
    },
    UnitDef {
        id: "m/s",
        kind: "speed",
        factor: 1.0,
        symbol: "m/s",
        names: &["m/s", "м/с"],
        to: &["km/h"],
    },
    UnitDef {
        id: "kn",
        kind: "speed",
        factor: 1852.0 / 3600.0,
        symbol: "kn",
        names: &["kn", "kt", "knot", "knots", "узел", "узла", "узлов"],
        to: &["km/h"],
    },
    // volume (base: litre)
    UnitDef {
        id: "ml",
        kind: "volume",
        factor: 0.001,
        symbol: "ml",
        names: &[
            "ml",
            "мл",
            "milliliter",
            "milliliters",
            "millilitre",
            "millilitres",
            "миллилитр",
            "миллилитра",
            "миллилитров",
        ],
        to: &["floz"],
    },
    UnitDef {
        id: "l",
        kind: "volume",
        factor: 1.0,
        symbol: "l",
        names: &[
            "l",
            "л",
            "liter",
            "liters",
            "litre",
            "litres",
            "литр",
            "литра",
            "литров",
        ],
        to: &["gal"],
    },
    UnitDef {
        id: "gal",
        kind: "volume",
        factor: 3.785411784,
        symbol: "gal",
        names: &["gal", "gallon", "gallons", "галлон", "галлона", "галлонов"],
        to: &["l"],
    },
    UnitDef {
        id: "floz",
        kind: "volume",
        factor: 0.0295735295625,
        symbol: "fl oz",
        names: &["fl oz", "floz", "fluid ounce", "fluid ounces"],
        to: &["ml"],
    },
    // area (base: square metre)
    UnitDef {
        id: "m2",
        kind: "area",
        factor: 1.0,
        symbol: "m²",
        names: &["m2", "m²", "м2", "м²", "sq m", "кв. м", "кв.м", "кв м"],
        to: &["ft2"],
    },
    UnitDef {
        id: "ft2",
        kind: "area",
        factor: 0.09290304,
        symbol: "ft²",
        names: &["ft2", "ft²", "sq ft", "square feet", "кв. фут", "кв. футов"],
        to: &["m2"],
    },
    UnitDef {
        id: "ha",
        kind: "area",
        factor: 10000.0,
        symbol: "ha",
        names: &[
            "ha",
            "га",
            "hectare",
            "hectares",
            "гектар",
            "гектара",
            "гектаров",
        ],
        to: &["ac"],
    },
    UnitDef {
        id: "ac",
        kind: "area",
        factor: 4046.8564224,
        symbol: "ac",
        names: &["ac", "acre", "acres", "акр", "акра", "акров"],
        to: &["ha"],
    },
];

fn unit_by_id(id: &str) -> Option<&'static UnitDef> {
    UNITS.iter().find(|u| u.id == id)
}

fn unit_named(raw_name: &str) -> Option<&'static UnitDef> {
    let trimmed = raw_name.trim().trim_end_matches('.');
    let normalized = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    // Lowercase b/kb/mb/gb/tb and mixed-case Kb/Mb/Gb/Tb denote bits on the web, not bytes.
    if matches!(
        normalized.as_str(),
        "b" | "kb" | "mb" | "gb" | "tb" | "Kb" | "Mb" | "Gb" | "Tb"
    ) {
        return None;
    }
    if normalized == "K" {
        return unit_by_id("K");
    }
    let lower = normalized.to_lowercase();
    UNITS.iter().find(|u| u.names.contains(&lower.as_str()))
}

fn temp_to_kelvin(v: f64, id: &str) -> f64 {
    match id {
        "C" => v + 273.15,
        "F" => (v - 32.0) * 5.0 / 9.0 + 273.15,
        _ => v,
    }
}

fn kelvin_to_temp(k: f64, id: &str) -> f64 {
    match id {
        "C" => k - 273.15,
        "F" => (k - 273.15) * 9.0 / 5.0 + 32.0,
        _ => k,
    }
}

/// Converts a physical quantity string (e.g. `"5 km"`, `"-40°F"`, `"1.5 GB"`)
/// into the units it is most commonly wanted in.
pub fn convert(text: &str) -> Vec<Conversion> {
    let source = text.trim();
    if source.is_empty() || source.encode_utf16().take(61).count() > 60 {
        return Vec::new();
    }
    let mut chars = source.char_indices();
    let mut end_num = 0usize;
    if let Some((i, c)) = chars.next() {
        if matches!(c, '-' | '+' | '−') {
            end_num = i + c.len_utf8();
        } else if c.is_ascii_digit() {
            end_num = i + c.len_utf8();
        } else {
            return Vec::new();
        }
    }
    // Skip spaces after optional sign
    while end_num < source.len() {
        let c = source[end_num..].chars().next().unwrap();
        if c.is_whitespace() || c == '\u{00a0}' || c == '\u{202f}' {
            end_num += c.len_utf8();
        } else {
            break;
        }
    }
    let first_digit = end_num;
    if source
        .as_bytes()
        .get(first_digit)
        .is_none_or(|b| !b.is_ascii_digit())
    {
        return Vec::new();
    }
    while end_num < source.len() {
        let c = source[end_num..].chars().next().unwrap();
        if c.is_ascii_digit()
            || matches!(c, '.' | ',' | '\'' | '\u{00a0}' | '\u{202f}')
            || c.is_whitespace()
        {
            end_num += c.len_utf8();
        } else {
            break;
        }
    }
    let num_part = source[..end_num].trim_end();
    let unit_part = &source[num_part.len()..];
    if unit_part.trim().is_empty() {
        return Vec::new();
    }
    let num_clean = num_part.replace('−', "-");
    let sign = if num_clean.trim_start().starts_with('-') {
        -1.0
    } else {
        1.0
    };
    let Some(raw_value) = parse_general_number(&num_clean) else {
        return Vec::new();
    };
    let value = sign * raw_value.abs();
    let Some(from) = unit_named(unit_part) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for target_id in from.to {
        let Some(to) = unit_by_id(target_id) else {
            continue;
        };
        let converted = if from.kind == "temperature" {
            kelvin_to_temp(temp_to_kelvin(value, from.id), to.id)
        } else {
            (value * from.factor) / to.factor
        };
        if converted.is_finite() {
            results.push(Conversion {
                value: converted,
                unit: to.id,
                symbol: to.symbol,
            });
        }
    }
    if from.kind == "temperature" || value == 0.0 {
        return results;
    }
    let readable: Vec<Conversion> = results
        .iter()
        .filter(|r| r.value.abs() >= 1.0)
        .cloned()
        .collect();
    if readable.is_empty() {
        results
    } else {
        readable
    }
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

    #[test]
    fn math_expressions_and_non_math_guards() {
        let cases = [
            ("125 * 4 + 10", 510.0),
            ("125 × 4 + 10 =", 510.0),
            ("2 + 3 * 4", 14.0),
            ("(2 + 3) * 4", 20.0),
            ("2^10", 1024.0),
            ("2 ** 8", 256.0),
            ("2^3^2", 512.0),
            ("-2^2", -4.0),
            ("10 / 4", 2.5),
            ("7 ÷ 2", 3.5),
            ("1,5 * 2", 3.0),
            ("-(3 - 5)", 2.0),
            ("15% of 80", 12.0),
            ("15% от 80", 12.0),
            ("200 + 15%", 230.0),
            ("200 - 10%", 180.0),
            ("50 * 10%", 5.0),
            ("sqrt(16) + abs(-2)", 6.0),
            ("2(3+4)", 14.0),
            ("(1+2)(3+4)", 21.0),
            ("2π", 2.0 * std::f64::consts::PI),
            ("round(2.5)", 3.0),
            ("log(1000)", 3.0),
            ("1e3 * 2", 2000.0),
        ];
        for (expr, expected) in cases {
            let got = evaluate(expr).unwrap_or_else(|| panic!("expected Some for {expr}"));
            assert!(
                (got - expected).abs() < 1e-9,
                "{expr}: got {got}, expected {expected}"
            );
        }
        let long = format!("{} + 1", "9".repeat(400));
        let deep = format!("{}1{}", "(".repeat(100), ")".repeat(100));
        for bad in [
            "",
            "42",
            "hello world",
            "3 apples + 2",
            "2024-01-15",
            "15/01/2024",
            "+7 (999) 123-45-67",
            "123-45-67",
            "1990-2000",
            "10:30",
            "1/0",
            "sqrt(-1)",
            "2 3",
            "(1 + 2",
            "1 + 2)",
            "alert(1)",
            "constructor",
            "__proto__",
            "1 +",
            "*",
            long.as_str(),
            deep.as_str(),
        ] {
            assert_eq!(evaluate(bad), None, "expected None for {bad}");
        }
    }

    #[test]
    fn unit_conversions_and_bit_vs_byte_guards() {
        let km = convert("5 km");
        assert_eq!(km.len(), 1);
        assert_eq!(km[0].unit, "mi");
        assert!((km[0].value - 3.106856).abs() < 1e-3);

        let f = convert("100 °F");
        assert_eq!(f[0].unit, "C");
        assert!((f[0].value - 37.777778).abs() < 1e-3);

        let neg = convert("-40°F");
        assert_eq!(neg[0].unit, "C");
        assert!((neg[0].value - -40.0).abs() < 1e-3);

        let gb = convert("1.5 GB");
        assert_eq!(gb.len(), 1);
        assert_eq!(gb[0].unit, "MB");
        assert!((gb[0].value - 1536.0).abs() < 1e-3);

        let min = convert("90 min");
        assert_eq!(
            min.iter().map(|c| c.unit).collect::<Vec<_>>(),
            vec!["h", "s"]
        );

        let sec = convert("5 с");
        assert_eq!(sec.iter().map(|c| c.unit).collect::<Vec<_>>(), vec!["ms"]);

        for bad in ["", "km", "5", "5 apples", "500 mb", "500 Mb", "5 k", "5 c"] {
            assert!(convert(bad).is_empty(), "expected empty for {bad}");
        }
    }
}
