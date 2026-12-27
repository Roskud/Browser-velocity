//! How busy the computer's processor is, for the new tab page's widget of
//! the system's load: the share of time it was not idle between two
//! readings, over all its cores.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Processor time since the system started, in the system's units: all of
/// it, and the part spent idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
}

/// The share of time the processor was busy between `before` and `after`,
/// in percent; none when no time passed between them (or the counters went
/// back, as after the computer slept on some systems).
pub fn busy_percent(before: CpuTimes, after: CpuTimes) -> Option<f64> {
    let total = after.total.checked_sub(before.total)?;
    let idle = after.idle.checked_sub(before.idle)?;
    if total == 0 || idle > total {
        return None;
    }
    Some((total - idle) as f64 * 100.0 / total as f64)
}

/// Readings closer together than this say little: the last one stands.
const MIN_INTERVAL: Duration = Duration::from_millis(500);

type Reading = (Instant, CpuTimes, Option<f64>);
static LAST: Mutex<Option<Reading>> = Mutex::new(None);

fn sample_busy_percent(
    last: &mut Option<Reading>,
    at: Instant,
    read: impl FnOnce() -> Option<CpuTimes>,
) -> Option<f64> {
    if let Some((previous, _, value)) = *last {
        if at.saturating_duration_since(previous) < MIN_INTERVAL {
            return value;
        }
    }

    let now = read()?;
    let value = last.and_then(|(_, before, _)| busy_percent(before, now));
    *last = Some((at, now, value));
    value
}

/// How busy the processor was since this was last asked, in percent. The
/// first time there is nothing to compare with yet: none.
pub fn system_busy_percent() -> Option<f64> {
    let mut last = LAST.lock().ok()?;
    // Check the cache before asking the OS. Hold the lock through a new
    // reading so concurrent widgets cannot publish samples out of order.
    sample_busy_percent(&mut last, Instant::now(), read_times)
}

/// The processor's times now, as the system reports them.
#[cfg(windows)]
pub fn read_times() -> Option<CpuTimes> {
    use windows::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: three structures that live for the call, as it asks.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    let value =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    // The kernel's time includes the idle time.
    Some(CpuTimes {
        total: value(kernel) + value(user),
        idle: value(idle),
    })
}

/// The processor's times now, from `/proc/stat` (development builds and
/// tests).
#[cfg(not(windows))]
pub fn read_times() -> Option<CpuTimes> {
    parse_proc_stat(&std::fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(any(not(windows), test))]
fn parse_proc_stat(text: &str) -> Option<CpuTimes> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    // user nice system idle iowait irq softirq steal (guest time is already
    // counted in user).
    let mut total = 0u64;
    let mut idle = 0u64;
    let mut count = 0usize;
    for field in line.split_whitespace().skip(1) {
        let value = field.parse::<u64>().ok()?;
        if count < 8 {
            total = total.saturating_add(value);
        }
        if count == 3 || count == 4 {
            idle = idle.saturating_add(value);
        }
        count += 1;
    }
    if count < 4 {
        return None;
    }
    Some(CpuTimes { total, idle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_busy_share_is_what_was_not_idle() {
        let before = CpuTimes {
            total: 1000,
            idle: 800,
        };
        let after = CpuTimes {
            total: 2000,
            idle: 1550,
        };
        assert_eq!(busy_percent(before, after), Some(25.0));
        // No time passed, or the counters went back: nothing to say.
        assert_eq!(busy_percent(after, after), None);
        assert_eq!(busy_percent(after, before), None);
    }

    #[test]
    fn proc_stat_is_read_as_the_system_writes_it() {
        let text = "cpu  100 5 50 800 20 3 2 0 0 0\ncpu0 50 2 25 400 10 1 1 0 0 0\nintr 1 2\n";
        assert_eq!(
            parse_proc_stat(text),
            Some(CpuTimes {
                total: 980,
                idle: 820
            })
        );
        assert_eq!(parse_proc_stat("intr 1"), None);
        assert_eq!(parse_proc_stat("cpu  1 2 3"), None);
        assert_eq!(parse_proc_stat("cpu  1 2 bad 4"), None);
    }

    #[test]
    fn frequent_widgets_share_one_os_read_per_sampling_interval() {
        let start = Instant::now();
        let mut last = None;
        let first = CpuTimes {
            total: 1000,
            idle: 800,
        };
        let next = CpuTimes {
            total: 2000,
            idle: 1550,
        };

        assert_eq!(sample_busy_percent(&mut last, start, || Some(first)), None);
        let cached = || panic!("a cache hit must not read the system counters");
        for update in 1..=120 {
            let at = start + Duration::from_millis(update * 4);
            assert_eq!(sample_busy_percent(&mut last, at, cached), None);
        }

        let due = start + MIN_INTERVAL;
        assert_eq!(
            sample_busy_percent(&mut last, due, || Some(next)),
            Some(25.0)
        );
        assert_eq!(sample_busy_percent(&mut last, due, cached), Some(25.0));
    }

    #[test]
    fn the_first_reading_has_nothing_to_compare_with() {
        // Whatever the system says, a second reading at once gives the first
        // one's answer, not a new one made of no time at all.
        let first = system_busy_percent();
        let second = system_busy_percent();
        assert_eq!(first, second);
    }
}
