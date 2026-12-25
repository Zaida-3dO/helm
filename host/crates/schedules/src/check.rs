//! The programs a schedule runs, and the check program of its end condition.
//!
//! The command is a program and its arguments, split on spaces (double quotes keep a part
//! together). It is started directly, never through a shell, and it must be a real program, not a
//! `.cmd` or `.bat` shim. It gets no window and no input. The sign-in and model-key variables Helm
//! hands its own processes are removed from its environment, as for every other program Helm starts
//! for a chat. It runs in the folder of the chat or project the schedule belongs to (the home
//! folder when that is gone), so a relative path in the command means a file there.
//!
//! For an end condition the output is dropped and the exit code decides: 0 means the condition is
//! met, any other code that it is not. A program that cannot be started, or that is still running
//! after [`TIMEOUT`], is a failure to check and says nothing about the condition. What a schedule's
//! own program says is read in [`crate::script`].

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a check may run before it is stopped.
pub const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_COMMAND: usize = 500;

/// Never handed to a program.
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
        return Err("A quote in the program is not closed.".into());
    }
    if any {
        parts.push(cur);
    }
    if parts.is_empty() {
        return Err("The program is empty.".into());
    }
    Ok(parts)
}

/// The refusal text for a command that cannot be saved, or `None`.
pub fn problem(command: &str) -> Option<String> {
    if command.len() > MAX_COMMAND || command.chars().any(char::is_control) {
        return Some("The program must be one line of 500 characters at most.".into());
    }
    let parts = match split(command) {
        Ok(p) => p,
        Err(e) => return Some(e),
    };
    let lower = parts[0].to_ascii_lowercase();
    if [".cmd", ".bat", ".ps1"].iter().any(|e| lower.ends_with(e)) {
        return Some(
            "It must be a real program (an .exe), not a .cmd, .bat or .ps1 script. Start the script through its interpreter, such as node or python.".into(),
        );
    }
    None
}

/// Where a program runs: `folder` while it is still a folder, else the home folder.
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
    match start(command, folder, None).and_then(|mut child| wait(&mut child, timeout)) {
        Ok(status) if status.success() => Outcome::Met,
        Ok(_) => Outcome::NotMet,
        Err(why) => Outcome::Failed(why),
    }
}

/// How much of a program's output is kept, from its end, in bytes.
const KEEP_OUTPUT: usize = 6000;
/// How long to wait for the last of the output once the program has ended: something it started
/// and left running can hold its output open for as long as it likes.
const LAST_OUTPUT: Duration = Duration::from_secs(2);

/// The end of what a program printed, both streams together as they came.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    cut: bool,
}

impl Tail {
    fn push(&mut self, more: &[u8]) {
        self.bytes.extend_from_slice(more);
        if self.bytes.len() > KEEP_OUTPUT {
            self.bytes.drain(..self.bytes.len() - KEEP_OUTPUT);
            self.cut = true;
        }
    }

    fn text(&self) -> String {
        let text: String = String::from_utf8_lossy(&self.bytes)
            .trim_start_matches(char::REPLACEMENT_CHARACTER)
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        let text = text.trim();
        if self.cut {
            format!("(earlier output left out)\n{text}")
        } else {
            text.to_owned()
        }
    }
}

/// Run a program to its end and give its exit status and the end of what it printed, or why there
/// is neither.
pub(crate) fn run_reading(
    command: &str,
    folder: Option<&str>,
    timeout: Duration,
) -> Result<(ExitStatus, String), String> {
    let tail = Arc::new(Mutex::new(Tail::default()));
    let (open, closed) = mpsc::channel::<()>();
    let mut child = start(command, folder, Some((tail.clone(), open)))?;
    let status = wait(&mut child, timeout)?;
    // Every reader holds a sender, so this ends when the last one is done.
    let _ = closed.recv_timeout(LAST_OUTPUT);
    let text = tail.lock().unwrap_or_else(|e| e.into_inner()).text();
    Ok((status, text))
}

/// Start a program, reading what it prints into the tail when there is one.
fn start(
    command: &str,
    folder: Option<&str>,
    read: Option<(Arc<Mutex<Tail>>, mpsc::Sender<()>)>,
) -> Result<std::process::Child, String> {
    let mut cmd = command_for(&split(command)?, folder);
    if read.is_some() {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("The program could not be started: {e}."))?;
    if let Some((tail, open)) = read {
        let streams: [Option<Box<dyn Read + Send>>; 2] = [
            child.stdout.take().map(|s| Box::new(s) as _),
            child.stderr.take().map(|s| Box::new(s) as _),
        ];
        for mut stream in streams.into_iter().flatten() {
            let (tail, open) = (tail.clone(), open.clone());
            std::thread::spawn(move || {
                let _open = open;
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = stream.read(&mut buf) {
                    tail.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(&buf[..n]);
                }
            });
        }
    }
    Ok(child)
}

/// Wait for a program to end; one still running after `timeout` is stopped.
fn wait(child: &mut std::process::Child, timeout: Duration) -> Result<ExitStatus, String> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                let secs = timeout.as_secs();
                let limit = match secs / 60 {
                    0 => format!("{secs} seconds"),
                    m => format!("{m} minutes"),
                };
                return Err(format!("The program did not finish within {limit}."));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => return Err(format!("The program could not be read: {e}.")),
        }
    }
}
