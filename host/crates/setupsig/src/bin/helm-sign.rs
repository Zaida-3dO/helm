//! `helm-sign`: sign the setup files this PC builds.
//!
//! - `new-key` makes this PC's signing key and prints its public half, for `keys.txt`. It refuses
//!   when there is one already: a new key locks out every Helm that knows only the old one.
//! - `sign <setup.exe>...` signs each file as the version in its name.
//! - `sign-built` signs the setup the installer build just wrote: this program's own version,
//!   from the build folder this program is in. A PC that has no key is told so, and it is not an
//!   error.
//! - `check <setup.exe>...` says whether a Helm built from this source would accept each file.
//!
//! The private key is kept in the system's credential store, for this user only, and is never
//! printed or written to a file.

use helm_platform::keychain::{Keychain, NativeKeychain};
use helm_setupsig::{built_in, verify, SigningKey};
use ring::rand::{SecureRandom, SystemRandom};
use std::path::Path;
use std::process::ExitCode;

const SERVICE: &str = "Helm setup signing key";
const ACCOUNT: &str = "default";

fn store() -> NativeKeychain {
    NativeKeychain::with_service(SERVICE)
}

fn saved_key() -> Result<Option<SigningKey>, String> {
    match store().get_key(ACCOUNT).map_err(|e| e.to_string())? {
        None => Ok(None),
        Some(seed) => SigningKey::from_seed(&seed)
            .map(Some)
            .ok_or_else(|| "The saved signing key is damaged.".into()),
    }
}

fn new_key() -> Result<(), String> {
    if let Some(key) = saved_key()? {
        return Err(format!(
            "This PC already has a signing key. Its public half is {}",
            hex::encode(key.public())
        ));
    }
    let mut seed = [0u8; 32];
    SystemRandom::new()
        .fill(&mut seed)
        .map_err(|_| "No random numbers from the system.".to_owned())?;
    store().set_key(ACCOUNT, &seed).map_err(|e| e.to_string())?;
    let key = saved_key()?.ok_or("The key was not kept by the credential store.")?;
    println!("{}", hex::encode(key.public()));
    Ok(())
}

/// The version in a setup's name: `Helm_<version>_x64-setup.exe`.
fn version_of(path: &Path) -> Result<&str, String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("Helm_")?.strip_suffix("_x64-setup.exe"))
        .ok_or_else(|| format!("{}: not a Helm setup file's name", path.display()))
}

fn check(file: &str) -> Result<(), String> {
    let path = Path::new(file);
    let version = version_of(path)?;
    let mut f = std::fs::File::open(path).map_err(|e| format!("{file}: {e}"))?;
    verify(&mut f, version, &built_in()).map_err(|e| format!("{file}: {e}"))?;
    println!("{file}: signed, version {version}");
    Ok(())
}

const NO_KEY: &str = "This PC has no signing key, so the setup is NOT signed and no Helm will \
                      take it as an update. It can still be opened by hand.";

fn sign_built() -> Result<(), String> {
    if saved_key()?.is_none() {
        eprintln!("helm-sign: {NO_KEY}");
        return Ok(());
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = format!("Helm_{}_x64-setup.exe", env!("CARGO_PKG_VERSION"));
    let setup = me.with_file_name("bundle").join("nsis").join(name);
    sign(&[setup.to_string_lossy().into_owned()])
}

fn sign(files: &[String]) -> Result<(), String> {
    let key = saved_key()?.ok_or(NO_KEY)?;
    if !built_in().contains(&key.public()) {
        return Err(
            "This PC's signing key is not in keys.txt, so Helm would refuse the \
                    setup. Add its public half there and build again."
                .into(),
        );
    }
    for file in files {
        let path = Path::new(file);
        key.sign(path, version_of(path)?)
            .map_err(|e| format!("{file}: {e}"))?;
        check(file)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.split_first() {
        Some((c, [])) if c == "new-key" => new_key(),
        Some((c, [])) if c == "sign-built" => sign_built(),
        Some((c, files)) if c == "sign" && !files.is_empty() => sign(files),
        Some((c, files)) if c == "check" && !files.is_empty() => {
            files.iter().try_for_each(|f| check(f))
        }
        _ => Err(
            "usage: helm-sign new-key | sign <setup.exe>... | sign-built | check <setup.exe>..."
                .into(),
        ),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("helm-sign: {e}");
            ExitCode::FAILURE
        }
    }
}
