//! Performance measurement.
//!
//! Everything shown on the Performance page is measured by this module on
//! the machine it runs on; nothing is estimated or hard-coded:
//!
//! * the start-up timeline (elapsed time at named milestones),
//! * navigation timings of recent page loads,
//! * memory and CPU of the browser process and of the WebView2 processes,
//! * database worker statistics.

#[cfg(shell)]
pub mod commands;
pub mod cpu;
pub mod engine;
pub mod gpu;
pub mod memory;
pub mod tabs;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

use serde::Serialize;

/// A named point on the start-up timeline.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Mark {
    pub name: String,
    /// Milliseconds since the process started measuring.
    pub at_ms: f64,
}

/// Timing of one top-level page load.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct NavTiming {
    pub host: String,
    pub duration_ms: f64,
    pub success: bool,
    /// Unix time (ms) when the navigation finished.
    pub finished_at: i64,
}

/// Number of recent navigations kept for the dashboard (in memory only: this
/// is not a second browsing history).
const NAV_HISTORY: usize = 50;
const PAGE_NAVIGATIONS: usize = 15;

/// Independent cursors let two open dashboards poll without consuming
/// each other's updates. An omitted list is unchanged, an empty list clears it.
#[derive(Serialize, Debug, Default)]
pub struct Timeline {
    revision: [u64; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    startup: Option<Vec<Mark>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scale_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    navigations: Option<Vec<NavTiming>>,
}

#[derive(Debug)]
struct Inner {
    origin: Instant,
    marks: Vec<Mark>,
    navigations: VecDeque<NavTiming>,
    navigation_revision: u64,
    tabs_created: u64,
    tabs_slept: u64,
    /// Requests to suspend a page that the engine refused.
    tabs_sleep_refused: u64,
    tabs_discarded: u64,
    /// Of those, unloaded because the system was short of memory.
    tabs_unloaded_for_memory: u64,
    blocked_requests: u64,
    /// Time spent creating WebViews (count, total ms, max ms).
    webview_creations: (u64, f64, f64),
    /// Tabs that took a view prepared ahead of need, and the time handing
    /// it over took (count, total ms).
    prepared_views_used: (u64, f64),
    /// Switches between tabs that both had a view (count, total ms, max ms).
    tab_switches: (u64, f64, f64),
}

/// Cheap, clonable handle to the process-wide metrics.
#[derive(Clone, Debug)]
pub struct Metrics {
    inner: Arc<Mutex<Inner>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

fn valid_elapsed_ms(elapsed_ms: f64) -> Option<f64> {
    (elapsed_ms.is_finite() && elapsed_ms >= 0.0).then_some(elapsed_ms)
}

fn avg_ms(total: f64, count: u64) -> f64 {
    if count > 0 {
        total / count as f64
    } else {
        0.0
    }
}

impl Metrics {
    /// Starts measuring; call as early in `main` as possible.
    pub fn new() -> Metrics {
        Metrics {
            inner: Arc::new(Mutex::new(Inner {
                origin: Instant::now(),
                marks: Vec::new(),
                navigations: VecDeque::new(),
                navigation_revision: 0,
                tabs_created: 0,
                tabs_slept: 0,
                tabs_sleep_refused: 0,
                tabs_discarded: 0,
                tabs_unloaded_for_memory: 0,
                blocked_requests: 0,
                webview_creations: (0, 0.0, 0.0),
                prepared_views_used: (0, 0.0),
                tab_switches: (0, 0.0, 0.0),
            })),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> Option<T> {
        self.inner.lock().ok().map(|mut inner| f(&mut inner))
    }

    /// Records a start-up milestone (the first call per name wins).
    pub fn mark(&self, name: &str) {
        self.with(|inner| {
            if inner.marks.iter().any(|m| m.name == name) {
                return;
            }
            let at_ms = inner.origin.elapsed().as_secs_f64() * 1000.0;
            tracing::debug!(mark = name, at_ms = at_ms.round() as u64, "milestone");
            inner.marks.push(Mark {
                name: name.to_string(),
                at_ms,
            });
        });
    }

    pub fn marks(&self) -> Vec<Mark> {
        self.with(|inner| inner.marks.clone()).unwrap_or_default()
    }

    pub fn mark_ms(&self, name: &str) -> Option<f64> {
        self.with(|inner| inner.marks.iter().find(|m| m.name == name).map(|m| m.at_ms))
            .flatten()
    }

    pub fn uptime_ms(&self) -> f64 {
        self.with(|inner| inner.origin.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }

    pub fn record_navigation(&self, host: &str, duration_ms: f64, success: bool) {
        let Some(duration_ms) = valid_elapsed_ms(duration_ms) else {
            return;
        };
        self.with(|inner| {
            if inner.navigations.len() >= NAV_HISTORY {
                inner.navigations.pop_front();
            }
            inner.navigation_revision += 1;
            inner.navigations.push_back(NavTiming {
                host: host.to_string(),
                duration_ms,
                success,
                finished_at: crate::storage::now_ms(),
            });
        });
    }

    pub fn navigations(&self) -> Vec<NavTiming> {
        self.recent_navigations(NAV_HISTORY)
    }

    /// The latest recorded navigations, in their original (oldest-first) order.
    pub fn recent_navigations(&self, limit: usize) -> Vec<NavTiming> {
        self.with(|inner| {
            let start = inner.navigations.len().saturating_sub(limit);
            inner.navigations.iter().skip(start).cloned().collect()
        })
        .unwrap_or_default()
    }

    /// Forgets recorded navigations (when history is cleared).
    pub fn clear_navigations(&self) {
        self.with(|inner| {
            inner.navigations.clear();
            inner.navigation_revision += 1;
        });
    }

    /// Take both revisions and their data under one lock. Marks only append,
    /// while the bounded navigation log can rotate or be explicitly cleared.
    pub fn timeline(&self, since: Option<[u64; 2]>) -> Timeline {
        self.with(|inner| {
            let revision = [inner.marks.len() as u64, inner.navigation_revision];
            let marks_changed = since.is_none_or(|old| old[0] != revision[0]);
            let loads_changed = since.is_none_or(|old| old[1] != revision[1]);
            Timeline {
                revision,
                startup: marks_changed.then(|| inner.marks.clone()),
                scale_ms: marks_changed
                    .then(|| inner.marks.last().map_or(1.0, |mark| mark.at_ms.max(1.0))),
                navigations: loads_changed.then(|| {
                    inner
                        .navigations
                        .iter()
                        .rev()
                        .take(PAGE_NAVIGATIONS)
                        .cloned()
                        .collect()
                }),
            }
        })
        .unwrap_or_default()
    }

    pub fn record_webview_creation(&self, elapsed_ms: f64) {
        let Some(elapsed_ms) = valid_elapsed_ms(elapsed_ms) else {
            return;
        };
        self.with(|inner| {
            inner.webview_creations.0 += 1;
            inner.webview_creations.1 += elapsed_ms;
            inner.webview_creations.2 = inner.webview_creations.2.max(elapsed_ms);
        });
    }

    /// A tab got its view from the one prepared ahead of need.
    pub fn record_prepared_view_used(&self, elapsed_ms: f64) {
        let Some(elapsed_ms) = valid_elapsed_ms(elapsed_ms) else {
            return;
        };
        self.with(|inner| {
            inner.prepared_views_used.0 += 1;
            inner.prepared_views_used.1 += elapsed_ms;
        });
    }

    /// The user switched to a tab whose view already existed; `elapsed_ms`
    /// is how long the window was busy making it the visible one.
    pub fn record_tab_switch(&self, elapsed_ms: f64) {
        let Some(elapsed_ms) = valid_elapsed_ms(elapsed_ms) else {
            return;
        };
        self.with(|inner| {
            inner.tab_switches.0 += 1;
            inner.tab_switches.1 += elapsed_ms;
            inner.tab_switches.2 = inner.tab_switches.2.max(elapsed_ms);
        });
    }

    pub fn count_tab_created(&self) {
        self.with(|inner| inner.tabs_created += 1);
    }

    /// A page the engine has suspended.
    pub fn count_tab_slept(&self) {
        self.with(|inner| inner.tabs_slept += 1);
    }

    /// A page the engine would not suspend.
    pub fn count_tab_sleep_refused(&self) {
        self.with(|inner| inner.tabs_sleep_refused += 1);
    }

    pub fn count_tab_discarded(&self) {
        self.with(|inner| inner.tabs_discarded += 1);
    }

    pub fn count_tab_unloaded_for_memory(&self) {
        self.with(|inner| inner.tabs_unloaded_for_memory += 1);
    }

    pub fn count_blocked(&self, n: u64) {
        self.with(|inner| inner.blocked_requests += n);
    }

    pub fn counters(&self) -> Counters {
        self.with(|inner| Counters {
            tabs_created: inner.tabs_created,
            tabs_slept: inner.tabs_slept,
            tabs_sleep_refused: inner.tabs_sleep_refused,
            tabs_discarded: inner.tabs_discarded,
            tabs_unloaded_for_memory: inner.tabs_unloaded_for_memory,
            blocked_requests: inner.blocked_requests,
            webviews_created: inner.webview_creations.0,
            webview_create_avg_ms: avg_ms(inner.webview_creations.1, inner.webview_creations.0),
            webview_create_max_ms: inner.webview_creations.2,
            prepared_views_used: inner.prepared_views_used.0,
            prepared_view_avg_ms: avg_ms(inner.prepared_views_used.1, inner.prepared_views_used.0),
            tab_switches: inner.tab_switches.0,
            tab_switch_avg_ms: avg_ms(inner.tab_switches.1, inner.tab_switches.0),
            tab_switch_max_ms: inner.tab_switches.2,
        })
        .unwrap_or_default()
    }
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Counters {
    pub tabs_created: u64,
    pub tabs_slept: u64,
    pub tabs_sleep_refused: u64,
    pub tabs_discarded: u64,
    /// Of `tabs_discarded`, unloaded because the system was short of memory.
    pub tabs_unloaded_for_memory: u64,
    pub blocked_requests: u64,
    pub webviews_created: u64,
    pub webview_create_avg_ms: f64,
    pub webview_create_max_ms: f64,
    /// Tabs whose view had been prepared ahead of need.
    pub prepared_views_used: u64,
    /// Average time handing a prepared view to a tab took.
    pub prepared_view_avg_ms: f64,
    /// Switches between tabs whose views both existed.
    pub tab_switches: u64,
    pub tab_switch_avg_ms: f64,
    pub tab_switch_max_ms: f64,
}

/// Memory and CPU of one process, as reported by the operating system.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ProcessUsage {
    pub pid: u32,
    /// Physical memory in use (working set / resident set), bytes.
    pub working_set: u64,
    /// Memory private to the process (commit charge), bytes. 0 if unknown.
    pub private_bytes: u64,
    /// Total CPU time consumed (user + kernel), milliseconds.
    pub cpu_ms: u64,
}

/// Usage of the current process.
pub fn current_process_usage() -> Option<ProcessUsage> {
    process_usage(std::process::id())
}

#[cfg(windows)]
pub(crate) fn process_usage_with_handle(
    handle: windows::Win32::Foundation::HANDLE,
    pid: u32,
) -> Option<ProcessUsage> {
    use windows::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
            },
            Threading::GetProcessTimes,
        },
    };
    // SAFETY: `handle` is an open handle with PROCESS_QUERY_LIMITED_INFORMATION
    // owned by the caller, and out-structures are sized as declared.
    unsafe {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let memory_ok = GetProcessMemoryInfo(
            handle,
            &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            size,
        )
        .is_ok();
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let times_ok =
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        if !memory_ok {
            return None;
        }
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Some(ProcessUsage {
            pid,
            working_set: counters.WorkingSetSize as u64,
            private_bytes: counters.PrivateUsage as u64,
            // FILETIME counts 100 ns intervals.
            cpu_ms: if times_ok {
                (ticks(kernel) + ticks(user)) / 10_000
            } else {
                0
            },
        })
    }
}

/// Usage of a process by id (`None` if it cannot be queried).
#[cfg(windows)]
pub fn process_usage(pid: u32) -> Option<ProcessUsage> {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: the handle is opened, used and closed within this function.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let usage = process_usage_with_handle(handle, pid);
        let _ = CloseHandle(handle);
        usage
    }
}

/// Linux: the resident memory (what Windows calls the working set: shared
/// libraries included), the memory that is the process's alone - resident
/// pages no other process shares, the nearest to Windows' private bytes -
/// and the processor time, from `/proc`.
#[cfg(not(windows))]
pub fn process_usage(pid: u32) -> Option<ProcessUsage> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    let private_bytes = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .map(|text| private_of_smaps(&text))
        .unwrap_or(0);
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesized command name; utime and stime are the
    // 12th and 13th of those.
    let after = stat.rsplit_once(')')?.1;
    let mut fields = after.split_whitespace().skip(11);
    let utime: u64 = fields.next()?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    // Page size and clock tick rate are 4096 and 100 on the platforms this
    // development path targets.
    Some(ProcessUsage {
        pid,
        working_set: resident_pages.saturating_mul(4096),
        private_bytes,
        cpu_ms: utime.saturating_add(stime).saturating_mul(10),
    })
}

/// Bytes of the clean and dirty pages of a process no other one shares, from
/// its `smaps_rollup` (kB).
#[cfg(any(not(windows), test))]
fn private_of_smaps(text: &str) -> u64 {
    text.lines()
        .filter(|line| line.starts_with("Private_Clean:") || line.starts_with("Private_Dirty:"))
        .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
        .fold(0u64, u64::saturating_add)
        .saturating_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_s_own_memory_is_its_unshared_pages() {
        let rollup = "00400000-7ffd0000 ---p 00000000 00:00 0 [rollup]\nRss: 184320 kB\n\
                      Pss: 90112 kB\nShared_Clean: 101376 kB\nShared_Dirty: 2048 kB\n\
                      Private_Clean: 4096 kB\nPrivate_Dirty: 76800 kB\nSwap: 0 kB\n";
        assert_eq!(private_of_smaps(rollup), (4096 + 76800) * 1024);
        assert_eq!(private_of_smaps(""), 0);
    }

    #[test]
    fn marks_are_monotonic_and_first_wins() {
        let metrics = Metrics::new();
        metrics.mark("a");
        std::thread::sleep(std::time::Duration::from_millis(2));
        metrics.mark("b");
        metrics.mark("a");
        let marks = metrics.marks();
        assert_eq!(marks.len(), 2);
        assert!(marks[0].at_ms <= marks[1].at_ms);
        assert_eq!(metrics.mark_ms("a"), Some(marks[0].at_ms));
        assert_eq!(metrics.mark_ms("missing"), None);
        assert!(metrics.uptime_ms() >= marks[1].at_ms);
    }

    #[test]
    fn timeline_omits_unchanged_sections_and_invalidates_after_clear_or_rotation() {
        let metrics = Metrics::new();
        metrics.mark("first");
        for i in 0..NAV_HISTORY {
            metrics.record_navigation(&format!("host-{i}"), 42., true);
        }
        let first = metrics.timeline(None);
        assert!(first.scale_ms.unwrap() >= 1.0);
        let rows = first.navigations.unwrap();
        assert_eq!(rows.len(), 15);
        assert_eq!(rows[0].host, "host-49");
        assert_eq!(rows[14].host, "host-35");
        let same = metrics.timeline(Some(first.revision));
        assert_eq!(
            serde_json::to_value(same).unwrap(),
            serde_json::json!({"revision":first.revision})
        );
        metrics.record_navigation("another", 20., true);
        let new = metrics.timeline(Some(first.revision));
        assert!(new.startup.is_none() && new.scale_ms.is_none());
        assert_eq!(new.navigations.unwrap()[0].host, "another");
        metrics.mark("late");
        let late = metrics.timeline(Some(new.revision));
        assert_eq!(late.startup.unwrap().len(), 2);
        assert!(late.navigations.is_none());
        metrics.clear_navigations();
        for cursor in [first.revision, late.revision] {
            assert!(metrics
                .timeline(Some(cursor))
                .navigations
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn navigation_history_is_bounded() {
        let metrics = Metrics::new();
        for i in 0..(NAV_HISTORY + 20) {
            metrics.record_navigation(&format!("host{i}"), i as f64, true);
        }
        let navs = metrics.navigations();
        assert_eq!(navs.len(), NAV_HISTORY);
        assert_eq!(navs[0].host, "host20");
        metrics.clear_navigations();
        assert!(metrics.navigations().is_empty());
    }

    #[test]
    fn recent_navigations_match_the_tail_without_trimming_stored_history() {
        let metrics = Metrics::new();
        const ROWS: usize = 15;
        assert!(metrics.recent_navigations(ROWS).is_empty());
        for i in 0..(NAV_HISTORY + 20) {
            metrics.record_navigation(&format!("host{i}.example"), i as f64, i % 2 == 0);
            let all = metrics.navigations();
            assert_eq!(all.len(), (i + 1).min(NAV_HISTORY));
            assert_eq!(
                metrics.recent_navigations(ROWS),
                all[all.len().saturating_sub(ROWS)..]
            );
        }
        assert!(metrics.recent_navigations(0).is_empty());
        metrics.clear_navigations();
        assert!(metrics.recent_navigations(ROWS).is_empty());
    }

    #[test]
    fn counters_accumulate() {
        let metrics = Metrics::new();
        metrics.count_tab_created();
        metrics.count_tab_created();
        metrics.count_tab_slept();
        metrics.count_blocked(5);
        metrics.record_webview_creation(10.0);
        metrics.record_webview_creation(30.0);
        let counters = metrics.counters();
        assert_eq!(counters.tabs_created, 2);
        assert_eq!(counters.tabs_slept, 1);
        assert_eq!(counters.blocked_requests, 5);
        assert_eq!(counters.webviews_created, 2);
        assert_eq!(counters.webview_create_avg_ms, 20.0);
        assert_eq!(counters.webview_create_max_ms, 30.0);
    }

    #[test]
    fn own_process_usage_is_measurable() {
        let usage = current_process_usage().expect("the current process can be measured");
        assert_eq!(usage.pid, std::process::id());
        assert!(usage.working_set > 1024 * 1024, "{usage:?}");
    }

    #[test]
    fn unknown_process_yields_none() {
        assert!(process_usage(u32::MAX - 7).is_none());
    }

    #[test]
    fn non_finite_and_negative_timings_do_not_poison_metrics() {
        let metrics = Metrics::new();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -5.0] {
            metrics.record_navigation("bad.example", bad, true);
            metrics.record_webview_creation(bad);
            metrics.record_prepared_view_used(bad);
            metrics.record_tab_switch(bad);
        }
        assert!(metrics.navigations().is_empty());
        assert_eq!(metrics.counters().webviews_created, 0);
        assert_eq!(metrics.counters().prepared_views_used, 0);
        assert_eq!(metrics.counters().tab_switches, 0);

        for i in 1..=200 {
            metrics.record_tab_switch(i as f64);
        }
        let counters = metrics.counters();
        assert_eq!(counters.tab_switches, 200);
        assert_eq!(counters.tab_switch_avg_ms, 100.5);
        assert_eq!(counters.tab_switch_max_ms, 200.0);
    }

    #[test]
    fn smaps_parser_saturates_and_empty_counters_average_zero() {
        let huge = format!("Private_Clean: {} kB\nPrivate_Dirty: 10 kB\n", u64::MAX);
        assert_eq!(private_of_smaps(&huge), u64::MAX);
        assert_eq!(private_of_smaps("Private_Clean: bad kB\nRss: 99 kB\n"), 0);

        let empty = Metrics::new().counters();
        assert_eq!(empty.webview_create_avg_ms, 0.0);
        assert_eq!(empty.prepared_view_avg_ms, 0.0);
        assert_eq!(empty.tab_switch_avg_ms, 0.0);
        assert_eq!(valid_elapsed_ms(0.0), Some(0.0));
        assert_eq!(valid_elapsed_ms(f64::MIN_POSITIVE), Some(f64::MIN_POSITIVE));
    }
}
