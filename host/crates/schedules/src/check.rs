//! The check program of a schedule's end condition.
//!
//! The command is a program and its arguments, split on spaces (double quotes keep a part
//! together). It is started directly, never through a shell, and it must be a real program, not a
//! `.cmd` or `.bat` shim. It gets no window, no input and its output is dropped. The sign-in and
//! model-key variables Helm hands its own processes are removed from its environment, as for every
//! other program Helm starts for a chat. It runs in the folder of the chat or project the schedule
//! belongs to (the home folder when that is gone), so a relative path in the command means a file
//! there. Exit code 0 means the condition is met; any other code
//! means it is not. A program that cannot be started, or that is still running after
//! [`TIMEOUT`], is a failure to check and says nothing about the condition.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long a check may run before it is stopped.
pub const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_COMMAND: usize = 500;

/// Never handed to a check program.
const STRIPPED_ENV: [&str; 7] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDECODE",
    "HELM_CLAUDE_TOKEN",
    "HELM_LOCAL_MODEL_KEY",
];

/// What one check said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Exit code 0: the condition is met.
    Met,
    /// Any other exit code: keep going.
    NotMet,
    /// The program could not be started or did not finish in time; the words say why.
    Failed(String),
}

/// The program and arguments of a command line, or why it is not one.
pub fn split(command: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in command.trim().chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    parts.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quoted {
        return Err("A quote in the check program is not closed.".into());
    }
    if any {
        parts.push(cur);
    }
    if parts.is_empty() {
        return Err("The check program is empty.".into());
    }
    Ok(parts)
}

/// The refusal text for a command that cannot be saved, or `None`.
pub fn problem(command: &str) -> Option<String> {
    if command.len() > MAX_COMMAND || command.chars().any(char::is_control) {
        return Some("The check program must be one line of 500 characters at most.".into());
    }
    let parts = match split(command) {
        Ok(p) => p,
        Err(e) => return Some(e),
    };
    let lower = parts[0].to_ascii_lowercase();
    if [".cmd", ".bat", ".ps1"].iter().any(|e| lower.ends_with(e)) {
        return Some(
            "The check must be a real program (an .exe), not a .cmd, .bat or .ps1 script. Start the script through its interpreter, such as node or python.".into(),
        );
    }
    None
}

/// Where a check runs: `folder` while it is still a folder, else the home folder.
pub fn working_dir(folder: Option<&str>) -> Option<PathBuf> {
    folder
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
        })
}

/// The process to start for a split command line: no window, no input, no output, no secrets, in
/// the working folder of [`working_dir`].
pub(crate) fn command_for(parts: &[String], folder: Option<&str>) -> Command {
    let mut cmd = Command::new(&parts[0]);
    if let Some(dir) = working_dir(folder) {
        cmd.current_dir(dir);
    }
    cmd.args(&parts[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for k in STRIPPED_ENV {
        cmd.env_remove(k);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run the check in `folder` (see [`working_dir`]) and say what it found.
pub fn run(command: &str, folder: Option<&str>, timeout: Duration) -> Outcome {
    let parts = match split(command) {
        Ok(p) => p,
        Err(e) => return Outcome::Failed(e),
    };
    let mut child = match command_for(&parts, folder).spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Failed(format!("The check program could not be started: {e}.")),
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Outcome::Met
                } else {
                    Outcome::NotMet
                }
            }
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Outcome::Failed(format!(
                    "The check program did not finish within {} seconds.",
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => return Outcome::Failed(format!("The check program could not be read: {e}.")),
        }
    }
}
