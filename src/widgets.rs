//! The new tab page's widgets that need more than the page has: the weather
//! of a place the user named, and how busy the computer is.
//!
//! The weather comes from Open-Meteo, which needs no account and no key:
//! the place's name goes to its geocoding service, its coordinates to its
//! forecast, both by the route the user's tabs take (`ProxyService::
//! download_in`): with a proxy, through it; with the kill switch and no
//! working proxy, not at all. Nothing else goes with them - no cookie, no
//! identifier. An answer is kept for a quarter of an hour, so a new tab
//! does not ask again.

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
    Some(Place {
        name: first["name"].as_str()?.chars().take(100).collect(),
        country: first["country"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(100)
            .collect(),
        latitude,
        longitude,
    })
}

/// The address of the weather now at `place`.
pub fn forecast_url(place: &Place) -> Option<url::Url> {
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
    let temperature = current["temperature_2m"].as_f64()?;
    Some(Weather {
        place,
        temperature,
        feels_like: current["apparent_temperature"].as_f64(),
        wind: current["wind_speed_10m"].as_f64(),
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
    let key = city.trim().to_lowercase();
    let last = LAST.lock().ok()?;
    let (place, at, weather) = last.as_ref()?;
    (*place == key && at.elapsed() < WEATHER_FRESH_FOR).then(|| weather.clone())
}

/// Keeps `weather` as the forecast for `city`.
pub fn keep_weather(city: &str, weather: &Weather) {
    if let Ok(mut last) = LAST.lock() {
        *last = Some((city.trim().to_lowercase(), Instant::now(), weather.clone()));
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
    fn the_load_says_what_it_knows() {
        let load = system_load();
        assert!(load.get("cpu_percent").is_some());
        assert!(load.get("memory_total_mb").is_some());
    }
}
