//! Gather only: a per-chat switch the user turns on from the composer, and their own chat's
//! agent may switch too. While it is on the chat only collects what the user sends into a list;
//! it acts on nothing until the switch is off. It outranks the working mode and any nudge that
//! says carry on, so a run-to-completion chat asked to gather stays still: the stop judge never
//! looks at its turn ends (`stoproute` skips them) and each dispatched turn carries the line
//! below instead of acting.
//!
//! One row per chat in `chat_gather_modes`: who set it ("user" or "agent"), why, when, and
//! whether the chat has been told the switch went off yet (`told_off`): a chat that goes quiet
//! about the change on its next turn gets the end line once, then silence.

use helm_core::db::Database;
use helm_hosttools::{CallOrigin, HostToolRegistry, ToolCtx, ToolError, ToolSpec};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::{json, Value};

/// The switch as the UI shows it. No generated TypeScript: the UI declares this small shape.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GatherView {
    pub on: bool,
    /// Who last changed it: `user` or `agent`; none while the chat has no row.
    pub set_by: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// When it was last changed (epoch ms).
    pub since: Option<i64>,
}

/// The body of [`ON_LINE`], shared with [`ON_NOTE`] so a running turn is told the same rules.
macro_rules! gather_body {
    () => {
        concat!(
    "Collect each item into a numbered list and answer each message in one short line (\"Got it: ",
    "3 items so far.\"). Reading to understand an item is fine. When the user says they are ",
    "finished, list every item back, grouped and without duplicates, and wait. Gather only ends ",
    "when the user turns it off, or when you turn it off with app_gather_mode (on: false) after ",
    "the user gives an explicit go or a condition they set is met; quote that go or condition in ",
    "reason."
)
    };
}

/// The line a turn carries every turn while gather only is on.
pub const ON_LINE: &str = concat!(
    "[Helm \u{b7} Gather only] The user turned on gather only for this chat. It outranks the ",
    "working mode and any message telling you to carry on. Do not act on what the user sends: no ",
    "edits, builds, commands that change anything, messages to other chats, or crews. ",
    gather_body!()
);

/// Into a running turn at the moment the user switches it on: finish what is open, start nothing
/// new, then gather. Carries [`GATHER_BODY`] so the rules arrive with the news.
pub const ON_NOTE: &str = concat!(
    "[Helm \u{b7} Gather only] The user just turned on gather only. Finish the step you are on, ",
    "start nothing new, and from now on only collect the user's items. ",
    gather_body!()
);

/// The end line: said once, on the turn after the switch went off, so the chat knows it may act
/// on what it collected.
pub const OFF_LINE: &str =
    "[Helm \u{b7} Gather only] Gather only is off now. Act on the collected \
    items as the user's message says; the working mode applies again.";

/// The switch for one chat, as the UI sees it (off with no row).
pub fn view(tx: &Transaction<'_>, chat_id: &str) -> rusqlite::Result<GatherView> {
    let row: Option<(i64, String, Option<String>, i64)> = tx
        .query_row(
            "SELECT gather, set_by, reason, set_at FROM chat_gather_modes WHERE chat_id = ?1",
            [chat_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(match row {
        None => GatherView {
            on: false,
            set_by: None,
            reason: None,
            since: None,
        },
        Some((gather, set_by, reason, set_at)) => GatherView {
            on: gather == 1,
            set_by: Some(set_by),
            reason,
            since: Some(set_at),
        },
    })
}

/// Whether the switch is on. A read error says off: the chat works as it always did.
pub fn is_on(tx: &Transaction<'_>, chat_id: &str) -> bool {
    tx.query_row(
        "SELECT gather FROM chat_gather_modes WHERE chat_id = ?1",
        [chat_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(0)
        == 1
}

/// Move the switch. `false` when it already stood where asked (who set it and why stay as they
/// were). Turning off leaves `told_off` at 0 so the chat hears the end line on its next turn.
pub fn set(
    tx: &Transaction<'_>,
    chat_id: &str,
    on: bool,
    by: &str,
    reason: Option<&str>,
    now: i64,
) -> rusqlite::Result<bool> {
    let wanted = i64::from(on);
    Ok(tx.execute(
        "INSERT INTO chat_gather_modes (chat_id, gather, set_by, reason, set_at, told_off)
         VALUES (?1, ?2, ?3, ?4, ?5, ?2)
         ON CONFLICT(chat_id) DO UPDATE SET gather = ?2, set_by = ?3, reason = ?4, set_at = ?5,
                                            told_off = ?2
         WHERE chat_gather_modes.gather <> ?2",
        params![chat_id, wanted, by, reason, now],
    )? > 0)
}

/// The line this turn carries: [`ON_LINE`] every turn while on; [`OFF_LINE`] once after the
/// switch went off (and nothing after that); `None` when there is nothing to say.
pub fn turn_line(db: &Database, chat_id: &str) -> Option<String> {
    db.write(|tx| {
        let row: Option<(i64, i64)> = tx
            .query_row(
                "SELECT gather, told_off FROM chat_gather_modes WHERE chat_id = ?1",
                [chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Ok::<_, rusqlite::Error>(None),
            Some((1, _)) => Ok(Some(ON_LINE.to_owned())),
            Some((_, 1)) => Ok(None),
            Some(_) => {
                tx.execute(
                    "UPDATE chat_gather_modes SET told_off = 1 WHERE chat_id = ?1",
                    [chat_id],
                )?;
                Ok(Some(OFF_LINE.to_owned()))
            }
        }
    })
    .ok()
    .flatten()
}

pub const DESCRIPTION: &str = "Switch this chat's gather only. While on you collect what the user sends into a numbered list and act on nothing: no edits, builds, messages to other chats or crews. Turn it on when the user asks you to only collect; turn it off only after their explicit go or when a condition they set is met, and quote that go or condition in reason. Takes effect from your next turn.";

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "on": {"type": "boolean", "description": "true to gather only, false to act again."},
            "reason": {"type": "string", "description": "One plain sentence, 1-500 characters: what was asked of you, or the user's go if switching off."}
        },
        "required": ["on", "reason"],
        "additionalProperties": false
    })
}

/// The tool's checks and write, without delivery: `(on, changed)`. Only the chat's own agent may
/// switch it, and every change names its reason.
pub fn apply_tool(
    db: &Database,
    chat_id: &str,
    is_child: bool,
    origin: CallOrigin,
    args: &Value,
    now: i64,
) -> Result<(bool, bool), ToolError> {
    if is_child || origin == CallOrigin::Subagent {
        return Err(ToolError::refused(
            "Only the chat's own agent can switch gather only, not a sub-agent.",
        ));
    }
    let on = args
        .get("on")
        .and_then(Value::as_bool)
        .ok_or_else(|| ToolError::refused("on must be true or false"))?;
    let reason = args.get("reason").and_then(Value::as_str).unwrap_or("");
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > 500 {
        return Err(ToolError::refused(
            "reason must be one plain sentence of 1-500 characters",
        ));
    }
    let changed = db
        .write(|tx| set(tx, chat_id, on, "agent", Some(reason), now))
        .map_err(|e| ToolError::maybe(e.to_string()))?;
    Ok((on, changed))
}

pub fn register_host_tools(r: &mut HostToolRegistry) {
    r.blocking(
        ToolSpec::write("app_gather_mode", DESCRIPTION, schema()),
        |ctx: &ToolCtx, args| {
            let db = ctx
                .services
                .get::<Database>()
                .ok_or_else(|| ToolError::refused("Gather only is not available here."))?;
            let now = helm_core::now_ms();
            let chat = ctx.caller_chat_id.clone();
            let (on, changed) = apply_tool(&db, &chat, ctx.is_child, ctx.origin, &args, now)?;
            if changed {
                if let Some(rt) = ctx.services.get::<helm_chats::ChatRuntime>() {
                    rt.add_context_row(
                        &chat,
                        helm_chats::types::ContextKind::Notice,
                        &format!(
                            "Gather only is {}: the agent switched it ({})",
                            if on { "on" } else { "off" },
                            args.get("reason")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                        ),
                    );
                }
                ctx.events
                    .emit(helm_ipc::AppEvent::new("gather_mode").with("chatId", json!(chat)));
            }
            Ok(json!({"on": on, "changed": changed, "appliesFrom": "next turn"}))
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::db::{Database, MigrationRegistry};
    use std::sync::Arc;

    fn env() -> (tempfile::TempDir, Arc<Database>, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        reg.initializer("gatekeeper", crate::store::init);
        let db = Arc::new(Database::open(&dir.path().join("t.db"), &reg).unwrap());
        let chat = db
            .write(|tx| helm_chats::store::create_chat(tx, "C:/w", None, None, 1))
            .unwrap();
        (dir, db, chat)
    }

    #[test]
    fn gather_only_is_said_every_turn_and_its_end_once() {
        let (_d, db, chat) = env();
        assert_eq!(
            db.snapshot(|tx| view(tx, &chat)).unwrap(),
            GatherView {
                on: false,
                set_by: None,
                reason: None,
                since: None
            }
        );

        // The user turns it on: the line rides every turn until it goes off.
        assert!(db
            .write(|tx| set(tx, &chat, true, "user", None, 10))
            .unwrap());
        let v = db.snapshot(|tx| view(tx, &chat)).unwrap();
        assert_eq!(
            (v.on, v.set_by.as_deref(), v.since),
            (true, Some("user"), Some(10))
        );
        assert_eq!(turn_line(&db, &chat).as_deref(), Some(ON_LINE));
        assert_eq!(turn_line(&db, &chat).as_deref(), Some(ON_LINE));

        // Asked again it is unchanged: who set it and when stay as they were.
        assert!(!db
            .write(|tx| set(tx, &chat, true, "agent", Some("again"), 20))
            .unwrap());
        let v = db.snapshot(|tx| view(tx, &chat)).unwrap();
        assert_eq!((v.set_by.as_deref(), v.since), (Some("user"), Some(10)));

        // The agent's tool: sub-agents are refused, an empty reason is refused, and switching off
        // needs the user's go quoted in reason.
        let args = json!({"on": true, "reason": "The user asked me to collect first."});
        let e = apply_tool(&db, &chat, true, CallOrigin::Subagent, &args, 30).unwrap_err();
        assert!(e.text().contains("sub-agent"));
        let e = apply_tool(
            &db,
            &chat,
            false,
            CallOrigin::Agent,
            &json!({"on": false, "reason": "   "}),
            30,
        )
        .unwrap_err();
        assert!(e.text().contains("reason"));
        let (on, changed) = apply_tool(
            &db,
            &chat,
            false,
            CallOrigin::Agent,
            &json!({"on": false, "reason": "The user said go ahead with all three."}),
            30,
        )
        .unwrap();
        assert_eq!((on, changed), (false, true));
        let v = db.snapshot(|tx| view(tx, &chat)).unwrap();
        assert_eq!(
            (v.on, v.set_by.as_deref(), v.reason.as_deref()),
            (
                false,
                Some("agent"),
                Some("The user said go ahead with all three.")
            )
        );

        // Off is said once on the next turn, then silence.
        assert_eq!(turn_line(&db, &chat).as_deref(), Some(OFF_LINE));
        assert_eq!(turn_line(&db, &chat), None);
        // A chat with no row has nothing to say, and is not on for the stop judge.
        assert_eq!(turn_line(&db, "no-such-chat"), None);
        db.write(|tx| set(tx, &chat, true, "user", None, 40))
            .unwrap();
        assert!(db
            .snapshot(|tx| Ok::<bool, rusqlite::Error>(is_on(tx, &chat)))
            .unwrap());
    }

    #[test]
    fn the_tool_registers_under_its_reserved_name() {
        let mut r = HostToolRegistry::new();
        register_host_tools(&mut r);
        assert!(r.contains("app_gather_mode"));
        assert!(!r.get("app_gather_mode").unwrap().spec.availability.children);
    }
}
