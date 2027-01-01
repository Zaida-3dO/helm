//! The signature on a Helm setup file.
//!
//! An update folder is often a shared one, so being able to write there must not be enough to have
//! a program run on every PC that looks in it. A setup therefore carries a signature, and Helm
//! offers and starts only one that verifies against a public key built into it ([`built_in`]).
//!
//! The signature is a fixed-size trailer at the end of the setup itself, so there is no second
//! file to lose. An NSIS setup allows data after its own, which is where a code-signing
//! certificate goes too.
//!
//! | bytes | what |
//! |---|---|
//! | 16 | [`MAGIC`] |
//! | 8 | length of the setup without the trailer, little endian |
//! | 32 | SHA-256 of those bytes |
//! | 64 | Ed25519 signature over [`signed_words`]: the version, the length and the hash |
//!
//! The version is part of what is signed, so an old setup renamed to look newer does not verify.

use ring::signature::{Ed25519KeyPair, UnparsedPublicKey, ED25519};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 16] = b"HELM-SETUP-SIG-1";
const TRAILER: usize = 16 + 8 + 32 + 64;
const DOMAIN: &[u8] = b"helm-setup-v1\0";

/// A public key a setup may be signed with.
pub type PublicKey = [u8; 32];

/// Why a setup file is not accepted.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// It carries no signature.
    Unsigned,
    /// It carries one that none of the keys made for a setup of this version and size.
    NotOurs,
    /// The signature is good, but the file is not the one that was signed.
    Changed,
    Unreadable(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Unsigned => f.write_str("it is not signed"),
            Refused::NotOurs => f.write_str("its signature is not valid"),
            Refused::Changed => f.write_str("it was changed or cut short after it was signed"),
            Refused::Unreadable(e) => write!(f, "it could not be read: {e}"),
        }
    }
}

impl From<io::Error> for Refused {
    fn from(e: io::Error) -> Self {
        Refused::Unreadable(e.to_string())
    }
}

/// The public keys built into this Helm. A list, so a new key can be built in a release before
/// the first setup signed with it.
pub fn built_in() -> Vec<PublicKey> {
    parse_keys(include_str!("../keys.txt"))
}

fn parse_keys(text: &str) -> Vec<PublicKey> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| hex::decode(l).ok()?.try_into().ok())
        .collect()
}

fn signed_words(version: &str, len: u64, hash: &[u8]) -> Vec<u8> {
    let mut m = DOMAIN.to_vec();
    m.extend((version.len() as u64).to_le_bytes());
    m.extend(version.as_bytes());
    m.extend(len.to_le_bytes());
    m.extend(hash);
    m
}

/// The trailer's length and hash, when the file ends in one.
struct Trailer {
    len: u64,
    hash: [u8; 32],
    signature: [u8; 64],
}

fn read_trailer(file: &mut File) -> Result<Option<Trailer>, Refused> {
    let size = file.metadata()?.len();
    let Some(body) = size.checked_sub(TRAILER as u64) else {
        return Ok(None);
    };
    let mut t = [0u8; TRAILER];
    file.seek(SeekFrom::Start(body))?;
    file.read_exact(&mut t)?;
    if &t[..16] != MAGIC {
        return Ok(None);
    }
    let len = u64::from_le_bytes(t[16..24].try_into().expect("8 bytes"));
    if len != body {
        return Ok(None);
    }
    Ok(Some(Trailer {
        len,
        hash: t[24..56].try_into().expect("32 bytes"),
        signature: t[56..].try_into().expect("64 bytes"),
    }))
}

fn hash_of(file: &mut File, len: u64) -> io::Result<[u8; 32]> {
    file.seek(SeekFrom::Start(0))?;
    let mut h = Sha256::new();
    let mut left = file.take(len);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match left.read(&mut buf)? {
            0 => return Ok(h.finalize().into()),
            n => h.update(&buf[..n]),
        }
    }
}

fn check_signature(file: &mut File, version: &str, keys: &[PublicKey]) -> Result<Trailer, Refused> {
    let t = read_trailer(file)?.ok_or(Refused::Unsigned)?;
    let words = signed_words(version, t.len, &t.hash);
    keys.iter()
        .any(|k| {
            UnparsedPublicKey::new(&ED25519, k)
                .verify(&words, &t.signature)
                .is_ok()
        })
        .then_some(t)
        .ok_or(Refused::NotOurs)
}

/// Whether `file` carries a good signature for `version`, and the whole file's size when it does
/// (the size is part of what was signed). It reads only the trailer, so it is quick on a network
/// share, and it does not prove the rest of the file: [`verify`] does that.
pub fn carries_signature(
    file: &mut File,
    version: &str,
    keys: &[PublicKey],
) -> Result<u64, Refused> {
    check_signature(file, version, keys).map(|t| t.len + TRAILER as u64)
}

/// Whether `file` is, byte for byte, the setup that was signed as `version`.
pub fn verify(file: &mut File, version: &str, keys: &[PublicKey]) -> Result<(), Refused> {
    let t = check_signature(file, version, keys)?;
    if hash_of(file, t.len)? != t.hash {
        return Err(Refused::Changed);
    }
    Ok(())
}

/// A private key, made from its 32-byte seed.
pub struct SigningKey(Ed25519KeyPair);

impl SigningKey {
    pub fn from_seed(seed: &[u8; 32]) -> Option<Self> {
        Ed25519KeyPair::from_seed_unchecked(seed).ok().map(Self)
    }

    pub fn public(&self) -> PublicKey {
        use ring::signature::KeyPair;
        let public = self.0.public_key().as_ref();
        public
            .try_into()
            .expect("an Ed25519 public key is 32 bytes")
    }

    /// Sign the setup at `path` as `version`, in place. A signature it already has is replaced.
    pub fn sign(&self, path: &Path, version: &str) -> Result<(), Refused> {
        let mut file = File::options().read(true).write(true).open(path)?;
        let len = match read_trailer(&mut file)? {
            Some(t) => t.len,
            None => file.metadata()?.len(),
        };
        let hash = hash_of(&mut file, len)?;
        let signature = self.0.sign(&signed_words(version, len, &hash));
        file.set_len(len)?;
        file.seek(SeekFrom::End(0))?;
        let mut t = MAGIC.to_vec();
        t.extend(len.to_le_bytes());
        t.extend(hash);
        t.extend(signature.as_ref());
        file.write_all(&t)?;
        file.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_file_that_was_signed_as_that_version_verifies() {
        let key = SigningKey::from_seed(&[7; 32]).unwrap();
        let other = SigningKey::from_seed(&[8; 32]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup.exe");
        let body = b"MZ the setup".repeat(200_000);
        std::fs::write(&path, &body).unwrap();
        let check = |bytes: &[u8], version: &str, keys: &[PublicKey]| {
            let p = dir.path().join("checked.exe");
            std::fs::write(&p, bytes).unwrap();
            let mut f = File::open(&p).unwrap();
            (
                carries_signature(&mut f, version, keys).map(|_| ()),
                verify(&mut f, version, keys),
            )
        };
        let ours = [other.public(), key.public()];
        let (no, bad) = (|| Err(Refused::Unsigned), || Err(Refused::NotOurs));
        assert_eq!(check(&body, "1.2.3", &ours), (no(), no()));
        assert_eq!(check(b"MZ", "1.2.3", &ours), (no(), no()));

        key.sign(&path, "1.2.3").unwrap();
        let signed = std::fs::read(&path).unwrap();
        assert_eq!(signed[..body.len()], body);
        assert_eq!(check(&signed, "1.2.3", &ours), (Ok(()), Ok(())));
        // Another version's name, somebody else's key, and no key at all.
        assert_eq!(check(&signed, "1.2.4", &ours), (bad(), bad()));
        assert_eq!(check(&signed, "1.2.3", &[other.public()]), (bad(), bad()));
        assert_eq!(check(&signed, "1.2.3", &[]), (bad(), bad()));

        // One byte of the program changed: the trailer still looks right, the file does not.
        let mut changed = signed.clone();
        changed[1000] ^= 1;
        assert_eq!(
            check(&changed, "1.2.3", &ours),
            (Ok(()), Err(Refused::Changed))
        );
        // The hash made to fit the changed program is not what was signed.
        let at = body.len() + 24;
        let fits: [u8; 32] = Sha256::digest(&changed[..body.len()]).into();
        changed[at..at + 32].copy_from_slice(&fits);
        assert_eq!(check(&changed, "1.2.3", &ours), (bad(), bad()));
        // Cut short, added to, and the signature moved onto another program.
        assert_eq!(check(&signed[..signed.len() - 1], "1.2.3", &ours).1, no());
        assert_eq!(check(&signed[1..], "1.2.3", &ours).1, no());
        let mut longer = signed.clone();
        longer.extend(b"more");
        assert_eq!(check(&longer, "1.2.3", &ours).1, no());
        let mut moved = b"MZ another".to_vec();
        moved.extend(&signed[body.len()..]);
        assert_eq!(check(&moved, "1.2.3", &ours).1, no());

        // Signing again replaces the signature rather than signing it too.
        other.sign(&path, "1.2.4").unwrap();
        let again = std::fs::read(&path).unwrap();
        assert_eq!(again.len(), signed.len());
        assert_eq!(check(&again, "1.2.4", &ours).1, Ok(()));
    }

    #[test]
    fn the_built_in_keys_are_all_read() {
        let lines = include_str!("../keys.txt")
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .count();
        assert!(lines > 0, "a Helm with no key could never be updated");
        assert_eq!(built_in().len(), lines);
    }
}
