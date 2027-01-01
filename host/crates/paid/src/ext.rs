//! `payAsYouGo`: the limit, the chats' switch, the picker's models and the output folder, as a key
//! chats read and change through `app_get_settings` and `app_update_settings`, with the usual
//! notice and Undo. The two parts that let chats spend more are staged for the person to approve;
//! turning them down is not. The keys are no part of it.

use crate::service::Paid;
use crate::store::{self, Settings, MAX_LIMIT, MAX_MODELS};
use helm_hosttools::{SettingsExtension, StagedPart};
use helm_ipc::AppEvent;
use rusqlite::Transaction;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub const KEY: &str = "payAsYouGo";

fn raises(before: &Value, after: &Value) -> bool {
    after.as_f64().unwrap_or(f64::MAX) > before.as_f64().unwrap_or(0.0)
}

fn allows(before: &Value, after: &Value) -> bool {
    after == &Value::Bool(true) && before != after
}

const STAGED: &[StagedPart] = &[
    StagedPart::loosening(
        "monthlyLimitUsd",
        "Chats could then spend more of your money each month.",
        raises,
    ),
    StagedPart::loosening(
        "chatsMayUse",
        "Chats could then start work that costs you money without asking.",
        allows,
    ),
];

/// Merge `patch` (only the fields to change, or null for the usual models and folder) into
/// `current`, and check the result.
pub(crate) fn apply_patch(
    current: &Settings,
    patch: &Value,
    private: &[PathBuf],
) -> Result<Settings, String> {
    let mut s = current.clone();
    let fields = match patch {
        Value::Null => {
            let base = Settings::default();
            s.models = base.models;
            s.output_folder = base.output_folder;
            return Ok(s);
        }
        Value::Object(o) => o,
        _ => return Err("payAsYouGo is an object with the fields to change.".into()),
    };
    for (k, v) in fields {
        match k.as_str() {
            "monthlyLimitUsd" => {
                s.monthly_limit_usd = v
                    .as_f64()
                    .filter(|n| (0.0..=MAX_LIMIT).contains(n))
                    .map(|n| (n * 100.0).round() / 100.0)
                    .ok_or_else(|| format!("monthlyLimitUsd is 0 to {MAX_LIMIT} dollars."))?;
            }
            "chatsMayUse" => {
                s.chats_may_use = v.as_bool().ok_or("chatsMayUse is true or false.")?;
            }
            "models" => {
                let list = v
                    .as_array()
                    .filter(|l| l.len() <= MAX_MODELS)
                    .ok_or_else(|| {
                        format!("models is a list of up to {MAX_MODELS} OpenRouter model ids.")
                    })?;
                s.models.clear();
                for m in list {
                    let m = store::model_name(m.as_str().ok_or("Each model is an id.")?)?;
                    if !s.models.contains(&m) {
                        s.models.push(m);
                    }
                }
            }
            "outputFolder" => {
                let raw = v.as_str().ok_or("outputFolder is a folder's full path.")?;
                s.output_folder = helm_imagegen::settings::check_folder(raw, private)?;
            }
            other => return Err(format!("{other} is not part of payAsYouGo.")),
        }
    }
    Ok(s)
}

struct PaidKey {
    /// `None` in a build without the service: the key is still listed and checked.
    paid: Option<Arc<Paid>>,
}

pub fn settings_extension(paid: Option<Arc<Paid>>) -> Arc<dyn SettingsExtension> {
    Arc::new(PaidKey { paid })
}

impl PaidKey {
    fn private(&self) -> &[PathBuf] {
        self.paid.as_ref().map_or(&[], |p| p.private.as_slice())
    }
}

fn unsaved(e: rusqlite::Error) -> String {
    format!("The pay as you go settings could not be saved: {e}")
}

impl SettingsExtension for PaidKey {
    fn keys(&self) -> Vec<&'static str> {
        vec![KEY]
    }

    fn describe(&self, key: &str) -> Option<Value> {
        (key == KEY).then(|| {
            json!({
                "type": "object",
                "merge": true,
                "default": Settings::default().to_json(),
                "about": "Settings > Pay as you go: text models billed by the answer through OpenRouter, and clips and pictures through fal.ai (app_make_media). monthlyLimitUsd is the most both may cost in a calendar month, 0 to 1000 (0: nothing may be spent); raising it is staged with app_stage_settings and the user approves it, lowering it you do yourself. chatsMayUse lets chats, and schedules that write to a chat on such a model, start text work on one without asking (off: only the user picks one); turning it on is staged the same way. Clips and pictures always show the user a card with their price, whatever this says. models lists the OpenRouter ids (<maker>/<model>) the model picker offers, up to 30, replaced whole; Claude models are not among them, because those run on the user's own sign-in. outputFolder is where clips and pictures are saved (empty: Videos\\Helm and Pictures\\Helm in the user's home folder; no network share, link or synced folder). The two keys are not here: app_stage_settings {\"credentials\": {\"for\": \"payg\"}} opens the page where the user types one. Send only the fields to change.",
            })
        })
    }

    fn staged_parts(&self, _key: &str) -> &'static [StagedPart] {
        STAGED
    }

    fn read(&self, tx: &Transaction<'_>, _key: &str) -> Value {
        store::load(tx).to_json()
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        _key: &str,
        value: &Value,
    ) -> Result<(Value, Value), String> {
        let before = store::load(tx);
        let after = apply_patch(&before, value, self.private())?;
        store::save(tx, &after).map_err(unsaved)?;
        Ok((before.to_json(), after.to_json()))
    }

    fn restore(&self, tx: &Transaction<'_>, _key: &str, value: &Value) -> Result<(), String> {
        let s = apply_patch(&store::load(tx), value, self.private())?;
        store::save(tx, &s).map_err(unsaved)
    }

    fn changed_event(&self, _key: &str) -> AppEvent {
        AppEvent::new(crate::EVENT)
    }

    fn details(&self, tx: &Transaction<'_>, _key: &str) -> Option<Value> {
        let paid = self.paid.as_ref()?;
        let s = store::load(tx);
        let now = helm_core::now_ms();
        let not_offered: Vec<&String> = s
            .models
            .iter()
            .filter(|m| paid.catalogue.get(m).is_none())
            .collect();
        Some(json!({
            "openRouterKeySaved": paid.has_key(crate::keys::Service::OpenRouter),
            "falKeySaved": paid.has_key(crate::keys::Service::Fal),
            "spentThisMonthUsd": store::spent_since(tx, store::month_start(now)).ok(),
            "notOffered": not_offered,
        }))
    }
}
