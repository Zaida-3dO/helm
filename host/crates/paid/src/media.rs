//! What can be made, what it costs, and the check of what a chat asks for before anyone is asked
//! to pay for it.
//!
//! Prices are fal.ai's list prices of January 2027, in US dollars. Before a card is shown, and
//! again when it is approved, they are compared with what fal says it charges this key.

use crate::store::{Input, Item};
use crate::types::{MediaKind, PaidItemState};
use helm_platform::private::PrivateRoots;
use serde_json::{json, Map, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const MAX_ITEMS: usize = 12;
const MAX_PROMPT: usize = 2_500;
const MAX_PICTURES: usize = 10;
const MAX_VIDEO: u64 = 100 * 1024 * 1024;

struct Size {
    name: &'static str,
    /// Dollars per second, per 1,000 tokens or per picture.
    usd: f64,
    /// The same without sound, where that is cheaper.
    silent: Option<f64>,
    /// Width times height, where the price or the request needs it.
    pixels: u64,
}

const fn size(name: &'static str, usd: f64) -> Size {
    Size {
        name,
        usd,
        silent: None,
        pixels: 0,
    }
}

const fn area(name: &'static str, usd: f64, pixels: u64) -> Size {
    Size {
        name,
        usd,
        silent: None,
        pixels,
    }
}

const fn sound(name: &'static str, usd: f64, silent: f64) -> Size {
    Size {
        name,
        usd,
        silent: Some(silent),
        pixels: 0,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum End {
    No,
    Yes,
    WithPrompt,
}

#[derive(Clone, Copy)]
enum Form {
    /// Made from a start picture or from words, billed by the second.
    Clip {
        seconds: (u32, u32, u32),
        /// The service wants the length as text.
        as_text: bool,
        start: &'static str,
        end: End,
        /// Whether `generate_audio` is a field.
        sound: bool,
        /// Billed by tokens of picture area and time.
        tokens: bool,
    },
    /// A picture moved as a source video moves.
    Motion,
    Picture {
        /// Dollars for each picture given.
        each_input: f64,
        /// Sized with `image_size`, not with `resolution` and `aspect_ratio`.
        by_size: bool,
    },
}

pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    /// With a picture to start from; without one.
    from_picture: &'static str,
    from_words: Option<&'static str>,
    form: Form,
    sizes: &'static [Size],
    /// Which of `sizes` is meant when none is named.
    usual: usize,
    aspects: &'static [&'static str],
    about: &'static str,
}

const WIDE: &[&str] = &["16:9", "9:16", "1:1", "4:3", "3:4", "21:9"];
const THREE: &[&str] = &["16:9", "9:16", "1:1"];
const STILLS: &[&str] = &["16:9", "9:16", "1:1", "4:3", "3:4", "3:2", "2:3", "21:9"];

const fn clip(seconds: (u32, u32, u32), end: End) -> Form {
    Form::Clip {
        seconds,
        as_text: false,
        start: "start_image_url",
        end,
        sound: false,
        tokens: false,
    }
}

const KLING_3: Form = Form::Clip {
    seconds: (3, 15, 5),
    as_text: true,
    start: "start_image_url",
    end: End::Yes,
    sound: true,
    tokens: false,
};

pub const MODELS: &[Model] = &[
    Model {
        id: "kling-4",
        name: "Kling 4",
        from_picture: "kling/v4/image-to-video",
        from_words: Some("kling/v4/text-to-video"),
        form: clip((3, 30, 5), End::Yes),
        sizes: &[size("720p", 0.157), size("1080p", 0.235), size("4k", 0.549)],
        usual: 1,
        aspects: WIDE,
        about: "best all-round clips",
    },
    Model {
        id: "kling-4-flash",
        name: "Kling 4 Flash",
        from_picture: "kling/v4/flash/image-to-video",
        from_words: Some("kling/v4/flash/text-to-video"),
        form: clip((3, 20, 5), End::No),
        sizes: &[size("720p", 0.094)],
        usual: 0,
        aspects: WIDE,
        about: "quicker and cheaper, 720p only",
    },
    Model {
        id: "kling-4.5-preview",
        name: "Kling 4.5 Preview",
        from_picture: "kling/v4.5-preview/image-to-video",
        from_words: Some("kling/v4.5-preview/text-to-video"),
        form: clip((3, 45, 10), End::WithPrompt),
        sizes: &[size("480p", 0.066), size("1080p", 0.246)],
        usual: 1,
        aspects: WIDE,
        about: "newest, longest clips; 480p is a cheap draft",
    },
    Model {
        id: "kling-3",
        name: "Kling 3",
        from_picture: "fal-ai/kling-video/v3/pro/image-to-video",
        from_words: Some("fal-ai/kling-video/v3/pro/text-to-video"),
        form: KLING_3,
        sizes: &[sound("pro", 0.168, 0.112)],
        usual: 0,
        aspects: THREE,
        about: "the earlier Kling; cheaper without sound",
    },
    Model {
        id: "kling-3-standard",
        name: "Kling 3 Standard",
        from_picture: "fal-ai/kling-video/v3/standard/image-to-video",
        from_words: Some("fal-ai/kling-video/v3/standard/text-to-video"),
        form: KLING_3,
        sizes: &[sound("standard", 0.126, 0.084)],
        usual: 0,
        aspects: THREE,
        about: "the earlier Kling, lower quality",
    },
    Model {
        id: "kling-3-motion",
        name: "Kling 3 Motion Control",
        from_picture: "fal-ai/kling-video/v3/pro/motion-control",
        from_words: None,
        form: Form::Motion,
        sizes: &[size("pro", 0.168)],
        usual: 0,
        aspects: &[],
        about: "the person in startImage moves as the one in sourceVideo does",
    },
    Model {
        id: "kling-3-motion-standard",
        name: "Kling 3 Motion Control Standard",
        from_picture: "fal-ai/kling-video/v3/standard/motion-control",
        from_words: None,
        form: Form::Motion,
        sizes: &[size("standard", 0.126)],
        usual: 0,
        aspects: &[],
        about: "the same, lower quality",
    },
    Model {
        id: "seedance-2.6",
        name: "Seedance 2.6",
        from_picture: "bytedance/seedance-2.6/image-to-video",
        from_words: Some("bytedance/seedance-2.6/text-to-video"),
        form: Form::Clip {
            seconds: (4, 30, 5),
            as_text: true,
            start: "image_url",
            end: End::Yes,
            sound: true,
            tokens: true,
        },
        sizes: &[
            area("720p", 0.0234, 1280 * 720),
            area("1080p", 0.0256, 1920 * 1080),
            area("4k", 0.0104, 3840 * 2160),
        ],
        usual: 0,
        aspects: WIDE,
        about: "ByteDance's clips, with sound",
    },
    Model {
        id: "seedream-5.5",
        name: "Seedream 5.5",
        from_picture: "bytedance/seedream/v5.5/edit",
        from_words: Some("bytedance/seedream/v5.5/text-to-image"),
        form: Form::Picture {
            each_input: 0.012,
            by_size: true,
        },
        sizes: &[
            area("1K", 0.03, 1024 * 1024),
            area("2K", 0.0525, 2048 * 2048),
            area("4K", 0.1185, 3840 * 2160),
        ],
        usual: 1,
        aspects: STILLS,
        about: "pictures, and changes to pictures you give",
    },
    Model {
        id: "kling-image-4",
        name: "Kling Image 4",
        from_picture: "kling/v4/image-to-image",
        from_words: Some("kling/v4/text-to-image"),
        form: Form::Picture {
            each_input: 0.003,
            by_size: false,
        },
        sizes: &[size("2K", 0.063), size("4K", 0.094), size("8K", 0.157)],
        usual: 0,
        aspects: STILLS,
        about: "pictures, and pictures made from ones you give",
    },
];

pub fn by_id(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

/// The model an endpoint belongs to.
fn by_endpoint(endpoint: &str) -> Option<&'static Model> {
    MODELS
        .iter()
        .find(|m| m.from_picture == endpoint || m.from_words == Some(endpoint))
}

impl Model {
    fn rate(&self, s: &Size, silent: bool) -> f64 {
        let usd = if silent {
            s.silent.unwrap_or(s.usd)
        } else {
            s.usd
        };
        match self.form {
            Form::Clip { tokens: true, .. } => usd * (s.pixels * 24) as f64 / 1024.0 / 1000.0,
            _ => usd,
        }
    }

    /// The row the tool's list shows.
    fn row(&self) -> Value {
        let (unit, kind) = match self.form {
            Form::Picture { .. } => ("usdPerPicture", "picture"),
            _ => ("usdPerSecond", "clip"),
        };
        let prices: Map<String, Value> = self
            .sizes
            .iter()
            .map(|s| (s.name.to_owned(), json!(cents(self.rate(s, false)))))
            .collect();
        let mut row = json!({
            "model": self.id,
            "name": self.name,
            "makes": kind,
            "about": self.about,
            unit: prices,
            "usualResolution": self.sizes[self.usual].name,
        });
        if !self.aspects.is_empty() {
            row["aspects"] = json!(self.aspects);
        }
        match self.form {
            Form::Clip {
                seconds: (least, most, usual),
                end,
                sound,
                ..
            } => {
                row["seconds"] = json!({"least": least, "most": most, "usual": usual});
                row["endImage"] = json!(end != End::No);
                row["sound"] = json!(sound);
                if let Some(s) = self.sizes[0].silent {
                    row["usdPerSecondWithoutSound"] = json!(s);
                }
            }
            Form::Motion => {
                row["needs"] = json!("startImage and sourceVideo (MP4 or MOV, up to 30 s, or 10 s with orientation image); billed for the length of sourceVideo");
            }
            Form::Picture { each_input, .. } => {
                row["usdPerPictureGiven"] = json!(each_input);
            }
        }
        row
    }
}

pub fn rows() -> Vec<Value> {
    MODELS.iter().map(Model::row).collect()
}

/// To a hundredth of a cent, so a price adds up the same wherever it is shown.
pub(crate) fn cents(usd: f64) -> f64 {
    (usd * 1e4).round() / 1e4
}

/// Whether what fal says it charges for a unit of `endpoint` is one of the prices Helm knows for
/// it. Services write a price by the token or by thousands of them, so that is allowed for.
pub fn price_known(endpoint: &str, unit_usd: f64) -> bool {
    by_endpoint(endpoint).is_some_and(|m| {
        m.sizes
            .iter()
            .flat_map(|s| [Some(s.usd), s.silent])
            .flatten()
            .any(|p| {
                [1.0, 1e3, 1e-3]
                    .iter()
                    .any(|by| (unit_usd - p * by).abs() <= p * by * 0.001)
            })
    })
}

/// What a model is called, by its endpoint.
pub fn name_of(endpoint: &str) -> Option<&'static str> {
    by_endpoint(endpoint).map(|m| m.name)
}

/// How many times dearer `endpoint` may be than Helm's table, when fal says a unit of it costs
/// `unit_usd` and that is no price Helm knows. fal tells one base price and not which size it is
/// for, so it is held against the cheapest: too much is kept of the monthly limit, never too
/// little. Never under 1.
pub fn dearer(endpoint: &str, unit_usd: f64) -> f64 {
    let cheapest = by_endpoint(endpoint)
        .into_iter()
        .flat_map(|m| m.sizes)
        .map(|s| s.silent.unwrap_or(s.usd).min(s.usd))
        .fold(f64::INFINITY, f64::min);
    [1.0, 1e3, 1e-3]
        .iter()
        .map(|by| unit_usd / (cheapest * by))
        .filter(|r| r.is_finite() && *r > 0.0)
        .min_by(|a, b| a.ln().abs().total_cmp(&b.ln().abs()))
        .unwrap_or(1.0)
        .max(1.0)
}

/// A file to copy beside the run before the card is shown.
pub struct Given {
    pub from: PathBuf,
    pub to: String,
}

fn text(v: &Value, k: &str) -> Result<Option<String>, String> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => Err(format!("{k} must be text.")),
    }
}

const FIELDS: &[&str] = &[
    "model",
    "prompt",
    "startImage",
    "endImage",
    "seconds",
    "resolution",
    "aspect",
    "images",
    "sourceVideo",
    "orientation",
    "sound",
];

/// Check one thing a chat asks for, and price it. Nothing is sent or copied here; the files it
/// names are read, to be refused now and not after someone has said yes.
pub fn plan(index: u32, v: &Value, private: &PrivateRoots) -> Result<(Item, Vec<Given>), String> {
    let given = v.as_object().ok_or("each item is an object.")?;
    if let Some(k) = given.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        return Err(format!(
            "{k} is not a field. An item takes {}.",
            FIELDS.join(", ")
        ));
    }
    let id = text(v, "model")?.ok_or("model is required.")?;
    let m = by_id(&id).ok_or_else(|| {
        format!(
            "there is no model {}. The models are {}.",
            id.chars().take(40).collect::<String>(),
            MODELS.iter().map(|m| m.id).collect::<Vec<_>>().join(", ")
        )
    })?;
    let prompt = text(v, "prompt")?.unwrap_or_default();
    if prompt.chars().count() > MAX_PROMPT {
        return Err(format!("the prompt is over {MAX_PROMPT} characters."));
    }
    if prompt
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("the prompt holds a control character.".to_owned());
    }
    let size = match text(v, "resolution")? {
        None => &m.sizes[m.usual],
        Some(r) => m
            .sizes
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&r))
            .ok_or_else(|| {
                format!(
                    "{} makes {}.",
                    m.name,
                    m.sizes
                        .iter()
                        .map(|s| s.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
    };
    let aspect = text(v, "aspect")?;
    if let Some(a) = aspect.as_deref().filter(|a| !m.aspects.contains(a)) {
        return Err(if m.aspects.is_empty() {
            format!(
                "{} takes its shape from startImage, so leave aspect out.",
                m.name
            )
        } else {
            format!(
                "{} has no shape {a}; it has {}.",
                m.name,
                m.aspects.join(", ")
            )
        });
    }
    let sound = match v.get("sound") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err("sound is true or false.".to_owned()),
    };
    let (start, end, video, orientation) = (
        text(v, "startImage")?,
        text(v, "endImage")?,
        text(v, "sourceVideo")?,
        text(v, "orientation")?,
    );
    let pictures: Vec<String> = match v.get("images") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(l)) if l.len() <= MAX_PICTURES => l
            .iter()
            .map(|p| p.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or("images is a list of file paths.")?,
        Some(_) => {
            return Err(format!(
                "images is a list of up to {MAX_PICTURES} file paths."
            ))
        }
    };
    let no = |given: bool, what: &str| {
        if given {
            Err(format!("{} does not take {what}.", m.name))
        } else {
            Ok(())
        }
    };

    let mut files = Files {
        index,
        private,
        inputs: Vec::new(),
        copies: Vec::new(),
    };
    let mut body = Map::new();
    if !prompt.is_empty() {
        body.insert("prompt".into(), json!(prompt));
    }
    let mut seconds = None;
    let (endpoint, price);
    match m.form {
        Form::Clip {
            seconds: (least, most, usual),
            as_text,
            start: start_field,
            end: takes_end,
            sound: has_sound,
            ..
        } => {
            no(
                !pictures.is_empty(),
                "images; a clip starts from startImage",
            )?;
            no(
                video.is_some() || orientation.is_some(),
                "sourceVideo or orientation",
            )?;
            no(sound.is_some() && !has_sound, "sound")?;
            no(end.is_some() && takes_end == End::No, "endImage")?;
            let n = match v.get("seconds") {
                None | Some(Value::Null) => u64::from(usual),
                Some(n) => n.as_u64().ok_or("seconds is a whole number.")?,
            };
            if !(u64::from(least)..=u64::from(most)).contains(&n) {
                return Err(format!(
                    "{} makes clips of {least} to {most} seconds.",
                    m.name
                ));
            }
            if end.is_some() && start.is_none() {
                return Err("endImage needs a startImage too.".to_owned());
            }
            if prompt.is_empty()
                && (start.is_none() || end.is_some() && takes_end == End::WithPrompt)
            {
                return Err("a prompt is needed here.".to_owned());
            }
            if let Some(s) = &start {
                if aspect.is_some() {
                    return Err(
                        "the clip takes its shape from startImage, so leave aspect out.".to_owned(),
                    );
                }
                files.picture("startImage", s, start_field, false, 300)?;
            }
            if let Some(e) = &end {
                files.picture("endImage", e, "end_image_url", false, 300)?;
            }
            body.insert(
                "duration".into(),
                if as_text {
                    json!(n.to_string())
                } else {
                    json!(n)
                },
            );
            // Kling 3's quality is its endpoint, not a field.
            if size.silent.is_none() {
                body.insert("resolution".into(), json!(size.name));
            }
            if let Some(a) = &aspect {
                body.insert("aspect_ratio".into(), json!(a));
            }
            if has_sound {
                body.insert("generate_audio".into(), json!(sound.unwrap_or(true)));
            }
            endpoint = if start.is_some() {
                m.from_picture
            } else {
                m.from_words.unwrap_or(m.from_picture)
            };
            price = n as f64 * m.rate(size, sound == Some(false));
            seconds = Some(n as u32);
        }
        Form::Motion => {
            no(!pictures.is_empty() || end.is_some(), "images or endImage")?;
            no(
                v.get("seconds").is_some_and(|s| !s.is_null()),
                "seconds; the clip is as long as sourceVideo",
            )?;
            let (Some(start), Some(video)) = (&start, &video) else {
                return Err(format!("{} needs startImage and sourceVideo.", m.name));
            };
            let orientation = orientation.unwrap_or_else(|| "video".to_owned());
            let most = match orientation.as_str() {
                "video" => 30.0,
                "image" => 10.0,
                _ => return Err("orientation is video or image.".to_owned()),
            };
            files.picture("startImage", start, "image_url", false, 340)?;
            let length = files.video(video, "video_url")?;
            if length > most + 0.05 {
                return Err(format!(
                    "sourceVideo is {length:.1} seconds long; with orientation {orientation} it can be up to {most:.0}."
                ));
            }
            body.insert("character_orientation".into(), json!(orientation));
            body.insert("keep_original_sound".into(), json!(sound.unwrap_or(true)));
            let n = (length.ceil() as u32).max(1);
            endpoint = m.from_picture;
            price = f64::from(n) * size.usd;
            seconds = Some(n);
        }
        Form::Picture {
            each_input,
            by_size,
        } => {
            no(
                start.is_some() || end.is_some() || video.is_some() || orientation.is_some(),
                "startImage, endImage, sourceVideo or orientation; pictures to work from go in images",
            )?;
            no(
                v.get("seconds").is_some_and(|s| !s.is_null()) || sound.is_some(),
                "seconds or sound",
            )?;
            if prompt.is_empty() {
                return Err("a prompt is needed here.".to_owned());
            }
            for p in &pictures {
                files.picture("images", p, "image_urls", true, 14)?;
            }
            body.insert("num_images".into(), json!(1));
            if by_size {
                let shape = match aspect.as_deref().and_then(ratio) {
                    Some((w, h)) => fit(w, h, size.pixels),
                    None => json!(format!("auto_{}", size.name)),
                };
                // The smallest size has no automatic shape of its own.
                let shape = if aspect.is_none() && size.name == "1K" {
                    fit(1, 1, size.pixels)
                } else {
                    shape
                };
                body.insert("image_size".into(), shape);
            } else {
                body.insert("resolution".into(), json!(size.name));
                if let Some(a) = &aspect {
                    body.insert("aspect_ratio".into(), json!(a));
                }
            }
            endpoint = if pictures.is_empty() {
                m.from_words.unwrap_or(m.from_picture)
            } else {
                m.from_picture
            };
            price = size.usd + each_input * pictures.len() as f64;
        }
    }
    Ok((
        Item {
            index,
            kind: match m.form {
                Form::Picture { .. } => MediaKind::Image,
                _ => MediaKind::Video,
            },
            model: m.id.to_owned(),
            model_name: m.name.to_owned(),
            endpoint: endpoint.to_owned(),
            prompt,
            seconds,
            resolution: size.name.to_owned(),
            price: cents(price),
            body: Value::Object(body),
            inputs: files.inputs,
            state: PaidItemState::Waiting,
            ticket: None,
            path: None,
            error: None,
            started_at: None,
            ended_at: None,
        },
        files.copies,
    ))
}

fn ratio(a: &str) -> Option<(u64, u64)> {
    let (w, h) = a.split_once(':')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// The largest picture of this shape that stays inside a price's area, in steps of 8.
fn fit(w: u64, h: u64, pixels: u64) -> Value {
    let unit = (pixels as f64 / (w * h) as f64).sqrt();
    let side = |n: u64| ((n as f64 * unit) as u64) / 8 * 8;
    json!({"width": side(w), "height": side(h)})
}

// ---- the files it starts from -------------------------------------------------------------------

struct Files<'a> {
    index: u32,
    private: &'a PrivateRoots,
    inputs: Vec<Input>,
    copies: Vec<Given>,
}

impl Files<'_> {
    /// The path, if a chat may have this file sent: a complete path on this PC, no share, no link
    /// along it, and nothing of Helm's own.
    fn admit(&self, what: &str, raw: &str) -> Result<PathBuf, String> {
        let path =
            helm_platform::pathgate::check(raw).map_err(|r| format!("{what}: {}", r.message()))?;
        helm_platform::fs::refuse_links_along(&path)
            .map_err(|_| format!("{what}: there is no such file, or it is behind a link."))?;
        if self.private.contains(&path) {
            return Err(format!("{what}: Helm's own data is not sent anywhere."));
        }
        Ok(path)
    }

    fn add(&mut self, from: PathBuf, field: &str, list: bool, mime: &str, ext: &str) {
        let to = format!("{}-{}.{ext}", self.index, self.inputs.len());
        self.inputs.push(Input {
            field: field.to_owned(),
            list,
            file: to.clone(),
            mime: mime.to_owned(),
            name: from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        });
        self.copies.push(Given { from, to });
    }

    fn picture(
        &mut self,
        what: &str,
        raw: &str,
        field: &str,
        list: bool,
        least: u32,
    ) -> Result<(), String> {
        let path = self.admit(what, raw)?;
        let unread = |_| format!("{what}: the file could not be read.");
        let mut bytes = Vec::new();
        helm_platform::fs::open_regular_no_follow(&path)
            .map_err(unread)?
            .take(25 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(unread)?;
        let p = helm_chats::shown_images::picture_from_bytes("picture", "", bytes)
            .map_err(|e| format!("{what}: {}", e.message.trim_start_matches("Picture: ")))?;
        let ext = match p.mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            _ => return Err(format!("{what}: a PNG, JPEG or WebP picture is needed.")),
        };
        let shape = f64::from(p.width) / f64::from(p.height.max(1));
        if p.width < least || p.height < least {
            return Err(format!(
                "{what} is {} by {} pixels; each side must be at least {least}.",
                p.width, p.height
            ));
        }
        if !list && !(0.4..=2.5).contains(&shape) {
            return Err(format!("{what} is too long and narrow: at most 5 to 2."));
        }
        self.add(path, field, list, p.mime, ext);
        Ok(())
    }

    fn video(&mut self, raw: &str, field: &str) -> Result<f64, String> {
        let what = "sourceVideo";
        let path = self.admit(what, raw)?;
        let mut file = helm_platform::fs::open_regular_no_follow(&path)
            .map_err(|_| format!("{what}: the file could not be read."))?;
        let size = file.metadata().map_or(u64::MAX, |m| m.len());
        if size > MAX_VIDEO {
            return Err(format!("{what} is over 100 MB."));
        }
        let length = video_seconds(&mut file, size).ok_or_else(|| {
            format!("{what}: an MP4 or MOV video is needed, and this is not one Helm can read.")
        })?;
        let mov = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mov"));
        let (mime, ext) = if mov {
            ("video/quicktime", "mov")
        } else {
            ("video/mp4", "mp4")
        };
        self.add(path, field, false, mime, ext);
        Ok(length)
    }
}

/// How long an MP4 or MOV runs, from its own header (`moov` / `mvhd`).
pub fn video_seconds(f: &mut (impl Read + Seek), size: u64) -> Option<f64> {
    /// The place and size of the first `want` box between two offsets.
    fn find(
        f: &mut (impl Read + Seek),
        mut at: u64,
        end: u64,
        want: &[u8; 4],
    ) -> Option<(u64, u64)> {
        for _ in 0..1_000 {
            if at + 8 > end {
                return None;
            }
            f.seek(SeekFrom::Start(at)).ok()?;
            let mut h = [0u8; 8];
            f.read_exact(&mut h).ok()?;
            let mut body = at + 8;
            let len = match u32::from_be_bytes(h[..4].try_into().ok()?) {
                0 => end - at,
                1 => {
                    let mut big = [0u8; 8];
                    f.read_exact(&mut big).ok()?;
                    body += 8;
                    u64::from_be_bytes(big)
                }
                n => u64::from(n),
            };
            let next = at.checked_add(len).filter(|n| *n >= body && *n <= end)?;
            if &h[4..] == want {
                return Some((body, next));
            }
            at = next;
        }
        None
    }
    let (from, to) = find(f, 0, size, b"moov")?;
    let (from, to) = find(f, from, to, b"mvhd")?;
    let mut b = vec![0u8; (to - from).min(32) as usize];
    f.seek(SeekFrom::Start(from)).ok()?;
    f.read_exact(&mut b).ok()?;
    let long = *b.first()? == 1;
    let (scale, length) = if long {
        (
            b.get(20..24)?,
            u64::from_be_bytes(b.get(24..32)?.try_into().ok()?),
        )
    } else {
        (
            b.get(12..16)?,
            u64::from(u32::from_be_bytes(b.get(16..20)?.try_into().ok()?)),
        )
    };
    let scale = u32::from_be_bytes(scale.try_into().ok()?);
    let secs = length as f64 / f64::from(scale);
    (scale > 0 && secs > 0.0 && secs.is_finite()).then_some(secs)
}

/// Copy what was checked into the run's own folder, so what is approved is what is sent.
pub fn copy_in(dir: &Path, files: &[Given]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("A file could not be copied: {e}");
    helm_core::privfs::create_private_dir_all(dir).map_err(failed)?;
    for g in files {
        let mut from = helm_platform::fs::open_regular_no_follow(&g.from).map_err(failed)?;
        let mut to = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(dir.join(&g.to))
            .map_err(failed)?;
        std::io::copy(&mut (&mut from).take(MAX_VIDEO), &mut to).map_err(failed)?;
    }
    Ok(())
}
