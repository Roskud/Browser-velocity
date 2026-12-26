//! How much memory the system has left, and whether it is short of it.
//!
//! A suspended page (`TrySuspend`) keeps its memory: WebView2 lets Windows
//! take it for other programs when they need it (the measurement in
//! docs/PERFORMANCE.md saw no change three seconds after sleep, on a machine
//! with memory to spare). What gives memory back at once is unloading a tab.
//! So while the system is short of memory, background tabs are put to sleep
//! and then unloaded one at a time, the one left the longest ago first
//! (`tabs::lifecycle::under_pressure`, `App::relieve_memory`).

use serde::Serialize;

#[cfg(windows)]
const MIB: u64 = 1024 * 1024;

/// The memory of the whole system, in MiB.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemMemory {
    /// Physical memory.
    pub total_mb: u64,
    /// Physical memory programs can have now: free, and what holds only a
    /// cache the system gives up on demand.
    pub available_mb: u64,
    /// How much memory programs may hold in all (physical memory and the
    /// page file).
    pub commit_limit_mb: u64,
    /// What they may still take before that limit, at which allocations -
    /// a page's among them - start to fail.
    pub commit_available_mb: u64,
}

/// What should stay free of `total_mb`: a twentieth of it, at least 400 MiB
/// and at most 1 GiB. Below that Windows starts to take memory from running
/// programs and write it to disk, and everything slows down.
pub fn reserve_mb(total_mb: u64) -> u64 {
    (total_mb / 20).clamp(400, 1024)
}

/// Whether the system is short of memory: of physical memory, or of what
/// programs may still allocate.
pub fn is_short(memory: SystemMemory) -> bool {
    below(memory, reserve_mb)
}

/// Whether the system, short of memory when last looked at, still is: until
/// a quarter more than [`reserve_mb`] is free again. A reading that hovers
/// about the mark then does not have the browser go back and forth (and
/// fill its log with it) every few seconds.
pub fn still_short(memory: SystemMemory) -> bool {
    below(memory, |total| reserve_mb(total) + reserve_mb(total) / 4)
}

fn below(memory: SystemMemory, mark: impl Fn(u64) -> u64) -> bool {
    let short = |available: u64, total: u64| total > 0 && available < mark(total);
    short(memory.available_mb, memory.total_mb)
        || short(memory.commit_available_mb, memory.commit_limit_mb)
}

/// The memory of the system now, as the system reports it.
#[cfg(windows)]
pub fn system_memory() -> Option<SystemMemory> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure carries its size, as the function requires, and
    // lives for the call.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(SystemMemory {
        total_mb: status.ullTotalPhys / MIB,
        available_mb: status.ullAvailPhys / MIB,
        commit_limit_mb: status.ullTotalPageFile / MIB,
        commit_available_mb: status.ullAvailPageFile / MIB,
    })
}

/// The memory of the system now, from `/proc/meminfo` (development builds
/// and tests).
#[cfg(not(windows))]
pub fn system_memory() -> Option<SystemMemory> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

#[cfg(any(not(windows), test))]
fn parse_meminfo(text: &str) -> Option<SystemMemory> {
    let field = |name: &str| -> Option<u64> {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .map(|kib| kib / 1024)
    };
    let commit_limit_mb = field("CommitLimit").unwrap_or(0);
    Some(SystemMemory {
        total_mb: field("MemTotal")?,
        available_mb: field("MemAvailable")?,
        commit_limit_mb,
        commit_available_mb: commit_limit_mb.saturating_sub(field("Committed_AS").unwrap_or(0)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(total_mb: u64, available_mb: u64) -> SystemMemory {
        SystemMemory {
            total_mb,
            available_mb,
            commit_limit_mb: total_mb * 2,
            commit_available_mb: total_mb,
        }
    }

    #[test]
    fn what_stays_free_grows_with_the_memory_within_bounds() {
        assert_eq!(reserve_mb(4 * 1024), 400);
        assert_eq!(reserve_mb(8 * 1024), 409);
        assert_eq!(reserve_mb(16 * 1024), 819);
        assert_eq!(reserve_mb(32 * 1024), 1024);
        assert_eq!(reserve_mb(128 * 1024), 1024);
    }

    #[test]
    fn short_of_physical_memory_or_of_what_may_be_allocated() {
        assert!(!is_short(memory(8 * 1024, 2 * 1024)));
        assert!(!is_short(memory(8 * 1024, 409)));
        assert!(is_short(memory(8 * 1024, 408)));
        assert!(is_short(memory(16 * 1024, 700)));
        assert!(!is_short(memory(64 * 1024, 1100)));
        // Plenty of physical memory, but programs hold nearly all they may.
        let committed = SystemMemory {
            commit_available_mb: 300,
            ..memory(16 * 1024, 6 * 1024)
        };
        assert!(is_short(committed));
        // A reading without a total says nothing.
        assert!(!is_short(SystemMemory {
            total_mb: 0,
            available_mb: 0,
            commit_limit_mb: 0,
            commit_available_mb: 0,
        }));
    }

    #[test]
    fn short_of_memory_lasts_until_a_quarter_more_is_free() {
        // 8 GiB: short below 409 MiB free, and still short below 511.
        assert!(is_short(memory(8 * 1024, 400)));
        assert!(!is_short(memory(8 * 1024, 450)));
        assert!(still_short(memory(8 * 1024, 450)));
        assert!(still_short(memory(8 * 1024, 510)));
        assert!(!still_short(memory(8 * 1024, 511)));
        // Whatever is short at the mark is still short above it.
        for available in [0, 100, 300, 408] {
            assert!(still_short(memory(8 * 1024, available)));
        }
    }

    #[test]
    fn meminfo_is_read_in_mebibytes() {
        let text = "MemTotal:       16303936 kB\nMemFree:         1024000 kB\n\
                    MemAvailable:    8151968 kB\nCommitLimit:    24346112 kB\n\
                    Committed_AS:   20152064 kB\n";
        assert_eq!(
            parse_meminfo(text),
            Some(SystemMemory {
                total_mb: 15921,
                available_mb: 7960,
                commit_limit_mb: 23775,
                commit_available_mb: 23775 - 19679,
            })
        );
        assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
    }

    #[test]
    fn this_machine_reports_its_memory() {
        let memory = system_memory().expect("memory is measurable here");
        assert!(memory.total_mb > 0);
        assert!(memory.available_mb <= memory.total_mb);
    }
}
