//! The llama.cpp servers Helm started itself, and stopping one again.
//!
//! When Helm starts a server it writes down the process id, the process's creation time and the
//! full path of its program, in the `local_launched` table, one row per server. A stop opens that
//! process id and ends it **only** when both the program path and the creation time still match:
//! a process id the system has since handed to another program is never touched. A process that
//! is gone, or that no longer matches, only loses its row. Nothing is ever ended by its program
//! name, and a server Helm did not start (no row) is never stopped. On Linux the process is pinned
//! by a process descriptor before the check, and the end is sent through it.

use rusqlite::{OptionalExtension, Transaction};
use std::time::Duration;

/// How long a stop waits for the process to end.
pub const STOP_WAIT: Duration = Duration::from_secs(15);

/// One server process Helm started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launched {
    pub pid: u32,
    /// When the process was created, as the system counts it (an opaque number that only has to
    /// match itself).
    pub created: u64,
    /// The program's full path as the system reported it right after the start.
    pub program: String,
}

/// What a stop found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The process was ended.
    Stopped,
    /// No process with that id, program and creation time was running.
    NotRunning,
}

pub fn init(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_launched (
             server_id  TEXT PRIMARY KEY,
             pid        INTEGER NOT NULL,
             created    INTEGER NOT NULL,
             program    TEXT NOT NULL,
             at         INTEGER NOT NULL
         );",
    )
}

pub fn record(tx: &Transaction<'_>, server_id: &str, l: &Launched) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO local_launched (server_id, pid, created, program, at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(server_id) DO UPDATE SET pid = excluded.pid, created = excluded.created,
             program = excluded.program, at = excluded.at",
        rusqlite::params![
            server_id,
            i64::from(l.pid),
            l.created as i64,
            l.program,
            helm_core::now_ms()
        ],
    )?;
    Ok(())
}

pub fn get(tx: &Transaction<'_>, server_id: &str) -> rusqlite::Result<Option<Launched>> {
    tx.query_row(
        "SELECT pid, created, program FROM local_launched WHERE server_id = ?1",
        [server_id],
        |r| {
            Ok(Launched {
                pid: r.get::<_, i64>(0)? as u32,
                created: r.get::<_, i64>(1)? as u64,
                program: r.get(2)?,
            })
        },
    )
    .optional()
}

pub fn forget(tx: &Transaction<'_>, server_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM local_launched WHERE server_id = ?1",
        [server_id],
    )?;
    Ok(())
}

/// Two program paths compared the way the system treats them: any case, either slash.
pub fn same_program(a: &str, b: &str) -> bool {
    let n = |p: &str| p.trim().replace('/', "\\").to_lowercase();
    n(a) == n(b)
}

/// The record for a process just started: its program path and creation time read back from
/// the system. `None` when it has already gone.
pub fn identify(pid: u32) -> Option<Launched> {
    let (program, created) = imp::probe(pid)?;
    Some(Launched {
        pid,
        created,
        program,
    })
}

/// End the recorded process, after checking that it is still the one Helm started.
pub fn stop_verified(rec: &Launched, wait: Duration) -> Result<Ended, String> {
    imp::stop(rec, wait)
}

/// A program Helm started in a job of its own (Windows), so a stop ends the whole tree it
/// started and nothing else. A venv program, for example, is a launcher that starts the real
/// interpreter as a child; ending only the launcher would leave the child holding its port and
/// the graphics card.
///
/// The process starts suspended, is put into the job, and only then runs, so nothing it starts can
/// begin outside the job. The job is held until [`Tree::stop`] or the drop; closing it ends
/// anything still in it with it.
#[cfg(windows)]
pub struct Tree(job::Job);

/// Elsewhere a start is never held in a tree, so there is no value of this type: the recorded
/// process alone is stopped, through [`stop_verified`].
#[cfg(not(windows))]
pub enum Tree {}

#[cfg(not(windows))]
impl Tree {
    pub fn pid(&self) -> u32 {
        match *self {}
    }

    pub fn stop(&self, _rec: &Launched, _wait: Duration) -> Result<Ended, String> {
        match *self {}
    }

    pub fn terminate(&self) {
        match *self {}
    }
}

#[cfg(windows)]
impl Tree {
    /// A `Command` for `program` that starts with a console that is never shown, in a process
    /// group of its own so Helm's own console signals never reach it.
    pub fn command(program: &std::path::Path) -> std::process::Command {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new(program);
        cmd.creation_flags(Self::FLAGS);
        cmd
    }

    const FLAGS: u32 = 0x0800_0000 /* CREATE_NO_WINDOW */ | 0x0000_0200 /* CREATE_NEW_PROCESS_GROUP */;

    /// Start `cmd` (made by [`Tree::command`]) suspended, put the process into a job of its own,
    /// then let it run: everything it starts is in the job from its first instruction. The child
    /// and the job are kept, so an early exit can be seen and the tree can be ended.
    pub fn start(cmd: &mut std::process::Command) -> Result<(std::process::Child, Self), String> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        cmd.creation_flags(Self::FLAGS | CREATE_SUSPENDED);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("its program could not be started: {e}"))?;
        let held = job::Job::new(child.as_raw_handle(), child.id())
            .and_then(|job| job::resume(child.id()).map(|()| job));
        match held {
            Ok(job) => Ok((child, Tree(job))),
            Err(e) => {
                // Not held, it could not be stopped whole later: end the one just started (by
                // its own handle) rather than leave it running outside the job.
                let _ = child.kill();
                let _ = child.wait();
                Err(format!(
                    "its program could not be held in a job of its own: {e}"
                ))
            }
        }
    }

    /// The job's process id, to check the start really is the process Helm started.
    pub fn pid(&self) -> u32 {
        self.0.pid
    }

    /// End every process in the tree, after checking that the recorded process is still the one
    /// Helm started: a process id the system has since handed to another program is never
    /// touched, and nothing outside the tree is ended.
    pub fn stop(&self, rec: &Launched, wait: Duration) -> Result<Ended, String> {
        if rec.pid != self.pid() {
            return Ok(Ended::NotRunning);
        }
        // The recorded process ends first, through the checked single end; then the job ends
        // every process left in the tree (a venv launcher's real interpreter, for example), even
        // when the launcher had already gone or would not end. The job holds only the processes
        // of this start, never a process id the system has since handed to another program.
        let ended = imp::stop(rec, wait);
        self.0.terminate();
        ended
    }

    /// End the whole tree now, without a record check: only for a start this very process made
    /// and identified (the job holds just that one process and its children).
    pub fn terminate(&self) {
        self.0.terminate();
    }
}

#[cfg(windows)]
mod job {
    use std::io;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// A Job Object that ends its processes when the handle is closed.
    pub struct Job {
        handle: HANDLE,
        /// The process assigned to the job: the one Helm started.
        pub pid: u32,
    }

    // A job handle may be used from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// A job that kills what is left in it when it is closed, holding the process `process`
        /// (whose id is `pid`) and every process it starts from now on.
        pub fn new(process: std::os::windows::io::RawHandle, pid: u32) -> Result<Self, String> {
            // SAFETY: plain Win32 calls; the handle is owned by the returned value.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(io::Error::last_os_error().to_string());
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    CloseHandle(handle);
                    return Err(io::Error::last_os_error().to_string());
                }
                let ok = AssignProcessToJobObject(handle, process as HANDLE);
                if ok == 0 {
                    let e = io::Error::last_os_error();
                    CloseHandle(handle);
                    return Err(e.to_string());
                }
                Ok(Job { handle, pid })
            }
        }

        /// End every process in the job now. The job itself is closed when the `Job` drops.
        pub fn terminate(&self) {
            // SAFETY: the handle is valid for the lifetime of the job.
            unsafe {
                TerminateJobObject(self.handle, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closing our own handle; kill-on-close ends anything still in the job.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    /// Let a process that was started suspended run: resume its threads (a new process has the
    /// one). Fails when no thread of it could be resumed.
    pub fn resume(pid: u32) -> Result<(), String> {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        };
        use windows_sys::Win32::System::Threading::{
            OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        };
        // SAFETY: plain Win32 calls; every handle opened here is closed here.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error().to_string());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut resumed = 0;
            let mut more = Thread32First(snap, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        if ResumeThread(thread) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
            if resumed == 0 {
                return Err("its program could not be let run after it was held".to_owned());
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and is closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn open(pid: u32, rights: u32) -> Option<Handle> {
        // SAFETY: OpenProcess has no preconditions; a null result means no handle.
        let h = unsafe { OpenProcess(rights, 0, pid) };
        (!h.is_null()).then_some(Handle(h))
    }

    /// The program path and creation time of an open process.
    fn read(h: &Handle) -> Option<(String, u64)> {
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: a valid handle with query rights; the buffer length is passed with it.
        if unsafe {
            QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
        } == 0
        {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: as above; four out-parameters owned here.
        if unsafe { GetProcessTimes(h.0, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let t = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        Some((path, t))
    }

    pub fn probe(pid: u32) -> Option<(String, u64)> {
        read(&open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?)
    }

    pub fn stop(rec: &Launched, wait: Duration) -> Result<Ended, String> {
        let Some(h) = open(
            rec.pid,
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
        ) else {
            return Ok(Ended::NotRunning);
        };
        // The same handle is checked and ended, so the process cannot change under the check.
        match read(&h) {
            Some((path, created))
                if created == rec.created && same_program(&path, &rec.program) => {}
            _ => return Ok(Ended::NotRunning),
        }
        // Already ended (the handle of a finished process still opens): nothing to do.
        // SAFETY: a valid handle with synchronise rights.
        if unsafe { WaitForSingleObject(h.0, 0) } == WAIT_OBJECT_0 {
            return Ok(Ended::NotRunning);
        }
        // SAFETY: a valid handle with terminate rights.
        if unsafe { TerminateProcess(h.0, 1) } == 0 {
            return Err(format!(
                "Windows refused to end it ({})",
                std::io::Error::last_os_error()
            ));
        }
        let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: as above.
        if unsafe { WaitForSingleObject(h.0, ms) } != WAIT_OBJECT_0 {
            return Err(format!(
                "it was told to end but was still running after {} seconds",
                wait.as_secs()
            ));
        }
        Ok(Ended::Stopped)
    }
}

#[cfg(unix)]
mod imp {
    use super::*;

    /// The program and the start time (field 22 of `stat`, in clock ticks since boot).
    pub fn probe(pid: u32) -> Option<(String, u64)> {
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name is in parentheses and may hold spaces: count from after it.
        let after = stat.rsplit_once(')')?.1;
        let start: u64 = after.split_whitespace().nth(19)?.parse().ok()?;
        Some((exe.to_string_lossy().into_owned(), start))
    }

    pub fn stop(rec: &Launched, wait: Duration) -> Result<Ended, String> {
        // On Linux the process is pinned before it is checked: the end is then sent through the
        // pin, which reaches that process only, even if its id is handed to another program
        // between the check and the end.
        #[cfg(target_os = "linux")]
        let pin = pin::Pin::open(rec.pid);
        #[cfg(target_os = "linux")]
        {
            if matches!(pin, pin::Opened::Gone) {
                return Ok(Ended::NotRunning);
            }
        }
        match probe(rec.pid) {
            Some((path, created)) if created == rec.created && path == rec.program => {}
            _ => return Ok(Ended::NotRunning),
        }
        #[cfg(target_os = "linux")]
        let pinned = match &pin {
            pin::Opened::Pinned(p) => {
                p.term()?;
                true
            }
            _ => false,
        };
        #[cfg(not(target_os = "linux"))]
        let pinned = false;
        if !pinned {
            // No pin to send through (an older Linux, or another Unix): the end goes by id.
            let sent = std::process::Command::new("kill")
                .args(["-TERM", &rec.pid.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map_err(|e| format!("it could not be told to end: {e}"))?;
            if !sent.success() {
                return Err("it could not be told to end".into());
            }
        }
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until {
            if probe(rec.pid).is_none_or(|(_, c)| c != rec.created) {
                return Ok(Ended::Stopped);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!(
            "it was told to end but was still running after {} seconds",
            wait.as_secs()
        ))
    }
}

/// A Linux process pinned by a process descriptor (`pidfd_open`), so a signal sent through it
/// reaches that process and no other.
#[cfg(target_os = "linux")]
mod pin {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    pub enum Opened {
        Pinned(Pin),
        /// No process has that id.
        Gone,
        /// The system cannot pin processes (a kernel older than 5.3).
        Unsupported,
    }

    pub struct Pin(OwnedFd);

    impl Pin {
        pub fn open(pid: u32) -> Opened {
            let Ok(pid) = libc::pid_t::try_from(pid) else {
                return Opened::Gone;
            };
            // SAFETY: pidfd_open takes a process id and flags, and returns a new descriptor or -1.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            if fd < 0 {
                return match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::ESRCH) => Opened::Gone,
                    _ => Opened::Unsupported,
                };
            }
            // SAFETY: the descriptor was just opened, and is owned here alone.
            Opened::Pinned(Pin(unsafe { OwnedFd::from_raw_fd(fd as RawFd) }))
        }

        /// Ask the pinned process to end. One that has already ended is not an error.
        pub fn term(&self) -> Result<(), String> {
            // SAFETY: a valid process descriptor, a signal number, no extra signal data, no flags.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.0.as_raw_fd(),
                    libc::SIGTERM,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
            if rc == 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            Err(format!("it could not be told to end: {e}"))
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    pub fn probe(_pid: u32) -> Option<(String, u64)> {
        None
    }

    pub fn stop(_rec: &Launched, _wait: Duration) -> Result<Ended, String> {
        Ok(Ended::NotRunning)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_round_trips_and_a_stop_never_ends_a_process_that_does_not_match() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = helm_core::db::MigrationRegistry::new();
        reg.initializer("t", init);
        let db = helm_core::db::Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap();
        let rec = Launched {
            pid: 4242,
            created: 1_234_567,
            program: "C:/llama/llama-server.exe".into(),
        };
        db.write(|tx| record(tx, "llama", &rec)).unwrap();
        assert_eq!(
            db.snapshot(|tx| get(tx, "llama")).unwrap(),
            Some(rec.clone())
        );
        db.write(|tx| forget(tx, "llama")).unwrap();
        assert_eq!(db.snapshot(|tx| get(tx, "llama")).unwrap(), None);
        assert!(same_program(
            "C:/Llama/llama-server.EXE",
            "c:\\llama\\llama-server.exe"
        ));
        assert!(!same_program(
            "C:/llama/llama-server.exe",
            "C:/llama/other.exe"
        ));

        // This very test process: identified, but a record with another creation time or another
        // program is not it, so the stop only reports it as not running and the test lives on.
        let me = identify(std::process::id()).expect("the running test can read itself");
        for wrong in [
            Launched {
                created: me.created.wrapping_add(1),
                ..me.clone()
            },
            Launched {
                program: "C:/elsewhere/llama-server.exe".into(),
                ..me.clone()
            },
        ] {
            assert_eq!(
                stop_verified(&wrong, Duration::from_millis(10)),
                Ok(Ended::NotRunning)
            );
        }
        // A process id nothing holds.
        let gone = Launched {
            pid: u32::MAX - 1,
            ..me
        };
        assert_eq!(
            stop_verified(&gone, Duration::from_millis(10)),
            Ok(Ended::NotRunning)
        );
    }

    /// The ids of the processes `parent` started, waiting until there is one. The console host
    /// Windows starts beside a console program is not one of them: it ends with its program, so
    /// a stop of it races its own exit.
    #[cfg(windows)]
    fn children_of(parent: u32) -> Vec<u32> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let mut out = Vec::new();
            // SAFETY: the snapshot handle is checked before use and closed once; the entry is a
            // plain struct sized as the API asks.
            unsafe {
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
                assert!(snap != INVALID_HANDLE_VALUE);
                let mut e: PROCESSENTRY32W = std::mem::zeroed();
                e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                let mut more = Process32FirstW(snap, &mut e) != 0;
                while more {
                    let len = e
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(e.szExeFile.len());
                    let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                    if e.th32ParentProcessID == parent && !name.eq_ignore_ascii_case("conhost.exe")
                    {
                        out.push(e.th32ProcessID);
                    }
                    more = Process32NextW(snap, &mut e) != 0;
                }
                CloseHandle(snap);
            }
            if !out.is_empty() || std::time::Instant::now() >= until {
                return out;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A launcher that starts the real program as a child (the shape of a venv's program):
    /// stopping the launcher alone leaves the child running, and stopping the tree ends both.
    #[cfg(windows)]
    #[test]
    fn a_stop_of_a_tree_ends_the_child_the_launcher_started() {
        let shell = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").expect("Windows names its folder"),
        )
        .join("System32")
        .join("cmd.exe");
        let launcher = || {
            let mut cmd = Tree::command(&shell);
            cmd.args(["/d", "/c", "ping", "-n", "30", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            cmd
        };
        let running =
            |rec: &Launched| identify(rec.pid).is_some_and(|now| now.created == rec.created);

        // Without a tree: the launcher ends, its child lives on (then ended by its own record).
        let mut plain = launcher().spawn().unwrap();
        let rec = identify(plain.id()).unwrap();
        let child = identify(*children_of(rec.pid).first().expect("the child started")).unwrap();
        assert_eq!(stop_verified(&rec, STOP_WAIT), Ok(Ended::Stopped));
        let _ = plain.wait();
        assert!(running(&child), "the launcher's child outlives it");
        assert_eq!(stop_verified(&child, STOP_WAIT), Ok(Ended::Stopped));

        // In a tree: a stop ends the launcher and the child with it.
        let (mut held, tree) = Tree::start(&mut launcher()).unwrap();
        let rec = identify(held.id()).unwrap();
        assert_eq!(tree.pid(), rec.pid);
        let child = identify(*children_of(rec.pid).first().expect("the child started")).unwrap();
        assert_eq!(tree.stop(&rec, STOP_WAIT), Ok(Ended::Stopped));
        let _ = held.wait();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while running(&child) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!running(&child), "the child ended with the tree");
    }
}
