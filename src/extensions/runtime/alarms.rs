//! `chrome.alarms`: an extension's alarms, kept by the browser, which tells
//! the extension's background (`alarms.onAlarm`) when one is due.
//!
//! Times are milliseconds since the Unix epoch, as `Date.now()` gives them.
//! As in Chrome: an alarm is due at least 30 seconds after it is set and
//! repeats at least every 30 seconds (an unpacked extension may go lower in
//! Chrome; here every one is held to it, so a page cannot be woken more
//! often), an extension has at most 500 alarms, and an alarm is for this
//! run of the browser.

use std::collections::BTreeMap;

use serde_json::{json, Value};

/// The shortest delay and period, in minutes.
pub const LEAST_MINUTES: f64 = 0.5;
/// The most alarms one extension keeps.
pub const MOST_ALARMS: usize = 500;

const MINUTE_MS: f64 = 60_000.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Alarm {
    pub name: String,
    pub scheduled_time: f64,
    pub period_in_minutes: Option<f64>,
}

impl Alarm {
    pub fn to_json(&self) -> Value {
        let mut value = json!({"name": self.name, "scheduledTime": self.scheduled_time});
        if let Some(period) = self.period_in_minutes {
            value["periodInMinutes"] = json!(period);
        }
        value
    }
}

/// One extension's alarms, by name.
#[derive(Debug, Clone, Default)]
pub struct Alarms {
    by_name: BTreeMap<String, Alarm>,
}

fn minutes(value: Option<&Value>) -> Result<Option<f64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_f64() {
            Some(minutes) if minutes.is_finite() && minutes >= 0.0 => {
                Ok(Some(minutes.max(LEAST_MINUTES)))
            }
            _ => Err("A time in minutes must be a number of zero or more.".into()),
        },
    }
}

impl Alarms {
    /// `alarms.create(name?, info)`, `now` being the time of the call. One
    /// of the same name is replaced.
    pub fn create(&mut self, name: &Value, info: &Value, now: f64) -> Result<(), String> {
        let name = match name {
            Value::Null => String::new(),
            Value::String(name) => name.clone(),
            _ => return Err("An alarm's name must be a string.".into()),
        };
        if !info.is_object() {
            return Err("alarmInfo must be an object.".into());
        }
        let when = match info.get("when") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_f64()
                    .filter(|when| when.is_finite())
                    .ok_or("when must be a time in milliseconds.")?,
            ),
        };
        let delay = minutes(info.get("delayInMinutes"))?;
        let period = minutes(info.get("periodInMinutes"))?;
        if when.is_some() && delay.is_some() {
            return Err("Cannot set both when and delayInMinutes.".into());
        }
        let least = now + LEAST_MINUTES * MINUTE_MS;
        let scheduled_time = match (when, delay, period) {
            (Some(when), _, _) => when.max(least),
            (None, Some(delay), _) => now + delay * MINUTE_MS,
            (None, None, Some(period)) => now + period * MINUTE_MS,
            (None, None, None) => {
                return Err("One of when, delayInMinutes or periodInMinutes is needed.".into())
            }
        };
        if !self.by_name.contains_key(&name) && self.by_name.len() >= MOST_ALARMS {
            return Err(format!(
                "An extension may have at most {MOST_ALARMS} alarms."
            ));
        }
        self.by_name.insert(
            name.clone(),
            Alarm {
                name,
                scheduled_time,
                period_in_minutes: period,
            },
        );
        Ok(())
    }

    pub fn get(&self, name: &Value) -> Option<&Alarm> {
        self.by_name.get(name.as_str().unwrap_or(""))
    }

    pub fn all(&self) -> Vec<&Alarm> {
        self.by_name.values().collect()
    }

    /// `alarms.clear(name?)`: whether there was one.
    pub fn clear(&mut self, name: &Value) -> bool {
        self.by_name.remove(name.as_str().unwrap_or("")).is_some()
    }

    /// `alarms.clearAll()`: whether there were any.
    pub fn clear_all(&mut self) -> bool {
        let had = !self.by_name.is_empty();
        self.by_name.clear();
        had
    }

    /// The alarms due at `now`, as they fire: a repeating one is set again
    /// a period after (after now, if the browser was busy for longer); the
    /// others go.
    pub fn due(&mut self, now: f64) -> Vec<Alarm> {
        let due: Vec<String> = self
            .by_name
            .values()
            .filter(|alarm| alarm.scheduled_time <= now)
            .map(|alarm| alarm.name.clone())
            .collect();
        let mut fired = Vec::new();
        for name in due {
            let Some(alarm) = self.by_name.remove(&name) else {
                continue;
            };
            if let Some(period) = alarm.period_in_minutes {
                let step = period * MINUTE_MS;
                let mut next = alarm.scheduled_time + step;
                if next <= now {
                    next = now + step;
                }
                self.by_name.insert(
                    name,
                    Alarm {
                        scheduled_time: next,
                        ..alarm.clone()
                    },
                );
            }
            fired.push(alarm);
        }
        fired
    }

    /// When the next alarm is due, if any: the browser need not look before.
    pub fn next_due(&self) -> Option<f64> {
        self.by_name
            .values()
            .map(|alarm| alarm.scheduled_time)
            .min_by(f64::total_cmp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_700_000_000_000.0;

    #[test]
    fn an_alarm_is_due_no_sooner_than_half_a_minute() {
        let mut alarms = Alarms::default();
        alarms
            .create(&json!("soon"), &json!({"delayInMinutes": 0.01}), NOW)
            .unwrap();
        alarms
            .create(&json!("then"), &json!({"when": NOW + 1000.0}), NOW)
            .unwrap();
        for alarm in alarms.all() {
            assert_eq!(alarm.scheduled_time, NOW + 30_000.0, "{alarm:?}");
        }
        assert!(alarms.due(NOW + 29_999.0).is_empty());
        assert_eq!(alarms.due(NOW + 30_000.0).len(), 2);
        assert!(alarms.all().is_empty());
    }

    #[test]
    fn a_repeating_alarm_comes_back_a_period_later() {
        let mut alarms = Alarms::default();
        alarms
            .create(&Value::Null, &json!({"periodInMinutes": 1}), NOW)
            .unwrap();
        assert_eq!(alarms.get(&Value::Null).unwrap().to_json()["name"], "");
        assert_eq!(alarms.next_due(), Some(NOW + 60_000.0));
        let fired = alarms.due(NOW + 60_000.0);
        assert_eq!(
            fired[0].to_json(),
            json!({"name": "", "scheduledTime": NOW + 60_000.0, "periodInMinutes": 1.0})
        );
        assert_eq!(alarms.next_due(), Some(NOW + 120_000.0));
        // The browser was busy for five minutes: once, then a period on.
        assert_eq!(alarms.due(NOW + 420_000.0).len(), 1);
        assert_eq!(alarms.next_due(), Some(NOW + 480_000.0));
    }

    #[test]
    fn a_name_is_replaced_cleared_and_bad_info_refused() {
        let mut alarms = Alarms::default();
        alarms
            .create(&json!("a"), &json!({"delayInMinutes": 1}), NOW)
            .unwrap();
        alarms
            .create(&json!("a"), &json!({"delayInMinutes": 2}), NOW)
            .unwrap();
        assert_eq!(alarms.all().len(), 1);
        assert_eq!(
            alarms.get(&json!("a")).unwrap().scheduled_time,
            NOW + 120_000.0
        );
        for bad in [
            json!({}),
            json!({"when": NOW, "delayInMinutes": 1}),
            json!({"delayInMinutes": -1}),
            json!({"periodInMinutes": "often"}),
            json!(5),
        ] {
            assert!(alarms.create(&json!("b"), &bad, NOW).is_err(), "{bad}");
        }
        assert!(alarms
            .create(&json!(3), &json!({"delayInMinutes": 1}), NOW)
            .is_err());
        assert!(alarms.clear(&json!("a")));
        assert!(!alarms.clear(&json!("a")));
        assert!(!alarms.clear_all());
    }

    #[test]
    fn an_extension_has_at_most_five_hundred() {
        let mut alarms = Alarms::default();
        for index in 0..MOST_ALARMS {
            alarms
                .create(
                    &json!(index.to_string()),
                    &json!({"delayInMinutes": 1}),
                    NOW,
                )
                .unwrap();
        }
        assert!(alarms
            .create(&json!("one more"), &json!({"delayInMinutes": 1}), NOW)
            .is_err());
        // Replacing one is still allowed.
        alarms
            .create(&json!("0"), &json!({"delayInMinutes": 5}), NOW)
            .unwrap();
    }
}
