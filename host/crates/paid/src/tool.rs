//! `app_make_media`: what a chat has for clips and pictures. It lists what can be made, asks for
//! some of it, and says how that stands. Asking never spends: it checks everything, works out the
//! price and shows the person a card, and only their yes starts the work.

use crate::budget::usd;
use crate::keys::{self, Service};
use crate::media;
use crate::runs::{count_words, Live, KIND};
use crate::service::Paid;
use crate::store::{self, Item, Run};
use crate::types::PaidRunState;
use helm_consent::store::{self as consent, NewRequest};
use helm_consent::AllowKinds;
use helm_core::now_ms;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use helm_ipc::AppEvent;
use serde_json::{json, Value};
use std::sync::Arc;

pub const TOOL: &str = "app_make_media";
const MAX_TITLE: usize = 80;

fn refused(why: impl Into<String>) -> ToolError {
    ToolError::refused(format!("[Helm] {}", why.into()))
}

fn paid(ctx: &ToolCtx) -> Result<Arc<Paid>, ToolError> {
    ctx.services
        .get::<Paid>()
        .ok_or_else(|| refused("Clips and pictures from a paid service are not available here."))
}

fn text<'a>(a: &'a Value, k: &str) -> &'a str {
    a[k].as_str().unwrap_or("").trim()
}

fn handle(ctx: &ToolCtx, a: Value) -> ToolResult {
    let paid = paid(ctx)?;
    match text(&a, "action") {
        "models" => models(&paid),
        "make" => make(ctx, &paid, &a),
        "status" => answer(paid.run_view(&ctx.caller_chat_id, text(&a, "runId"))),
        "stop" => answer(paid.stop_run(&ctx.caller_chat_id, text(&a, "runId"))),
        _ => Err(refused("action is models, make, status or stop.")),
    }
}

fn answer(run: Result<crate::types::PaidRun, String>) -> ToolResult {
    let run = run.map_err(refused)?;
    serde_json::to_value(run).map_err(|e| ToolError::maybe(e.to_string()))
}

fn models(paid: &Paid) -> ToolResult {
    let month = paid.budget.month().map_err(refused)?;
    let cents = |n: f64| (n * 100.0).round() / 100.0;
    Ok(json!({
        "models": media::rows(),
        "keySaved": paid.has_key(Service::Fal),
        "monthlyLimitUsd": month.limit,
        "leftThisMonthUsd": cents(month.left()),
        "note": "Prices are fal.ai's list prices. Without a resolution the usual one is made.",
    }))
}

const NO_KEY: &str = "No fal.ai key is saved, so nothing can be made yet. Call app_stage_settings with changes {\"credentials\": {\"for\": \"payg\"}} and a reason: on Approve, Helm opens the page where the user types it. Then make this call again.";

fn make(ctx: &ToolCtx, paid: &Arc<Paid>, a: &Value) -> ToolResult {
    let (Some(kinds), Some(key)) = (
        ctx.services.get::<AllowKinds>(),
        keys::read(&paid.creds, Service::Fal),
    ) else {
        return Err(refused(NO_KEY));
    };
    let title: String = text(a, "title")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() || title.chars().count() > MAX_TITLE || title.chars().any(char::is_control)
    {
        return Err(refused(format!("title is 1 to {MAX_TITLE} characters.")));
    }
    let wanted = a["items"]
        .as_array()
        .filter(|l| (1..=media::MAX_ITEMS).contains(&l.len()))
        .ok_or_else(|| refused(format!("items is a list of 1 to {}.", media::MAX_ITEMS)))?;
    let private = paid.private_roots();
    let (mut items, mut files) = (Vec::new(), Vec::new());
    for (n, v) in wanted.iter().enumerate() {
        let (item, given) = media::plan(n as u32, v, &private)
            .map_err(|why| refused(format!("Item {}: {why}", n + 1)))?;
        items.push(item);
        files.extend(given);
    }
    for i in &items {
        paid.folder(i.kind).map_err(refused)?;
    }
    let live = paid.live_prices(&key, &items).map_err(refused)?;
    if let Live::Other(now) = &live {
        for i in &mut items {
            if let Some(unit) = now.get(&i.endpoint) {
                i.price = media::cents(i.price * media::dearer(&i.endpoint, *unit));
            }
        }
    }
    let price = items.iter().map(|i| i.price).sum::<f64>();
    let month = paid.budget.month().map_err(refused)?;
    if price > month.left() + 1e-6 {
        let needed = (month.spent + month.held + price).ceil();
        return Err(refused(format!(
            "This costs about {}, and {} is left of the {} monthly limit. Make less or a cheaper model, or call app_stage_settings with changes {{\"payAsYouGo\": {{\"monthlyLimitUsd\": {needed}}}}} and a reason: the user approves it on one card, and then this call works.",
            usd(price),
            usd(month.left()),
            usd(month.limit)
        )));
    }
    let run = Run {
        id: uuid::Uuid::new_v4().to_string(),
        chat_id: ctx.caller_chat_id.clone(),
        title,
        request_id: None,
        state: PaidRunState::Waiting,
        price,
        live_price: matches!(live, Live::Same),
        items,
    };
    let other = match live {
        Live::Other(now) => Some(json!(now)),
        _ => None,
    };
    let filed = file(ctx, paid, &kinds, &run, &files, other, text(a, "reason"));
    if !matches!(&filed, Ok(f) if f.as_deref() == Some(run.id.as_str())) {
        // Refused, or this same call was answered before: the new run is not wanted.
        let _ = paid.db.write(|tx| store::forget_run(tx, &run.id));
        let _ = std::fs::remove_dir_all(paid.dir.join(&run.id));
    }
    let id = filed
        .map_err(refused)?
        .ok_or_else(|| refused("This was asked already and has gone."))?;
    let now = paid.run_view(&ctx.caller_chat_id, &id).map_err(refused)?;
    paid.changed(Some(&ctx.caller_chat_id));
    Ok(json!({
        "runId": now.run_id,
        "state": now.state,
        "priceUsd": now.price_usd,
        "note": format!(
            "The user sees a card asking to spend about {} on {}. Nothing is made before they say yes. What they answer, and later the files, reach you as notes: do not wait or ask again.",
            usd(now.price_usd),
            count_words(&run.items)
        ),
    }))
}

/// Copy the files, write the run down and show its card. Answers the run the card is about: this
/// one, or the earlier one when the same call comes again.
fn file(
    ctx: &ToolCtx,
    paid: &Paid,
    kinds: &AllowKinds,
    run: &Run,
    files: &[media::Given],
    other_price: Option<Value>,
    reason: &str,
) -> Result<Option<String>, String> {
    let dir = paid.dir.join(&run.id);
    media::copy_in(&dir, files)?;
    for i in &run.items {
        same_length(&dir, i)?;
    }
    let sql = |e: rusqlite::Error| format!("The request could not be saved: {e}");
    paid.db
        .write(|tx| store::insert_run(tx, run, now_ms()))
        .map_err(sql)?;
    let mut target = json!({ "runId": run.id });
    if let Some(now) = other_price {
        target["otherPrice"] = now;
    }
    let r = consent::request(
        &paid.db,
        kinds,
        NewRequest {
            chat_id: &ctx.caller_chat_id,
            kind: KIND,
            target: &target,
            reason: if reason.is_empty() {
                "A chat asked for these."
            } else {
                reason
            },
            evidence: "",
            grant_minutes: None,
            tool_use_id: ctx.tool_call_id.as_deref(),
        },
        now_ms(),
    )
    .map_err(|r| r.0)?;
    let about = paid
        .db
        .write(|tx| {
            if let Some(earlier) = store::run_of_request(tx, &r.id)? {
                return Ok(Some(earlier));
            }
            // A card of an earlier call whose run has since gone is not this run's card.
            let mine: bool = tx.query_row(
                "SELECT json_extract(target, '$.runId') = ?2 FROM consent_requests WHERE id = ?1",
                [&r.id, &run.id],
                |row| row.get(0),
            )?;
            if mine {
                store::set_request(tx, &run.id, &r.id)?;
            }
            Ok(mine.then(|| run.id.clone()))
        })
        .map_err(sql)?;
    ctx.events
        .emit(AppEvent::new("consent").with("chatId", ctx.caller_chat_id.clone()));
    if let Some(w) = ctx.services.get::<helm_consent::ConsentWake>() {
        w.0.notify_one();
    }
    Ok(about)
}

/// A clip billed by its source video is billed by the copy that is sent, so the copy is measured.
fn same_length(dir: &std::path::Path, i: &Item) -> Result<(), String> {
    for f in i.inputs.iter().filter(|f| f.mime.starts_with("video/")) {
        let length = std::fs::File::open(dir.join(&f.file))
            .ok()
            .and_then(|mut v| {
                let size = v.metadata().ok()?.len();
                media::video_seconds(&mut v, size)
            });
        if length.map(|s| (s.ceil() as u32).max(1)) != i.seconds {
            return Err("sourceVideo changed while it was being read. Try again.".to_owned());
        }
    }
    Ok(())
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    let mut spec = ToolSpec::write(
        TOOL,
        "Make video clips and pictures with paid models (Kling 4, Seedance, Seedream and others, through fal.ai), from a start picture or from words. Each request shows the user one card with every item's price, and nothing is made before they say yes. models: what there is, with prices, limits and what is left this month. make: title and items; answers at once with a runId. status and stop: by runId. The files are saved on this PC; their paths reach you as a note, and the user sees them in the chat.",
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["models", "make", "status", "stop"]},
                "title": {"type": "string", "maxLength": MAX_TITLE, "description": "For make: a few words for the card and the file names."},
                "reason": {"type": "string", "maxLength": 1000, "description": "For make: why, in one sentence for the user's card."},
                "items": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": media::MAX_ITEMS,
                    "description": "For make: everything wanted now, so the user answers one card.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "model": {"type": "string", "enum": media::MODELS.iter().map(|m| m.id).collect::<Vec<_>>()},
                            "prompt": {"type": "string", "maxLength": 2500, "description": "What happens, or what the picture shows. Needed unless a clip has a startImage."},
                            "startImage": {"type": "string", "description": "Full path of a PNG, JPEG or WebP on this PC: the clip's first frame."},
                            "endImage": {"type": "string", "description": "Full path: the last frame, where the model takes one."},
                            "seconds": {"type": "integer"},
                            "resolution": {"type": "string", "description": "One of the model's, from models."},
                            "aspect": {"type": "string", "description": "Such as 16:9. Not with startImage, which gives the shape."},
                            "images": {"type": "array", "items": {"type": "string"}, "maxItems": 10, "description": "For a picture model: full paths of pictures to work from."},
                            "sourceVideo": {"type": "string", "description": "For Motion Control: full path of the MP4 or MOV whose movement is copied."},
                            "orientation": {"type": "string", "enum": ["video", "image"], "description": "For Motion Control: whether the person faces as in the video (usual) or as in startImage."},
                            "sound": {"type": "boolean"}
                        },
                        "required": ["model"],
                        "additionalProperties": false
                    }
                },
                "runId": {"type": "string", "maxLength": 64, "description": "For status and stop."}
            },
            "required": ["action"],
            "additionalProperties": false
        }),
    )
    .large()
    .timeout_ms(90_000);
    // It reads files and asks fal for its prices first: nobody else's change waits for that.
    spec.self_locking = true;
    r.blocking(spec, handle);
}
