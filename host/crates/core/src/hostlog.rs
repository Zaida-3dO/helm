//! The host's own log written to a file, for release builds where stderr is lost
//! under `windows_subsystem = "windows"`.
//!
//! Past [`FILE_CAP`] the file is renamed to `<name>.1.log`, the older ones move up a number, and a
//! fresh file starts. [`OLD_FILES`] of them are kept, which is some months of an ordinary day's
//! lines, so a fault noticed late can still be traced. A log line that cannot be written is
//! dropped: the logger never takes the app down.

use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;

/// Each log file is kept under this size.
pub const FILE_CAP: u64 = 2 * 1024 * 1024;
/// How many older files are kept beside the current one.
pub const OLD_FILES: usize = 12;

/// A size-capped rolling file behind a mutex, usable as an `env_logger` sink.
pub struct RollingFile {
    path: PathBuf,
    cap: u64,
    old_files: usize,
    inner: Mutex<Option<Open>>,
}

struct Open {
    file: File,
    written: u64,
}

impl RollingFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        RollingFile {
            path: path.into(),
            cap: FILE_CAP,
            old_files: OLD_FILES,
            inner: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with_limits(mut self, cap: u64, old_files: usize) -> Self {
        self.cap = cap;
        self.old_files = old_files;
        self
    }

    fn old_file(&self, n: usize) -> PathBuf {
        self.path.with_extension(format!("{n}.log"))
    }

    /// Move the current file and the older ones up a number; the oldest is dropped. One that
    /// another program holds open stays where it is, and the rest move as far as they can.
    fn roll(&self) {
        let _ = std::fs::remove_file(self.old_file(self.old_files));
        for n in (1..self.old_files).rev() {
            let from = self.old_file(n);
            if from.exists() {
                let _ = std::fs::rename(from, self.old_file(n + 1));
            }
        }
        // The one older file earlier versions kept joins the numbered ones.
        let earlier = self.path.with_extension("old.log");
        if self.old_files > 1 && earlier.exists() {
            let _ = std::fs::rename(earlier, self.old_file(2));
        }
        let _ = std::fs::rename(&self.path, self.old_file(1));
    }

    /// Open the file for appending, rolling the old one away first when it has passed the cap.
    fn open_fresh(&self) -> io::Result<Open> {
        if let Some(parent) = self.path.parent() {
            crate::privfs::create_private_dir_all(parent)?;
        }
        let len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let written = if len > self.cap {
            // Where the current file could not move, it grows by another cap before the next try.
            self.roll();
            0
        } else {
            len
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        Ok(Open { file, written })
    }
}

impl Write for RollingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_none_or(|o| o.written + buf.len() as u64 > self.cap)
        {
            if let Some(mut open) = guard.take() {
                let _ = open.file.flush();
            }
            *guard = Some(self.open_fresh()?);
        }
        let open = guard.as_mut().expect("opened above");
        open.file.write_all(buf)?;
        open.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            Some(open) => open.file.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn lines_append_and_the_file_rolls_keeping_a_few_older_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("diagnostics").join("host.log");
        let text = |name: &str| {
            std::fs::read_to_string(dir.path().join("diagnostics").join(name)).unwrap()
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path.with_extension("old.log"), "from an earlier version").unwrap();
        // A restart carries on in the same file, and rolls it first when it is past the cap.
        let line = |i: usize| {
            let mut log = RollingFile::new(&path).with_limits(20, 3);
            writeln!(log, "line {i:0>2} padded to size").unwrap();
            log.flush().unwrap();
        };
        line(0);
        line(1);
        assert_eq!(text("host.2.log"), "from an earlier version");
        for i in 2..6 {
            line(i);
        }
        for (name, i) in [
            ("host.log", 5),
            ("host.1.log", 4),
            ("host.2.log", 3),
            ("host.3.log", 2),
        ] {
            assert_eq!(text(name), format!("line {i:0>2} padded to size\n"));
        }
        let mut files: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert_eq!(
            files,
            ["host.1.log", "host.2.log", "host.3.log", "host.log"]
        );
        // A program that holds any of them open never stops the log.
        #[cfg(windows)]
        for (i, held) in ["host.3.log", "host.2.log", "host.1.log", "host.log"]
            .into_iter()
            .enumerate()
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _open = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3) // others may read and write it, not move it
                .open(path.with_file_name(held))
                .unwrap();
            line(10 + i);
            let last = format!("line {} padded to size\n", 10 + i);
            assert!(text("host.log").ends_with(&last), "{held}");
        }
    }
}
