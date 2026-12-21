//! The rendering ops. Window only: no agent tool reads or writes them.
//!
//! | op | args | result |
//! |---|---|---|
//! | `es_render` | `{chatId, ids, force?, again?, mode?}` | `{renderings: EsRendering[]}`; answers at once from the cache, else `pending` and a job is queued; `force` shows the Spanish although the view is off, `again` translates again whatever is cached, `mode: "full"` asks for the whole reply rather than a summary |
//! | `es_events` | `{chatId, messageId, seen, hovered, spans, source?}` | `{}`; what the reader did with one message: `hovered` are dictionary forms, `spans` the selected texts |
//! | `es_span` | `{chatId?, text, to}` | `EsSpanAnswer`; `to` is `en` or `es` |
//! | `es_span_get` | `{id}` | `EsSpanAnswer` |
//!
//! Events are `spanish` with a `what`: `rendering` (`chatId`, `ids`: these rows have an answer
//! now, read them again) and `span` (`id`: a selection has its answer).

use super::service::{RenderOpts, Renderer};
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
            .span(&who, &a.text, &a.to, None)
            .map_err(ApiError::bad_args)?;
        to_value(&answer)
    })
    .blocking("es_span_get", OpClass::Blocking, |ctx, args| {
        let a: SpanGetArgs = parse(args)?;
        let (r, who) = reader(ctx)?;
        let answer = r.span_get(&who, a.id).map_err(ApiError::bad_args)?;
        to_value(&answer)
    });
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
struct SpanArgs {
    #[serde(default)]
    #[allow(dead_code)]
    chat_id: Option<String>,
    text: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpanGetArgs {
    id: i64,
}
