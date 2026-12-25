//! A packed session log: `sessions/<chat>.jsonl.gz`, the same bytes as `<chat>.jsonl`, compressed.
//!
//! The logs of chats archived a while ago are packed ([`crate::tidy`]). Everything that reads a
//! log goes through [`read_bytes`], so a packed log reads like a plain one; the first append (or an
//! edit) unpacks it again.
//!
//! At any moment at least one whole copy is on disk. Packing writes the packed file beside the
//! plain one, reads it back and compares it before the plain one goes; unpacking is the same the
//! other way round. A stop in between leaves both, which [`read_bytes`] settles.

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard};

/// Taken for reading by an append and for writing while a plain log is replaced by its packed
/// copy, so no line lands in a file on its way out.
static FILES: RwLock<()> = RwLock::new(());

/// The log as a plain file, kept one until the guard goes. Call it before appending a line.
pub(crate) fn for_append(log: &Path) -> io::Result<RwLockReadGuard<'static, ()>> {
    loop {
        unpack(log)?;
        let guard = FILES.read().unwrap_or_else(|p| p.into_inner());
        if !packed_path(log).exists() {
            return Ok(guard);
        }
    }
}

/// The packed file of the plain log `log`.
pub fn packed_path(log: &Path) -> PathBuf {
    let mut p = log.as_os_str().to_owned();
    p.push(".gz");
    PathBuf::from(p)
}

/// Whether the chat has a log, plain or packed.
pub fn exists(log: &Path) -> bool {
    log.exists() || packed_path(log).exists()
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn inflate(gz: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    GzDecoder::new(gz).read_to_end(&mut out)?;
    Ok(out)
}

fn deflate(plain: &[u8]) -> io::Result<Vec<u8>> {
    let mut z = GzEncoder::new(Vec::new(), Compression::default());
    z.write_all(plain)?;
    z.finish()
}

/// The log's bytes, from whichever file holds them; `None` when the chat has no log.
pub fn read_bytes(log: &Path) -> io::Result<Option<Vec<u8>>> {
    // Packed first: a log unpacked between the two reads is then found plain.
    let packed = read_optional(&packed_path(log))?;
    let plain = read_optional(log)?;
    Ok(match (plain, packed) {
        (plain, None) => plain,
        (None, Some(gz)) => Some(inflate(&gz)?),
        (Some(plain), Some(gz)) => Some(match inflate(&gz) {
            Ok(packed) => join(plain, packed),
            // Not finished being written: the plain one is still the whole log.
            Err(_) => plain,
        }),
    })
}

/// One log out of a plain and a packed file. A stop while packing or unpacking leaves the same
/// lines in both. A version of Helm that does not know packed logs starts a new plain one, whose
/// lines follow the packed ones.
fn join(plain: Vec<u8>, mut packed: Vec<u8>) -> Vec<u8> {
    if plain.starts_with(&packed) {
        return plain;
    }
    if !packed.ends_with(b"\n") {
        packed.push(b'\n');
    }
    let had: HashSet<Vec<u8>> = packed.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect();
    // The first line is the new file's header.
    for line in plain.split_inclusive(|&b| b == b'\n').skip(1) {
        if !had.contains(line.strip_suffix(b"\n").unwrap_or(line)) {
            packed.extend_from_slice(line);
        }
    }
    packed
}

/// Make the log a plain file again. Does nothing when it is one already.
pub fn unpack(log: &Path) -> io::Result<()> {
    let gz = packed_path(log);
    if !gz.exists() {
        return Ok(());
    }
    let _lock = FILES.write().unwrap_or_else(|p| p.into_inner());
    let Some(bytes) = read_bytes(log)? else {
        return Ok(());
    };
    helm_core::privfs::write_atomic(log, &bytes)?;
    if std::fs::read(log)? != bytes {
        return Err(io::Error::other("the unpacked log does not read back the same"));
    }
    std::fs::remove_file(gz)
}

/// Pack the log. `Ok(false)` when there is nothing to pack. On an error the plain log is
/// still there.
pub fn pack(log: &Path) -> io::Result<bool> {
    let gz = packed_path(log);
    let _lock = FILES.write().unwrap_or_else(|p| p.into_inner());
    if !log.exists() {
        return Ok(false);
    }
    let Some(bytes) = read_bytes(log)? else {
        return Ok(false);
    };
    helm_core::privfs::write_atomic(&gz, &deflate(&bytes)?)?;
    if inflate(&std::fs::read(&gz)?)? != bytes {
        std::fs::remove_file(&gz)?;
        return Err(io::Error::other("the packed log does not read back the same"));
    }
    std::fs::remove_file(log)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "{\"type\":\"header\"}\n";

    #[test]
    fn a_log_reads_the_same_plain_packed_and_stopped_half_way() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("c.jsonl");
        let gz = packed_path(&log);
        let whole = format!("{HEAD}{{\"id\":\"a\"}}\n{{\"id\":\"b\"}}\n");
        let packed = deflate(whole.as_bytes()).unwrap();
        let other = "{\"type\":\"header\",\"cwd\":\"x\"}\n";
        // (plain file, packed file, what the log reads as)
        let cases: [(Option<String>, Option<&[u8]>, String); 7] = [
            (Some(whole.clone()), None, whole.clone()),
            (None, Some(&packed), whole.clone()),
            // Stopped after the packed file was written, or before it was finished.
            (Some(whole.clone()), Some(&packed), whole.clone()),
            (Some(whole.clone()), Some(&packed[..packed.len() / 2]), whole.clone()),
            // Unpacked and written to before the packed file went.
            (
                Some(format!("{whole}{{\"id\":\"c\"}}\n")),
                Some(&packed),
                format!("{whole}{{\"id\":\"c\"}}\n"),
            ),
            // Written to by a version that saw no log and began one.
            (
                Some(format!("{other}{{\"id\":\"c\"}}\n")),
                Some(&packed),
                format!("{whole}{{\"id\":\"c\"}}\n"),
            ),
            (Some(other.to_owned()), Some(&packed), whole.clone()),
        ];
        for (i, (plain, pk, want)) in cases.into_iter().enumerate() {
            for then in ["read", "unpack", "pack"] {
                let _ = std::fs::remove_file(&log);
                let _ = std::fs::remove_file(&gz);
                if let Some(p) = &plain {
                    std::fs::write(&log, p).unwrap();
                }
                if let Some(p) = pk {
                    std::fs::write(&gz, p).unwrap();
                }
                match then {
                    "unpack" => unpack(&log).unwrap(),
                    "pack" => {
                        pack(&log).unwrap();
                    }
                    _ => {}
                }
                let got = read_bytes(&log).unwrap().unwrap();
                assert_eq!(String::from_utf8(got).unwrap(), want, "case {i}, {then}");
                match then {
                    "unpack" => assert!(log.exists() && !gz.exists(), "case {i}"),
                    "pack" => assert!(gz.exists() && !log.exists(), "case {i}"),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn a_log_that_cannot_be_packed_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("c.jsonl");
        assert!(!pack(&log).unwrap(), "no log");
        assert!(read_bytes(&log).unwrap().is_none());
        std::fs::write(&log, HEAD).unwrap();
        // Something that cannot be written over stands where the packed file goes.
        std::fs::create_dir(packed_path(&log)).unwrap();
        std::fs::write(packed_path(&log).join("x"), "x").unwrap();
        assert!(pack(&log).is_err());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), HEAD);
    }
}
