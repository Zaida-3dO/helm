//! Point and talk: the user presses a shortcut, talks while pointing at things on the screen, and
//! presses it again. The words arrive in the open chat's box with a number at each "this", and
//! the pictures carry the same numbers where the pointer was.
//!
//! - A thread follows the pointer about 20 times a second and takes a picture each time it rests.
//!   Nothing is watched outside those two presses, and a small note on the screen says so while
//!   it lasts.
//! - The page records the voice and hands it over at the end, or the words with their times when
//!   Windows' own speech service heard them.
//! - [`matched`] ties the words to the places. It knows nothing of screens or sound, so another
//!   source of places (a finger on a phone's picture) can use it as it is.

use crate::computer::secrets_open;
use crate::{lock, this_pc, Pc, Rect};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use helm_dictation::transcribe::Word;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_millis(50);
/// The pointer rests when it stays this near one spot for this long.
const REST_PX: i32 = 14;
const REST_MS: u64 = 280;
/// Two marks this near each other on one picture are the same thing.
const SAME_PX: i32 = 24;
/// A word belongs to a rest that ended at most this long before it or begins this soon after:
/// people point a little before they say the word, or just after.
const BEFORE_MS: u64 = 900;
const AFTER_MS: u64 = 1_300;
/// The longest one runs, should the second press never come.
pub const LONGEST: Duration = Duration::from_secs(120);
const MAX_SHOTS: usize = 60;

/// One place the pointer rested.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rest {
    pub from_ms: u64,
    pub to_ms: u64,
    pub x: i32,
    pub y: i32,
    /// What is there, in words: `Save button in "Notes"`. Empty when Windows does not say.
    pub what: String,
    /// The picture taken then.
    pub shot: Option<usize>,
}

/// A picture of the place `rect`, in the coordinates the rests use, as a JPEG whose pixels each
/// cover `scale` of them.
pub struct Picture {
    pub rect: Rect,
    pub scale: f64,
    pub jpeg: Vec<u8>,
}

struct Shot {
    picture: Picture,
    /// A tiny copy, to tell whether two pictures show the same thing.
    tiny: Vec<u8>,
}

#[derive(Default)]
struct Seen {
    rests: Vec<Rest>,
    shots: Vec<Shot>,
}

struct Running {
    since: Instant,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    thread: Option<JoinHandle<()>>,
}

impl Running {
    fn end(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end();
    }
}

/// The one point-and-talk of this PC, while it lasts.
#[derive(Default)]
pub struct Pointing(Mutex<Option<Running>>);

fn take_shot(pc: &dyn Pc, x: i32, y: i32) -> Option<Shot> {
    if secrets_open(pc) {
        return None;
    }
    let rect = pc.screen_at(x, y);
    let (p, scale) = crate::computer::shrink(pc.screen_picture(rect)?);
    let tiny = image::imageops::thumbnail(&p, 64, 36).into_raw();
    let jpeg = crate::computer::jpeg(&p).ok()?;
    let picture = Picture { rect, scale, jpeg };
    Some(Shot { picture, tiny })
}

/// Whether two pictures show the same screen in the same state, near enough.
fn same_picture(a: &Shot, b: &Shot) -> bool {
    a.picture.rect == b.picture.rect
        && a.tiny.len() == b.tiny.len()
        && a.tiny
            .iter()
            .zip(&b.tiny)
            .filter(|(a, b)| a.abs_diff(**b) > 12)
            .count()
            * 100
            < a.tiny.len()
}

/// Follow the pointer until told to stop.
fn follow(pc: &dyn Pc, since: Instant, stop: &AtomicBool, seen: &Mutex<Seen>) {
    let now = || since.elapsed().as_millis() as u64;
    let (mut at, mut from) = (pc.pointer(), now());
    let mut noted = false;
    while !stop.load(Ordering::SeqCst) && since.elapsed() < LONGEST {
        let p = pc.pointer();
        let t = now();
        if (p.0 - at.0).abs() > REST_PX || (p.1 - at.1).abs() > REST_PX {
            (at, from, noted) = (p, t, false);
        } else if noted {
            if let Some(r) = lock(seen).rests.last_mut() {
                r.to_ms = t;
            }
        } else if t - from >= REST_MS {
            noted = true;
            let shot = if lock(seen).shots.len() < MAX_SHOTS {
                take_shot(pc, at.0, at.1)
            } else {
                None
            };
            let what = pc.named_at(at.0, at.1);
            let mut s = lock(seen);
            let shot = shot.map(|new| {
                // Pointing at two things on one page is one picture with two numbers.
                match s.shots.iter().position(|old| same_picture(old, &new)) {
                    Some(i) => i,
                    None => {
                        s.shots.push(new);
                        s.shots.len() - 1
                    }
                }
            });
            s.rests.push(Rest {
                from_ms: from,
                to_ms: now(),
                x: at.0,
                y: at.1,
                what,
                shot,
            });
        }
        std::thread::sleep(EVERY);
    }
}

/// The word without its punctuation, in lower case.
fn bare(w: &str) -> String {
    w.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
        .replace('\u{2019}', "'")
}

/// Whether the word at `i` points at something, and whether it needs the pointer to rest to say
/// so: "that" and "there" mostly join a sentence together.
fn points(words: &[Word], i: usize) -> Option<bool> {
    let next = words.get(i + 1).map(|w| bare(&w.text)).unwrap_or_default();
    let ends = |w: &Word| w.text.trim_end().ends_with(['.', ',', '!', '?', ';', ':']);
    let first = i == 0 || ends(&words[i - 1]) || bare(&words[i - 1].text) == "and";
    let last = ends(&words[i]);
    match bare(&words[i].text).as_str() {
        "this" => {
            let time = [
                "morning",
                "afternoon",
                "evening",
                "week",
                "month",
                "year",
                "time",
                "way",
            ];
            (last || !time.contains(&next.as_str())).then_some(false)
        }
        "these" | "here" => Some(false),
        "those" => Some(true),
        "there" => (last
            || ![
                "is", "are", "was", "were", "will", "isn't", "aren't", "should",
            ]
            .contains(&next.as_str()))
        .then_some(true),
        "that" => {
            let joins = [
                "is", "are", "was", "were", "has", "have", "had", "will", "would", "can", "could",
                "should", "doesn't", "don't", "isn't", "i", "you", "we", "they", "he", "she", "it",
                "the", "a", "an", "my", "your", "our",
            ];
            (last || first || !joins.contains(&next.as_str())).then_some(true)
        }
        _ => None,
    }
}

/// The words with a number after each one that points at something, and the rest each number
/// stands for (the first is number 1).
pub fn matched(words: &[Word], rests: &[Rest]) -> (String, Vec<usize>) {
    let mut marks: Vec<usize> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let gap = |r: &Rest| {
            if w.at_ms < r.from_ms {
                (r.from_ms - w.at_ms, AFTER_MS)
            } else {
                (w.at_ms.saturating_sub(r.to_ms), BEFORE_MS)
            }
        };
        let near = points(words, i).and_then(|strict| {
            let (at, (far, most)) = rests
                .iter()
                .enumerate()
                .map(|(n, r)| (n, gap(r)))
                .min_by_key(|(_, (g, _))| *g)?;
            (far <= most || !strict).then_some(at)
        });
        let Some(at) = near else {
            out.push(w.text.clone());
            continue;
        };
        let same = |a: &Rest, b: &Rest| {
            a.shot == b.shot && (a.x - b.x).abs() <= SAME_PX && (a.y - b.y).abs() <= SAME_PX
        };
        let n = match marks.iter().position(|m| same(&rests[*m], &rests[at])) {
            Some(n) => n,
            None => {
                marks.push(at);
                marks.len() - 1
            }
        };
        let end = w
            .text
            .trim_end_matches(['.', ',', '!', '?', ';', ':'])
            .len();
        let (word, tail) = w.text.split_at(end);
        out.push(format!("{word} ({}){tail}", n + 1));
    }
    let mut text = out.join(" ");
    // They pointed and never said "this": the place they stayed at longest is what it is about.
    if marks.is_empty() {
        let longest = (0..rests.len())
            .rev()
            .max_by_key(|i| rests[*i].to_ms - rests[*i].from_ms);
        if let Some(i) = longest {
            marks.push(i);
            text = format!("{text} (1)").trim_start().to_owned();
        }
    }
    (text, marks)
}

const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 2, 2, 2],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];

/// A ring around the spot, with its number on a disc beside it so the thing itself stays visible.
fn draw_mark(p: &mut image::RgbImage, x: i32, y: i32, n: usize) {
    const RED: image::Rgb<u8> = image::Rgb([214, 40, 40]);
    const WHITE: image::Rgb<u8> = image::Rgb([255, 255, 255]);
    let (w, h) = (p.width() as i32, p.height() as i32);
    let mut put = |x: i32, y: i32, c| {
        if (0..w).contains(&x) && (0..h).contains(&y) {
            p.put_pixel(x as u32, y as u32, c);
        }
    };
    let mut disc = |cx: i32, cy: i32, from: i32, to: i32, c| {
        for dy in -to..=to {
            for dx in -to..=to {
                let d = dx * dx + dy * dy;
                if d <= to * to && d >= from * from {
                    put(cx + dx, cy + dy, c);
                }
            }
        }
    };
    disc(x, y, 15, 20, WHITE);
    disc(x, y, 16, 19, RED);
    let bx = if x + 50 < w { x + 32 } else { x - 32 };
    let by = if y > 50 { y - 32 } else { y + 32 };
    disc(bx, by, 0, 17, WHITE);
    disc(bx, by, 0, 15, RED);
    let text = n.to_string();
    let left = bx - (text.len() as i32 * 12 - 3) / 2;
    for (i, ch) in text.bytes().enumerate() {
        for (row, bits) in DIGITS[usize::from(ch - b'0')].iter().enumerate() {
            for col in 0..3 {
                if bits & (4 >> col) != 0 {
                    for a in 0..9 {
                        let px = left + i as i32 * 12 + col * 3 + a % 3;
                        put(px, by - 7 + row as i32 * 3 + a / 3, WHITE);
                    }
                }
            }
        }
    }
}

/// What the chat gets: the numbered text with a line for each number, and the marked pictures.
pub fn marked(
    words: &[Word],
    rests: &[Rest],
    shots: &[Picture],
) -> Result<(String, Vec<Vec<u8>>), String> {
    let (mut text, marks) = matched(words, rests);
    let mut pictures: Vec<(usize, image::RgbImage)> = Vec::new();
    let mut lines = Vec::new();
    for (i, m) in marks.iter().enumerate() {
        let r = &rests[*m];
        let mut line = format!("({}) {}", i + 1, r.what);
        if let Some((n, shot)) = r.shot.and_then(|n| Some((n, shots.get(n)?))) {
            let at = match pictures.iter().position(|(s, _)| *s == n) {
                Some(at) => at,
                None => {
                    let p = image::load_from_memory(&shot.jpeg).map_err(|e| e.to_string())?;
                    pictures.push((n, p.to_rgb8()));
                    pictures.len() - 1
                }
            };
            let to = |v: i32| (f64::from(v) / shot.scale).round() as i32;
            let (x, y) = (to(r.x - shot.rect.x), to(r.y - shot.rect.y));
            draw_mark(&mut pictures[at].1, x, y, i + 1);
            let sep = if r.what.is_empty() { "" } else { ", " };
            line += &format!("{sep}picture {}", at + 1);
        }
        // Neither a name nor a picture: the number alone would explain nothing.
        if !line.ends_with(") ") {
            lines.push(line);
        }
    }
    if !lines.is_empty() {
        text = format!("{text}\n\n{}", lines.join("\n"));
    }
    let jpegs = pictures.iter().map(|(_, p)| crate::computer::jpeg(p));
    Ok((text, jpegs.collect::<Result<_, _>>()?))
}

fn pointing(ctx: &OpCtx) -> Result<Arc<Pointing>, ApiError> {
    ctx.services
        .get::<Pointing>()
        .ok_or_else(|| ApiError::new("not_available", "Point and talk is not available here."))
}

/// `point_start`: follow the pointer from now on.
fn point_start(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct A {
        /// What the note on the screen says.
        note: String,
    }
    let a: A = serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let pc = this_pc()
        .ok_or_else(|| ApiError::new("not_available", "Point and talk works on Windows only."))?;
    let all = pointing(ctx)?;
    let (stop, seen) = (Arc::new(AtomicBool::new(false)), Arc::default());
    let since = Instant::now();
    let thread = {
        let (stop, seen) = (stop.clone(), Arc::clone(&seen));
        std::thread::spawn(move || {
            let _note = pc.show_note(&a.note);
            follow(pc, since, &stop, &seen);
        })
    };
    *lock(&all.0) = Some(Running {
        since,
        stop,
        seen,
        thread: Some(thread),
    });
    Ok(json!({}))
}

/// `point_finish`: stop following and answer `{text, pictures: [{name, data}]}`. The voice comes
/// as a recording, or as words Windows' speech service already heard.
fn point_finish(ctx: &OpCtx, args: Value) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct A {
        #[serde(default)]
        wav_base64: Option<String>,
        #[serde(default)]
        words: Vec<Word>,
        /// How long after `point_start` the voice began.
        #[serde(default)]
        offset_ms: u64,
    }
    let a: A = serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))?;
    let all = pointing(ctx)?;
    let mut run = lock(&all.0)
        .take()
        .ok_or_else(|| ApiError::new("not_found", "Point and talk is not running."))?;
    run.end();
    // The words land in the open chat, so that is what the user sees next. Not before the last
    // picture is taken.
    if let Some(app) = ctx.services.get::<helm_core::lifecycle::Shell>() {
        app.0.show_main();
    }
    log::info!("desktop: point and talk took {:?}", run.since.elapsed());
    let mut words = match a.wav_base64 {
        Some(wav) => helm_dictation::timed_words(ctx, &wav)?,
        None => a.words,
    };
    for w in &mut words {
        w.at_ms += a.offset_ms;
    }
    if words.is_empty() {
        return Ok(json!({"text": "", "pictures": []}));
    }
    let seen = std::mem::take(&mut *lock(&run.seen));
    let shots: Vec<Picture> = seen.shots.into_iter().map(|s| s.picture).collect();
    let (text, jpegs) = marked(&words, &seen.rests, &shots).map_err(ApiError::internal)?;
    let pictures: Vec<Value> = jpegs
        .iter()
        .enumerate()
        .map(|(i, p)| json!({"name": format!("pointed-{}.jpg", i + 1), "data": STANDARD.encode(p)}))
        .collect();
    Ok(json!({ "text": text, "pictures": pictures }))
}

/// `point_cancel`: stop and forget.
fn point_cancel(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let run = lock(&pointing(ctx)?.0).take();
    drop(run);
    Ok(json!({}))
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("point_start", OpClass::Blocking, point_start)
        .blocking("point_finish", OpClass::Blocking, point_finish)
        .blocking("point_cancel", OpClass::Blocking, point_cancel);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<Word> {
        // One word every 500 ms.
        let one = |(i, w): (usize, &str)| Word {
            text: w.into(),
            at_ms: i as u64 * 500,
        };
        s.split_whitespace().enumerate().map(one).collect()
    }

    fn rest(from_ms: u64, to_ms: u64, x: i32) -> Rest {
        Rest {
            from_ms,
            to_ms,
            x,
            y: 10,
            shot: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn each_this_gets_the_place_the_pointer_was_at() {
        let two = [rest(0, 1_000, 100), rest(2_000, 3_000, 500)];
        for (said, rests, text, marks) in [
            (
                "make this bigger and move this.",
                &two[..],
                "make this (1) bigger and move this (2).",
                vec![0, 1],
            ),
            // The pointer came to rest just after the word.
            (
                "well, look at this",
                &two[1..],
                "well, look at this (1)",
                vec![0],
            ),
            ("this and this", &two[..1], "this (1) and this (1)", vec![0]),
            // Joining words are not pointing.
            (
                "this week I think that it works",
                &two,
                "this week I think that it works (1)",
                vec![0],
            ),
            (
                "the thing that is red",
                &two,
                "the thing that is red (1)",
                vec![0],
            ),
            ("that is wrong", &two, "that (1) is wrong", vec![0]),
            (
                "move it over there",
                &two,
                "move it over there (1)",
                vec![0],
            ),
            ("there is a gap", &two, "there is a gap (1)", vec![0]),
            // Nobody pointed.
            ("make this bigger", &[], "make this bigger", vec![]),
        ] {
            let (got, m) = matched(&words(said), rests);
            assert_eq!(got, text, "{said}");
            assert_eq!(m, marks, "{said}");
        }
        // "that" with no rest near it is left alone, "this" takes the nearest there is.
        let late = [rest(20_000, 21_000, 1)];
        assert_eq!(
            matched(&words("fix that now this"), &late).0,
            "fix that now this (1)"
        );
    }

    #[test]
    fn the_pictures_carry_the_numbers() {
        let shot = Picture {
            rect: Rect {
                x: 100,
                y: 0,
                w: 800,
                h: 400,
            },
            scale: 2.0,
            jpeg: crate::computer::jpeg(&image::RgbImage::new(400, 200)).unwrap(),
        };
        let mut a = rest(0, 1_000, 300);
        a.y = 200;
        a.what = "Save button".into();
        let rests = [a, rest(2_000, 3_000, 890)];
        let said = words("make this bigger and move this");
        let (text, jpegs) = marked(&said, &rests, &[shot]).unwrap();
        assert_eq!(
            text,
            "make this (1) bigger and move this (2)\n\n(1) Save button, picture 1\n(2) picture 1"
        );
        assert_eq!(jpegs.len(), 1);
        let p = image::load_from_memory(&jpegs[0]).unwrap().to_rgb8();
        // The ring sits around (300 - 100) / 2, 200 / 2, and what is inside it stays as it was.
        assert!(p.get_pixel(100 + 17, 100)[0] > 120, "ring");
        assert!(p.get_pixel(100, 100)[0] < 60, "the spot itself");
    }
}
