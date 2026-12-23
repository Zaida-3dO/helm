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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn the_process_stats_answer_on_windows() {
        let s = process_stats().expect("Windows can say");
        assert!(s.working_set_bytes > 0, "{}", s.working_set_bytes);
        assert!(s.handle_count > 0, "{}", s.handle_count);
    }

    #[cfg(not(windows))]
    #[test]
    fn off_windows_there_is_nothing_to_say() {
        assert_eq!(process_stats(), None);
    }
}
