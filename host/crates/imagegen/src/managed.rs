//! A ComfyUI Helm starts itself, and stopping that one again.
//!
//! When Settings > Image generation names ComfyUI's program, a picture chat whose message finds
//! ComfyUI not answering starts it, the same way a llama.cpp server is started for a local chat:
//! the program from its full path, with the words the settings give, in its own folder, with a
//! console that is never shown and in a process group of its own. The process is identified right
//! after the start (its program path and creation time) and recorded in the local model servers'
//! table of started processes, under the id `image`, which no local server may take.
//!
//! A stop ends **only** that recorded process, and only while its program path and creation time
//! still match, so a process id the system has since handed to another program is never touched.
//! Nothing is ever ended by its program name, and a ComfyUI the user started themselves (no
//! record) is never stopped. Helm stops it when a chat from an automatic source (Telegram, the
//! speakers, voice, a schedule) needs the graphics card for a text model, after the picture being
//! made has finished.

use crate::comfy::Comfy;
use crate::picture::{answers, STOPPED};
use crate::settings::Settings;
use crate::ImageGen;
use helm_localmodels::launched::{self, Ended, Launched};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The record's key in the started-processes table: the id no local server may take.
pub const LAUNCH_KEY: &str = "image";
/// How long a started ComfyUI may take to answer (it loads its custom nodes first).
const START_WAIT: Duration = Duration::from_secs(180);
const START_POLL: Duration = Duration::from_millis(500);

/// Start the program and identify the process. The child is kept so an early exit can be seen.
fn launch(s: &Settings) -> Result<(std::process::Child, Option<Launched>), String> {
    let program = std::path::Path::new(&s.program);
    if !program.is_file() {
        return Err(format!("its program {} is not there", program.display()));
    }
    let args = helm_localmodels::llama::split_args(&s.args)?;
    let folder = program
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let mut cmd = std::process::Command::new(program);
    cmd.args(&args)
        .current_dir(&folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A console program: give it a console that is never shown, in a group of its own so
        // Helm's own console signals never reach it.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("its program could not be started: {e}"))?;
    let rec = launched::identify(child.id());
    Ok((child, rec))
}

/// Whether the recorded process is still the one Helm started: the same id, program and creation
/// time (an id the system has since handed to another program does not count).
fn still_running(rec: &Launched) -> bool {
    launched::identify(rec.pid).is_some_and(|now| {
        now.created == rec.created && launched::same_program(&now.program, &rec.program)
    })
}

impl ImageGen {
    /// ComfyUI does not answer: start it when the settings name its program, and wait until it
    /// answers. An `Err` is the sentence the chat shows.
    pub(crate) fn start_comfy(
        &self,
        s: &Settings,
        comfy: &Comfy,
        stop: &AtomicBool,
        note: &dyn Fn(&str),
    ) -> Result<(), String> {
        if self.off {
            return Err(format!(
                "ComfyUI does not answer at {}: local servers are switched off for this run.",
                s.base_url
            ));
        }
        if s.program.is_empty() {
            return Err(format!(
                "ComfyUI does not answer at {}. Start ComfyUI, or set its program in Settings > Image generation so Helm can start it, then send the message again.",
                s.base_url
            ));
        }
        // A ComfyUI Helm started earlier may still be loading (a Stop during its start wait leaves
        // it running). Wait for that one rather than start a second, which would find its port
        // taken, exit, and overwrite the record of the first so it could never be stopped.
        let mut earlier = self
            .db
            .snapshot(|tx| launched::get(tx, LAUNCH_KEY))
            .ok()
            .flatten()
            .filter(still_running);
        // The process this start waits on, when Helm starts a new one: the child (so an early exit
        // is seen) and its identity, recorded once it has outlived the first poll.
        let mut started: Option<(std::process::Child, Option<Launched>)> = None;
        if earlier.is_some() {
            note("Waiting for ComfyUI to start…");
        } else {
            note("Starting ComfyUI…");
            started = Some(launch(s).map_err(|e| format!("ComfyUI could not be started: {e}."))?);
        }
        let mut recorded = false;
        let until = Instant::now() + START_WAIT;
        loop {
            std::thread::sleep(START_POLL);
            if answers(comfy, self.limits.reach) {
                if let (Some((_, Some(rec))), false) = (&started, recorded) {
                    self.record(rec);
                }
                return Ok(());
            }
            if let Some((child, rec)) = started.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    // Gone before it answered: its record (if it got one) goes too.
                    if recorded {
                        if let Err(e) = self.db.write(|tx| launched::forget(tx, LAUNCH_KEY)) {
                            log::warn!("image generation: could not remove ComfyUI's record: {e}");
                        }
                    }
                    let how = match status.code() {
                        Some(c) => format!("exited with code {c}"),
                        None => "did not finish normally".to_owned(),
                    };
                    return Err(format!(
                        "ComfyUI could not be started: its program {how}. Check the program and its start-up words in Settings > Image generation."
                    ));
                }
                if !recorded {
                    match rec {
                        Some(rec) => self.record(rec),
                        None => log::warn!(
                            "image generation: ComfyUI's process could not be identified"
                        ),
                    }
                    recorded = true;
                }
            } else if earlier.as_ref().is_some_and(|rec| !still_running(rec)) {
                // The earlier one ended before it answered: forget it and start a fresh one.
                earlier = None;
                if let Err(e) = self.db.write(|tx| launched::forget(tx, LAUNCH_KEY)) {
                    log::warn!("image generation: could not remove ComfyUI's record: {e}");
                }
                note("Starting ComfyUI…");
                started =
                    Some(launch(s).map_err(|e| format!("ComfyUI could not be started: {e}."))?);
            }
            // A stop here leaves the started ComfyUI running: it is recorded, and the next
            // picture waits for it rather than starting another.
            if stop.load(Ordering::SeqCst) {
                return Err(STOPPED.to_owned());
            }
            if Instant::now() >= until {
                return Err(format!(
                    "ComfyUI was started but did not answer at {} within {} seconds.",
                    s.base_url,
                    START_WAIT.as_secs()
                ));
            }
        }
    }

    /// Keep the identity of the ComfyUI Helm started, so only that process is ever stopped.
    fn record(&self, rec: &Launched) {
        if let Err(e) = self.db.write(|tx| launched::record(tx, LAUNCH_KEY, rec)) {
            log::warn!("image generation: could not record ComfyUI's process: {e}");
        }
    }

    /// Stop the ComfyUI Helm started, if it did, once the picture being made (if any) is done.
    /// Off the calling thread. A ComfyUI the user started has no record and is never touched.
    pub fn stop_started_comfy(self: &Arc<Self>) {
        let has_record = self
            .db
            .snapshot(|tx| launched::get(tx, LAUNCH_KEY))
            .ok()
            .flatten()
            .is_some();
        if !has_record || self.off {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            // After the current picture: the lock is free only between pictures.
            let _one = me.one.lock().unwrap_or_else(|p| p.into_inner());
            let Some(rec) = me
                .db
                .snapshot(|tx| launched::get(tx, LAUNCH_KEY))
                .ok()
                .flatten()
            else {
                return;
            };
            match launched::stop_verified(&rec, launched::STOP_WAIT) {
                Ok(how) => {
                    if how == Ended::Stopped {
                        log::info!("image generation: stopped the ComfyUI Helm started");
                    }
                    if let Err(e) = me.db.write(|tx| launched::forget(tx, LAUNCH_KEY)) {
                        log::warn!("image generation: could not remove ComfyUI's record: {e}");
                    }
                }
                Err(e) => log::warn!("image generation: could not stop ComfyUI: {e}"),
            }
        });
    }
}
