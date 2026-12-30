//! Which of a person's PCs takes a channel, for a chat to see and to change: the
//! `app_channel_pc` host tool, and [`take`], which switches a channel on here when this PC is the
//! one chosen (from this PC or, with the hub's `channel_take` frame, from another).

use crate::client::LineHandle;
use crate::{people, telegram, voice};
use helm_core::db::Database;
use helm_core::profile::Profile;
use helm_hosttools::{HostToolRegistry, ToolCtx, ToolError, ToolResult, ToolSpec};
use helm_ipc::{AppEvent, EventSink, Services};
use serde_json::{json, Value};

const TOOL: &str = "app_channel_pc";
/// The hub feature that lets a pin name another PC, or only ask how things stand.
const FEATURE: &str = "route_choose";

/// Switch `channel` (`telegram` or `voice`) on for `profile_id` on this PC, and tell the hub when
/// that changed anything. `false`: it was on already, or it is no such channel.
pub(crate) fn take(
    services: &Services,
    events: &dyn EventSink,
    profile_id: &str,
    channel: &str,
) -> Result<bool, String> {
    let profile = services.get::<Profile>().ok_or("Helm is still starting.")?;
    let changed = match channel {
        "telegram" => {
            let path = people::telegram_paths(&profile.dir, profile_id).policy;
            let mut f = telegram::load_file(&path);
            let changed = f.take_telegram != Some(true);
            f.take_telegram = Some(true);
            if changed {
                telegram::save_policy(&path, f).map_err(|_| "The switch could not be saved.")?;
            }
            changed
        }
        "voice" => {
            let path = people::voice_paths(&profile.dir, profile_id).policy;
            let mut f = voice::load_file(&path);
            let changed = f.take_voice != Some(true);
            f.take_voice = Some(true);
            if changed {
                voice::save_policy(&path, &f).map_err(|_| "The switch could not be saved.")?;
            }
            changed
        }
        _ => false,
    };
    if changed {
        events.emit(AppEvent::new("device_changed"));
    }
    Ok(changed)
}

/// What a call asks for.
#[derive(Debug, PartialEq, Eq)]
enum Ask<'a> {
    Show,
    This,
    Auto,
    Named(&'a str),
}

fn ask(args: &Value) -> Ask<'_> {
    let pc = args.get("pc").and_then(Value::as_str).unwrap_or("").trim();
    match pc.to_ascii_lowercase().as_str() {
        "" => Ask::Show,
        "this" => Ask::This,
        "auto" => Ask::Auto,
        _ => Ask::Named(pc),
    }
}

/// The hub frame for it. `Err`: the hub is too old to do it, in words for the chat.
fn frame(ask: &Ask<'_>, person: &str, channel: &str, chooses: bool) -> Result<Value, String> {
    let mut f = json!({ "type": "route_pin", "personId": person, "channel": channel });
    match ask {
        Ask::This => {}
        Ask::Auto => f["clear"] = json!(true),
        Ask::Show | Ask::Named(_) if !chooses => {
            return Err(
                "The home hub is an older version: from here it can only be told \"this\" or \
                 \"auto\". Updating the hub adds the rest."
                    .into(),
            )
        }
        Ask::Show => f["show"] = json!(true),
        Ask::Named(name) => f["machine"] = json!(name),
    }
    Ok(f)
}

async fn channel_pc(ctx: ToolCtx, args: Value) -> ToolResult {
    let channel = match args.get("channel").and_then(Value::as_str) {
        Some("voice") => "voice",
        _ => "telegram",
    };
    let db = ctx
        .services
        .get::<Database>()
        .ok_or_else(|| ToolError::refused("Helm's database is not available."))?;
    let wanted = args
        .get("person")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let profile = db
        .snapshot(|tx| match wanted {
            None => helm_profiles::store::profile_of_chat(tx, &ctx.caller_chat_id),
            Some(who) => Ok(helm_profiles::store::list(tx)?
                .into_iter()
                .find(|p| p.id == who || p.name.eq_ignore_ascii_case(who))),
        })
        .ok()
        .flatten()
        .ok_or_else(|| {
            ToolError::refused("There is no such person here: the profiles setting lists them.")
        })?;
    let person = profile.hub_person_id.clone().ok_or_else(|| {
        ToolError::refused(format!(
            "{} is not linked to a person on the home hub, so no messages are routed for them.",
            profile.name
        ))
    })?;
    let line = ctx
        .services
        .get::<LineHandle>()
        .ok_or_else(|| ToolError::refused("Helm is not connected to the home hub."))?;
    let ask = ask(&args);
    let f = frame(&ask, &person, channel, line.has_feature(FEATURE)).map_err(ToolError::refused)?;
    let answer = line.request(f).await.map_err(ToolError::refused)?;
    let mut out = json!({ "channel": channel, "person": profile.name });
    if ask == Ask::This {
        take(&ctx.services, &*ctx.events, &profile.id, channel).map_err(ToolError::refused)?;
        out["now"] = json!("this PC");
    } else if let Some(pcs) = answer.get("machines").filter(|m| m.is_array()) {
        // The list was made before this PC took the channel, so "this" answers without it.
        out["pcs"] = pcs.clone();
        let off = pcs
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["pinned"] == true && p["on"] == false);
        if let (Ask::Named(_), Some(name)) = (&ask, off.and_then(|p| p["name"].as_str())) {
            out["note"] = json!(format!(
                "{name} is off. It takes these messages once Helm is open there; until then another PC does, if one can."
            ));
        }
    }
    Ok(out)
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.async_tool(
        ToolSpec::write(
            TOOL,
            "See or choose which PC takes a person's messages from their phone. channel: telegram \
             (default) or voice. pc: \"this\" for this PC, another PC's name as the answer lists \
             it, or \"auto\" to let the hub decide again; left out, nothing changes and the answer \
             tells how it is now. person: whose messages, by name; left out, this chat's person. \
             Answers pcs: each with name, on (Helm is open and connected there), takes (it is \
             switched on for this channel), pinned (it was chosen) and now (the next message goes \
             there). To put a choice back, call it again with what was pinned before.",
            json!({
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "enum": ["telegram", "voice"] },
                    "pc": { "type": "string", "maxLength": 120 },
                    "person": { "type": "string", "maxLength": 120 }
                },
                "additionalProperties": false
            }),
        )
        .self_locking()
        .timeout_ms(35_000),
        channel_pc,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_becomes_the_frame_the_hub_understands() {
        let base = |more: Value| {
            let mut f = json!({"type": "route_pin", "personId": "7", "channel": "telegram"});
            f.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            f
        };
        // (pc, a hub that lets a PC be named, one that does not)
        for (pc, new, old) in [
            (json!(null), Some(json!({"show": true})), None),
            (json!("this"), Some(json!({})), Some(json!({}))),
            (
                json!("Auto"),
                Some(json!({"clear": true})),
                Some(json!({"clear": true})),
            ),
            (json!(" Desk "), Some(json!({"machine": "Desk"})), None),
        ] {
            let args = json!({ "pc": pc });
            let got = |chooses| frame(&ask(&args), "7", "telegram", chooses).ok();
            assert_eq!(got(true), new.map(base), "{args}");
            assert_eq!(got(false), old.map(base), "{args}");
        }
    }
}
