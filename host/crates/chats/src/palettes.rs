//! Each person's colour settings on each PC, so a message can be shown in the colour of the PC it
//! was written on. The settings are listed, not finished colours: whoever shows them solves them
//! against its own light or dark page.
//!
//! This PC's are read live. Another PC's come from what it last said of itself, which is kept, so
//! they are known while it is off.

use std::collections::HashMap;

use helm_hosttools::{ToolCtx, ToolError, ToolResult};
use helm_ipc::{ApiError, OpCtx};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::sender;

/// One person's colours on one PC.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Palette {
    pub profile_id: String,
    pub person_id: String,
    pub name: String,
    pub device_id: String,
    pub device_name: String,
    pub theme: String,
    pub accent_hue: Option<u16>,
    pub second_hue: Option<u16>,
    pub tint: String,
    pub contrast: String,
    /// When they last wrote from that PC.
    pub last_used_at: Option<i64>,
}

/// This PC's profiles: `(id, name, hub person or empty, whether it is the home one)`. The table is
/// another crate's, and a database without it has nobody.
fn profiles(conn: &Connection) -> Vec<(String, String, String, bool)> {
    let read = || -> rusqlite::Result<Vec<_>> {
        let mut st = conn.prepare(
            "SELECT id, name, COALESCE(hub_person_id, ''), is_home FROM profiles ORDER BY name",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect()
    };
    read().unwrap_or_default()
}

/// What this PC's people have set here.
pub fn own(conn: &Connection) -> Vec<Palette> {
    let Some((device_id, device_name)) = sender::this_pc(conn) else {
        return Vec::new();
    };
    let pref = |key: &str| helm_core::prefs::read(conn, key);
    let colours = pref("customColours").unwrap_or_default();
    let theme = pref("interfaceTheme")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "default".to_owned());
    let used = sender::last_used_here(conn);
    profiles(conn)
        .into_iter()
        .map(|(id, name, person_id, home)| {
            // With no profile chosen the window saves under "default": that is the home one's.
            let set = colours
                .get(&id)
                .or_else(|| home.then(|| colours.get("default")).flatten());
            let text = |key: &str, otherwise: &str| {
                set.and_then(|c| c.get(key))
                    .and_then(Value::as_str)
                    .unwrap_or(otherwise)
                    .to_owned()
            };
            let hue = |key: &str| {
                set.and_then(|c| c.get(key))
                    .and_then(Value::as_u64)
                    .and_then(|h| u16::try_from(h).ok())
            };
            Palette {
                accent_hue: hue("accentHue"),
                second_hue: hue("secondHue"),
                tint: text("tint", "none"),
                contrast: text("contrast", "standard"),
                last_used_at: used.get(&id).copied(),
                profile_id: id,
                person_id,
                name,
                device_id: device_id.clone(),
                device_name: device_name.clone(),
                theme: theme.clone(),
            }
        })
        .collect()
}

/// Hub person → profile of this PC, to name another PC's people as this one does.
fn local_profiles(conn: &Connection) -> HashMap<String, String> {
    profiles(conn)
        .into_iter()
        .filter(|p| !p.2.is_empty())
        .map(|p| (p.2, p.0))
        .collect()
}

/// This PC's palettes and those the other PCs last sent.
pub fn all(conn: &Connection) -> Vec<Palette> {
    let mut out = own(conn);
    let local = local_profiles(conn);
    let others = || -> rusqlite::Result<Vec<(String, String, String)>> {
        let mut st = conn.prepare(
            "SELECT uid, name, hello FROM devices WHERE is_self = 0 AND hello IS NOT NULL",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    };
    for (uid, device, hello) in others().unwrap_or_default() {
        let sent: Vec<Palette> = serde_json::from_str::<Value>(&hello)
            .ok()
            .and_then(|mut h| serde_json::from_value(h["palettes"].take()).ok())
            .unwrap_or_default();
        out.extend(sent.into_iter().map(|mut p| {
            if let Some(id) = local.get(&p.person_id) {
                p.profile_id = id.clone();
            }
            p.device_id = uid.clone();
            p.device_name = device.clone();
            p
        }));
    }
    out
}

/// Name each message's `from` as this PC's [`all`] does, for a reader outside the app.
pub(crate) fn name_senders(conn: &Connection, messages: &mut [Value]) {
    let local = local_profiles(conn);
    for from in messages.iter_mut().filter_map(|m| m.get_mut("from")) {
        let person = from.as_object_mut().and_then(|f| f.remove("personId"));
        if let Some(id) = person.and_then(|p| local.get(p.as_str()?)) {
            from["profileId"] = json!(id);
        }
    }
}

/// The `app_palettes` tool.
pub(crate) fn tool(ctx: &ToolCtx, _: Value) -> ToolResult {
    let db = ctx
        .services
        .need::<helm_core::db::Database>()
        .map_err(|e| ToolError::maybe(e.message))?;
    let palettes = db
        .snapshot(|tx| Ok::<_, rusqlite::Error>(all(tx)))
        .map_err(|e| ToolError::maybe(e.to_string()))?;
    Ok(json!({ "palettes": palettes }))
}

/// The `palettes` op.
pub(crate) fn op(ctx: &OpCtx, _: Value) -> Result<Value, ApiError> {
    let db = ctx.services.need::<helm_core::db::Database>()?;
    // The window also needs to know who is reading: this PC, and the profile it is on.
    let out = db
        .snapshot(|tx| {
            let active = helm_core::prefs::read(tx, "activeProfile");
            let active = active.as_ref().and_then(Value::as_str);
            let all_of_them = profiles(tx);
            let me = all_of_them
                .iter()
                .find(|p| Some(p.0.as_str()) == active)
                .or_else(|| all_of_them.iter().find(|p| p.3));
            Ok::<_, rusqlite::Error>(json!({
                "palettes": all(tx),
                "selfDevice": sender::this_pc(tx).map(|p| p.0),
                "selfProfile": me.map(|p| p.0.clone()),
                "selfPerson": me.map(|p| p.2.clone()).unwrap_or_default(),
            }))
        })
        .map_err(crate::ops::sql)?;
    Ok(out)
}
