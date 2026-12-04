//! Resource usage of the web engine's processes.
//!
//! WebView2 runs out of process: a browser process plus renderer, GPU and
//! utility processes, all descendants of the Velocity process. Their memory
//! is the bulk of the browser's footprint, so the Performance page reports
//! them individually (measured through the operating system).

use serde::Serialize;

use super::{process_usage, ProcessUsage};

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
    let table = process_table();
    let parent_of = |pid: u32| {
        table
            .iter()
            .find(|(candidate, _, _)| *candidate == pid)
            .map(|(_, parent, _)| *parent)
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
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("webkitwebproces") {
        "renderer"
    } else if lower.starts_with("webkitnetworkpr") {
        "network"
    } else if lower.starts_with("webkitgpuproces") {
        "gpu"
    } else if lower.contains("msedgewebview2") {
        "engine"
    } else {
        "other"
    }
}

/// All processes descended from the current process, with their usage.
/// `kinds` supplies roles reported by the engine, by process id.
pub fn engine_processes_with(kinds: &[(u32, String)]) -> Vec<EngineProcess> {
    let table = process_table();
    let own = std::process::id();
    let mut descendants: Vec<u32> = Vec::new();
    let mut frontier = vec![own];
    // Breadth-first over the parent links; bounded in case of pid reuse loops.
    for _ in 0..16 {
        let mut next = Vec::new();
        for (pid, ppid, _) in &table {
            if frontier.contains(ppid) && *pid != own && !descendants.contains(pid) {
                descendants.push(*pid);
                next.push(*pid);
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    let mut processes: Vec<EngineProcess> = descendants
        .into_iter()
        .filter_map(|pid| {
            let name = table
                .iter()
                .find(|(candidate, _, _)| *candidate == pid)
                .map(|(_, _, name)| name.clone())
                .unwrap_or_default();
            let kind = kinds
                .iter()
                .find(|(candidate, _)| *candidate == pid)
                .map(|(_, kind)| kind.clone())
                .unwrap_or_else(|| kind_from_name(&name).to_string());
            process_usage(pid).map(|usage| EngineProcess {
                pid,
                name,
                kind,
                usage,
            })
        })
        .collect();
    processes.sort_by_key(|process| std::cmp::Reverse(process.usage.working_set));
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
        assert_eq!(kind_from_name("notepad.exe"), "other");
    }
}
