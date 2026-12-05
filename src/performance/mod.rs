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

#[derive(Debug)]
struct Inner {
    origin: Instant,
    marks: Vec<Mark>,
    navigations: VecDeque<NavTiming>,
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

impl Metrics {
    /// Starts measuring; call as early in `main` as possible.
    pub fn new() -> Metrics {
        Metrics {
            inner: Arc::new(Mutex::new(Inner {
                origin: Instant::now(),
                marks: Vec::new(),
                navigations: VecDeque::new(),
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
        self.marks()
            .into_iter()
            .find(|m| m.name == name)
            .map(|m| m.at_ms)
    }

    pub fn uptime_ms(&self) -> f64 {
        self.with(|inner| inner.origin.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }

    pub fn record_navigation(&self, host: &str, duration_ms: f64, success: bool) {
        self.with(|inner| {
            if inner.navigations.len() >= NAV_HISTORY {
                inner.navigations.pop_front();
            }
            inner.navigations.push_back(NavTiming {
                host: host.to_string(),
                duration_ms,
                success,
                finished_at: crate::storage::now_ms(),
            });
        });
    }

    pub fn navigations(&self) -> Vec<NavTiming> {
        self.with(|inner| inner.navigations.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Forgets recorded navigations (when history is cleared).
    pub fn clear_navigations(&self) {
        self.with(|inner| inner.navigations.clear());
    }

    pub fn record_webview_creation(&self, elapsed_ms: f64) {
        self.with(|inner| {
            inner.webview_creations.0 += 1;
            inner.webview_creations.1 += elapsed_ms;
            inner.webview_creations.2 = inner.webview_creations.2.max(elapsed_ms);
        });
    }

    /// A tab got its view from the one prepared ahead of need.
    pub fn record_prepared_view_used(&self, elapsed_ms: f64) {
        self.with(|inner| {
            inner.prepared_views_used.0 += 1;
            inner.prepared_views_used.1 += elapsed_ms;
        });
    }

    /// The user switched to a tab whose view already existed; `elapsed_ms`
    /// is how long the window was busy making it the visible one.
    pub fn record_tab_switch(&self, elapsed_ms: f64) {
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
            webview_create_avg_ms: if inner.webview_creations.0 > 0 {
                inner.webview_creations.1 / inner.webview_creations.0 as f64
            } else {
                0.0
            },
            webview_create_max_ms: inner.webview_creations.2,
            prepared_views_used: inner.prepared_views_used.0,
            prepared_view_avg_ms: if inner.prepared_views_used.0 > 0 {
                inner.prepared_views_used.1 / inner.prepared_views_used.0 as f64
            } else {
                0.0
            },
            tab_switches: inner.tab_switches.0,
            tab_switch_avg_ms: if inner.tab_switches.0 > 0 {
                inner.tab_switches.1 / inner.tab_switches.0 as f64
            } else {
                0.0
            },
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

/// Processor time one thread of this process has used.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadCpu {
    pub id: u32,
    /// The name the thread was given (empty when it has none).
    pub name: String,
    /// User and kernel time, milliseconds.
    pub cpu_ms: u64,
}

/// The threads of this process and the processor time each has used, as
/// the system reports them. An engine in the browser's process (Servo)
/// shows here which of its parts is busy.
#[cfg(windows)]
pub fn current_threads_cpu() -> Vec<ThreadCpu> {
    use windows::Win32::{
        Foundation::{CloseHandle, LocalFree, FILETIME, HLOCAL},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD,
                THREADENTRY32,
            },
            Threading::{
                GetCurrentProcessId, GetThreadDescription, GetThreadTimes, OpenThread,
                THREAD_QUERY_LIMITED_INFORMATION,
            },
        },
    };
    let mut threads = Vec::new();
    // SAFETY: the snapshot and each thread's handle are opened, used and
    // closed here; the description is freed with LocalFree as documented.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return threads;
        };
        let process = GetCurrentProcessId();
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(snapshot, &mut entry).is_ok();
        while more {
            if entry.th32OwnerProcessID == process {
                if let Ok(handle) =
                    OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, entry.th32ThreadID)
                {
                    let (mut creation, mut exit, mut kernel, mut user) = (
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                        FILETIME::default(),
                    );
                    let ticks = |t: FILETIME| {
                        (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
                    };
                    let cpu_ms =
                        if GetThreadTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
                            .is_ok()
                        {
                            (ticks(kernel) + ticks(user)) / 10_000
                        } else {
                            0
                        };
                    let name = match GetThreadDescription(handle) {
                        Ok(text) if !text.is_null() => {
                            let name = text.to_string().unwrap_or_default();
                            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
                            name
                        }
                        _ => String::new(),
                    };
                    let _ = CloseHandle(handle);
                    threads.push(ThreadCpu {
                        id: entry.th32ThreadID,
                        name,
                        cpu_ms,
                    });
                }
            }
            more = Thread32Next(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    threads
}

/// Linux: from `/proc/self/task`.
#[cfg(not(windows))]
pub fn current_threads_cpu() -> Vec<ThreadCpu> {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    tasks
        .filter_map(|task| {
            let task = task.ok()?;
            let id: u32 = task.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(task.path().join("stat")).ok()?;
            let (name, after) = stat.split_once(" (")?.1.rsplit_once(')')?;
            let fields: Vec<&str> = after.split_whitespace().collect();
            let utime: u64 = fields.get(11)?.parse().ok()?;
            let stime: u64 = fields.get(12)?.parse().ok()?;
            Some(ThreadCpu {
                id,
                name: name.to_string(),
                cpu_ms: (utime + stime) * 10,
            })
        })
        .collect()
}

/// The threads that used the most processor time between two readings of
/// [`current_threads_cpu`]: up to `count`, busiest first, as
/// "name (id): ms". Threads that ended between them are left out.
pub fn busiest_threads(before: &[ThreadCpu], after: &[ThreadCpu], count: usize) -> Vec<String> {
    let mut used: Vec<(u64, &ThreadCpu)> = after
        .iter()
        .map(|thread| {
            let earlier = before
                .iter()
                .find(|old| old.id == thread.id)
                .map_or(0, |old| old.cpu_ms);
            (thread.cpu_ms.saturating_sub(earlier), thread)
        })
        .filter(|(ms, _)| *ms > 0)
        .collect();
    used.sort_by_key(|(ms, _)| std::cmp::Reverse(*ms));
    used.into_iter()
        .take(count)
        .map(|(ms, thread)| {
            let name = if thread.name.is_empty() {
                "unnamed"
            } else {
                thread.name.as_str()
            };
            format!("{name} ({}): {ms} ms", thread.id)
        })
        .collect()
}

/// Usage of the current process.
pub fn current_process_usage() -> Option<ProcessUsage> {
    process_usage(std::process::id())
}

/// Usage of a process by id (`None` if it cannot be queried).
#[cfg(windows)]
pub fn process_usage(pid: u32) -> Option<ProcessUsage> {
    use windows::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::{
            ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
            },
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    // SAFETY: the handle is opened, used and closed within this function, and
    // the out-structures are sized as declared.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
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
        let _ = CloseHandle(handle);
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
    let fields: Vec<&str> = after.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    // Page size and clock tick rate are 4096 and 100 on the platforms this
    // development path targets.
    Some(ProcessUsage {
        pid,
        working_set: resident_pages * 4096,
        private_bytes,
        cpu_ms: (utime + stime) * 10,
    })
}

/// Bytes of the clean and dirty pages of a process no other one shares, from
/// its `smaps_rollup` (kB).
#[cfg(any(not(windows), test))]
fn private_of_smaps(text: &str) -> u64 {
    text.lines()
        .filter(|line| line.starts_with("Private_Clean:") || line.starts_with("Private_Dirty:"))
        .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
        .sum::<u64>()
        * 1024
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
    fn busiest_threads_are_listed_by_the_time_they_used() {
        let thread = |id, name: &str, cpu_ms| ThreadCpu {
            id,
            name: name.into(),
            cpu_ms,
        };
        let before = [
            thread(1, "main", 100),
            thread(2, "Script", 50),
            thread(3, "", 7),
        ];
        let after = [
            thread(1, "main", 110),
            thread(2, "Script", 450),
            thread(3, "", 7),
            thread(4, "new", 30),
        ];
        assert_eq!(
            busiest_threads(&before, &after, 2),
            ["Script (2): 400 ms", "new (4): 30 ms"]
        );
        assert_eq!(busiest_threads(&before, &after, 9).len(), 3);
    }

    #[test]
    fn this_process_threads_are_read() {
        let threads = current_threads_cpu();
        assert!(threads.iter().any(|thread| thread.id != 0));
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
}
