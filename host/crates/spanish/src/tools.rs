//! The Spanish layer's one agent tool: the lesson votes. A scheduled review reads the votes cast
//! since a date, finds the patterns, improves the extra guidance beside the built-in grammar
//! guide (the tool names its path and version), and marks the votes handled. The votes carry the
//! selection, the sentence, the whole section, the model and the guide version, so the review can
//! tell a bad model from a bad lesson.

use crate::learner::viewer_of;
use crate::render::lesson;
use crate::render::schema;
use helm_core::db::Database;
use helm_hosttools::settings_ext::chat_profile;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use serde_json::{json, Value};

/// `since` as milliseconds: a number passes through, a `YYYY-MM-DD` date is that day at midnight
/// UTC. `None` is all of them.
fn since_ms(v: Option<&Value>) -> Result<i64, ToolError> {
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n.as_i64().ok_or_else(|| {
            ToolError::refused("since is a time in milliseconds or a YYYY-MM-DD date.")
        }),
        Some(Value::String(s)) => {
            let s = s.trim();
            let mut parts = s.split('-');
            let (y, m, d) = (parts.next(), parts.next(), parts.next());
            let (Some(y), Some(m), Some(d)) = (y, m, d) else {
                return Err(ToolError::refused(
                    "since is a time in milliseconds or a YYYY-MM-DD date.",
                ));
            };
            let ok = |s: &str, n: u32| {
                s.parse::<u32>().ok().filter(|v| *v <= n).ok_or_else(|| {
                    ToolError::refused("since is a time in milliseconds or a YYYY-MM-DD date.")
                })
            };
            let (y, m, d) = (ok(y, 9999)?, ok(m, 12)?, ok(d, 31)?);
            // Days from the epoch to that date, then milliseconds: the same calendar the stamps
            // are read in, a day of room either way being harmless for a review.
            let days = days_from_civil(y, m, d);
            Ok(days * 86_400_000)
        }
        Some(_) => Err(ToolError::refused(
            "since is a time in milliseconds or a YYYY-MM-DD date.",
        )),
    }
}

/// Days from 1970-01-01 to `y`-`m`-`d` (Howard Hinnant's civil calendar algorithm).
fn days_from_civil(y: u32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn votes(ctx: &ToolCtx, a: Value) -> ToolResult {
    let db = ctx
        .services
        .get::<Database>()
        .ok_or_else(|| ToolError::refused("The votes are not available here."))?;
    let since = since_ms(a.get("since"))?;
    let limit = a
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(100)
        .clamp(1, 200);
    let handled_too = a
        .get("includeHandled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let profile = db
        .snapshot(|tx| {
            // The person the calling chat belongs to, not whoever the sidebar shows right now.
            Ok::<_, rusqlite::Error>(
                chat_profile(tx, &ctx.caller_chat_id).unwrap_or_else(|| viewer_of(tx)),
            )
        })
        .map_err(|e| ToolError::maybe(e.to_string()))?;
    let rows = db
        .snapshot(|tx| schema::votes_since(tx, &profile, since, limit, handled_too))
        .map_err(|e| ToolError::maybe(e.to_string()))?;
    let marked = match a.get("markHandled") {
        Some(Value::Array(ids)) => {
            let ids: Vec<i64> = ids.iter().filter_map(Value::as_i64).collect();
            db.write(|tx| schema::votes_mark_handled(tx, &profile, &ids))
                .map_err(|e| ToolError::maybe(e.to_string()))?
        }
        _ => 0,
    };
    let guidance = ctx.services.get::<helm_core::profile::Profile>().map(|p| {
        let path = p.dir.join(lesson::GUIDANCE_FILE);
        let version = lesson::extra_guidance(&p.dir).map(|(_, v)| v);
        json!({
            "path": path.to_string_lossy(),
            "version": version,
            "note": "Change this file to guide future lessons; put your new version number on its version: line.",
        })
    });
    Ok(json!({
        "votes": rows.iter().map(|v| json!({
            "id": v.id,
            "up": v.up,
            "reasons": v.reasons,
            "note": v.note,
            "selection": v.selection,
            "sentence": v.sentence,
            "section": lesson::section_text(&v.section.heading, &v.section.blocks),
            "model": v.model,
            "guideVersion": v.guide_version,
            "createdAt": v.created_at,
            "handled": v.handled,
        })).collect::<Vec<_>>(),
        "count": rows.len(),
        "marked": marked,
        "guidance": guidance.unwrap_or(Value::Null),
    }))
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write(
            "app_spanish_votes",
            "What the person this chat belongs to thought of each section of their \"Learn more\" Spanish lessons: up or down, with the reasons, the selection, the sentence, the section, the model and the guide version. For a scheduled review: read the votes no review has handled yet, find the patterns, improve the guidance file the answer names (and bump its version line), then mark the votes you acted on as handled.",
            json!({
                "type": "object",
                "properties": {
                    "since": {"type": ["string", "integer"], "description": "Only the votes at or after this moment: a time in milliseconds since 1970, or a date as YYYY-MM-DD (that day at midnight UTC). Left out: all of them."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "At most this many votes, oldest first. Default 100."},
                    "includeHandled": {"type": "boolean", "description": "Also the votes an earlier review handled. Default false."},
                    "markHandled": {"type": "array", "items": {"type": "integer"}, "description": "The ids of the votes you acted on, to mark them handled so the next review does not read them again."}
                },
                "additionalProperties": false
            }),
        ),
        votes,
    );
}
