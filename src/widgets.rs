//! The new tab page's widgets that need more than the page has: the weather
//! of a place the user named, exchange rates, and how busy the computer is.
//!
//! The weather comes from Open-Meteo, which needs no account and no key:
//! the place's name goes to its geocoding service, its coordinates to its
//! forecast, both by the route the user's tabs take (`ProxyService::
//! download_in`): with a proxy, through it; with the kill switch and no
//! working proxy, not at all. Nothing else goes with them - no cookie, no
//! identifier. An answer is kept for a quarter of an hour, so a new tab
//! does not ask again. Exchange rates come the same way from
//! open.er-api.com (no account, no key), kept for an hour.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

/// How long a forecast is shown before it is asked for again.
pub const WEATHER_FRESH_FOR: Duration = Duration::from_secs(15 * 60);
/// The most an answer of either service may be.
pub const WEATHER_MAX_ANSWER_BYTES: usize = 64 * 1024;
pub const WEATHER_TIMEOUT: Duration = Duration::from_secs(10);

/// A place the geocoding service found.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    pub name: String,
    pub country: String,
    pub latitude: f64,
    pub longitude: f64,
}

/// The weather at a place now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Weather {
    pub place: Place,
    /// Degrees Celsius.
    pub temperature: f64,
    pub feels_like: Option<f64>,
    /// Kilometres an hour.
    pub wind: Option<f64>,
    /// The WMO weather code (0 clear sky, 61 rain, 71 snow and so on).
    pub code: u32,
    pub is_day: bool,
}

/// The address that finds `city`, its name in `language` ("ru", "en").
pub fn geocode_url(city: &str, language: &str) -> Option<url::Url> {
    let city = city.trim();
    if city.is_empty() {
        return None;
    }
    let mut address = url::Url::parse("https://geocoding-api.open-meteo.com/v1/search").ok()?;
    address
        .query_pairs_mut()
        .append_pair("name", city)
        .append_pair("count", "1")
        .append_pair("language", language)
        .append_pair("format", "json");
    Some(address)
}

/// The first place of the geocoding service's answer.
pub fn parse_place(answer: &[u8]) -> Option<Place> {
    let value: Value = serde_json::from_slice(answer).ok()?;
    let first = value["results"].as_array()?.first()?;
    let latitude = first["latitude"].as_f64()?;
    let longitude = first["longitude"].as_f64()?;
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return None;
    }
    let name: String = first["name"]
        .as_str()?
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    if name.is_empty() {
        return None;
    }
    Some(Place {
        name,
        country: first["country"]
            .as_str()
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect(),
        latitude,
        longitude,
    })
}

/// The address of the weather now at `place`.
pub fn forecast_url(place: &Place) -> Option<url::Url> {
    if !(-90.0..=90.0).contains(&place.latitude) || !(-180.0..=180.0).contains(&place.longitude) {
        return None;
    }
    let mut address = url::Url::parse("https://api.open-meteo.com/v1/forecast").ok()?;
    address
        .query_pairs_mut()
        .append_pair("latitude", &format!("{:.4}", place.latitude))
        .append_pair("longitude", &format!("{:.4}", place.longitude))
        .append_pair(
            "current",
            "temperature_2m,apparent_temperature,weather_code,wind_speed_10m,is_day",
        )
        .append_pair("timezone", "auto");
    Some(address)
}

/// The weather now, from the forecast service's answer.
pub fn parse_weather(place: Place, answer: &[u8]) -> Option<Weather> {
    let value: Value = serde_json::from_slice(answer).ok()?;
    let current = &value["current"];
    let temperature = current["temperature_2m"]
        .as_f64()
        .filter(|t| t.is_finite())?;
    Some(Weather {
        place,
        temperature,
        feels_like: current["apparent_temperature"]
            .as_f64()
            .filter(|v| v.is_finite()),
        wind: current["wind_speed_10m"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0),
        code: current["weather_code"]
            .as_u64()
            .and_then(|code| u32::try_from(code).ok())
            .unwrap_or(0),
        is_day: current["is_day"].as_u64() != Some(0),
    })
}

/// The last forecast: for which place (as typed, in lower case), when.
static LAST: Mutex<Option<(String, Instant, Weather)>> = Mutex::new(None);

/// The forecast kept for `city`, while it is fresh.
pub fn kept_weather(city: &str) -> Option<Weather> {
    let trimmed = city.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last = LAST.lock().ok()?;
    let (place, at, weather) = last.as_ref()?;
    if at.elapsed() >= WEATHER_FRESH_FOR {
        return None;
    }
    let matches = if trimmed.chars().any(char::is_uppercase) {
        *place == trimmed.to_lowercase()
    } else {
        *place == trimmed
    };
    matches.then(|| weather.clone())
}

/// Keeps `weather` as the forecast for `city`.
pub fn keep_weather(city: &str, weather: &Weather) {
    if let Ok(mut last) = LAST.lock() {
        *last = Some((city.trim().to_lowercase(), Instant::now(), weather.clone()));
    }
}

/// The currencies the rates widget is shown in.
pub const CURRENCIES: &[&str] = &[
    "RUB", "UAH", "KZT", "BYN", "USD", "EUR", "GBP", "CNY", "TRY", "PLN",
];
/// The currencies whose rates it shows (each but the one it is shown in).
pub const RATED: &[&str] = &["USD", "EUR", "CNY"];
/// How long rates are shown before they are asked for again (the service
/// updates them once a day).
pub const RATES_FRESH_FOR: Duration = Duration::from_secs(60 * 60);

/// The currency a language's speakers most likely count in.
pub fn currency_for_language(language: &str) -> &'static str {
    match language {
        "ru" => "RUB",
        "uk" => "UAH",
        _ => "USD",
    }
}

/// The address of the day's rates against `base`.
pub fn rates_url(base: &str) -> Option<url::Url> {
    if !CURRENCIES.contains(&base) {
        return None;
    }
    url::Url::parse(&format!("https://open.er-api.com/v6/latest/{base}")).ok()
}

/// What one unit of each of [`RATED`] costs in `base`, from the service's
/// answer (it gives how much of each one unit of `base` buys).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rates {
    pub base: String,
    pub rates: Vec<(String, f64)>,
    /// When the service last updated them, as it says it.
    pub updated: String,
}

pub fn parse_rates(base: &str, answer: &[u8]) -> Option<Rates> {
    let value: Value = serde_json::from_slice(answer).ok()?;
    if value["result"] != "success" || value["base_code"] != base {
        return None;
    }
    let rates = RATED
        .iter()
        .filter(|code| **code != base)
        .filter_map(|code| {
            let per_base = value["rates"][*code].as_f64()?;
            (per_base > 0.0 && per_base.is_finite()).then(|| (code.to_string(), 1.0 / per_base))
        })
        .collect::<Vec<_>>();
    if rates.is_empty() {
        return None;
    }
    Some(Rates {
        base: base.to_string(),
        rates,
        updated: value["time_last_update_utc"]
            .as_str()
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect(),
    })
}

/// How much of `to` one unit of `from` buys, from the service's answer of
/// the rates of `from` (the bar of a selection: "100 USD" in roubles).
pub fn parse_rate(from: &str, to: &str, answer: &[u8]) -> Option<f64> {
    let value: Value = serde_json::from_slice(answer).ok()?;
    if value["result"] != "success" || value["base_code"] != from {
        return None;
    }
    let rate = value["rates"][to].as_f64()?;
    (rate > 0.0 && rate.is_finite()).then_some(rate)
}

static LAST_RATES: Mutex<Option<(Instant, Rates)>> = Mutex::new(None);

/// The rates kept for `base`, while they are fresh.
pub fn kept_rates(base: &str) -> Option<Rates> {
    let last = LAST_RATES.lock().ok()?;
    let (at, rates) = last.as_ref()?;
    (rates.base == base && at.elapsed() < RATES_FRESH_FOR).then(|| rates.clone())
}

pub fn keep_rates(rates: &Rates) {
    if let Ok(mut last) = LAST_RATES.lock() {
        *last = Some((Instant::now(), rates.clone()));
    }
}

/// How busy the computer is: its processor (none the first time asked) and
/// its memory.
pub fn system_load() -> Value {
    let memory = crate::performance::memory::system_memory();
    serde_json::json!({
        "cpu_percent": crate::performance::cpu::system_busy_percent().map(|value| value.round()),
        "memory_total_mb": memory.map(|memory| memory.total_mb),
        "memory_used_mb": memory.map(|memory| memory.total_mb.saturating_sub(memory.available_mb)),
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_rate_is_read_for_the_pair_asked() {
        let answer =
            br#"{"result":"success","base_code":"USD","rates":{"RUB":92.5,"EUR":0.9,"BAD":-1}}"#;
        assert_eq!(parse_rate("USD", "RUB", answer), Some(92.5));
        assert_eq!(parse_rate("USD", "EUR", answer), Some(0.9));
        assert_eq!(parse_rate("USD", "BAD", answer), None);
        assert_eq!(parse_rate("USD", "GBP", answer), None);
        // An answer for another currency is not taken.
        assert_eq!(parse_rate("EUR", "RUB", answer), None);
        assert_eq!(parse_rate("USD", "RUB", br#"{"result":"error"}"#), None);
    }

    use super::*;

    #[test]
    fn a_place_is_asked_for_by_its_name_alone() {
        let address = geocode_url("  Санкт-Петербург ", "ru").unwrap();
        assert_eq!(address.host_str(), Some("geocoding-api.open-meteo.com"));
        let pairs: Vec<(String, String)> = address.query_pairs().into_owned().collect();
        assert!(pairs.contains(&("name".into(), "Санкт-Петербург".into())));
        assert!(pairs.contains(&("language".into(), "ru".into())));
        assert!(geocode_url("   ", "en").is_none());
    }

    #[test]
    fn the_first_place_found_is_taken_and_a_nonsense_one_refused() {
        let answer = br#"{"results":[{"name":"Moscow","country":"Russia","latitude":55.75222,"longitude":37.61556},{"name":"Moscow","country":"United States","latitude":46.7,"longitude":-117.0}]}"#;
        let place = parse_place(answer).unwrap();
        assert_eq!(place.name, "Moscow");
        assert_eq!(place.country, "Russia");
        assert!((place.latitude - 55.75222).abs() < 1e-9);
        assert!(parse_place(br#"{"generationtime_ms":0.5}"#).is_none());
        assert!(
            parse_place(br#"{"results":[{"name":"X","latitude":200,"longitude":0}]}"#).is_none()
        );
        assert!(parse_place(b"<html>").is_none());
    }

    #[test]
    fn the_weather_now_is_read_from_the_forecast() {
        let place =
            parse_place(br#"{"results":[{"name":"Oslo","latitude":59.9,"longitude":10.7}]}"#)
                .unwrap();
        let address = forecast_url(&place).unwrap();
        assert_eq!(address.host_str(), Some("api.open-meteo.com"));
        assert!(address.query().unwrap().contains("latitude=59.9000"));
        let answer = br#"{"current":{"time":"2026-12-04T12:00","temperature_2m":-3.4,"apparent_temperature":-8.1,"weather_code":71,"wind_speed_10m":14.2,"is_day":1}}"#;
        let weather = parse_weather(place.clone(), answer).unwrap();
        assert_eq!(weather.temperature, -3.4);
        assert_eq!(weather.feels_like, Some(-8.1));
        assert_eq!(weather.code, 71);
        assert!(weather.is_day);
        assert!(parse_weather(place, br#"{"current":{}}"#).is_none());
    }

    #[test]
    fn a_forecast_is_kept_for_its_place_only() {
        let place = Place {
            name: "Kyiv".into(),
            country: String::new(),
            latitude: 50.45,
            longitude: 30.52,
        };
        let weather = Weather {
            place,
            temperature: 1.0,
            feels_like: None,
            wind: None,
            code: 3,
            is_day: false,
        };
        keep_weather("Kyiv ", &weather);
        assert_eq!(kept_weather("kyiv"), Some(weather));
        assert_eq!(kept_weather("Lviv"), None);
    }

    #[test]
    fn rates_are_what_one_unit_costs_in_the_chosen_currency() {
        assert!(rates_url("XXX").is_none());
        assert_eq!(
            rates_url("RUB").unwrap().as_str(),
            "https://open.er-api.com/v6/latest/RUB"
        );
        let answer = br#"{"result":"success","base_code":"RUB","time_last_update_utc":"Fri, 04 Dec 2026 00:02:31 +0000","rates":{"RUB":1,"USD":0.0125,"EUR":0.0108,"CNY":0.0901}}"#;
        let rates = parse_rates("RUB", answer).unwrap();
        assert_eq!(rates.rates[0], ("USD".to_string(), 80.0));
        assert_eq!(rates.rates.len(), 3);
        // Shown in dollars: the dollar is not rated against itself.
        let usd =
            br#"{"result":"success","base_code":"USD","rates":{"USD":1,"EUR":0.8,"CNY":7.0}}"#;
        let rates = parse_rates("USD", usd).unwrap();
        assert_eq!(
            rates
                .rates
                .iter()
                .map(|(code, _)| code.as_str())
                .collect::<Vec<_>>(),
            ["EUR", "CNY"]
        );
        // Another base than asked, or an error: nothing.
        assert!(parse_rates("RUB", usd).is_none());
        assert!(parse_rates(
            "RUB",
            br#"{"result":"error","error-type":"unsupported-code"}"#
        )
        .is_none());
        assert_eq!(currency_for_language("uk"), "UAH");
    }

    #[test]
    fn the_load_says_what_it_knows() {
        let load = system_load();
        assert!(load.get("cpu_percent").is_some());
        assert!(load.get("memory_total_mb").is_some());
    }

    #[test]
    fn widgets_sanitize_control_chars_and_reject_invalid_bounds_and_rates() {
        assert!(
            parse_place(br#"{"results":[{"name":"  \n\t ","latitude":10,"longitude":20}]}"#)
                .is_none()
        );
        let cleaned = parse_place(
            br#"{"results":[{"name":"Ri\nga","country":"Lat\tvia","latitude":56.95,"longitude":24.11}]}"#,
        )
        .unwrap();
        assert_eq!(cleaned.name, "Riga");
        assert_eq!(cleaned.country, "Latvia");
        assert!(forecast_url(&Place {
            name: "Bad".into(),
            country: String::new(),
            latitude: f64::NAN,
            longitude: 0.0,
        })
        .is_none());
        assert!(forecast_url(&Place {
            name: "Bad".into(),
            country: String::new(),
            latitude: 0.0,
            longitude: 181.0,
        })
        .is_none());

        let w = parse_weather(
            cleaned,
            br#"{"current":{"temperature_2m":5.0,"wind_speed_10m":-3.0,"weather_code":9999999999999999999,"is_day":0}}"#,
        )
        .unwrap();
        assert_eq!(w.wind, None);
        assert_eq!(w.code, 0);
        assert!(!w.is_day);

        let r = parse_rates(
            "RUB",
            br#"{"result":"success","base_code":"RUB","time_last_update_utc":"Fri\r\n00:00","rates":{"USD":0.0,"EUR":-1.0,"CNY":0.1}}"#,
        )
        .unwrap();
        assert_eq!(r.updated, "Fri00:00");
        assert_eq!(r.rates, [("CNY".to_string(), 10.0)]);
        keep_rates(&r);
        assert_eq!(kept_rates("RUB").as_ref(), Some(&r));
        assert!(kept_rates("EUR").is_none());
        assert!(kept_weather("   ").is_none());
    }
}
