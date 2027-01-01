//! The learner's shapes: the ones the rest of the crate passes around, and the ones the interface
//! reads (exported to `ui/src/api/generated/spanish/` by `bindings.rs`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// A level of reading, from beginner to advanced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
pub enum Band {
    A1,
    A2,
    B1,
    B2,
    C1,
}

impl Band {
    pub const ALL: [Band; 5] = [Band::A1, Band::A2, Band::B1, Band::B2, Band::C1];

    pub fn as_str(self) -> &'static str {
        match self {
            Band::A1 => "A1",
            Band::A2 => "A2",
            Band::B1 => "B1",
            Band::B2 => "B2",
            Band::C1 => "C1",
        }
    }

    pub fn parse(s: &str) -> Option<Band> {
        Band::ALL.into_iter().find(|b| b.as_str() == s)
    }

    /// The next band up (the top one stays).
    pub fn next(self) -> Band {
        match self {
            Band::A1 => Band::A2,
            Band::A2 => Band::B1,
            Band::B1 => Band::B2,
            Band::B2 | Band::C1 => Band::C1,
        }
    }

    /// The word the prompt uses for the level.
    pub fn words(self) -> &'static str {
        match self {
            Band::A1 => "beginner",
            Band::A2 => "elementary",
            Band::B1 => "intermediate",
            Band::B2 => "upper intermediate",
            Band::C1 => "advanced",
        }
    }

    /// The grammar the rendering may use at this level.
    pub fn grammar(self) -> &'static str {
        match self {
            Band::A1 => "present tense, ser/estar, tener, hay, ir a + infinitive and simple questions",
            Band::A2 => "present tense, ser/estar, tener, hay, ir a + infinitive, simple questions, the preterite of common verbs, the present perfect, reflexive verbs and object pronouns",
            Band::B1 => "everything at A2, plus the imperfect, the future, the conditional and commands",
            Band::B2 => "everything at B1, plus the present subjunctive",
            Band::C1 => "any grammar",
        }
    }

    /// What this band adds to the one below it (the prompt's "you may use once or twice").
    pub fn grammar_added(self) -> &'static str {
        match self {
            Band::A1 => "the present tense and simple questions",
            Band::A2 => "the preterite of common verbs, the present perfect, reflexive verbs and object pronouns",
            Band::B1 => "the imperfect, the future, the conditional and commands",
            Band::B2 => "the present subjunctive",
            Band::C1 => "any grammar",
        }
    }

    /// The upper edge of the frequency ranks this band covers.
    pub fn rank_cutoff(self) -> u32 {
        match self {
            Band::A1 => 800,
            Band::A2 => 2_000,
            Band::B1 => 4_000,
            Band::B2 => 7_000,
            Band::C1 => u32::MAX,
        }
    }
}

/// Which Spanish the reader wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub enum Dialect {
    #[serde(rename = "es-ES")]
    #[ts(rename = "es-ES")]
    Spain,
    #[serde(rename = "es-419")]
    #[ts(rename = "es-419")]
    LatinAmerica,
}

impl Dialect {
    pub fn as_str(self) -> &'static str {
        match self {
            Dialect::Spain => "es-ES",
            Dialect::LatinAmerica => "es-419",
        }
    }

    pub fn parse(s: &str) -> Option<Dialect> {
        match s {
            "es-ES" => Some(Dialect::Spain),
            "es-419" => Some(Dialect::LatinAmerica),
            _ => None,
        }
    }

    /// The rules the prompt gives for this dialect.
    pub fn rules(self) -> &'static str {
        match self {
            Dialect::Spain => "Spain Spanish: tú (vosotros only when needed), Spain words such as ordenador, móvil, coche, zumo, patata, vale",
            Dialect::LatinAmerica => "Latin American Spanish: tú and ustedes, words such as computadora, celular, carro, jugo, papa",
        }
    }
}

/// How close to the reader's level the Spanish is pitched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Strictness {
    Gentle,
    Normal,
    Stretch,
}

impl Strictness {
    pub fn as_str(self) -> &'static str {
        match self {
            Strictness::Gentle => "gentle",
            Strictness::Normal => "normal",
            Strictness::Stretch => "stretch",
        }
    }

    pub fn parse(s: &str) -> Option<Strictness> {
        match s {
            "gentle" => Some(Strictness::Gentle),
            "normal" => Some(Strictness::Normal),
            "stretch" => Some(Strictness::Stretch),
            _ => None,
        }
    }

    /// The share of words that should be ones the reader knows.
    pub fn coverage(self) -> f32 {
        match self {
            Strictness::Gentle => 0.97,
            Strictness::Normal => 0.95,
            Strictness::Stretch => 0.90,
        }
    }
}

/// The level setting: worked out from what the reader knows, or fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub enum Level {
    #[serde(rename = "auto")]
    #[ts(rename = "auto")]
    Auto,
    A1,
    A2,
    B1,
    B2,
    C1,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "auto" => Some(Level::Auto),
            other => Band::parse(other).map(|b| match b {
                Band::A1 => Level::A1,
                Band::A2 => Level::A2,
                Band::B1 => Level::B1,
                Band::B2 => Level::B2,
                Band::C1 => Level::C1,
            }),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Auto => "auto",
            Level::A1 => "A1",
            Level::A2 => "A2",
            Level::B1 => "B1",
            Level::B2 => "B2",
            Level::C1 => "C1",
        }
    }

    /// The band this fixes, none for `auto`.
    pub fn band(self) -> Option<Band> {
        match self {
            Level::Auto => None,
            Level::A1 => Some(Band::A1),
            Level::A2 => Some(Band::A2),
            Level::B1 => Some(Band::B1),
            Level::B2 => Some(Band::B2),
            Level::C1 => Some(Band::C1),
        }
    }
}

/// What a long technical reply turns into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum LongReplies {
    Summary,
    Full,
}

/// Part of the day the layer is on: `from` and `to` are local times as `HH:MM`; a window may
/// cross midnight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EsWindow {
    pub from: String,
    pub to: String,
}

/// A person's Spanish settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsSettings {
    pub enabled: bool,
    /// `false`: nothing turns on by itself, only the chats set to "always" are shown in Spanish.
    pub every_chat: bool,
    /// `null`: all day.
    pub window: Option<EsWindow>,
    /// Off until this moment (epoch ms): "off today" sets it to the next 04:00.
    #[ts(type = "number | null")]
    pub off_until: Option<i64>,
    pub dialect: Dialect,
    pub level: Level,
    pub strictness: Strictness,
    pub long_replies: LongReplies,
    /// Whether the phone shows Spanish too.
    pub phone: bool,
    /// A local model id (`local/<server>/<model>`); `null`: picked automatically.
    pub model: Option<String>,
    /// The local model that makes the lessons (`local/<server>/<model>`); `null`: the same
    /// automatic pick as the renderings. Lessons think, so a person may prefer another model.
    pub lesson_model: Option<String>,
    /// Whether the offline translator stands in while no local model can be asked.
    pub offline: bool,
}

impl Default for EsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            every_chat: true,
            window: Some(EsWindow {
                from: "19:00".into(),
                to: "23:00".into(),
            }),
            off_until: None,
            dialect: Dialect::Spain,
            level: Level::Auto,
            strictness: Strictness::Normal,
            long_replies: LongReplies::Summary,
            phone: true,
            model: None,
            lesson_model: None,
            offline: true,
        }
    }
}

/// Why the layer is on or off for a person (and chat) right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum EsActiveReason {
    /// The chat runs on another computer, so it stays in English.
    Remote,
    ChatOff,
    ChatOn,
    Disabled,
    /// Only chosen chats are shown in Spanish, and this one was not.
    NotChosen,
    OffToday,
    OutsideWindow,
    Window,
    AllDay,
}

/// Whether the layer is on, and until when the answer holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsActive {
    pub active: bool,
    pub reason: EsActiveReason,
    /// When this answer changes by itself (epoch ms), if it does.
    #[ts(type = "number | null")]
    pub until: Option<i64>,
    /// Whether the phone shows Spanish too (the person's setting).
    pub phone: bool,
}

/// A chat's own switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum EsChatMode {
    Follow,
    On,
    Off,
}

impl EsChatMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EsChatMode::Follow => "follow",
            EsChatMode::On => "on",
            EsChatMode::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<EsChatMode> {
        match s {
            "follow" => Some(EsChatMode::Follow),
            "on" => Some(EsChatMode::On),
            "off" => Some(EsChatMode::Off),
            _ => None,
        }
    }
}

/// One count of words in a strength range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsBucket {
    pub from: u8,
    pub to: u8,
    pub count: u32,
}

/// A word the reader knows or is learning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsWordRow {
    pub lemma: String,
    pub gloss: Option<String>,
    pub strength: u8,
    /// `seed`, `basics`, `met` or `marked`.
    pub source: String,
    #[ts(type = "number | null")]
    pub known_since: Option<i64>,
    /// How many times the reader looked it up.
    pub lookups: u32,
}

/// A word from the most-looked-up list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLookupRow {
    pub lemma: String,
    pub gloss: Option<String>,
    pub count: u32,
    pub strength: u8,
}

/// The last seven days.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsWeek {
    /// Words that became known this week.
    pub learned: Vec<EsWordRow>,
    pub lookups: u32,
    /// Words the reader wrote in Spanish.
    pub words_written: u32,
    /// Messages the reader saw in Spanish.
    pub messages: u32,
}

/// Everything the Progress page shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsStats {
    pub band: Band,
    /// One line saying why that band.
    pub reason: String,
    pub known_words: u32,
    /// Tenses and forms the reader writes correctly.
    pub tenses: Vec<String>,
    pub active: EsActive,
    /// Words met, by strength: 0-19, 20-39, 40-59, 60-79, 80-100.
    pub buckets: Vec<EsBucket>,
    pub week: EsWeek,
    /// The 20 words looked up most in 30 days.
    pub most_looked_up: Vec<EsLookupRow>,
    /// Whether a starter list was imported that the reader has not looked over yet.
    pub starter_words: u32,
}

/// A page of the "words I know" list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsWordsPage {
    pub rows: Vec<EsWordRow>,
    pub total: u32,
}

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsImportResult {
    pub added: u32,
    pub already: u32,
    /// The first 20 words the bundled list does not know (added all the same).
    pub unknown: Vec<String>,
}

/// A words file the settings pane may offer to import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsImportCandidate {
    pub path: String,
    /// The folder it was found in (a skill's name).
    pub label: String,
    pub lines: u32,
}

// ---- Shapes the rest of the crate passes around (not exported to the interface) ----

/// A dictionary form found for a word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lemma {
    pub lemma: String,
    pub rank: u32,
    pub band: Band,
    /// False when the bundled list does not know the word.
    pub found: bool,
}

/// What language a text is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    English,
    Spanish,
    Mixed,
}

/// Where an event came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Desktop,
    Phone,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Desktop => "desktop",
            Source::Phone => "phone",
        }
    }
}

/// A word offered to the translator to work in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub lemma: String,
    pub gloss: Option<String>,
    /// Never met (or nearly), as against one the reader is part way through.
    pub new: bool,
}

/// What the translator is told about the reader for one rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Changes when the pitch changes, so renderings made for an older one can be told apart.
    pub version: i64,
    pub band: Band,
    pub dialect: Dialect,
    /// Dictionary forms the reader knows, most common first (at most 600).
    pub known: Vec<String>,
    pub targets: Vec<Target>,
    /// The share of words that should be known ones.
    pub coverage: f32,
    pub strictness: Strictness,
    pub grammar: &'static str,
    pub next_grammar: &'static str,
    pub band_words: &'static str,
}

impl Snapshot {
    /// How many words outside the known ones a rendering may use, for a message with this many
    /// content words.
    pub fn max_new(&self, content_words: usize) -> u32 {
        let n = ((content_words as f32 / 25.0).round() as i64).clamp(2, 6) as u32;
        match self.strictness {
            Strictness::Gentle => (n / 2).max(1),
            Strictness::Normal => n,
            Strictness::Stretch => ((n as f32 * 1.5).ceil() as u32).min(9),
        }
    }
}

/// A word the translator used that is not in the known list, with the dictionary form it named
/// for it in context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Glossed {
    pub surface: String,
    pub lemma: String,
    pub gloss: Option<String>,
}

/// One word of a rendering, against the reader's current strengths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub surface: String,
    /// The surface in lower case, accents kept: `esta` and `está` are different words.
    pub key: String,
    pub lemma: String,
    pub strength: u8,
    /// Below the known line: underlined, with a gloss on hover.
    pub weak: bool,
    /// Never met or nearly.
    pub new: bool,
    /// Counts toward the known share (not a name, a number or a word kept from the English).
    pub counted: bool,
    pub gloss: Option<String>,
    /// The other dialect's word for it, when there is one.
    pub variant: Option<String>,
}

/// A rendering read against the reader's strengths.
#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    pub tokens: Vec<Token>,
    /// The share of counted words that are known (1 when nothing is counted).
    pub known_share: f32,
    /// Distinct dictionary forms among the counted words that are new.
    pub new_lemmas: Vec<String>,
    pub counted: usize,
}

/// What the reader did with one message on screen.
#[derive(Clone, Debug)]
pub struct View {
    pub chat_id: Option<String>,
    pub message_id: Option<i64>,
    /// Every dictionary form in the message.
    pub lemmas: Vec<String>,
    /// The message stayed on screen long enough to count as read.
    pub seen: bool,
    /// Words whose gloss was looked up.
    pub hovered: Vec<String>,
    /// Selections translated, each as the dictionary forms in it.
    pub spans: Vec<Vec<String>>,
    /// The words that were below the known line when the message was shown.
    pub weak_at_view: Vec<String>,
    pub source: Source,
}

/// What the reader wrote in Spanish in one message.
#[derive(Clone, Debug)]
pub struct Writing {
    pub chat_id: Option<String>,
    pub message_id: Option<i64>,
    /// Words written correctly (accents ignored), as dictionary forms.
    pub ok: Vec<String>,
    pub wrong: Vec<String>,
    /// Tenses and forms used correctly.
    pub grammar: Vec<String>,
    pub words: u32,
    pub sentences: u32,
    pub source: Source,
}
