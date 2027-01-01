//! Finding a newer setup file in the update folder.
//!
//! The installer build writes `Helm_<version>_x64-setup.exe`. A candidate must carry exactly that
//! name, be a plain file (not a link) that starts like a Windows program, and have a higher
//! version than the running app. It must also carry a good signature for that version
//! ([`helm_setupsig`]): being able to write to the folder is not enough to be offered. Nothing
//! here runs the file.
//!
//! The folder may be a share that others can write to, so the file there is never the one that is
//! started. [`stage`] copies it into a new private folder, checks every byte of the copy, and
//! keeps the copy open so that it stays as it was checked.

use helm_setupsig::{PublicKey, Refused};
use std::cmp::Ordering;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

const PREFIX: &str = "Helm_";
const SUFFIX: &str = "_x64-setup.exe";

/// A version as the installer names it: `major.minor.patch` with an optional `-pre.release` part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let nums: Vec<u64> = core
            .split('.')
            .map(|n| {
                if !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()) {
                    n.parse().ok()
                } else {
                    None
                }
            })
            .collect::<Option<_>>()?;
        let core: [u64; 3] = nums.try_into().ok()?;
        let pre = match pre {
            None => Vec::new(),
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(str::to_owned).collect();
                let ok = ids
                    .iter()
                    .all(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_alphanumeric()));
                if !ok {
                    return None;
                }
                ids
            }
        };
        Some(Version { core, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| {
            // A release outranks any pre-release of the same numbers.
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => cmp_pre(&self.pre, &other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// The version inside a setup file name, or `None` when the name is not exactly the installer's.
pub fn version_of_setup_name(name: &str) -> Option<Version> {
    Version::parse(name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?)
}

/// A setup file that is newer than the running app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The version text as it appears in the file name.
    pub version: String,
    pub file_name: String,
}

/// The newest file name in `names` whose version is higher than `current`.
pub fn pick_newest<'a>(
    names: impl IntoIterator<Item = &'a str>,
    current: &Version,
) -> Option<Candidate> {
    names
        .into_iter()
        .filter_map(|n| version_of_setup_name(n).map(|v| (v, n)))
        .filter(|(v, _)| v > current)
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, n)| Candidate {
            version: n[PREFIX.len()..n.len() - SUFFIX.len()].to_owned(),
            file_name: n.to_owned(),
        })
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    helm_platform::fs::is_link_like(meta)
}

/// Check that `dir` is a real folder (not a link).
fn check_folder(dir: &Path) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err("The update folder must be an absolute path.".into());
    }
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|_| "The update folder does not exist.".to_owned())?;
    if !meta.is_dir() || is_link(&meta) {
        return Err("The update folder is not a plain folder.".into());
    }
    Ok(())
}

/// What a look in the folder found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The newest setup that may be offered.
    pub setup: Option<Candidate>,
    /// Why a newer one was passed over, when its signature is the reason.
    pub refused: Option<String>,
}

/// Look in `dir` for the newest setup file that passes the file checks.
pub fn scan(dir: &Path, current: &Version, keys: &[PublicKey]) -> Result<Found, String> {
    check_folder(dir)?;
    let mut names: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("Could not read the folder: {e}"))? {
        let Ok(entry) = entry else { continue };
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    let mut found = Found::default();
    // Try the candidates from the newest down, so one bad file does not hide an older good one.
    let mut remaining: Vec<&str> = names.iter().map(String::as_str).collect();
    while let Some(c) = pick_newest(remaining.iter().copied(), current) {
        match validate(dir, &c.file_name, current, keys) {
            Ok(_) => {
                found.setup = Some(c);
                break;
            }
            Err(Invalid::Signature(why)) if found.refused.is_none() => {
                found.refused = Some(not_offered(&c.version, &why));
            }
            Err(_) => {}
        }
        remaining.retain(|n| *n != c.file_name);
    }
    Ok(found)
}

fn not_offered(version: &str, why: &Refused) -> String {
    format!("Helm {version} is in the update folder but was left alone: {why}.")
}

/// Why a file in the folder is not a setup to offer.
#[derive(Debug)]
enum Invalid {
    File(&'static str),
    Signature(Refused),
}

/// Check one file: the name, that it is newer, that it sits directly in the folder, that it is a
/// plain file that starts like a Windows program, and that it carries a good signature for its
/// version. Returns its path and version.
fn validate(
    dir: &Path,
    file_name: &str,
    current: &Version,
    keys: &[PublicKey],
) -> Result<PathBuf, Invalid> {
    check_folder(dir).map_err(|_| Invalid::File("The update folder is not a plain folder."))?;
    let plain_name = Path::new(file_name)
        .file_name()
        .is_some_and(|n| n == std::ffi::OsStr::new(file_name));
    let newer = version_of_setup_name(file_name).is_some_and(|v| &v > current);
    if !plain_name || !newer {
        return Err(Invalid::File("That is not a newer Helm setup file."));
    }
    let path = dir.join(file_name);
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|_| Invalid::File("The setup file is no longer there."))?;
    if !meta.is_file() || is_link(&meta) {
        return Err(Invalid::File("The setup file is not a plain file."));
    }
    let unreadable = |_| Invalid::File("The setup file could not be read.");
    let mut file = File::open(&path).map_err(unreadable)?;
    let mut head = [0u8; 2];
    file.read_exact(&mut head).map_err(unreadable)?;
    if &head != b"MZ" {
        return Err(Invalid::File("The setup file is not a Windows program."));
    }
    helm_setupsig::carries_signature(&mut file, version_text(file_name), keys)
        .map_err(Invalid::Signature)?;
    Ok(path)
}

/// The version text in a setup's name, as it was signed.
fn version_text(file_name: &str) -> &str {
    &file_name[PREFIX.len()..file_name.len() - SUFFIX.len()]
}

/// A checked copy of a setup file, in a folder of its own. While this is held, nothing can write
/// to the copy or replace it.
#[derive(Debug)]
pub struct Staged {
    pub path: PathBuf,
    pub version: String,
    _held: File,
}

/// Why no checked copy was made.
#[derive(Debug)]
pub enum NotStaged {
    /// The setup is not one to start.
    Refused(String),
    /// It could not be copied, which says nothing about the setup.
    NotCopied(String),
}

/// Copy the candidate into a new folder under `into` and check the whole copy. The copy is what
/// the caller starts: the one in the update folder may be changed by others at any moment, and a
/// setup started there would also load what somebody put beside it.
pub fn stage(
    dir: &Path,
    candidate: &Candidate,
    current: &Version,
    keys: &[PublicKey],
    into: &Path,
) -> Result<Staged, NotStaged> {
    let failed = |e: &dyn std::fmt::Display| {
        NotStaged::NotCopied(format!(
            "The setup file could not be copied to this PC: {e}"
        ))
    };
    let refused = |why: Refused| match why {
        Refused::Unreadable(e) => failed(&e),
        why => NotStaged::Refused(not_offered(&candidate.version, &why)),
    };
    let from = validate(dir, &candidate.file_name, current, keys).map_err(|e| match e {
        Invalid::File(why) => NotStaged::Refused(why.to_owned()),
        Invalid::Signature(why) => refused(why),
    })?;
    let folder = into.join(uuid::Uuid::new_v4().to_string());
    helm_core::privfs::create_private_dir_all(&folder).map_err(|e| failed(&e))?;
    let path = folder.join(&candidate.file_name);
    let version = version_text(&candidate.file_name);
    // The bytes alone: no attributes and no second streams come along from the folder. And no
    // more of them than were signed, however long the file has become.
    let checked = (|| {
        let mut from = File::open(&from).map_err(|e| failed(&e))?;
        let size = helm_setupsig::carries_signature(&mut from, version, keys).map_err(refused)?;
        from.rewind().map_err(|e| failed(&e))?;
        let mut from = std::io::BufReader::with_capacity(1 << 20, from).take(size);
        File::create_new(&path)
            .and_then(|mut to| std::io::copy(&mut from, &mut to))
            .map_err(|e| failed(&e))?;
        let mut file = hold(&path).map_err(|e| failed(&e))?;
        helm_setupsig::verify(&mut file, version, keys).map_err(refused)?;
        Ok(file)
    })();
    match checked {
        Ok(held) => Ok(Staged {
            path,
            version: candidate.version.clone(),
            _held: held,
        }),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&folder);
            Err(e)
        }
    }
}

/// Open a file for reading in a way that lets others read and run it, and nobody write, rename or
/// delete it.
fn hold(path: &Path) -> std::io::Result<File> {
    let mut how = File::options();
    how.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        how.share_mode(FILE_SHARE_READ);
    }
    how.open(path)
}

/// Remove the copies earlier updates left. One that is still running stays for the next time.
pub fn sweep(into: &Path) {
    for entry in std::fs::read_dir(into).into_iter().flatten().flatten() {
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_setupsig::SigningKey;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn names_versions_and_the_newest_pick() {
        // (file names in the folder, running version, expected pick)
        let cases: &[(&[&str], &str, Option<&str>)] = &[
            (&[], "0.3.0", None),
            (&["Helm_0.3.0_x64-setup.exe"], "0.3.0", None), // same version: not an update
            (&["Helm_0.2.9_x64-setup.exe"], "0.3.0", None),
            (&["Helm_0.3.1_x64-setup.exe"], "0.3.0", Some("0.3.1")),
            (
                &[
                    "Helm_0.3.1_x64-setup.exe",
                    "Helm_0.10.0_x64-setup.exe",
                    "Helm_0.9.0_x64-setup.exe",
                ],
                "0.3.0",
                Some("0.10.0"), // numeric, not text, order
            ),
            (&["Helm_1.0.0-beta.2_x64-setup.exe"], "1.0.0", None), // a pre-release is older
            (&["Helm_1.0.0_x64-setup.exe"], "1.0.0-beta.2", Some("1.0.0")),
            (
                &[
                    "Helm_1.0.0-beta.10_x64-setup.exe",
                    "Helm_1.0.0-beta.9_x64-setup.exe",
                ],
                "0.9.0",
                Some("1.0.0-beta.10"),
            ),
            // Anything that is not exactly the installer's name is ignored.
            (
                &[
                    "Helm_0.4.0_x64-setup.exe.part",
                    "helm_0.4.0_x64-setup.exe",
                    "Helm_0.4_x64-setup.exe",
                ],
                "0.3.0",
                None,
            ),
            (
                &[
                    "Helm_0.4.0_x64_en-US.msi",
                    "Helm_x_x64-setup.exe",
                    "Helm__x64-setup.exe",
                    "notes.txt",
                ],
                "0.3.0",
                None,
            ),
            (
                &[
                    "Helm_0.4.0+build_x64-setup.exe",
                    "Helm_0.4.0-_x64-setup.exe",
                ],
                "0.3.0",
                None,
            ),
        ];
        for (names, current, want) in cases {
            let got = pick_newest(names.iter().copied(), &v(current)).map(|c| c.version);
            assert_eq!(got.as_deref(), *want, "{names:?} against {current}");
        }
    }

    #[test]
    fn the_folder_scan_and_the_checked_copy() {
        let key = SigningKey::from_seed(&[1; 32]).unwrap();
        let stranger = SigningKey::from_seed(&[2; 32]).unwrap();
        let keys = [key.public()];
        let dir = tempfile::tempdir().unwrap();
        let into = dir.path().join("staged");
        let folder = dir.path().join("share");
        std::fs::create_dir(&folder).unwrap();
        let cur = v("0.3.0");
        let name = |version: &str| format!("Helm_{version}_x64-setup.exe");
        let put = |version: &str, bytes: &[u8]| {
            let path = folder.join(name(version));
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let look = || scan(&folder, &cur, &keys).unwrap();
        // A newer-looking file that is not a program, a folder with a setup name, and a real one.
        key.sign(&put("0.9.0", b"not a program"), "0.9.0").unwrap();
        std::fs::create_dir(folder.join(name("0.8.0"))).unwrap();
        key.sign(&put("0.4.0", b"MZ pretend"), "0.4.0").unwrap();
        let good = Candidate {
            version: "0.4.0".into(),
            file_name: name("0.4.0"),
        };
        assert_eq!(
            look(),
            Found {
                setup: Some(good.clone()),
                refused: None
            }
        );
        // The install-time check refuses what the scan would not have offered.
        for bad in [
            name("0.9.0"),                    // not a program
            name("0.8.0"),                    // a folder
            name("0.2.0"),                    // missing and older
            format!("..\\{}", name("0.4.0")), // outside the folder
            format!("sub/{}", name("0.4.0")),
            "evil.exe".into(),
        ] {
            assert!(validate(&folder, &bad, &cur, &keys).is_err(), "{bad}");
        }
        // The running app caught up after the file was found: no longer an update.
        assert!(validate(&folder, &name("0.4.0"), &v("0.4.0"), &keys).is_err());

        // Newer ones with no signature, somebody else's, or a good one made for another version:
        // each is passed over with the reason, and the older good one is still offered.
        let signed = std::fs::read(folder.join(name("0.4.0"))).unwrap();
        for (why, made) in [
            ("not signed", b"MZ other".to_vec()),
            ("not valid", {
                let p = put("0.5.0", b"MZ other");
                stranger.sign(&p, "0.5.0").unwrap();
                std::fs::read(p).unwrap()
            }),
            ("not valid", signed.clone()),
        ] {
            put("0.5.0", &made);
            let found = look();
            assert_eq!(found.setup.as_ref(), Some(&good), "{why}");
            let refused = found.refused.unwrap();
            assert!(
                refused.contains("Helm 0.5.0") && refused.contains(why),
                "{refused}"
            );
        }
        std::fs::remove_file(folder.join(name("0.5.0"))).unwrap();

        // What starts is a private copy, alone in its folder, whatever stands beside the original.
        std::fs::write(folder.join("version.dll"), b"MZ planted").unwrap();
        let staged = stage(&folder, &good, &cur, &keys, &into).unwrap();
        assert!(staged.path.starts_with(&into));
        assert_eq!(std::fs::read(&staged.path).unwrap(), signed);
        let beside = std::fs::read_dir(staged.path.parent().unwrap()).unwrap();
        assert_eq!(beside.count(), 1);
        #[cfg(windows)]
        {
            assert!(File::options().write(true).open(&staged.path).is_err());
            assert!(std::fs::remove_file(&staged.path).is_err());
        }
        // The one in the folder changes after it was offered: same size, same signature.
        let mut swapped = signed.clone();
        swapped[5] ^= 1;
        put("0.4.0", &swapped);
        assert_eq!(
            look().setup.as_ref(),
            Some(&good),
            "the quick look cannot tell"
        );
        let e = stage(&folder, &good, &cur, &keys, &into).unwrap_err();
        assert!(
            matches!(&e, NotStaged::Refused(why) if why.contains("changed")),
            "{e:?}"
        );
        assert_eq!(
            std::fs::read_dir(&into).unwrap().count(),
            1,
            "the bad copy is gone"
        );
        drop(staged);
        sweep(&into);
        assert_eq!(std::fs::read_dir(&into).unwrap().count(), 0);

        // A missing or relative folder is an error, not "nothing found".
        assert!(scan(&dir.path().join("gone"), &cur, &keys).is_err());
        assert!(scan(Path::new("relative"), &cur, &keys).is_err());
    }
}
