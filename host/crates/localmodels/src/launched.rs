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
}
