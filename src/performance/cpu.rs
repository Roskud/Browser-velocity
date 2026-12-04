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

static LAST: Mutex<Option<(Instant, CpuTimes, Option<f64>)>> = Mutex::new(None);

/// How busy the processor was since this was last asked, in percent. The
/// first time there is nothing to compare with yet: none.
pub fn system_busy_percent() -> Option<f64> {
    let now = read_times()?;
    let mut last = LAST.lock().ok()?;
    match *last {
        Some((at, _, value)) if at.elapsed() < MIN_INTERVAL => value,
        Some((_, before, _)) => {
            let value = busy_percent(before, now);
            *last = Some((Instant::now(), now, value));
            value
        }
        None => {
            *last = Some((Instant::now(), now, None));
            None
        }
    }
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
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map(|field| field.parse().ok())
        .collect::<Option<_>>()?;
    // user nice system idle iowait irq softirq steal (guest time is already
    // counted in user).
    let total = fields.iter().take(8).sum();
    let idle = fields.get(3)? + fields.get(4).copied().unwrap_or(0);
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
