//! Which processes run inside a terminal tab.
//!
//! A tab only knows the pid of its shell; the agent CLI is a child (or
//! grandchild, behind `node` / a `.cmd` shim) of that shell. Agents that
//! record their session per pid (Claude Code's
//! `~/.claude/sessions/<pid>.json`) can then be matched to the exact tab
//! they run in — see [`crate::agents::claude::live_session`].

use std::collections::{HashMap, HashSet};

/// One `(pid, parent pid)` pair per running process.
pub type ProcessTable = Vec<(u32, u32)>;

/// The executable of each process by pid: its file name on Windows (`codex.exe`), what `ps`
/// reports as `comm` elsewhere (a name, or a path on macOS).
pub type ProcessNames = HashMap<u32, String>;

/// Every descendant of `root` in `table`, breadth-first (children
/// before grandchildren). `root` itself is not included.
pub fn descendants(root: u32, table: &[(u32, u32)]) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for &(pid, ppid) in table {
        // The idle / system process is its own parent on Windows.
        if pid != ppid {
            children.entry(ppid).or_default().push(pid);
        }
    }
    let mut seen = HashSet::from([root]);
    let mut out = Vec::new();
    let mut frontier = vec![root];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for parent in frontier {
            for &child in children.get(&parent).into_iter().flatten() {
                // A recycled parent pid can make the table cyclic.
                if seen.insert(child) {
                    out.push(child);
                    next.push(child);
                }
            }
        }
        frontier = next;
    }
    out
}

/// Snapshot of the running processes. Empty when the platform query
/// fails — callers treat that as "nothing known", never as an error.
pub fn process_table() -> ProcessTable {
    named_process_table().0
}

/// [`process_table`] with each process's executable; both empty when the platform query fails.
#[cfg(windows)]
pub fn named_process_table() -> (ProcessTable, ProcessNames) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut out = Vec::new();
    let mut names = HashMap::new();
    // SAFETY: the snapshot handle is checked, only read through the
    // ToolHelp calls below, and closed before returning.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return (out, names);
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            out.push((entry.th32ProcessID, entry.th32ParentProcessID));
            let file = &entry.szExeFile;
            let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
            names.insert(entry.th32ProcessID, String::from_utf16_lossy(&file[..len]));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    (out, names)
}

/// [`process_table`] with each process's executable; both empty when the platform query fails.
#[cfg(not(windows))]
pub fn named_process_table() -> (ProcessTable, ProcessNames) {
    crate::process::no_window_command("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "comm="])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_ps(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// Parse `ps -o pid= -o ppid= -o comm=` output: two numbers per line, then the name, which may
/// hold spaces.
#[cfg_attr(windows, allow(dead_code))]
fn parse_ps(text: &str) -> (ProcessTable, ProcessNames) {
    let mut table = Vec::new();
    let mut names = HashMap::new();
    for line in text.lines() {
        let mut rest = line.trim_start();
        let mut number = || {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let parsed = rest[..end].parse::<u32>().ok();
            rest = rest[end..].trim_start();
            parsed
        };
        let (Some(pid), Some(ppid)) = (number(), number()) else {
            continue;
        };
        table.push((pid, ppid));
        let name = rest.trim_end();
        if !name.is_empty() {
            names.insert(pid, name.to_string());
        }
    }
    (table, names)
}

/// Whether `pid` is stopped by job control (Ctrl+Z), so what its terminal types reaches the shell.
#[cfg(not(windows))]
pub fn is_stopped(pid: u32) -> bool {
    crate::process::no_window_command("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| stopped_state(&String::from_utf8_lossy(&o.stdout)))
}

/// Always false: Windows consoles have no job control that stops a process.
#[cfg(windows)]
pub fn is_stopped(_pid: u32) -> bool {
    false
}

#[cfg_attr(windows, allow(dead_code))]
fn stopped_state(stat: &str) -> bool {
    stat.trim_start().starts_with('T')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_state_starting_with_t_is_stopped() {
        assert!(stopped_state("T+\n"));
        assert!(stopped_state("  Ts\n"));
        assert!(!stopped_state("S+\n"));
        assert!(!stopped_state("R\n"));
        assert!(!stopped_state(""));
    }

    #[test]
    fn this_process_is_not_stopped() {
        assert!(!is_stopped(std::process::id()));
    }

    #[test]
    fn descendants_walks_children_before_grandchildren() {
        // shell 10 → node 11 → claude 12; shell 10 → git 13; unrelated 20.
        let table = vec![(10, 1), (11, 10), (12, 11), (13, 10), (20, 1)];
        assert_eq!(descendants(10, &table), vec![11, 13, 12]);
    }

    #[test]
    fn descendants_of_a_leaf_is_empty() {
        assert!(descendants(12, &[(12, 11)]).is_empty());
    }

    #[test]
    fn descendants_survives_cycles_from_recycled_pids() {
        let table = vec![(2, 1), (1, 2), (0, 0)];
        assert_eq!(descendants(1, &table), vec![2]);
        assert!(descendants(0, &table).is_empty());
    }

    #[test]
    fn parse_ps_reads_pid_ppid_pairs_and_skips_junk() {
        let text = "    1     0\n  412     1\nnot a row\n  413\n";
        assert_eq!(parse_ps(text).0, vec![(1, 0), (412, 1)]);
    }

    #[test]
    fn parse_ps_names_each_process_by_the_rest_of_its_line() {
        let text = "    1     0 launchd\n  412     1 /opt/homebrew/bin/codex\n  \
                    413   412 Google Chrome Helper\n  414   412\n";
        let (table, names) = parse_ps(text);
        assert_eq!(table, vec![(1, 0), (412, 1), (413, 412), (414, 412)]);
        assert_eq!(names.get(&1).map(String::as_str), Some("launchd"));
        assert_eq!(names.get(&412).map(String::as_str), Some("/opt/homebrew/bin/codex"));
        assert_eq!(names.get(&413).map(String::as_str), Some("Google Chrome Helper"));
        assert_eq!(names.get(&414), None, "a row without a name is still in the table");
    }

    #[test]
    fn own_process_table_contains_this_process() {
        let me = std::process::id();
        assert!(process_table().iter().any(|&(pid, _)| pid == me));
    }

    #[test]
    fn the_named_table_names_this_process() {
        let me = std::process::id();
        let (table, names) = named_process_table();
        assert!(table.iter().any(|&(pid, _)| pid == me));
        assert!(names.get(&me).is_some_and(|name| !name.is_empty()));
    }
}
