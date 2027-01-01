//! The shapes of a rendering the interface reads (exported to `ui/src/api/generated/spanish/`).

use crate::learner::types::Band;
use serde::{Deserialize, Serialize};
use std::path::Path;
use ts_rs::TS;

/// Where a rendering stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum EsRenderState {
    /// The Spanish is ready.
    Ready,
    /// A translation is on its way; the English shows meanwhile.
    Pending,
    /// There is no local model to ask right now, so the message stays in English.
    Waiting,
    /// The translation did not work; the message stays in English.
    Failed,
    /// The layer is off for this chat or this message is not shown in Spanish.
    Off,
}

/// How a message was put into Spanish.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum EsMode {
    /// The whole reply, translated.
    Full,
    /// A long or technical reply as a short Spanish summary; the English follows under a fold.
    Summary,
    /// The reader's own English message, said in Spanish.
    Own,
    /// The reader's own Spanish message, with accents restored and mistakes marked.
    OwnSpanish,
}

impl EsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EsMode::Full => "full",
            EsMode::Summary => "summary",
            EsMode::Own => "own",
            EsMode::OwnSpanish => "ownSpanish",
        }
    }

    pub fn parse(s: &str) -> Option<EsMode> {
        match s {
            "full" => Some(EsMode::Full),
            "summary" => Some(EsMode::Summary),
            "own" => Some(EsMode::Own),
            "ownSpanish" => Some(EsMode::OwnSpanish),
            _ => None,
        }
    }
}

/// One word of a rendering the reader may hover: the ones below the known line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsWord {
    /// As written in the Spanish.
    pub surface: String,
    /// The surface in lower case, accents kept: what to match words against. `esta` and `está`
    /// are different words, so each has its own entry.
    pub key: String,
    /// The dictionary form.
    pub lemma: String,
    /// A short English meaning.
    pub gloss: Option<String>,
    /// 0 to 100, now.
    pub strength: u8,
    /// Below the known line.
    pub weak: bool,
    /// Never met, or nearly.
    pub is_new: bool,
    /// The other dialect's word for it, when there is one.
    pub variant: Option<String>,
}

/// A word of the reader's own Spanish that was wrong, and what it should be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsFix {
    pub written: String,
    pub fixed: String,
}

/// What the check of a rendering found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsCheck {
    /// The share of the words that were known ones (0 to 1).
    pub known: f32,
    /// Words that were new to the reader.
    pub new: u32,
    /// How many times the translator was asked.
    pub attempts: u32,
    /// Whether the rendering met the target.
    pub passed: bool,
}

/// One message in Spanish, or why it is not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsRendering {
    #[ts(type = "number")]
    pub message_id: i64,
    pub state: EsRenderState,
    /// One plain sentence saying why, when there is no Spanish.
    pub reason: Option<String>,
    /// The reader may still ask for this one although the layer did not put it into Spanish on its
    /// own: true when it arrived while the view was off (an older message, or one from outside the
    /// hours). The interface then still offers "Show in Spanish" for it.
    #[serde(default)]
    pub askable: bool,
    pub mode: Option<EsMode>,
    /// The Spanish, with code, paths and links exactly as written.
    pub spanish: Option<String>,
    /// The words of it below the known line, each once.
    pub words: Vec<EsWord>,
    /// Wrong words of the reader's own Spanish.
    pub fixes: Vec<EsFix>,
    /// Which pitch the rendering was made for; it changes when the reader's level does.
    #[ts(type = "number")]
    pub version: i64,
    pub band: Option<Band>,
    pub check: Option<EsCheck>,
    /// A quick one from the offline translator: the local model's replaces it when it can be asked.
    #[serde(default)]
    pub rough: bool,
}

impl EsRendering {
    /// No Spanish for this message, and why.
    pub fn without(message_id: i64, state: EsRenderState, reason: Option<String>) -> Self {
        Self {
            message_id,
            state,
            reason,
            askable: false,
            mode: None,
            spanish: None,
            words: Vec::new(),
            fixes: Vec::new(),
            version: 0,
            band: None,
            check: None,
            rough: false,
        }
    }
}

/// The answer to `es_render`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsRenderAnswer {
    pub renderings: Vec<EsRendering>,
}

/// What one word of a sentence means in it, and the words that go with it: the word card's
/// in-sentence answer. `en` is the whole sentence in English, with the part standing for the unit
/// wrapped in ⟦ and ⟧ when the answer can point at it reliably.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsWordUnit {
    /// The word asked about, as written in the sentence.
    pub key: String,
    /// The words of the sentence that carry this one's meaning, as written, with "…" where a gap is.
    pub unit: String,
    /// What the unit means in this sentence.
    pub meaning: String,
    /// What the word asked about means by itself, when the unit is more than it.
    #[serde(default)]
    pub own: Option<String>,
    /// Other meanings the unit can have elsewhere, never repeating `meaning`.
    pub other: Vec<String>,
    pub en: Option<String>,
    /// The quick one, from the offline translator: the chat's own model replaces it.
    #[serde(default)]
    pub rough: bool,
}

/// The word card's answer for one sentence: ready entries, or why there are none yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsWordMeaning {
    pub sha: String,
    pub state: EsRenderState,
    pub reason: Option<String>,
    pub units: Vec<EsWordUnit>,
    /// The chat's own model is being asked for a better answer than a rough one here.
    pub improving: bool,
}

/// A selection translated on its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsSpanAnswer {
    #[ts(type = "number")]
    pub id: i64,
    pub state: EsRenderState,
    pub text: Option<String>,
    pub reason: Option<String>,
    /// The quick one, from the offline translator.
    #[serde(default)]
    pub rough: bool,
    /// The chat's own model is being asked for a better one.
    #[serde(default)]
    pub improving: bool,
}

/// What the reader typed, in English for the agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsEnglish {
    /// None when there is nothing to put into English (or it could not be, see `failed`).
    pub english: Option<String>,
    /// From the offline translator: the chat's own model did not answer.
    pub rough: bool,
    /// It is Spanish and nothing could put it into English: it goes as it was typed.
    pub failed: bool,
}

/// Where the offline translator's download stands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsOffline {
    /// Its files are here: it can translate.
    pub ready: bool,
    pub downloading: bool,
    /// How much of it is here, in megabytes, and how much there is.
    pub done_mb: u32,
    pub total_mb: u32,
    /// One plain sentence saying why the download did not work.
    pub reason: Option<String>,
}

// ---- The lesson ("Learn more") ----

/// What kind of part a selection splits into: a word, a unit that belongs together, a turn of
/// phrase, or a sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum EsLessonPartKind {
    Word,
    Unit,
    Phrase,
    Sentence,
}

/// One part of a selection: a chip on top of the lesson, and the section below it explains it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonPart {
    /// The part as written in the selection.
    pub text: String,
    pub kind: EsLessonPartKind,
}

/// One Spanish piece with its English under it (`pieces`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonPiece {
    pub es: String,
    pub en: String,
}

/// One stretch of the English in a compare, in English order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonMatch {
    pub en: String,
    /// The place of the Spanish part it says; `None` for English with no word in the Spanish.
    pub of: Option<u32>,
}

/// One node of a small arrow drawing of who does what to whom (`roles`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonRoleNode {
    pub es: String,
    pub en: String,
}

/// One form of a table, with the changing ending highlighted by the interface; `marked` is the
/// reader's own form when the selection shows one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonForm {
    pub form: String,
    pub marked: bool,
}

/// One example: the Spanish with a speaker, the English quieter under it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonExample {
    pub es: String,
    pub en: String,
}

/// One block of a section, as the model filled it in and the checks let it through. The model picks
/// from these fixed shapes and fills them in as data; the interface draws them. Never any HTML or
/// SVG the model wrote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EsLessonBlock {
    /// What the part means here. Always first.
    Meaning { text: String },
    /// How it is built: Spanish pieces in a row, the English of each under it.
    Pieces { parts: Vec<EsLessonPiece> },
    /// Spanish above English with lines between the matching parts, where the order or the number
    /// of words differs.
    Compare {
        spanish: Vec<String>,
        english: Vec<EsLessonMatch>,
    },
    /// A small arrow drawing of who does what to whom.
    Roles { nodes: Vec<EsLessonRoleNode> },
    /// A few forms with the changing ending highlighted.
    Table {
        lemma: String,
        forms: Vec<EsLessonForm>,
    },
    /// Up to three simple pictures from the bundled set, only when they help.
    Scene { icons: Vec<String> },
    /// The gotcha, or how English misleads.
    WatchOut { text: String },
    /// Two or three examples with a speaker.
    Examples { items: Vec<EsLessonExample> },
}

impl EsLessonBlock {
    /// Whether the block draws something (pieces, compare, roles, table or scene): every section
    /// where one helps has at least one.
    pub fn drawn(&self) -> bool {
        matches!(
            self,
            EsLessonBlock::Pieces { .. }
                | EsLessonBlock::Compare { .. }
                | EsLessonBlock::Roles { .. }
                | EsLessonBlock::Table { .. }
                | EsLessonBlock::Scene { .. }
        )
    }

    /// The block's words, counted for the length bounds.
    pub fn words(&self) -> usize {
        let count = |s: &str| s.split_whitespace().count();
        match self {
            EsLessonBlock::Meaning { text } => count(text),
            EsLessonBlock::Pieces { parts } => {
                parts.iter().map(|p| count(&p.es) + count(&p.en)).sum()
            }
            EsLessonBlock::Compare { spanish, english } => {
                spanish.iter().map(|s| count(s)).sum::<usize>()
                    + english.iter().map(|m| count(&m.en)).sum::<usize>()
            }
            EsLessonBlock::Roles { nodes } => {
                nodes.iter().map(|n| count(&n.es) + count(&n.en)).sum()
            }
            EsLessonBlock::Table { lemma, forms } => {
                count(lemma) + forms.iter().map(|f| count(&f.form)).sum::<usize>()
            }
            EsLessonBlock::Scene { icons } => icons.len(),
            EsLessonBlock::WatchOut { text } => count(text),
            EsLessonBlock::Examples { items } => {
                items.iter().map(|i| count(&i.es) + count(&i.en)).sum()
            }
        }
    }
}

/// One section of a lesson: one part of the selection, explained in blocks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonSection {
    /// The part this section explains, as written.
    pub heading: String,
    /// What that part is in English here.
    #[serde(default)]
    pub en: Option<String>,
    pub blocks: Vec<EsLessonBlock>,
}

/// The reader's vote on one section: up or down, changed at most once per section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonVote {
    /// Which section of the lesson (its place among the sections).
    #[ts(type = "number")]
    pub section: i64,
    pub up: bool,
}

/// The answer to `es_lesson`: the stored lesson when there is one, `pending` while it is being
/// made, and an event says when each part of it arrives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EsLessonAnswer {
    #[ts(type = "number")]
    pub id: i64,
    pub state: EsRenderState,
    /// One plain sentence saying why there is no lesson, when there is none yet.
    pub reason: Option<String>,
    pub selection: String,
    pub sentence: Option<String>,
    /// The parts (chips) once they are in; empty while they are being made.
    pub parts: Vec<EsLessonPart>,
    /// How many parts the lesson will explain: the chips' count once they are in, 0 before.
    pub parts_total: usize,
    /// The sections made so far, in order; more arrive while the lesson is pending.
    pub sections: Vec<EsLessonSection>,
    /// The reader's vote on each section so far.
    pub votes: Vec<EsLessonVote>,
    /// The model that made it, and the grammar guide's version beside it.
    pub model: Option<String>,
    pub guide_version: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
}

/// Write the rendering bindings into `dir`. Returns the file names written.
pub fn export(dir: &Path) -> Result<Vec<String>, String> {
    EsRenderAnswer::export_all_to(dir).map_err(|e| e.to_string())?;
    EsSpanAnswer::export_all_to(dir).map_err(|e| e.to_string())?;
    // Nothing else references these, so their files are written by name.
    EsWordMeaning::export_all_to(dir).map_err(|e| e.to_string())?;
    EsOffline::export_all_to(dir).map_err(|e| e.to_string())?;
    EsEnglish::export_all_to(dir).map_err(|e| e.to_string())?;
    crate::render::speech::EsSpeechState::export_all_to(dir).map_err(|e| e.to_string())?;
    EsLessonAnswer::export_all_to(dir).map_err(|e| e.to_string())?;
    Ok([
        EsCheck::ident(),
        EsEnglish::ident(),
        EsFix::ident(),
        EsLessonAnswer::ident(),
        EsLessonBlock::ident(),
        EsLessonMatch::ident(),
        EsLessonExample::ident(),
        EsLessonForm::ident(),
        EsLessonPart::ident(),
        EsLessonPartKind::ident(),
        EsLessonPiece::ident(),
        EsLessonRoleNode::ident(),
        EsLessonSection::ident(),
        EsLessonVote::ident(),
        EsMode::ident(),
        EsOffline::ident(),
        EsRenderAnswer::ident(),
        EsRenderState::ident(),
        EsRendering::ident(),
        EsSpanAnswer::ident(),
        EsWord::ident(),
        EsWordMeaning::ident(),
        EsWordUnit::ident(),
        crate::render::speech::EsSpeechState::ident(),
    ]
    .into_iter()
    .map(|n| format!("{n}.ts"))
    .collect())
}
