//! What this process is using right now, for the trail's heartbeat.
//!
//! [`process_stats`] reads the working-set memory and the open handle count of the calling
//! process. The heartbeat writes them beside the time, so a run that ends without warning shows
//! whether memory or handles were climbing before the silence.

/// This process's memory and handle counts, as one moment of the trail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessStats {
    /// Working-set memory, in bytes.
    pub working_set_bytes: u64,
    /// Open handles.
    pub handle_count: u32,
}

/// What this process is using right now. `None` where the platform cannot say (off Windows for
/// now): the heartbeat then leaves the two figures out.
#[cfg(windows)]
pub fn process_stats() -> Option<ProcessStats> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    unsafe {
        // SAFETY: the counters start zeroed with their size set, which is what the call reads
        // first; the process handle is the pseudo-handle, which is never closed.
        let mut counts: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counts.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut counts, counts.cb) == 0 {
            return None;
        }
        let mut handles: u32 = 0;
        if GetProcessHandleCount(GetCurrentProcess(), &mut handles) == 0 {
            return None;
        }
        Some(ProcessStats {
            working_set_bytes: counts.WorkingSetSize as u64,
            handle_count: handles,
        })
    }
}

/// Off Windows there is no cheap figure to give.
#[cfg(not(windows))]
pub fn process_stats() -> Option<ProcessStats> {
    None
}

/// Keep the number of the process that started this one from being given to another program.
///
/// Windows reuses process numbers, and a child keeps its parent's number after the parent has
/// ended. A tool that ends "a process and everything it started" by number (Git Bash's `kill` and
/// `timeout`) would then take this process, or what it runs, for the child of an unrelated
/// command. The setup that starts the app after an update ends at once, so that is the usual case.
/// A number is not reused while a handle to its process is open, so one is held until this process
/// ends. Call it first thing, while the parent still runs. Answers the parent's number.
#[cfg(windows)]
pub fn keep_parent_number() -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let me = std::process::id();
    let mut parent = None;
    // SAFETY: the entry starts zeroed with its size set, and the snapshot is closed once read.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut e) != 0;
        while more && parent.is_none() {
            if e.th32ProcessID == me {
                parent = Some(e.th32ParentProcessID);
            }
            more = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    let parent = parent?;
    // SAFETY: a plain open by number. The handle is left open on purpose: it is what holds the
    // number, and Windows closes it when this process ends.
    let held = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, parent) };
    (!held.is_null()).then_some(parent)
}

/// Off Windows a process whose parent ends is given a new, lasting parent.
#[cfg(not(windows))]
pub fn keep_parent_number() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn the_process_stats_answer_on_windows() {
        let s = process_stats().expect("Windows can say");
        assert!(s.working_set_bytes > 0, "{}", s.working_set_bytes);
        assert!(s.handle_count > 0, "{}", s.handle_count);
        assert!(keep_parent_number().is_some(), "the test runner is running");
    }

    #[cfg(not(windows))]
    #[test]
    fn off_windows_there_is_nothing_to_say() {
        assert_eq!(process_stats(), None);
    }
}
