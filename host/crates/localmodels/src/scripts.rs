//! The scripts a model may have: one run before Helm checks memory for a model that has to be
//! loaded, one when the last chat working on it finishes a turn.
//!
//! A script is a few lines of the platform's own shell (PowerShell on Windows, `sh` elsewhere),
//! typed in Settings > Local models. Helm runs it with no window, a time limit and the model's
//! name in `HELM_LOCAL_MODEL`, its server's id in `HELM_LOCAL_SERVER`, the server's address in
//! `HELM_LOCAL_SERVER_URL`, the phase (`before` or `after`) in `HELM_LOCAL_PHASE` and the chat
//! that caused the run in `HELM_LOCAL_CHAT`; the environment it starts from has Helm's own
//! secrets taken out. It never gets a server's key.
//!
//! A script can only help: when it fails or runs out of time, the chat carries on and Helm's own
//! memory check does what it always does. Running a program is why a chat only stages a change
//! to a script, for the user to approve; the Settings page edits one directly.

use crate::task::wait_or_kill;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long one script may run before it is stopped.
pub const TIMEOUT: Duration = Duration::from_secs(90);

/// Variables Helm holds secrets in; a script's environment never has them.
const SECRETS: [&str; 5] = [
    "HELM_CLAUDE_TOKEN",
    "HELM_LOCAL_MODEL_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

/// Runs a script. `Err` is a sentence for the user: what went wrong, without the script's text.
pub trait ScriptRunner: Send + Sync {
    fn run(&self, script: &str, env: &[(&str, String)], limit: Duration) -> Result<(), String>;
}

/// The real thing.
pub struct Shell;

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(A[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The program and arguments that run `script`: Windows PowerShell by its full path with the
/// script passed encoded (no quoting for a shell to get wrong), or `sh -c` elsewhere.
pub fn command_for(script: &str) -> (std::path::PathBuf, Vec<String>) {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let program = std::path::PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let args = [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
        ]
        .map(str::to_owned)
        .into_iter()
        .chain([base64(&utf16)])
        .collect();
        (program, args)
    } else {
        ("/bin/sh".into(), vec!["-c".into(), script.to_owned()])
    }
}

impl ScriptRunner for Shell {
    fn run(&self, script: &str, env: &[(&str, String)], limit: Duration) -> Result<(), String> {
        let (program, args) = command_for(script);
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for k in SECRETS {
            cmd.env_remove(k);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("it could not be started: {e}"))?;
        // What the script said on its error line, kept short: it explains a failure.
        let said = child.stderr.take().map(|mut e| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = e.by_ref().take(4_000).read_to_end(&mut buf);
                String::from_utf8_lossy(&buf).into_owned()
            })
        });
        let status = wait_or_kill(child, limit)?;
        let said = said.and_then(|h| h.join().ok()).unwrap_or_default();
        if status.success() {
            return Ok(());
        }
        let last = said
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or_default();
        let code = status
            .code()
            .map_or_else(|| "it was ended".to_owned(), |c| format!("exit code {c}"));
        Err(if last.is_empty() {
            code
        } else {
            format!("{code}: {}", last.chars().take(200).collect::<String>())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet() {
        for (raw, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(raw.as_bytes()), want, "{raw}");
        }
    }

    /// The real shell, with scripts that mean the same in PowerShell and in `sh`.
    #[test]
    fn a_script_succeeds_fails_with_its_words_or_times_out() {
        let env = [("HELM_LOCAL_MODEL", "tiny:1b".to_owned())];
        let run = |script: &str, secs: u64| Shell.run(script, &env, Duration::from_secs(secs));
        assert_eq!(run("exit 0", 30), Ok(()));
        let why = run("exit 3", 30).unwrap_err();
        assert!(why.contains("exit code 3"), "{why}");
        let why = run("sleep 20", 1).unwrap_err();
        assert!(why.contains("did not finish within 1 second"), "{why}");
        // The environment carries the model, and Helm's secrets are not in it.
        std::env::set_var("HELM_CLAUDE_TOKEN", "not-a-real-token");
        let check = if cfg!(windows) {
            "if ($env:HELM_LOCAL_MODEL -ne 'tiny:1b') { exit 4 }; if ($env:HELM_CLAUDE_TOKEN) { exit 5 }"
        } else {
            "[ \"$HELM_LOCAL_MODEL\" = tiny:1b ] || exit 4; [ -z \"$HELM_CLAUDE_TOKEN\" ] || exit 5"
        };
        assert_eq!(run(check, 30), Ok(()));
    }
}
