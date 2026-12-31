//! The cards of this PC's background services, in the Health rows' words: what one look found
//! about one service, as its state, its tone and its lines. The same words the Health place drew
//! before the rows moved to the host.

use crate::Tone;
use helm_services::Service;

/// What one look found about one service, as the look answers it.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceLook {
    pub name: String,
    pub up: Option<bool>,
    pub detail: Option<String>,
    pub pid: Option<u32>,
    pub ram_bytes: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub gpu_bytes: Option<u64>,
    pub task: Option<TaskLook>,
}

/// One scheduled task's last run, as Task Scheduler says it.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskLook {
    pub state: String,
    pub last_result: i64,
    pub last_run_ms: Option<i64>,
}

/// One service's card: its state word, the tone it carries, and its lines.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceCard {
    pub name: String,
    pub state: String,
    pub tone: Tone,
    pub lines: Vec<String>,
}

/// Task Scheduler's own codes that are not failures: running now, and never run.
const TASK_RUNNING: i64 = 0x41301;
const TASK_NEVER_RUN: i64 = 0x41303;

fn size(bytes: u64) -> String {
    if bytes >= 1024u64.pow(3) {
        format!("{:.1} GB", bytes as f64 / 1024f64.powi(3))
    } else {
        format!("{} MB", (bytes as f64 / 1024f64.powi(2)).round() as u64)
    }
}

/// One instant as the page said it: "Jan 15, 08:00 AM", in the machine's clock.
fn when(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%b %-d, %I:%M %p").to_string())
        .unwrap_or_default()
}

fn capitalise(s: &str) -> String {
    let mut chars = s.chars();
    let mut out = String::new();
    if let Some(c) = chars.next() {
        out.extend(c.to_uppercase());
    }
    out.extend(chars);
    out
}

/// What one look says about one service. No look at all: "Could not look".
pub fn service_card(s: &Service, look: Option<&ServiceLook>) -> ServiceCard {
    let Some(look) = look else {
        return ServiceCard {
            name: s.name.clone(),
            state: "Could not look".to_owned(),
            tone: Tone::Warn,
            lines: vec![],
        };
    };
    let mut lines: Vec<String> = vec![];
    let job = look.task.as_ref();
    let mut state = match look.up {
        Some(true) => "Up",
        Some(false) => "Down",
        None => "Unknown",
    };
    let mut tone = match look.up {
        Some(true) => Tone::Ok,
        Some(false) => Tone::Danger,
        None => Tone::Plain,
    };
    if let Some(job) = job {
        let failed = job.last_run_ms.is_some()
            && ![0, TASK_RUNNING, TASK_NEVER_RUN].contains(&job.last_result);
        let run = match job.last_run_ms {
            None => "Has not run yet".to_owned(),
            Some(ms) => {
                let tail = if failed {
                    format!("failed (code {})", job.last_result)
                } else if job.last_result == TASK_RUNNING {
                    "running now".to_owned()
                } else {
                    "went well".to_owned()
                };
                format!("Last ran {}: {tail}", when(ms))
            }
        };
        lines.push(run);
        if look.up.is_none() {
            state = if job.state == "Running" {
                "Running"
            } else if job.state == "Disabled" {
                "Switched off"
            } else if failed {
                "Failed"
            } else {
                "Waiting"
            };
            tone = if job.state == "Disabled" {
                Tone::Plain
            } else if failed {
                Tone::Danger
            } else {
                Tone::Ok
            };
        }
    }
    let use_lines: Vec<String> = [
        look.ram_bytes.map(|b| format!("RAM {}", size(b))),
        look.cpu_percent.map(|p| format!("CPU {p}%")),
        look.gpu_bytes.map(|b| format!("GPU memory {}", size(b))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !use_lines.is_empty() {
        lines.push(use_lines.join(" · "));
    }
    if let Some(detail) = look.detail.as_deref().filter(|d| !d.is_empty()) {
        lines.push(capitalise(detail));
    }
    ServiceCard {
        name: s.name.clone(),
        state: state.to_owned(),
        tone,
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn svc(name: &str) -> Service {
        Service {
            name: name.to_owned(),
            health: None,
            port: None,
            process: None,
            task: None,
        }
    }

    #[test]
    fn a_service_card_says_up_down_or_how_the_last_run_went_with_what_it_uses() {
        let s = svc("a");
        // (the look or none, the state, the tone, the first line's ending or none)
        let cases: Vec<(Option<serde_json::Value>, &str, Tone, Option<&str>)> = vec![
            (None, "Could not look", Tone::Warn, None),
            (
                Some(
                    json!({"name": "a", "up": true, "ramBytes": 912 * 1024u64 * 1024, "cpuPercent": 1.5, "gpuBytes": 5 * 1024u64 * 1024 * 1024}),
                ),
                "Up",
                Tone::Ok,
                Some("RAM 912 MB · CPU 1.5% · GPU memory 5.0 GB"),
            ),
            (
                Some(json!({"name": "a", "up": false, "detail": "health did not answer"})),
                "Down",
                Tone::Danger,
                Some("Health did not answer"),
            ),
            (
                Some(
                    json!({"name": "a", "task": {"state": "Ready", "lastResult": 0, "lastRunMs": 1}}),
                ),
                "Waiting",
                Tone::Ok,
                Some("went well"),
            ),
            (
                Some(
                    json!({"name": "a", "task": {"state": "Ready", "lastResult": 2, "lastRunMs": 1}}),
                ),
                "Failed",
                Tone::Danger,
                Some("failed (code 2)"),
            ),
            (
                Some(json!({"name": "a", "task": {"state": "Ready", "lastResult": 0x41303}})),
                "Waiting",
                Tone::Ok,
                Some("Has not run yet"),
            ),
        ];
        for (json, state, tone, line) in cases {
            let look: Option<ServiceLook> = json
                .as_ref()
                .map(|v| serde_json::from_value(v.clone()).unwrap());
            let card = service_card(&s, look.as_ref());
            assert_eq!((card.state.as_str(), card.tone), (state, tone), "{json:?}");
            if let Some(line) = line {
                assert!(
                    card.lines.first().is_some_and(|l| l.ends_with(line)),
                    "{json:?}: {:?}",
                    card.lines
                );
            }
        }
    }
}
