//! The clocks of other browsers.

/// Microseconds between 1601-01-01 (where Chromium's clock starts) and
/// 1970-01-01.
const WINDOWS_EPOCH_OFFSET_MICROS: i64 = 11_644_473_600_000_000;

/// Chromium keeps times as microseconds since 1601-01-01 UTC. Returns Unix
/// milliseconds; zero or less for "never" and for times before 1970.
pub fn chromium_time_to_unix_ms(time: i64) -> i64 {
    time.saturating_sub(WINDOWS_EPOCH_OFFSET_MICROS) / 1000
}

/// Firefox keeps times as microseconds since 1970-01-01 UTC.
pub fn firefox_time_to_unix_ms(time: i64) -> i64 {
    time / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_times() {
        // 2024-01-01T00:00:00Z.
        assert_eq!(
            chromium_time_to_unix_ms(13_348_540_800_000_000),
            1_704_067_200_000
        );
        assert!(chromium_time_to_unix_ms(0) <= 0);
        assert!(chromium_time_to_unix_ms(i64::MIN) <= 0);
        assert!(chromium_time_to_unix_ms(i64::MAX) > 0);
    }

    #[test]
    fn firefox_times() {
        assert_eq!(
            firefox_time_to_unix_ms(1_704_067_200_000_000),
            1_704_067_200_000
        );
        assert_eq!(firefox_time_to_unix_ms(0), 0);
    }
}
