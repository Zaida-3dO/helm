//! The rendering ops. Window only: no agent tool reads or writes them.
//!
//! | op | args | result |
//! |---|---|---|
//! | `es_render` | `{chatId, ids, force?, again?, mode?}` | `{renderings: EsRendering[]}`; answers at once from the cache, else `pending` and a job is queued; `force` shows the Spanish although the view is off, `again` translates again whatever is cached, `mode: "full"` asks for the whole reply rather than a summary |
//! | `es_events` | `{chatId, messageId, seen, hovered, spans, source?}` | `{}`; what the reader did with one message: `hovered` are dictionary forms, `spans` the selected texts |
//! | `es_span` | `{chatId?, text, to}` | `EsSpanAnswer`; `to` is `en` or `es`; the quick answer first, then that of the chat's own model |
//! | `es_span_get` | `{id}` | `EsSpanAnswer` |
//! | `es_offline` | `{fetch?}` | `EsOffline`: where the offline translator's download stands; `fetch` starts it now |
//! | `es_word` | `{sentence, words, english?, chatId?}` | `EsWordMeaning`: the stored entries when every word is there, else `pending`; `improving` while the chat's own model is asked for better ones; `again` asks past a refusal |
//! | `es_english` | `{chatId, text}` | `EsEnglish`: what the reader typed, in English for the agent; waits for the chat's own model, so the sender calls it before `chat_send` |
//! | `es_lesson` | `{selection, sentence?, english?, again?}` | `EsLessonAnswer`: the stored lesson when it is ready, else `pending` and a job is queued; `again` is "Make it again" |
//! | `es_lesson_vote` | `{lessonId, section, up, reasons?, note?}` | `{}`; the reader's up or down on one section, stored with the selection, the sentence, the section, the model and the guide version |
//!
//! Events are `spanish` with a `what`: `rendering` (`chatId`, `ids`: these rows have an answer
//! now, read them again), `span` (`id`: a selection has its answer), `word` (`sha`: a
//! sentence's word answers moved), `offline` (read `es_offline` again) and `lesson` (`id`, `sha`, `stage`: `chips`, `section`,
//! `done` or `failed` — a lesson moved, read it again).

use super::plan;
use super::service::{word_key, RenderOpts, Renderer};
use super::types::EsRenderAnswer;
use crate::learner::types::Source;
use crate::learner::viewer_of;
use helm_ipc::{ApiError, OpClass, OpCtx, OpRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// The most messages one `es_render` call may ask about.
const MAX_IDS: usize = 50;

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("es_render", OpClass::Blocking, |ctx, args| {
        let a: RenderArgs = parse(args)?;
        if a.ids.len() > MAX_IDS {
            return Err(ApiError::bad_args(format!(
                "Ask about at most {MAX_IDS} messages at a time."
            )));
        }
        if a.mode.as_deref().is_some_and(|m| m != "full") {
            return Err(ApiError::bad_args("mode is \"full\" or left out."));
        }
        let (r, who) = reader(ctx)?;
        let renderings = r.render(
            &who,
            &a.chat_id,
            &a.ids,
            RenderOpts {
                force: a.force.unwrap_or(false),
                again: a.again.unwrap_or(false),
                translate_all: a.mode.is_some(),
            },
        );
        to_value(&EsRenderAnswer { renderings })
    })
    .blocking("es_events", OpClass::Blocking, |ctx, args| {
        let a: EventsArgs = parse(args)?;
        let source = match a.source.as_deref() {
            None | Some("desktop") => Source::Desktop,
            Some("phone") => Source::Phone,
            Some(_) => return Err(ApiError::bad_args("source is \"desktop\" or \"phone\".")),
        };
        let (r, who) = reader(ctx)?;
        let hovered: Vec<String> = a.hovered.into_iter().take(100).collect();
        let spans: Vec<String> = a.spans.into_iter().take(20).collect();
        r.view(
            &who,
            &a.chat_id,
            a.message_id,
            a.seen,
            &hovered,
            &spans,
            source,
        )
        .map_err(ApiError::internal)?;
        Ok(json!({}))
    })
    .blocking("es_span", OpClass::Blocking, |ctx, args| {
        let a: SpanArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        let answer = r
            .span(&who, &a.text, &a.to, a.chat_id.as_deref(), None)
            .map_err(ApiError::bad_args)?;
        to_value(&answer)
    })
    .blocking("es_span_get", OpClass::Blocking, |ctx, args| {
        let a: SpanGetArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        let answer = r.span_get(&who, a.id).map_err(ApiError::bad_args)?;
        to_value(&answer)
    })
    .blocking("es_english", OpClass::Blocking, |ctx, args| {
        let a: EnglishArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        to_value(&r.to_english(&who, &a.chat_id, &a.text))
    })
    .blocking("es_offline", OpClass::Blocking, |ctx, args| {
        let a: OfflineArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        to_value(&r.offline_state(&who, a.fetch))
    })
    .blocking("es_speech_state", OpClass::Blocking, |ctx, _| {
        let (r, who) = reader(ctx)?;
        let dialect = dialect_of(&r, &who);
        to_value(&super::speech::state(dialect.as_deref()))
    })
    .blocking("es_speak", OpClass::Blocking, |ctx, args| {
        let a: SpeakArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        let dialect = dialect_of(&r, &who);
        let st = super::speech::state(dialect.as_deref());
        if !st.available {
            return Err(ApiError::new(
                "unavailable",
                "There is no voice service on this computer.",
            ));
        }
        use base64::Engine as _;
        match super::speech::speak(&a.text, &st.voice) {
            Ok(bytes) => {
                Ok(json!({ "bytes": base64::engine::general_purpose::STANDARD.encode(bytes) }))
            }
            Err(e) => Err(ApiError::new("unavailable", e)),
        }
    })
    .blocking("es_word", OpClass::Blocking, |ctx, args| {
        let a: WordArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        if a.again.unwrap_or(false) {
            // Past a refusal: drop the pause so the sentence is asked about again.
            let sha = plan::sha_of(a.sentence.trim());
            r.unpause_word(&word_key(&sha));
        }
        let words: Vec<String> = a.words.iter().take(40).cloned().collect();
        let answer = r
            .word_meaning(
                &who,
                &a.sentence,
                &words,
                a.english.as_deref(),
                a.chat_id.as_deref(),
            )
            .map_err(ApiError::bad_args)?;
        to_value(&answer)
    })
    .blocking("es_lesson", OpClass::Blocking, |ctx, args| {
        let a: LessonArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        let answer = r
            .lesson(
                &who,
                &a.selection,
                a.sentence.as_deref(),
                a.english.as_deref(),
                a.again.unwrap_or(false),
                a.chat_id.as_deref(),
            )
            .map_err(ApiError::bad_args)?;
        to_value(&answer)
    })
    .blocking("es_lesson_vote", OpClass::Blocking, |ctx, args| {
        let a: LessonVoteArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        r.vote(
            &who,
            a.lesson_id,
            a.section,
            a.up,
            &a.reasons,
            a.note.as_deref(),
        )
        .map_err(ApiError::bad_args)?;
        Ok(json!({}))
    });
}

/// The reader's dialect, for the voice the card asks for.
fn dialect_of(r: &Renderer, who: &str) -> Option<String> {
    r.db()
        .snapshot(|tx| {
            Ok::<_, rusqlite::Error>(crate::settings::load(tx, who).dialect.as_str().to_owned())
        })
        .ok()
}

/// The renderer and the profile that is reading on this computer.
fn reader(ctx: &OpCtx) -> Result<(Arc<Renderer>, String), ApiError> {
    let r = ctx.services.need::<Renderer>()?;
    let who = r
        .db()
        .snapshot(|tx| Ok::<_, rusqlite::Error>(viewer_of(tx)))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((r, who))
}

fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, ApiError> {
    serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RenderArgs {
    chat_id: String,
    ids: Vec<i64>,
    #[serde(default)]
    force: Option<bool>,
    #[serde(default)]
    again: Option<bool>,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EventsArgs {
    chat_id: String,
    message_id: i64,
    #[serde(default)]
    seen: bool,
    #[serde(default)]
    hovered: Vec<String>,
    #[serde(default)]
    spans: Vec<String>,
    #[serde(default)]
    source: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpeakArgs {
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WordArgs {
    sentence: String,
    words: Vec<String>,
    #[serde(default)]
    english: Option<String>,
    #[serde(default)]
    again: Option<bool>,
    #[serde(default, rename = "chatId")]
    chat_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpanArgs {
    #[serde(default)]
    chat_id: Option<String>,
    text: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EnglishArgs {
    chat_id: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpanGetArgs {
    id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineArgs {
    #[serde(default)]
    fetch: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LessonArgs {
    selection: String,
    #[serde(default)]
    sentence: Option<String>,
    #[serde(default)]
    english: Option<String>,
    #[serde(default)]
    again: Option<bool>,
    #[serde(default, rename = "chatId")]
    chat_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LessonVoteArgs {
    lesson_id: i64,
    section: i64,
    up: bool,
    #[serde(default)]
    reasons: Vec<String>,
    #[serde(default)]
    note: Option<String>,
}
