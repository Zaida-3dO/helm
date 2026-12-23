//! The ops behind Settings > Image generation (the renderer only; agents use the settings key and
//! `app_make_image`).

use crate::comfy;
use crate::ext::EVENT;
use crate::settings::{self, Settings};
use crate::workflow;
use crate::ImageGen;
use helm_ipc::{ApiError, AppEvent, OpClass, OpCtx, OpRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn svc(ctx: &OpCtx) -> Result<Arc<ImageGen>, ApiError> {
    ctx.services.need::<ImageGen>()
}

fn view(s: &Settings) -> Value {
    json!({
        "settings": s.to_json(),
        "defaultOutputFolder": settings::default_output_folder().to_string_lossy(),
    })
}

pub(crate) fn get(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    Ok(view(&svc(ctx)?.settings()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    settings: Value,
}

/// Save the fields to change, under the same rules as the settings key.
pub(crate) fn save(ctx: &OpCtx, v: Value) -> Result<Value, ApiError> {
    let a: SaveArgs = serde_json::from_value(v)
        .map_err(|_| ApiError::bad_args("Expected {settings}: the fields to change."))?;
    let svc = svc(ctx)?;
    let saved = svc
        .db
        .write(|tx| {
            let before = settings::load(tx);
            Ok::<_, rusqlite::Error>(
                match settings::apply_patch(&before, &a.settings, svc.private_roots()) {
                    Ok(after) => settings::save(tx, &after).map(|_| Ok(after))?,
                    Err(why) => Err(why),
                },
            )
        })
        .map_err(|_| ApiError::internal("The image generation settings could not be saved."))?
        .map_err(ApiError::bad_args)?;
    ctx.events.emit(AppEvent::new(EVENT));
    Ok(view(&saved))
}

/// `class` made safe for one part of an address.
fn path_part(class: &str) -> String {
    class
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Reach ComfyUI, read its version and card, and check it has every node the default model's
/// workflow uses. A failure is an answer (`ok: false`), so the page shows it beside the button.
pub(crate) fn test(ctx: &OpCtx, _args: Value) -> Result<Value, ApiError> {
    let svc = svc(ctx)?;
    let s = svc.settings();
    let c = svc.comfy(&s.base_url);
    let stats = match c.get("/system_stats", svc.limits.reach) {
        Ok(r) if r.ok() => r.body,
        Ok(r) => {
            return Ok(
                json!({"ok": false, "message": format!("Something at {} answered {}, but it is not ComfyUI.", s.base_url, r.status), "missingNodes": []}),
            )
        }
        Err(_) => {
            return Ok(
                json!({"ok": false, "message": format!("ComfyUI does not answer at {}. Start it, then test again.", s.base_url), "missingNodes": []}),
            )
        }
    };
    let (version, card) = comfy::read_stats(&stats);
    let mut out = json!({"ok": true, "missingNodes": []});
    let mut parts = vec![match &version {
        Some(v) => format!("ComfyUI {v} answers."),
        None => "ComfyUI answers.".to_owned(),
    }];
    if let Some(v) = version {
        out["version"] = json!(v);
    }
    if let Some(card) = &card {
        out["device"] = json!(card.name);
        out["freeGb"] = json!(comfy::gb(card.free_to_comfy).parse::<f64>().unwrap_or(0.0));
        out["totalGb"] = json!(comfy::gb(card.total).parse::<f64>().unwrap_or(0.0));
        parts.push(format!(
            "{}: {} of {} GB free to ComfyUI.",
            card.name,
            comfy::gb(card.free_to_comfy),
            comfy::gb(card.total)
        ));
    }
    let graph = match s.model(None) {
        Ok(m) if m.workflow.is_empty() => Ok(workflow::builtin()),
        Ok(m) => workflow::read_file(&m.workflow),
        Err(e) => Err(e),
    };
    match graph {
        Err(why) => {
            out["ok"] = json!(false);
            parts.push(why);
        }
        Ok(graph) => {
            let mut missing = Vec::new();
            for class in workflow::class_types(&graph) {
                let known = c
                    .get(
                        &format!("/object_info/{}", path_part(&class)),
                        comfy::MANAGE,
                    )
                    .map(|r| r.ok() && r.body.get(&class).is_some())
                    .unwrap_or(false);
                if !known {
                    missing.push(class);
                }
            }
            if !missing.is_empty() {
                out["ok"] = json!(false);
                parts.push(format!(
                    "This ComfyUI lacks nodes the default model needs: {}. Update ComfyUI or install them.",
                    missing.join(", ")
                ));
            }
            out["missingNodes"] = json!(missing);
        }
    }
    out["message"] = json!(parts.join(" "));
    Ok(out)
}

pub fn register_ops(reg: &mut OpRegistry) {
    reg.blocking("image_gen_get", OpClass::Blocking, get)
        .blocking("image_gen_save", OpClass::Maintenance, save)
        .blocking("image_gen_test", OpClass::Blocking, test);
}
