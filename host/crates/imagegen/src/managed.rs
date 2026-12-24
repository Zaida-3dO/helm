//! A ComfyUI Helm starts itself, and stopping that one again.
//!
//! When Settings > Image generation names ComfyUI's program, a picture chat whose message finds
//! ComfyUI not answering starts it, the same way a llama.cpp server is started for a local chat:
//! the program from its full path, with the words the settings give, in its own folder, with a
//! console that is never shown and in a process group of its own. On Windows the process is put
//! into a Job Object of its own straight after the start, so the whole tree it starts (a venv
//! launcher's real interpreter, for example) is held with it and nothing else is; the job ends
//! that tree when Helm closes, so a ComfyUI Helm started never outlives it there. The process is
//! identified right after the start (its program path and creation time) and recorded in the local
//! model servers' table of started processes, under the id `image`, which no local server may take.
//!
//! A stop ends **only** the tree of that recorded process, and only while its program path and
//! creation time still match, so a process id the system has since handed to another program is
//! never touched, and nothing outside the tree is ended. The recorded process is ended first,
//! through the checked single end; then the job ends every process left in it. Nothing is ever
//! ended by its program name, and a ComfyUI the user started themselves (no record) is never
//! stopped. Helm stops it when a chat from an automatic source (Telegram, the speakers, voice, a
//! schedule, another chat) needs the graphics card for a text model, once the picture chats have
//! made every picture they have waiting.

use crate::comfy::Comfy;
use crate::picture::{answers, STOPPED};
use crate::settings::Settings;
use crate::ImageGen;
use helm_localmodels::launched::{self, Ended, Launched, Tree};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The record's key in the started-processes table: the id no local server may take.
pub const LAUNCH_KEY: &str = "image";
/// How long a started ComfyUI may take to answer (it loads its custom nodes first).
const START_WAIT: Duration = Duration::from_secs(180);
const START_POLL: Duration = Duration::from_millis(500);

/// Start the program in a tree of its own and identify the process. The child is kept so an
/// early exit can be seen; on Windows the process is put into a Job Object of its own straight
/// after the start, so a stop ends the whole tree it started (a venv launcher's real interpreter,
/// for example) and never anything else.
fn launch(s: &Settings) -> Result<(std::process::Child, Option<Launched>, Option<Tree>), String> {
    let program = std::path::Path::new(&s.program);
    if !program.is_file() {
        return Err(format!("its program {} is not there", program.display()));
    }
    let args = helm_localmodels::llama::split_args(&s.args)?;
    let folder = program
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(windows)]
    let mut cmd = Tree::command(program);
    #[cfg(not(windows))]
    let mut cmd = std::process::Command::new(program);
    cmd.args(&args)
        .current_dir(&folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        let (child, tree) = Tree::start(&mut cmd)?;
        let rec = launched::identify(child.id());
        Ok((child, rec, Some(tree)))
    }
    #[cfg(not(windows))]
    {
        let child = cmd
            .spawn()
            .map_err(|e| format!("its program could not be started: {e}"))?;
        let rec = launched::identify(child.id());
        Ok((child, rec, None))
    }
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
        // A ComfyUI Helm started earlier may still be loading (a start wait that ran out of time
        // leaves it running). Wait for that one rather than start a second, which would find its
        // port taken, exit, and overwrite the record of the first so it could never be stopped.
        let mut earlier = self
            .db
            .snapshot(|tx| launched::get(tx, LAUNCH_KEY))
            .ok()
            .flatten()
            .filter(still_running);
        // The process this start waits on, when Helm starts a new one: the child (so an early exit
        // is seen), its identity, recorded once it has outlived the first poll, and the tree the
        // start holds (Windows: a Job Object, so a stop ends the whole tree it started).
        let mut started: Option<(std::process::Child, Option<Launched>, Option<Tree>)> = None;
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
                if let (Some((_, Some(rec), _)), false) = (&started, recorded) {
                    self.record(rec);
                }
                // The tree is kept for as long as the ComfyUI it holds runs: closing its job ends
                // the tree, so it must not drop meanwhile.
                if let Some((_, _, Some(tree))) = started.take() {
                    self.keep_tree(tree);
                }
                return Ok(());
            }
            if let Some((child, rec, tree)) = started.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    // Gone before it answered: its record (if it got one) goes too, and the tree
                    // it started ends with it.
                    if let Some(tree) = tree.take() {
                        tree.terminate();
                    }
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
            // A Stop here cancels the start this picture made: the person asked for nothing to go
            // on, and a ComfyUI loading on its own would hold the card with no picture coming.
            // The tree it started ends with it, and its record goes. One an earlier picture
            // started is left to finish starting; the next picture waits for it.
            if stop.load(Ordering::SeqCst) {
                if let Some((mut child, _, tree)) = started.take() {
                    match tree {
                        Some(tree) => tree.terminate(),
                        None => {
                            let _ = child.kill();
                        }
                    }
                    let _ = child.wait();
                    if recorded {
                        if let Err(e) = self.db.write(|tx| launched::forget(tx, LAUNCH_KEY)) {
                            log::warn!("image generation: could not remove ComfyUI's record: {e}");
                        }
                    }
                }
                return Err(STOPPED.to_owned());
            }
            if Instant::now() >= until {
                if let Some((_, _, Some(tree))) = started.take() {
                    self.keep_tree(tree);
                }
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

    /// Hold the tree of a ComfyUI this run started, until a stop ends it (Windows). Only one tree
    /// is ever held: a tree kept over another one ends that one, which is gone anyway.
    fn keep_tree(&self, tree: Tree) {
        *self.tree.lock().unwrap_or_else(|e| e.into_inner()) = Some(tree);
    }

    /// Stop the ComfyUI Helm started, if it did, once no picture chat is making pictures: a chat
    /// with more pictures waiting keeps it until its last one is done (the picture chats call this
    /// again when the last of them ends). Off the calling thread. A ComfyUI the user started has
    /// no record and is never touched.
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
            // A picture chat still has pictures to make (one may have started while this waited
            // for the lock): the stop waits for its end rather than leave it a cold start.
            if helm_chats::pictures::stop_waits_for_lanes() {
                return;
            }
            me.end_started();
        });
    }

    /// Whether a ComfyUI Helm started is on record (and so may be stopped).
    pub(crate) fn started_comfy(&self) -> bool {
        !self.off
            && self
                .db
                .snapshot(|tx| launched::get(tx, LAUNCH_KEY))
                .ok()
                .flatten()
                .is_some()
    }

    /// End the ComfyUI Helm started, now, on the calling thread: the caller holds the picture
    /// lock or is a picture that ComfyUI will not let go of. A ComfyUI the user started has no
    /// record and is never touched.
    pub(crate) fn end_started(&self) {
        if self.off {
            return;
        }
        // The tree this run started (Windows), if any: the stop ends its whole tree. With no
        // tree (a start before this run, or another platform) the recorded process alone is
        // ended.
        let tree = {
            let mut held = self.tree.lock().unwrap_or_else(|e| e.into_inner());
            held.take()
        };
        let Some(rec) = self
            .db
            .snapshot(|tx| launched::get(tx, LAUNCH_KEY))
            .ok()
            .flatten()
        else {
            return;
        };
        let outcome = match &tree {
            Some(tree) if tree.pid() == rec.pid => tree.stop(&rec, launched::STOP_WAIT),
            // A record of a process this run did not start: end that one alone.
            _ => launched::stop_verified(&rec, launched::STOP_WAIT),
        };
        match outcome {
            Ok(how) => {
                if how == Ended::Stopped {
                    log::info!("image generation: stopped the ComfyUI Helm started");
                }
                if let Err(e) = self.db.write(|tx| launched::forget(tx, LAUNCH_KEY)) {
                    log::warn!("image generation: could not remove ComfyUI's record: {e}");
                }
            }
            Err(e) => log::warn!("image generation: could not stop ComfyUI: {e}"),
        }
        // The picker's remembered look would still say it answers.
        *self.look.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // The tree drops here: closing its job ends whatever was left in it.
    }
}
