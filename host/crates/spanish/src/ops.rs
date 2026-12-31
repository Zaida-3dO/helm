//! The Spanish layer's `api` ops that belong to the learner and the settings. Window only: no
//! agent tool reads or writes them (a chat reaches the settings through `app_update_settings`).
//!
//! | op | args | result |
//! |---|---|---|
//! | `es_state` | `{chatId?}` | `EsActive`: whether the layer is on for the person reading now (for that chat), why, and until when |
//! | `es_settings_get` | `{}` | the person's `EsSettings` |
//! | `es_settings_save` | `{settings}` | strict save of the whole record, then it |
//! | `es_chat_set` | `{chatId, mode}` | `mode` is `follow`, `on` or `off`; answers with the chat's `EsActive` |
//! | `es_stats` | `{}` | `EsStats`: the Progress page |
//! | `es_words` | `{filter?, query?, limit?, offset?}` | `{rows: EsWordRow[], total}`; `filter` is `all`, `starter` or `learned` |
//! | `es_word_mark` | `{lemma, known}` | the reader says they know a word, or do not; answers with the dictionary form used |
//! | `es_word_info` | `{words}` | `{rows}`: the bundled word table's entries for those forms — the dictionary form, what the form is in plain words, the part of speech, a noun's gender and up to three meanings |
//! | `es_import_candidates` | `{}` | `{candidates: EsImportCandidate[]}`: word files found among the person's own files |
//! | `es_import` | `{text?, path?, basics?}` | `EsImportResult`; `path` must be one of the candidates |
//!
//! Events are `spanish` with a `what`: `state` (the answer for someone may have changed; read it
//! again) and `words` (the words the reader knows changed).

use crate::learner::import;
use crate::learner::types::{EsActive, EsChatMode, EsImportResult};
use crate::learner::viewer_of;
use crate::settings::{self, Spanish};
use helm_ipc::{ApiError, AppEvent, OpClass, OpCtx, OpRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_IMPORT_TEXT: usize = 200_000;
const MAX_PAGE: usize = 500;

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("es_state", OpClass::Blocking, |ctx, args| {
        let a: StateArgs = parse(args)?;
        to_value(&state(ctx, a.chat_id.as_deref())?)
    })
    .blocking("es_settings_get", OpClass::Blocking, |ctx, _| {
        let sp = svc(ctx)?;
        let s = sp
            .db()
            .snapshot(|tx| Ok::<_, rusqlite::Error>(settings::load(tx, &viewer_of(tx))))
            .map_err(internal)?;
        to_value(&s)
    })
    .blocking("es_settings_save", OpClass::Maintenance, |ctx, args| {
        let a: SaveArgs = parse(args)?;
        let s = settings::parse_strict(&a.settings).map_err(ApiError::bad_args)?;
        let sp = svc(ctx)?;
        sp.db()
            .write(|tx| settings::save(tx, &viewer_of(tx), &s))
            .map_err(internal)?;
        sp.settings_changed();
        to_value(&s)
    })
    .blocking("es_chat_set", OpClass::Maintenance, |ctx, args| {
        let a: ChatSetArgs = parse(args)?;
        let mode = EsChatMode::parse(&a.mode).ok_or_else(|| {
            ApiError::bad_args(format!(
                "\"{}\" is not a mode: use \"follow\", \"on\" or \"off\".",
                a.mode
            ))
        })?;
        let sp = svc(ctx)?;
        sp.db()
            .write(|tx| settings::set_chat_mode(tx, &a.chat_id, mode).map_err(Failed))
            .map_err(|Failed(m)| ApiError::bad_args(m))?;
        sp.settings_changed();
        ctx.events.emit(
            AppEvent::new("spanish")
                .with("what", "state")
                .with("chatId", a.chat_id.clone()),
        );
        to_value(&state(ctx, Some(&a.chat_id))?)
    })
    .blocking("es_stats", OpClass::Blocking, |ctx, _| {
        let sp = svc(ctx)?;
        let now = helm_core::now_ms();
        let (who, active) = sp
            .db()
            .snapshot(|tx| {
                let who = viewer_of(tx);
                let active = settings::effective(tx, &who, None, now, &**sp.zone());
                Ok::<_, rusqlite::Error>((who, active))
            })
            .map_err(internal)?;
        to_value(
            &sp.learner
                .stats(&who, active, now)
                .map_err(ApiError::internal)?,
        )
    })
    .blocking("es_words", OpClass::Blocking, |ctx, args| {
        let a: WordsArgs = parse(args)?;
        let sp = svc(ctx)?;
        let who = reader(&sp)?;
        let page = sp
            .learner
            .words(
                &who,
                a.filter.as_deref().unwrap_or("all"),
                a.query.as_deref().unwrap_or(""),
                a.limit.unwrap_or(100).clamp(1, MAX_PAGE),
                a.offset.unwrap_or(0),
                helm_core::now_ms(),
            )
            .map_err(ApiError::internal)?;
        to_value(&page)
    })
    .blocking("es_word_mark", OpClass::Maintenance, |ctx, args| {
        let a: MarkArgs = parse(args)?;
        let sp = svc(ctx)?;
        let who = reader(&sp)?;
        let lemma = sp
            .learner
            .mark(&who, &a.lemma, a.known, helm_core::now_ms())
            .map_err(ApiError::bad_args)?;
        ctx.events
            .emit(AppEvent::new("spanish").with("what", "words"));
        Ok(json!({ "lemma": lemma }))
    })
    .blocking("es_word_info", OpClass::Blocking, |_ctx, args| {
        let a: WordInfoArgs = parse(args)?;
        let table = crate::lexicon::word_table();
        let rows: Vec<Value> = a
            .words
            .iter()
            .take(60)
            .flat_map(|w| {
                let w = w.trim();
                table.readings(w).into_iter().map(move |i| {
                    json!({
                        "word": w,
                        "lemma": i.lemma,
                        "rank": i.rank,
                        "pos": i.pos,
                        "gender": i.gender,
                        "senses": i.senses,
                        "formDesc": i.form_desc,
                    })
                })
            })
            .collect();
        Ok(json!({ "rows": rows }))
    })
    .blocking("es_import_candidates", OpClass::Blocking, |ctx, _| {
        let sp = svc(ctx)?;
        let who = reader(&sp)?;
        let dir = ctx
            .services
            .need::<helm_core::profile::Profile>()?
            .dir
            .clone();
        to_value(&json!({ "candidates": import::candidates(&dir, &who) }))
    })
    .blocking("es_import", OpClass::Maintenance, |ctx, args| {
        let a: ImportArgs = parse(args)?;
        if a.text.is_none() && a.path.is_none() && a.basics != Some(true) {
            return Err(ApiError::bad_args(
                "Give a list to import: text, a path from the offered files, or basics.",
            ));
        }
        let sp = svc(ctx)?;
        let who = reader(&sp)?;
        let now = helm_core::now_ms();
        let mut total = EsImportResult::default();
        let mut add = |r: EsImportResult| {
            total.added += r.added;
            total.already += r.already;
            for w in r.unknown {
                if total.unknown.len() < 20 {
                    total.unknown.push(w);
                }
            }
        };
        if let Some(path) = &a.path {
            let dir = ctx
                .services
                .need::<helm_core::profile::Profile>()?
                .dir
                .clone();
            if !import::candidates(&dir, &who)
                .iter()
                .any(|c| &c.path == path)
            {
                return Err(ApiError::bad_args(
                    "That file is not one of the word lists offered.",
                ));
            }
            let text =
                import::read_words_file(std::path::Path::new(path)).map_err(ApiError::bad_args)?;
            add(sp
                .learner
                .import_text(&who, &text, now)
                .map_err(ApiError::internal)?);
        }
        if let Some(text) = &a.text {
            if text.len() > MAX_IMPORT_TEXT {
                return Err(ApiError::bad_args("That list is too long to import."));
            }
            add(sp
                .learner
                .import_text(&who, text, now)
                .map_err(ApiError::internal)?);
        }
        if a.basics == Some(true) {
            add(sp
                .learner
                .import_basics(&who, now)
                .map_err(ApiError::internal)?);
        }
        ctx.events
            .emit(AppEvent::new("spanish").with("what", "words"));
        to_value(&total)
    });
}

/// Whether the layer is on for the person reading now, for a chat or in general.
fn state(ctx: &OpCtx, chat_id: Option<&str>) -> Result<EsActive, ApiError> {
    let sp = svc(ctx)?;
    let now = helm_core::now_ms();
    sp.db()
        .snapshot(|tx| {
            Ok::<_, rusqlite::Error>(settings::effective(
                tx,
                &viewer_of(tx),
                chat_id,
                now,
                &**sp.zone(),
            ))
        })
        .map_err(internal)
}

/// The profile that is reading on this computer.
fn reader(sp: &Spanish) -> Result<String, ApiError> {
    sp.db()
        .snapshot(|tx| Ok::<_, rusqlite::Error>(viewer_of(tx)))
        .map_err(internal)
}

/// A refusal from inside a write, to tell it apart from a database failure.
struct Failed(String);

impl From<rusqlite::Error> for Failed {
    fn from(e: rusqlite::Error) -> Self {
        Failed(e.to_string())
    }
}

fn internal(e: rusqlite::Error) -> ApiError {
    ApiError::internal(e.to_string())
}

fn svc(ctx: &OpCtx) -> Result<Arc<Spanish>, ApiError> {
    ctx.services.need::<Spanish>()
}

fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, ApiError> {
    serde_json::from_value(args).map_err(|e| ApiError::bad_args(e.to_string()))
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, ApiError> {
    serde_json::to_value(v).map_err(|e| ApiError::internal(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StateArgs {
    #[serde(default)]
    chat_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    settings: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChatSetArgs {
    chat_id: String,
    mode: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WordsArgs {
    #[serde(default)]
    filter: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MarkArgs {
    lemma: String,
    known: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WordInfoArgs {
    words: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImportArgs {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    basics: Option<bool>,
}
