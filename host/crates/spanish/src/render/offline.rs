//! The files of the offline translator: the small engine that stands in when no local model can be
//! asked (the translate helper's `offline.ts` runs it). They are downloaded once, from Mozilla,
//! who make them for Firefox; each is pinned by its size and sha256, lands in a `.part` file and is
//! renamed only when it checks out. Only the files are asked for: no text ever leaves this computer.
//!
//! They are not part of the installer, which they would more than triple for everyone, at every
//! update, for a view not everyone uses.

use super::types::EsOffline;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where the files are, under Mozilla's own file server.
const ORIGIN: &str = "https://firefox-settings-attachments.cdn.mozilla.net/main-workspace/";
/// A download that did not work is tried again only after this long.
const RETRY: Duration = Duration::from_secs(600);
/// The longest one file may take.
const FILE_TIMEOUT: Duration = Duration::from_secs(900);

/// One file: its name here, where it is, its size and its sha256.
pub(super) struct Pinned {
    pub name: &'static str,
    pub path: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// The engine (v0.6.0) and the models of both directions (3.0).
const FILES: [Pinned; 6] = [
    Pinned {
        name: "bergamot-translator.wasm",
        path: "translations-wasm/05082c31-aee8-4249-9e01-c1865afd7520.wasm",
        size: 4_960_506,
        sha256: "a3a89d9ad0a4ed8f27bf3e403701b23f5709816f6376438503f2fa5b0182c2dc",
    },
    Pinned {
        name: "vocab.spm.zst",
        path: "translations-models-v2/b2b5907b-8759-4cc8-a721-89c283e6e45b.zst",
        size: 348_996,
        sha256: "76b9ef220b22cec379f097852ca6312cabf065d5ddfb05149d5af31aa050ec22",
    },
    Pinned {
        name: "model.enes.zst",
        path: "translations-models-v2/1d705201-9be0-40c4-a0b4-18d1e3973777.zst",
        size: 22_085_725,
        sha256: "ce7ba731d3352d7e595d96ed4fac513744568eaf9a271daf90b5fa8fa33b195d",
    },
    Pinned {
        name: "lex.enes.zst",
        path: "translations-models-v2/51318160-1249-451f-80fb-12e61f8c1def.zst",
        size: 1_687_731,
        sha256: "0dd2945dc8a5bbccad6fb1e1dfce137d363de839f4492cab717f60f1f38c09e6",
    },
    Pinned {
        name: "model.esen.zst",
        path: "translations-models-v2/fccccf6a-6d29-407d-82a5-0cf73b23d892.zst",
        size: 22_849_210,
        sha256: "7d1a512f3d3c420a0d87e52dccf6c83bf7eba7f4c54608824d3f86b757993a3e",
    },
    Pinned {
        name: "lex.esen.zst",
        path: "translations-models-v2/64f16997-3cf3-4cc8-a069-b143760b1173.zst",
        size: 1_880_457,
        sha256: "5c3aae52d8fddeb2e09098171cdecf059ea453474633edcebc77375b04cbcaee",
    },
];

#[derive(Default)]
struct Progress {
    running: bool,
    /// Bytes of the files that are here, the one on its way included.
    done: u64,
    failed: Option<(String, Instant)>,
}

/// The folder the files live in, and how their download stands.
pub struct OfflineFiles {
    dir: PathBuf,
    origin: String,
    files: &'static [Pinned],
    progress: Mutex<Progress>,
    /// Told whenever the state moved.
    changed: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl OfflineFiles {
    /// In the profile folder `profile_dir`.
    pub fn new(profile_dir: &Path) -> Arc<Self> {
        Self::with(profile_dir.join("spanish-offline"), ORIGIN, &FILES)
    }

    pub(super) fn with(dir: PathBuf, origin: &str, files: &'static [Pinned]) -> Arc<Self> {
        Arc::new(Self {
            dir,
            origin: origin.to_owned(),
            files,
            progress: Mutex::default(),
            changed: Mutex::default(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn on_change(&self, told: Arc<dyn Fn() + Send + Sync>) {
        *self.changed.lock().unwrap_or_else(|p| p.into_inner()) = Some(told);
    }

    fn tell(&self) {
        let told = self
            .changed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(f) = told {
            f();
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn here(&self, f: &Pinned) -> bool {
        // Checked in full before it got its name, so its size is enough to know it by.
        std::fs::metadata(self.dir.join(f.name)).is_ok_and(|m| m.is_file() && m.len() == f.size)
    }

    /// Whether every file is here.
    pub fn ready(&self) -> bool {
        self.files.iter().all(|f| self.here(f))
    }

    pub fn state(&self) -> EsOffline {
        let total: u64 = self.files.iter().map(|f| f.size).sum();
        let ready = self.ready();
        let p = self.lock();
        EsOffline {
            ready,
            downloading: p.running,
            done_mb: mb(if ready { total } else { p.done }),
            total_mb: mb(total),
            reason: p
                .failed
                .as_ref()
                .filter(|_| !ready && !p.running)
                .map(|(why, _)| why.clone()),
        }
    }

    /// Download what is missing, behind everything else. Nothing to do when the files are here, on
    /// their way, or refused a moment ago (`again` asks past that).
    pub fn fetch(self: &Arc<Self>, again: bool) {
        if self.ready() {
            return;
        }
        {
            let mut p = self.lock();
            let lately = p
                .failed
                .as_ref()
                .is_some_and(|(_, at)| at.elapsed() < RETRY);
            if p.running || (lately && !again) {
                return;
            }
            p.running = true;
            p.failed = None;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("spanish-offline".into())
            .spawn(move || {
                let got = me.fetch_all();
                {
                    let mut p = me.lock();
                    p.running = false;
                    p.failed = got.err().map(|e| {
                        log::warn!("the offline translator was not downloaded: {e}");
                        (e, Instant::now())
                    });
                }
                me.tell();
            });
        if spawned.is_err() {
            self.lock().running = false;
        }
        self.tell();
    }

    fn fetch_all(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|_| NOT_WRITTEN.to_owned())?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_global(Some(FILE_TIMEOUT))
            .user_agent("helm-home")
            .build()
            .new_agent();
        let mut done: u64 = 0;
        for f in self.files {
            if !self.here(f) {
                self.fetch_one(&agent, f, done)?;
            }
            done += f.size;
            self.lock().done = done;
        }
        Ok(())
    }

    fn fetch_one(&self, agent: &ureq::Agent, f: &Pinned, before: u64) -> Result<(), String> {
        let mut answer = agent
            .get(format!("{}{}", self.origin, f.path))
            .call()
            .map_err(|e| match e {
                ureq::Error::StatusCode(_) => "Mozilla no longer offers one of its files.",
                _ => "The download from Mozilla did not work.",
            })?;
        let part = self.dir.join(format!("{}.part", f.name));
        let mut out = std::fs::File::create(&part).map_err(|_| NOT_WRITTEN)?;
        // One byte more than it should have is enough to know it is the wrong file.
        let mut body = answer.body_mut().as_reader().take(f.size + 1);
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let (mut size, mut told) = (0u64, 0u64);
        loop {
            let n = body
                .read(&mut buf)
                .map_err(|_| "The download from Mozilla broke off.")?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|_| NOT_WRITTEN)?;
            size += n as u64;
            self.lock().done = before + size;
            if size - told > 4 * 1024 * 1024 {
                told = size;
                self.tell();
            }
        }
        out.sync_all().map_err(|_| NOT_WRITTEN)?;
        drop(out);
        if size != f.size || format!("{:x}", hash.finalize()) != f.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err("A file that arrived is not the one Helm asked for.".into());
        }
        std::fs::rename(&part, self.dir.join(f.name)).map_err(|_| NOT_WRITTEN.to_owned())
    }
}

const NOT_WRITTEN: &str = "Its files could not be written on this computer.";

fn mb(bytes: u64) -> u32 {
    (bytes as f64 / 1_000_000.0).round() as u32
}
