//! Resource usage of the web engine's processes.
//!
//! WebView2 runs out of process: a browser process plus renderer, GPU and
//! utility processes, all descendants of the Velocity process. Their memory
//! is the bulk of the browser's footprint, so the Performance page reports
//! them individually (measured through the operating system).

use serde::Serialize;

use super::ProcessUsage;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct EngineProcess {
    pub pid: u32,
    /// Executable name.
    pub name: String,
    /// Role when known ("browser", "renderer", "gpu", "utility", ...).
    pub kind: String,
    #[serde(flatten)]
    pub usage: ProcessUsage,
}

#[derive(Serialize, Debug, Default)]
pub struct RoleUsage {
    pub count: usize,
    pub working_set: u64,
    pub private_bytes: u64,
}

/// Both the dashboard and the many-tab self-test use the same OS sample.
/// Roles borrow their names from the sample, never the executable or URL.
#[derive(Serialize, Debug, Default)]
pub struct EngineSummary<'a> {
    pub working_set: u64,
    pub private_bytes: u64,
    pub roles: std::collections::BTreeMap<&'a str, RoleUsage>,
}

impl<'a> EngineSummary<'a> {
    pub fn of(processes: &'a [EngineProcess]) -> Self {
        let mut summary = Self::default();
        for process in processes {
            let role = summary.roles.entry(process.kind.as_str()).or_default();
            role.count += 1;
            role.working_set += process.usage.working_set;
            role.private_bytes += process.usage.private_bytes;
            summary.working_set += process.usage.working_set;
            summary.private_bytes += process.usage.private_bytes;
        }
        summary
    }
}

// Match the original dashboard order (unknown kinds first), then show
// the biggest working sets first within each group.
fn display_order(process: &EngineProcess) -> (u8, std::cmp::Reverse<u64>) {
    let group = match process.kind.as_str() {
        "browser" => 1,
        "renderer" => 2,
        "extension" => 3,
        "gpu" => 4,
        "network" => 5,
        "utility" => 6,
        "engine" => 7,
        _ => 0,
    };
    (group, std::cmp::Reverse(process.usage.working_set))
}

/// (pid, parent pid, executable name) of every process visible to us.
#[cfg(windows)]
pub(crate) fn process_table() -> Vec<(u32, u32, String)> {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };
    let mut table = Vec::new();
    // SAFETY: the snapshot handle is closed before returning and the entry
    // structure carries its size as the API requires.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return table;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                table.push((
                    entry.th32ProcessID,
                    entry.th32ParentProcessID,
                    String::from_utf16_lossy(&entry.szExeFile[..len]),
                ));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    table
}

#[cfg(not(windows))]
pub(crate) fn process_table() -> Vec<(u32, u32, String)> {
    let mut table = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return table;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // "pid (comm) state ppid ..." - comm may contain spaces/parentheses.
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let name = stat[open + 1..close].to_string();
        let ppid = stat[close + 1..]
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        table.push((pid, ppid, name));
    }
    table
}

/// (pid, parent pid) of every process visible to us.
#[cfg(windows)]
pub fn process_parents() -> Vec<(u32, u32)> {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };
    let mut table = Vec::new();
    // SAFETY: the snapshot handle is closed before returning and the entry
    // structure carries its size as the API requires.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return table;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                table.push((entry.th32ProcessID, entry.th32ParentProcessID));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    table
}

/// (pid, parent pid) of every process visible to us.
#[cfg(not(windows))]
pub fn process_parents() -> Vec<(u32, u32)> {
    process_table()
        .into_iter()
        .map(|(pid, parent, _)| (pid, parent))
        .collect()
}

/// Is `pid` this process's descendant (child, grandchild, ...)?
///
/// Decided from a snapshot of the process table. A parent id can outlive its
/// process and be reused, so this is an identification aid, not a security
/// boundary on its own.
pub fn is_descendant_of(pid: u32, ancestor: u32) -> bool {
    if pid == ancestor {
        return false;
    }
    let table = process_parents();
    let parent_of = |pid: u32| {
        table
            .iter()
            .find(|(candidate, _)| *candidate == pid)
            .map(|(_, parent)| *parent)
    };
    let mut current = pid;
    // Engine processes are at most a few levels below the host.
    for _ in 0..8 {
        match parent_of(current) {
            Some(parent) if parent == ancestor => return true,
            Some(parent) if parent != 0 && parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

/// Guesses a process role from its executable name (used when the engine
/// does not report roles itself). Linux keeps only the first 15 characters
/// of a process's name ("WebKitWebProces"), so WebKit's are told by those.
fn kind_from_name(name: &str) -> &'static str {
    let bytes = name.as_bytes();
    let starts_with = |prefix: &[u8]| {
        bytes
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts_with(b"webkitwebproces") {
        "renderer"
    } else if starts_with(b"webkitnetworkpr") {
        "network"
    } else if starts_with(b"webkitgpuproces") {
        "gpu"
    } else if bytes
        .windows(b"msedgewebview2".len())
        .any(|w| w.eq_ignore_ascii_case(b"msedgewebview2"))
    {
        "engine"
    } else {
        "other"
    }
}

/// A Chromium process's role from its command line (`--type=`): a page's,
/// an extension's (its renderer), the graphics', the network service's or
/// another service's.
#[cfg(any(windows, test))]
fn kind_from_command_line(line: &str) -> &'static str {
    let value = |name: &str| {
        line.split_whitespace()
            .find_map(|token| token.trim_matches('"').strip_prefix(name))
            .map(|value| value.trim_matches('"'))
    };
    match value("--type=") {
        None => "browser",
        Some("renderer") if line.contains("--extension-process") => "extension",
        Some("renderer") => "renderer",
        Some("gpu-process") => "gpu",
        Some("utility")
            if value("--utility-sub-type=").is_some_and(|sub| sub.starts_with("network.")) =>
        {
            "network"
        }
        Some(_) => "utility",
    }
}

/// The command line of an already-opened process, if this process may read it.
#[cfg(windows)]
fn command_line_with_handle(process: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use windows::{
        Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS},
        Win32::Foundation::UNICODE_STRING,
    };
    // ProcessCommandLineInformation (Windows 8.1 and later).
    const COMMAND_LINE: PROCESSINFOCLASS = PROCESSINFOCLASS(60);
    // SAFETY: `process` is an open handle owned by the caller; the buffer is
    // as large as Windows asked for, and the string it returns points into it.
    unsafe {
        let mut needed = 0u32;
        let _ =
            NtQueryInformationProcess(process, COMMAND_LINE, std::ptr::null_mut(), 0, &mut needed);
        let mut line = None;
        if needed as usize >= std::mem::size_of::<UNICODE_STRING>() && needed < 1 << 20 {
            // u64s: aligned for the UNICODE_STRING at its start.
            let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
            let status = NtQueryInformationProcess(
                process,
                COMMAND_LINE,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            );
            if status.is_ok() {
                let text = &*(buffer.as_ptr() as *const UNICODE_STRING);
                if !text.Buffer.is_null() {
                    let chars =
                        std::slice::from_raw_parts(text.Buffer.0, usize::from(text.Length) / 2);
                    line = Some(String::from_utf16_lossy(chars));
                }
            }
        }
        line
    }
}

/// Reads optional role (from command line) and resource usage using one handle.
#[cfg(windows)]
fn inspect_process(pid: u32, need_kind: bool) -> Option<(&'static str, ProcessUsage)> {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: the handle is opened, used and closed within this function.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let kind = if need_kind {
            command_line_with_handle(handle).map(|line| kind_from_command_line(&line))
        } else {
            None
        };
        let usage = super::process_usage_with_handle(handle, pid);
        let _ = CloseHandle(handle);
        usage.map(|usage| (kind.unwrap_or(""), usage))
    }
}

#[cfg(not(windows))]
fn inspect_process(pid: u32, _need_kind: bool) -> Option<(&'static str, ProcessUsage)> {
    super::process_usage(pid).map(|usage| ("", usage))
}

// Keep OS enumeration order within each level, including ties on memory.
// Index children by parent once instead of rescanning the OS process table on
// every level, and sort each level's indices to preserve original table order.
fn descendants(table: &[(u32, u32, String)], own: u32) -> Vec<(u32, &str)> {
    use std::collections::{HashMap, HashSet};
    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    for (idx, (_, parent, _)) in table.iter().enumerate() {
        if *parent != 0 || own == 0 {
            children.entry(*parent).or_default().push(idx);
        }
    }
    let mut seen = HashSet::from([own]);
    let mut found = Vec::new();
    let mut frontier = vec![own];
    let mut next_indices = Vec::new();
    let mut next_frontier = Vec::new();
    for depth in 0..16 {
        for parent in &frontier {
            if let Some(list) = children.get(parent) {
                next_indices.extend_from_slice(list);
            }
        }
        if next_indices.is_empty() {
            break;
        }
        if depth > 0 {
            next_indices.sort_unstable();
        }
        for idx in next_indices.drain(..) {
            let (pid, _, name) = &table[idx];
            if seen.insert(*pid) {
                found.push((*pid, name.as_str()));
                next_frontier.push(*pid);
            }
        }
        if next_frontier.is_empty() {
            break;
        }
        std::mem::swap(&mut frontier, &mut next_frontier);
        next_frontier.clear();
    }
    found
}

/// All processes descended from the current process, with their usage.
/// `kinds` supplies roles reported by the engine, by process id.
pub fn engine_processes_with(kinds: &[(u32, String)]) -> Vec<EngineProcess> {
    let table = process_table();
    // In case contexts list a process more than once, the first role wins.
    let roles: std::collections::HashMap<_, _> =
        kinds.iter().rev().map(|(pid, role)| (*pid, role)).collect();
    let mut processes: Vec<EngineProcess> = descendants(&table, std::process::id())
        .into_iter()
        .filter_map(|(pid, name)| {
            let reported = roles.get(&pid).copied();
            let (probed_kind, usage) = inspect_process(pid, reported.is_none())?;
            let kind = match reported {
                Some(kind) => kind.clone(),
                None if !probed_kind.is_empty() => probed_kind.to_string(),
                None => kind_from_name(name).to_string(),
            };
            Some(EngineProcess {
                pid,
                name: name.to_owned(),
                kind,
                usage,
            })
        })
        .collect();
    processes.sort_by_key(display_order);
    processes
}

/// Descendant processes with roles guessed from executable names.
pub fn engine_processes() -> Vec<EngineProcess> {
    engine_processes_with(&[])
}

/// Sum of the working sets of a process list, in bytes.
pub fn total_working_set(processes: &[EngineProcess]) -> u64 {
    processes.iter().map(|p| p.usage.working_set).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_matches_dashboard_order_and_counts_multiple_gpu_processes() {
        let mut processes = [
            (1, "gpu", 50),
            (2, "renderer", 20),
            (3, "other", 1),
            (4, "gpu", 60),
            (5, "renderer", 20),
            (6, "browser", 10),
        ]
        .map(|(pid, kind, working_set)| EngineProcess {
            pid,
            name: String::new(),
            kind: kind.into(),
            usage: ProcessUsage {
                pid,
                working_set,
                private_bytes: working_set * 2,
                cpu_ms: 0,
            },
        });
        processes.sort_by_key(display_order);
        assert_eq!(processes.each_ref().map(|p| p.pid), [3, 6, 2, 5, 4, 1]);
        let summary = EngineSummary::of(&processes);
        assert_eq!(summary.working_set, 161);
        assert_eq!(summary.private_bytes, 322);
        assert_eq!(summary.roles["gpu"].count, 2);
        assert_eq!(summary.roles["gpu"].working_set, 110);
        assert_eq!(summary.roles["renderer"].private_bytes, 80);
        assert!(EngineSummary::of(&[]).roles.is_empty());
    }

    #[test]
    fn descendants_skip_loops_duplicates_and_unrelated_processes() {
        let table = [
            (8, 4),
            (4, 1),
            (3, 1),
            (9, 3),
            (8, 4),
            (1, 8),
            (2, 2),
            (5, 2),
        ]
        .map(|(pid, parent)| (pid, parent, pid.to_string()));
        assert_eq!(
            descendants(&table, 1),
            [(4, "4"), (3, "3"), (8, "8"), (9, "9")]
        );
        let chain: Vec<_> = (1..=25).map(|id| (id, id - 1, String::new())).collect();
        assert_eq!(descendants(&chain, 0).len(), 16);
    }

    #[test]
    fn descendants_preserve_table_order_across_interleaved_parents_and_large_tables() {
        // Parent 10 has children 101 and 102; parent 20 has children 201 and 202.
        // At depth 2, table order is [201, 101, 202, 102], not grouped by parent.
        let mut table: Vec<(u32, u32, String)> = vec![
            (201, 20, "201".into()),
            (10, 1, "10".into()),
            (101, 10, "101".into()),
            (20, 1, "20".into()),
            (202, 20, "202".into()),
            (102, 10, "102".into()),
        ];
        // Add 500 unrelated processes to confirm scaling stays clean.
        for pid in 1000..1500 {
            table.push((pid, 999, "unrelated".into()));
        }
        assert_eq!(
            descendants(&table, 1),
            [
                (10, "10"),
                (20, "20"),
                (201, "201"),
                (101, "101"),
                (202, "202"),
                (102, "102"),
            ]
        );
    }

    #[test]
    fn child_processes_are_found_and_measured() {
        // Spawn a child that stays alive long enough to be observed.
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 3 127.0.0.1 > NUL"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep")
            .arg("2")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let processes = engine_processes();
        let found = processes.iter().any(|p| p.pid == child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(found, "child {} not in {processes:?}", child.id());
        assert!(processes.iter().all(|p| p.pid != std::process::id()));
    }

    #[test]
    fn descendants_are_recognized() {
        let me = std::process::id();
        assert!(!is_descendant_of(me, me));
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 4 127.0.0.1 >NUL"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep")
            .arg("3")
            .spawn()
            .unwrap();
        assert!(is_descendant_of(child.id(), me));
        // Our own parent is not our descendant, nor is a made-up pid.
        assert!(!is_descendant_of(u32::MAX - 7, me));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn chromium_processes_are_told_by_their_command_line() {
        let kind = kind_from_command_line;
        assert_eq!(
            kind(r#""C:\\v\\velocity.exe" --type=renderer --lang=ru"#),
            "renderer"
        );
        assert_eq!(
            kind("velocity.exe --type=renderer --extension-process --lang=ru"),
            "extension"
        );
        assert_eq!(kind("velocity.exe --type=gpu-process"), "gpu");
        assert_eq!(
            kind("velocity.exe --type=utility --utility-sub-type=network.mojom.NetworkService"),
            "network"
        );
        assert_eq!(
            kind("velocity.exe --type=utility --utility-sub-type=storage.mojom.StorageService"),
            "utility"
        );
        assert_eq!(kind("velocity.exe --type=crashpad-handler"), "utility");
    }

    #[test]
    fn reported_kinds_take_precedence() {
        #[cfg(not(windows))]
        {
            let mut child = std::process::Command::new("sleep")
                .arg("2")
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            let processes = engine_processes_with(&[(child.id(), "renderer".to_string())]);
            let kind = processes
                .iter()
                .find(|p| p.pid == child.id())
                .map(|p| p.kind.clone());
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(kind.as_deref(), Some("renderer"));
        }
        assert_eq!(kind_from_name("WebKitWebProcess"), "renderer");
        // As Linux names them: cut at 15 characters.
        assert_eq!(kind_from_name("WebKitWebProces"), "renderer");
        assert_eq!(kind_from_name("WebKitNetworkPr"), "network");
        assert_eq!(kind_from_name("WebKitGPUProces"), "gpu");
        assert_eq!(kind_from_name("msedgewebview2.exe"), "engine");
        assert_eq!(kind_from_name("MsEdgeWebView2.EXE"), "engine");
        assert_eq!(kind_from_name("WEBKITWEBPROCESS"), "renderer");
        assert_eq!(kind_from_name("процесс"), "other");
        assert_eq!(kind_from_name("notepad.exe"), "other");
    }
}
