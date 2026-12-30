//! Live estimates use the already throttled byte events. Keep no addresses,
//! file paths or persistent data, and never mix samples between windows.
use serde_json::Value;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const SAMPLE: Duration = Duration::from_millis(750);
const GAP: Duration = Duration::from_secs(6);
const CAP: usize = 128;

#[derive(Default)]
pub(super) struct Transfers(HashMap<i64, Sample>);

struct Sample {
    at: Instant,
    bytes: u64,
    rate: u64,
}

impl Transfers {
    fn observe(&mut self, id: i64, bytes: u64, now: Instant) -> Option<u64> {
        if self.0.len() >= CAP && !self.0.contains_key(&id) {
            self.0
                .retain(|_, sample| now.saturating_duration_since(sample.at) < GAP);
            if self.0.len() >= CAP {
                return None;
            }
        }
        let sample = self.0.entry(id).or_insert(Sample {
            at: now,
            bytes,
            rate: 0,
        });
        let elapsed = now.saturating_duration_since(sample.at);
        if elapsed >= GAP || bytes < sample.bytes {
            *sample = Sample {
                at: now,
                bytes,
                rate: 0,
            };
        } else if elapsed >= SAMPLE {
            let delta = bytes - sample.bytes;
            let rate =
                (u128::from(delta) * 1000 / elapsed.as_millis()).min(u128::from(u64::MAX)) as u64;
            // Blend two parts of the previous rate with one new part.
            // A stalled transfer should immediately stop advertising an ETA.
            sample.rate = if sample.rate == 0 || rate == 0 {
                rate
            } else {
                ((2 * u128::from(sample.rate) + u128::from(rate)) / 3) as u64
            };
            sample.at = now;
            sample.bytes = bytes;
        }
        (sample.rate > 0).then_some(sample.rate)
    }

    pub(super) fn estimate(&mut self, data: &Value, now: Instant) -> Option<Value> {
        let id = data.get("id")?.as_i64()?;
        let bytes = data.get("received_bytes")?.as_u64()?;
        let total = data
            .get("total_bytes")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        if total > 0 && bytes >= total {
            self.0.remove(&id);
            return None;
        }
        let rate = self.observe(id, bytes, now)?;
        let mut progress = data.clone();
        progress["bytes_per_second"] = rate.into();
        if total > bytes {
            progress["seconds_left"] = (total - bytes).div_ceil(rate).into();
        }
        Some(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn estimates_round_up_and_ignore_unknown_totals() {
        let now = Instant::now();
        let mut meter = Transfers::default();
        let event = |received, total: i64| json!({"id": 8, "received_bytes": received, "total_bytes": total});
        assert!(meter.estimate(&event(0, -1), now).is_none());
        let progress = meter
            .estimate(&event(100, -1), now + Duration::from_secs(1))
            .unwrap();
        assert_eq!(progress["bytes_per_second"], 100);
        assert!(progress.get("seconds_left").is_none());
        let progress = meter
            .estimate(&event(500, 901), now + Duration::from_secs(2))
            .unwrap();
        assert_eq!(progress["bytes_per_second"], 200);
        assert_eq!(progress["seconds_left"], 3);
        assert!(meter
            .estimate(&event(901, 901), now + Duration::from_secs(3))
            .is_none());
        assert!(meter.0.is_empty());
    }

    #[test]
    fn restarts_stalls_and_separate_ids_do_not_inherit_rate() {
        let now = Instant::now();
        let mut meter = Transfers::default();
        assert_eq!(meter.observe(1, 0, now), None);
        assert_eq!(meter.observe(1, 2, now + Duration::from_millis(20)), None);
        assert_eq!(meter.observe(1, 20, now + Duration::from_secs(1)), Some(20));
        assert_eq!(meter.observe(2, 20, now + Duration::from_secs(1)), None);
        assert_eq!(meter.observe(1, 20, now + Duration::from_secs(2)), None);
        assert_eq!(meter.observe(1, 40, now + Duration::from_secs(3)), Some(20));
        assert_eq!(meter.observe(1, 1, now + Duration::from_secs(4)), None);
        assert_eq!(meter.observe(1, 80, now + Duration::from_secs(12)), None);
    }

    #[test]
    fn bounded_samples_are_reclaimed_after_inactivity() {
        let now = Instant::now();
        let mut meter = Transfers::default();
        for id in 0..200 {
            meter.observe(id, 1, now);
        }
        assert_eq!(meter.0.len(), CAP);
        meter.observe(201, 2, now + GAP);
        assert_eq!(meter.0.len(), 1);
    }

    #[test]
    fn backwards_clock_and_malformed_or_extreme_payloads_stay_safe() {
        let now = Instant::now() + Duration::from_secs(10);
        let mut meter = Transfers::default();
        assert!(meter.estimate(&json!({}), now).is_none());
        assert!(meter
            .estimate(&json!({"id": 1, "received_bytes": -5}), now)
            .is_none());
        assert!(meter
            .estimate(
                &json!({"id": 1, "received_bytes": 0, "total_bytes": 0}),
                now
            )
            .is_none());
        assert_eq!(meter.observe(1, 0, now), None);
        // Backwards clock saturates elapsed to 0 without overwriting or panicking.
        assert_eq!(meter.observe(1, 500, now - Duration::from_secs(5)), None);
        // Extreme jump stays bounded and never overflows u128 arithmetic.
        assert_eq!(
            meter.observe(1, u64::MAX, now + Duration::from_secs(1)),
            Some(u64::MAX)
        );
    }
}
