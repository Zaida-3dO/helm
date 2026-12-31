//! The Health place's rows: what each surface says about itself, in plain words — what is wrong
//! and what to do, never a status code. No React and no I/O in this file, so the honesty rules
//! are unit-tested: a server nobody has asked reads "not checked yet", never "up"; a hub that is
//! not set up is never a green light; a channel row says what this PC does, not that the far end
//! is alive. One group per surface, in the order the place shows them.

use crate::services_rows::{service_card, ServiceLook};
use crate::{why_text, HealthRow, Icon, Look, Scrub, Tone};
use helm_chats::types::LocalServerKind;
use helm_localmodels::types::ServerView;
use helm_mcp::presets::McpPreset;
use helm_mcp::status::ServerStatus;
use helm_mcp::types::McpServer;
use helm_relay::config::RelayConnectionView;
use helm_relay::sink::TelegramView;
use helm_relay::speaker_sink::SpeakerView;
use helm_relay::voice_sink::VoiceView;
use helm_schedules::{Run, Schedule, ScheduleState};
use helm_services::Service;
use std::collections::BTreeMap;

use crate::readiness::{is_google_server, server_readiness, ReadinessState};
use crate::schedule_model::{
    date_time_text, needs_approval, relative_future, run_text, troubled_run,
};

/// A source that could not be had says so in its own row; the others still read. The reason goes
/// out as it came, or as the fixed sentence, by the [`Scrub`].
fn could_not_look(id: &str, icon: Icon, title: &str, why: Option<&str>, scrub: Scrub) -> HealthRow {
    HealthRow::new(
        id,
        icon,
        title,
        "Could not look",
        Tone::Warn,
        why_text(scrub, why),
    )
}

fn kind_word(kind: LocalServerKind) -> &'static str {
    match kind {
        LocalServerKind::Strata => "Strata",
        LocalServerKind::Ollama => "Ollama",
        LocalServerKind::Llamacpp => "llama.cpp",
    }
}

/// The hub and its three channels. The line carries the colours; the channels say what this PC
/// does, never that the far end is alive.
pub fn hub_rows(
    connection: Look<RelayConnectionView>,
    telegram: Look<TelegramView>,
    voice: Look<VoiceView>,
    speaker: Look<SpeakerView>,
    scrub: Scrub,
) -> Vec<HealthRow> {
    let line = match connection.value() {
        Some(c) => line_row(c, scrub),
        None => could_not_look("hub-line", Icon::Link, "Hub line", connection.why(), scrub),
    };
    let online = connection.value().is_some_and(|c| c.state == "online");
    let not_up = if online {
        ""
    } else {
        " The hub line is not up."
    };
    vec![
        line,
        match telegram.value() {
            Some(t) => telegram_row(t, not_up),
            None => could_not_look("telegram", Icon::Plane, "Telegram", telegram.why(), scrub),
        },
        match voice.value() {
            Some(v) => voice_row(v, not_up),
            None => could_not_look("voice", Icon::Mic, "Voice", voice.why(), scrub),
        },
        match speaker.value() {
            Some(s) => speaker_row(s, not_up),
            None => could_not_look("speaker", Icon::Speaker, "Speakers", speaker.why(), scrub),
        },
    ]
}

fn line_row(c: &RelayConnectionView, scrub: Scrub) -> HealthRow {
    let who = if !c.person_name.is_empty() || !c.machine_name.is_empty() {
        let person = if c.person_name.is_empty() {
            "this person"
        } else {
            &c.person_name
        };
        let on = if c.machine_name.is_empty() {
            String::new()
        } else {
            format!(" on {}", c.machine_name)
        };
        Some(format!("Paired as {person}{on}."))
    } else {
        None
    };
    match c.state.as_str() {
        "online" => HealthRow::new(
            "hub-line",
            Icon::Link,
            "Hub line",
            "Connected",
            Tone::Ok,
            who,
        ),
        "connecting" => HealthRow::new(
            "hub-line",
            Icon::Link,
            "Hub line",
            "Connecting…",
            Tone::Plain,
            None,
        ),
        "offline" => {
            let err = if !c.line_refusal.is_empty() {
                Some(c.line_refusal.as_str())
            } else if !c.config_problem.is_empty() {
                Some(c.config_problem.as_str())
            } else {
                None
            };
            let sub = why_text(scrub, err)
                .unwrap_or_else(|| "The last attempt to reach the hub failed.".to_owned());
            let mut row = HealthRow::new(
                "hub-line",
                Icon::Link,
                "Hub line",
                "Can’t reach the hub",
                Tone::Danger,
                Some(sub),
            );
            row.pane = Some("hub".to_owned());
            row
        }
        _ => {
            let mut row = HealthRow::new(
                "hub-line",
                Icon::Link,
                "Hub line",
                "Not connected",
                Tone::Plain,
                Some("Set up the hub line to pair this PC with the household server.".to_owned()),
            );
            row.pane = Some("hub".to_owned());
            row
        }
    }
}

fn telegram_row(t: &TelegramView, not_up: &str) -> HealthRow {
    if t.take_telegram == Some(false) {
        let mut row = HealthRow::new(
            "telegram",
            Icon::Plane,
            "Telegram",
            "Off here",
            Tone::Plain,
            Some("This PC does not take Telegram messages.".to_owned()),
        );
        row.off = Some(true);
        row.pane = Some("hub".to_owned());
        return row;
    }
    let sub = if let Some(chat) = &t.chat {
        format!("Its chat: {}.{not_up}", chat.title)
    } else if t.take_telegram.is_none() {
        format!("No choice saved; the home PC takes it by default.{not_up}")
    } else {
        format!("Waits for messages from the phone.{not_up}")
    };
    let mut row = HealthRow::new(
        "telegram",
        Icon::Plane,
        "Telegram",
        if t.take_telegram.is_none() {
            "By default"
        } else {
            "On"
        },
        Tone::Plain,
        Some(sub),
    );
    row.pane = Some("hub".to_owned());
    row
}

fn voice_row(v: &VoiceView, not_up: &str) -> HealthRow {
    if !v.take_voice {
        let mut row = HealthRow::new(
            "voice",
            Icon::Mic,
            "Voice",
            "Off here",
            Tone::Plain,
            Some("This PC does not take voice messages.".to_owned()),
        );
        row.off = Some(true);
        row.pane = Some("hub".to_owned());
        return row;
    }
    let sub = match &v.chat {
        Some(chat) => format!("Its chat: {}.{not_up}", chat.title),
        None => format!("Waits for voice messages from the phone.{not_up}"),
    };
    let mut row = HealthRow::new("voice", Icon::Mic, "Voice", "On", Tone::Plain, Some(sub));
    row.pane = Some("hub".to_owned());
    row
}

fn speaker_row(s: &SpeakerView, not_up: &str) -> HealthRow {
    if !s.take_speaker {
        let mut row = HealthRow::new(
            "speaker",
            Icon::Speaker,
            "Speakers",
            "Off here",
            Tone::Plain,
            Some("This PC does not take room speakers.".to_owned()),
        );
        row.off = Some(true);
        row.pane = Some("hub".to_owned());
        return row;
    }
    let sub = match s.talks.first() {
        Some(talk) => {
            let room = talk
                .room
                .as_deref()
                .filter(|r| !r.is_empty())
                .map(|r| format!(" in {r}"))
                .unwrap_or_default();
            format!("A talk is open{room}.{not_up}")
        }
        None => format!("Listens for room speakers.{not_up}"),
    };
    let mut row = HealthRow::new(
        "speaker",
        Icon::Speaker,
        "Speakers",
        "On",
        Tone::Plain,
        Some(sub),
    );
    row.pane = Some("hub".to_owned());
    row
}

/// One row per configured server. Reachability is only ever what the last check said: Helm never
/// asks at start-up, so an unchecked server says so and points at the test.
pub fn model_rows(models: Look<Vec<ServerView>>, scrub: Scrub) -> Vec<HealthRow> {
    let Some(list) = models.value() else {
        return vec![could_not_look(
            "models",
            Icon::Server,
            "Local models",
            models.why(),
            scrub,
        )];
    };
    if list.is_empty() {
        let mut row = HealthRow::new(
            "models-none",
            Icon::Server,
            "Local models",
            "None set up",
            Tone::Plain,
            Some("Add a server in Settings → Local models to run models on this PC.".to_owned()),
        );
        row.pane = Some("localmodels".to_owned());
        return vec![row];
    }
    list.iter().map(|s| model_row(s, scrub)).collect()
}

fn model_row(s: &ServerView, scrub: Scrub) -> HealthRow {
    let id = format!("model-{}", s.id);
    let what = format!("{} server", kind_word(s.kind));
    let mut row = if !s.enabled {
        let mut row = HealthRow::new(
            &id,
            Icon::Server,
            &s.name,
            "Off",
            Tone::Plain,
            Some(format!("{what}, turned off.")),
        );
        row.off = Some(true);
        row
    } else {
        match s.reachable {
            Some(true) => HealthRow::new(&id, Icon::Server, &s.name, "Up", Tone::Ok, Some(what)),
            Some(false) => {
                let sub = why_text(scrub, s.note.as_deref())
                    .unwrap_or_else(|| format!("{what} did not answer the last time Helm asked."));
                HealthRow::new(
                    &id,
                    Icon::Server,
                    &s.name,
                    "Did not answer",
                    Tone::Warn,
                    Some(sub),
                )
            }
            None => HealthRow::new(
                &id,
                Icon::Server,
                &s.name,
                "Not checked yet",
                Tone::Plain,
                Some(format!(
                    "{what}; Helm has not asked it since it started. Test it in Settings."
                )),
            ),
        }
    };
    row.pane = Some("localmodels".to_owned());
    row
}

/// The tool servers as the MCP pane reads them, plus the Google row when no Google server exists.
pub fn tool_rows(
    servers: Look<Vec<McpServer>>,
    statuses: Look<Vec<ServerStatus>>,
    presets: Look<Vec<McpPreset>>,
    scrub: Scrub,
) -> Vec<HealthRow> {
    let Some(list) = servers.value() else {
        return vec![could_not_look(
            "tools",
            Icon::Bolt,
            "Tool servers",
            servers.why(),
            scrub,
        )];
    };
    // Without what the last checks said, a server that failed would read "Ready".
    let Some(statuses) = statuses.value() else {
        return vec![could_not_look(
            "tools",
            Icon::Bolt,
            "Tool servers",
            statuses.why(),
            scrub,
        )];
    };
    let no_presets: Vec<McpPreset> = Vec::new();
    let presets: &[McpPreset] = presets.value().unwrap_or(&no_presets);
    let by_id: BTreeMap<&str, &ServerStatus> =
        statuses.iter().map(|s| (s.server_id.as_str(), s)).collect();
    let mut rows: Vec<HealthRow> = list
        .iter()
        .map(|s| tool_row(s, by_id.get(s.id.as_str()).copied(), presets, scrub))
        .collect();
    if !list.iter().any(is_google_server) {
        let mut row = HealthRow::new(
            "google",
            Icon::Mail,
            "Google (Gmail)",
            "Not set up",
            Tone::Plain,
            Some(
                "Chats cannot read mail until a Google server is added in Settings → MCP."
                    .to_owned(),
            ),
        );
        row.pane = Some("mcp".to_owned());
        rows.push(row);
    }
    rows
}

fn tool_row(
    s: &McpServer,
    status: Option<&ServerStatus>,
    presets: &[McpPreset],
    scrub: Scrub,
) -> HealthRow {
    let r = server_readiness(s, status, presets, scrub);
    let (meta, tone) = match r.state {
        ReadinessState::Ready => ("Ready", Tone::Ok),
        ReadinessState::Off => ("Off", Tone::Plain),
        ReadinessState::Inactive => ("Needs you", Tone::Warn),
    };
    let mut row = HealthRow::new(
        &format!("tool-{}", s.id),
        Icon::Bolt,
        &s.name,
        meta,
        tone,
        Some(r.reason),
    );
    if r.state == ReadinessState::Off {
        row.off = Some(true);
    }
    row.pane = Some("mcp".to_owned());
    row
}

/// The schedules: what failed or needs the person first, then the summary.
pub fn schedule_rows(
    schedules: Look<Vec<Schedule>>,
    runs: Look<Vec<Run>>,
    now: i64,
    scrub: Scrub,
) -> Vec<HealthRow> {
    let Some(list) = schedules.value() else {
        return vec![could_not_look(
            "schedules",
            Icon::Clock,
            "Schedules",
            schedules.why(),
            scrub,
        )];
    };
    let active: Vec<&Schedule> = list
        .iter()
        .filter(|s| s.state == ScheduleState::Active)
        .collect();
    let no_runs: Vec<Run> = Vec::new();
    let run_list: &[Run] = runs.value().unwrap_or(&no_runs);
    let mut rows: Vec<HealthRow> = Vec::new();

    // The failures first, newest first.
    let mut bad: Vec<(&Schedule, &Run)> = Vec::new();
    for s in &active {
        if let Some(r) = troubled_run(
            &s.definition.timing,
            run_list.iter().filter(|r| r.schedule_id == s.id),
        ) {
            bad.push((s, r));
        }
    }
    bad.sort_by_key(|(_, r)| std::cmp::Reverse(r.started_at));
    for (s, r) in &bad {
        let mut parts: Vec<String> = Vec::new();
        if let Some(e) = why_text(scrub, r.error.as_deref()) {
            parts.push(e);
        }
        parts.push(date_time_text(r.started_at));
        let mut row = HealthRow::new(
            &format!("sched-run-{}-{}", r.schedule_id, r.scheduled_at),
            Icon::Alert,
            &s.definition.title,
            &run_text(r, &s.definition),
            if r.status == helm_schedules::RunStatus::Failed {
                Tone::Danger
            } else {
                Tone::Warn
            },
            Some(parts.join(" · ")),
        );
        row.pane = Some("schedules".to_owned());
        rows.push(row);
    }

    // Then the programs waiting on the person.
    for s in &active {
        if needs_approval(s) {
            rows.push(HealthRow::new(
                &format!("sched-approval-{}", s.id),
                Icon::Alert,
                &s.definition.title,
                "Needs you",
                Tone::Warn,
                Some("Its program needs your approval before it can run.".to_owned()),
            ));
        }
    }

    // Then the summary.
    let next = active
        .iter()
        .filter_map(|s| s.next_run_at.map(|at| (at, s)))
        .min_by_key(|(at, _)| *at);
    let sub = if active.is_empty() {
        "Turn one on in the Schedules view.".to_owned()
    } else {
        let head = match next {
            Some((at, s)) => format!("Next: {} {}.", s.definition.title, relative_future(at, now)),
            None => "Nothing waiting to run.".to_owned(),
        };
        let note = if runs.value().is_some() {
            ""
        } else {
            " Recent runs could not be read."
        };
        format!("{head}{note}")
    };
    let meta = if active.is_empty() {
        "None on".to_owned()
    } else {
        format!("{} on", active.len())
    };
    rows.push(HealthRow::new(
        "sched-summary",
        Icon::Clock,
        "Schedules",
        &meta,
        Tone::Plain,
        Some(sub),
    ));
    rows
}

/// This PC's background services: one row each, its card's words in it. A list that could not be
/// read, a look that failed as a whole, or a source that could not be had at all, says so in one
/// row of its own.
pub fn service_rows(
    source: Look<(Vec<Service>, Vec<serde_json::Value>, Option<String>)>,
    scrub: Scrub,
) -> Vec<HealthRow> {
    let Some((services, looks, problem)) = source.value() else {
        return vec![could_not_look(
            "services",
            Icon::Server,
            "Services on this PC",
            source.why(),
            scrub,
        )];
    };
    if let Some(problem) = problem {
        return vec![could_not_look(
            "services",
            Icon::Server,
            "Services on this PC",
            Some(problem),
            scrub,
        )];
    }
    services
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let look: Option<ServiceLook> = looks
                .get(i)
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let card = service_card(s, look.as_ref());
            HealthRow::new(
                &format!("service-{i}"),
                Icon::Server,
                &card.name,
                &card.state,
                card.tone,
                if card.lines.is_empty() {
                    None
                } else {
                    Some(card.lines.join(" · "))
                },
            )
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use helm_mcp::status::ServerState;
    use helm_mcp::types::{Transport, TransportKind};
    use helm_relay::speaker_sink::TalkView;
    use helm_relay::voice::WatchLevel;
    use helm_relay::voice_sink::VoiceChatView;
    use helm_schedules::{Definition, Destination, RunStatus, ScheduleKind, Timing};
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    fn ok<T>(value: T) -> Look<T> {
        Look::Value(value)
    }
    fn fail<T>() -> Look<T> {
        Look::Why("the host said no".into())
    }
    fn row<'a>(rows: &'a [HealthRow], id: &str) -> &'a HealthRow {
        rows.iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("no row with id {id}"))
    }
    fn has_word(text: &str, word: &str) -> bool {
        text.split(|c: char| !c.is_alphanumeric())
            .any(|w| w == word)
    }

    fn conn(over: impl FnOnce(&mut RelayConnectionView)) -> RelayConnectionView {
        let mut c = RelayConnectionView {
            has_address: true,
            has_fallback: false,
            has_token: true,
            state: "online".into(),
            person_name: "Ann".into(),
            machine_name: "Desk".into(),
            ..Default::default()
        };
        over(&mut c);
        c
    }
    fn telegram(over: impl FnOnce(&mut TelegramView)) -> TelegramView {
        let mut t = TelegramView {
            chat: None,
            max_age_hours: 24,
            max_tokens: 0,
            away_alerts: false,
            approvals: false,
            remote_answers: false,
            gate: false,
            asked_only: false,
            digest: false,
            digest_at: String::new(),
            quiet: false,
            quiet_from: String::new(),
            quiet_until: String::new(),
            model: None,
            effort: None,
            take_telegram: Some(true),
            board_id: String::new(),
            home_profile: true,
        };
        over(&mut t);
        t
    }
    fn voice(over: impl FnOnce(&mut VoiceView)) -> VoiceView {
        let mut v = VoiceView {
            chat: None,
            model: String::new(),
            effort: String::new(),
            idle_minutes: 10,
            max_age_hours: 24,
            max_tokens: 0,
            watch: WatchLevel::Off,
            take_voice: true,
            quick_model: String::new(),
            quick_effort: String::new(),
            quick_roll_at: 0,
            deep_roll_at: 0,
        };
        over(&mut v);
        v
    }
    fn speaker(over: impl FnOnce(&mut SpeakerView)) -> SpeakerView {
        let mut s = SpeakerView {
            talks: vec![],
            model: String::new(),
            effort: String::new(),
            take_speaker: true,
            previous_hours: 1,
            lean: false,
            lean_prompt: String::new(),
            lean_prompt_default: "",
            lean_tools: vec![],
            lean_tools_default: vec![],
            lean_tools_custom: false,
            board_id: String::new(),
            quick_model: String::new(),
            quick_effort: String::new(),
            quick_roll_at: 0,
            deep_roll_at: 0,
            kept: vec![],
        };
        over(&mut s);
        s
    }
    fn hub(
        connection: Look<RelayConnectionView>,
        telegram: Look<TelegramView>,
        voice: Look<VoiceView>,
        speaker: Look<SpeakerView>,
    ) -> Vec<HealthRow> {
        hub_rows(connection, telegram, voice, speaker, Scrub::Keep)
    }

    fn server(over: impl FnOnce(&mut ServerView)) -> ServerView {
        let mut s = ServerView {
            id: "s1".into(),
            name: "Strata".into(),
            kind: LocalServerKind::Strata,
            base_url: "http://127.0.0.1:8000".into(),
            enabled: true,
            model: None,
            auto_start: true,
            folder: None,
            preset: None,
            chat_cap: None,
            program: None,
            model_file: None,
            draft_file: None,
            args: None,
            need_gb: None,
            has_key: false,
            reachable: None,
            note: None,
        };
        over(&mut s);
        s
    }

    fn mcp_server(over: impl FnOnce(&mut McpServer)) -> McpServer {
        let mut s = McpServer {
            id: "github".into(),
            name: "GitHub".into(),
            enabled: true,
            allow_private_http: false,
            preset: None,
            transport: Transport {
                kind: TransportKind::Stdio,
                command: Some("gh".into()),
                args: vec![],
                env: BTreeMap::new(),
                url: None,
                headers: BTreeMap::new(),
                oauth: None,
            },
        };
        over(&mut s);
        s
    }
    fn status(state: ServerState, over: impl FnOnce(&mut ServerStatus)) -> ServerStatus {
        let mut st = ServerStatus {
            server_id: "github".into(),
            state,
            error: None,
            tool_count: None,
            at: NOW,
        };
        over(&mut st);
        st
    }

    fn schedule(over: impl FnOnce(&mut Schedule)) -> Schedule {
        let mut s = Schedule {
            id: "s1".into(),
            definition: Definition {
                title: "Check-in".into(),
                message: "hi".into(),
                description: None,
                timing: Timing::Interval {
                    seconds: 1800,
                    start_at: None,
                },
                kind: ScheduleKind::Prompt,
                destination: Destination::Chat,
                chat_id: "c1".into(),
                project_id: None,
                board_id: None,
                created_by_chat: None,
                unasked: false,
                models: vec![],
                muted: false,
                script: None,
                template: None,
                end_at: None,
                max_runs: None,
                end_script: None,
                end_words: None,
            },
            state: ScheduleState::Active,
            next_run_at: Some(NOW + 3_600_000),
            revision: 1,
            created_at: NOW,
            chat_title: "Chat".into(),
            ended_reason: None,
            run_count: 2,
        };
        over(&mut s);
        s
    }
    fn run(over: impl FnOnce(&mut Run)) -> Run {
        let mut r = Run {
            schedule_id: "s1".into(),
            scheduled_at: NOW,
            started_at: NOW,
            status: RunStatus::Done,
            chat_id: "c1".into(),
            error: None,
        };
        over(&mut r);
        r
    }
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
    fn the_hub_line_carries_the_colours_and_the_channels_say_what_this_pc_does() {
        for (state, meta, tone) in [
            ("off", "Not connected", Tone::Plain),
            ("online", "Connected", Tone::Ok),
            ("offline", "Can’t reach the hub", Tone::Danger),
            ("connecting", "Connecting…", Tone::Plain),
        ] {
            let rows = hub(
                ok(conn(|c| c.state = state.to_owned())),
                ok(telegram(|_| {})),
                ok(voice(|_| {})),
                ok(speaker(|_| {})),
            );
            let line = row(&rows, "hub-line");
            assert_eq!(line.meta, meta, "{state}");
            assert_eq!(line.tone, tone, "{state}");
        }
        // A hub that is not set up is neither green nor red: it says what to do.
        let off = hub(
            ok(conn(|c| c.state = "off".into())),
            ok(telegram(|_| {})),
            ok(voice(|_| {})),
            ok(speaker(|_| {})),
        );
        assert!(row(&off, "hub-line")
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("Set up the hub line")));
        assert_eq!(row(&off, "hub-line").pane.as_deref(), Some("hub"));
        // Offline says why the last attempt failed, in the hub's own words.
        let refused = hub(
            ok(conn(|c| {
                c.state = "offline".into();
                c.line_refusal = "Timed out.".into();
            })),
            ok(telegram(|_| {})),
            ok(voice(|_| {})),
            ok(speaker(|_| {})),
        );
        assert_eq!(row(&refused, "hub-line").sub.as_deref(), Some("Timed out."));
        // The channels never claim the far end is alive: the switch, and the line when it matters.
        let waiting = hub(
            ok(conn(|c| c.state = "offline".into())),
            ok(telegram(|_| {})),
            ok(voice(|_| {})),
            ok(speaker(|_| {})),
        );
        assert_eq!(row(&waiting, "telegram").meta, "On");
        assert!(row(&waiting, "telegram")
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("hub line is not up")));
        let by_default = hub(
            ok(conn(|_| {})),
            ok(telegram(|t| t.take_telegram = None)),
            ok(voice(|_| {})),
            ok(speaker(|_| {})),
        );
        assert_eq!(row(&by_default, "telegram").meta, "By default");
        let t_off = hub(
            ok(conn(|_| {})),
            ok(telegram(|t| t.take_telegram = Some(false))),
            ok(voice(|_| {})),
            ok(speaker(|_| {})),
        );
        let t_off = row(&t_off, "telegram");
        assert_eq!(t_off.off, Some(true));
        assert_eq!(t_off.meta, "Off here");
        let v_off = hub(
            ok(conn(|_| {})),
            ok(telegram(|_| {})),
            ok(voice(|v| v.take_voice = false)),
            ok(speaker(|_| {})),
        );
        assert_eq!(row(&v_off, "voice").meta, "Off here");
        let talking = hub(
            ok(conn(|_| {})),
            ok(telegram(|_| {})),
            ok(voice(|v| {
                v.chat = Some(VoiceChatView {
                    id: "c".into(),
                    title: "Phone".into(),
                    started_at: NOW,
                    tokens_used: 3,
                })
            })),
            ok(speaker(|_| {})),
        );
        assert!(row(&talking, "voice")
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("Phone")));
        let roomy = hub(
            ok(conn(|_| {})),
            ok(telegram(|_| {})),
            ok(voice(|_| {})),
            ok(speaker(|s| {
                s.talks = vec![TalkView {
                    session: "s".into(),
                    chat_id: "c".into(),
                    title: "T".into(),
                    started_at: NOW,
                    room: Some("Kitchen".into()),
                }]
            })),
        );
        assert!(row(&roomy, "speaker")
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("Kitchen")));
        // A source that could not be had says so in its own row; the others still read.
        let failed = hub(
            fail(),
            ok(telegram(|_| {})),
            ok(voice(|_| {})),
            ok(speaker(|_| {})),
        );
        assert_eq!(row(&failed, "hub-line").meta, "Could not look");
        assert_eq!(row(&failed, "hub-line").tone, Tone::Warn);
        assert_eq!(row(&failed, "speaker").meta, "On");
    }

    #[test]
    fn a_model_server_is_never_up_before_helm_has_asked_it() {
        let rows = model_rows(ok(vec![server(|s| s.reachable = Some(true))]), Scrub::Keep);
        let up = row(&rows, "model-s1");
        assert_eq!(up.meta, "Up");
        assert_eq!(up.tone, Tone::Ok);
        let rows = model_rows(
            ok(vec![server(|s| {
                s.reachable = Some(false);
                s.note = Some("It was starting.".into());
            })]),
            Scrub::Keep,
        );
        let silent = row(&rows, "model-s1");
        assert_eq!(silent.meta, "Did not answer");
        assert_eq!(silent.tone, Tone::Warn);
        assert_eq!(silent.sub.as_deref(), Some("It was starting."));
        let rows = model_rows(ok(vec![server(|_| {})]), Scrub::Keep);
        let unchecked = row(&rows, "model-s1");
        assert_eq!(unchecked.meta, "Not checked yet");
        assert_eq!(unchecked.tone, Tone::Plain);
        assert!(!has_word(
            &(unchecked.meta.clone() + unchecked.sub.as_deref().unwrap_or("")),
            "Up"
        ));
        let rows = model_rows(ok(vec![server(|s| s.enabled = false)]), Scrub::Keep);
        let off = row(&rows, "model-s1");
        assert_eq!(off.off, Some(true));
        assert_eq!(off.meta, "Off");
        assert_eq!(
            row(&model_rows(ok(vec![]), Scrub::Keep), "models-none").meta,
            "None set up"
        );
        assert_eq!(
            row(&model_rows(fail(), Scrub::Keep), "models").meta,
            "Could not look"
        );
    }

    #[test]
    fn the_tool_servers_read_the_mcp_panes_own_readiness_words() {
        let rows = tool_rows(
            ok(vec![mcp_server(|_| {})]),
            ok(vec![]),
            ok(vec![]),
            Scrub::Keep,
        );
        let idle = row(&rows, "tool-github");
        assert_eq!(idle.meta, "Ready");
        assert_eq!(idle.tone, Tone::Ok);
        assert_eq!(
            idle.sub.as_deref(),
            Some("Ready: connects when a chat first uses it.")
        );
        let rows = tool_rows(
            ok(vec![mcp_server(|_| {})]),
            ok(vec![status(ServerState::Failed, |st| {
                st.error = Some("It dropped.".into())
            })]),
            ok(vec![]),
            Scrub::Keep,
        );
        let failed = row(&rows, "tool-github");
        assert_eq!(failed.meta, "Needs you");
        assert_eq!(failed.tone, Tone::Warn);
        assert_eq!(failed.sub.as_deref(), Some("It dropped."));
        let rows = tool_rows(
            ok(vec![mcp_server(|_| {})]),
            ok(vec![status(ServerState::SigninRequired, |_| {})]),
            ok(vec![]),
            Scrub::Keep,
        );
        let signin = row(&rows, "tool-github");
        assert_eq!(signin.sub.as_deref(), Some("Needs you to sign in."));
        let rows = tool_rows(
            ok(vec![mcp_server(|s| s.enabled = false)]),
            ok(vec![]),
            ok(vec![]),
            Scrub::Keep,
        );
        let off = row(&rows, "tool-github");
        assert_eq!(off.off, Some(true));
        assert_eq!(off.meta, "Off");
        // No Google server: mail says it is not set up, and where it gets set up.
        let rows = tool_rows(
            ok(vec![mcp_server(|_| {})]),
            ok(vec![]),
            ok(vec![]),
            Scrub::Keep,
        );
        let google = row(&rows, "google");
        assert_eq!(google.meta, "Not set up");
        assert_eq!(google.pane.as_deref(), Some("mcp"));
        assert_eq!(
            row(
                &tool_rows(fail(), ok(vec![]), ok(vec![]), Scrub::Keep),
                "tools"
            )
            .meta,
            "Could not look"
        );
        // Nor is a server called ready when what the last checks said could not be read.
        let blind = tool_rows(
            ok(vec![mcp_server(|_| {})]),
            fail(),
            ok(vec![]),
            Scrub::Keep,
        );
        assert_eq!(blind.len(), 1);
        assert_eq!(row(&blind, "tools").meta, "Could not look");
    }

    #[test]
    fn schedule_rows_put_the_failures_and_the_approvals_first_then_the_summary() {
        // Runs of one schedule, newest first.
        let history = |schedule_id: &str, statuses: &[RunStatus]| -> Vec<Run> {
            statuses
                .iter()
                .enumerate()
                .map(|(i, status)| {
                    run(|r| {
                        r.schedule_id = schedule_id.to_owned();
                        r.status = *status;
                        r.scheduled_at = NOW - (i as i64 + 1) * 60_000;
                        r.started_at = r.scheduled_at;
                    })
                })
                .collect()
        };
        // [seconds between runs, statuses newest first, what the row says or nothing]
        let judged: [(u64, Vec<RunStatus>, Option<&str>); 8] = [
            (
                86_400,
                vec![RunStatus::Failed, RunStatus::Done],
                Some("Failed"),
            ),
            (86_400, vec![RunStatus::Done, RunStatus::Failed], None),
            (
                86_400,
                vec![RunStatus::NothingToDo, RunStatus::Blocked],
                None,
            ),
            (
                86_400,
                vec![
                    RunStatus::Retrying,
                    RunStatus::Started,
                    RunStatus::Uncertain,
                    RunStatus::Done,
                ],
                Some("Unknown"),
            ),
            (
                21_600,
                vec![RunStatus::Failed, RunStatus::Failed, RunStatus::Done],
                None,
            ),
            (21_600, vec![RunStatus::Failed, RunStatus::Failed], None),
            (
                1800,
                vec![
                    RunStatus::Blocked,
                    RunStatus::Started,
                    RunStatus::Failed,
                    RunStatus::Failed,
                    RunStatus::Done,
                ],
                Some("Chat unavailable"),
            ),
            (
                21_601,
                vec![RunStatus::Failed, RunStatus::Done],
                Some("Failed"),
            ),
        ];
        for (seconds, statuses, want) in judged {
            let s = schedule(|x| {
                x.definition.timing = Timing::Interval {
                    seconds,
                    start_at: None,
                }
            });
            let rows = schedule_rows(ok(vec![s]), ok(history("s1", &statuses)), NOW, Scrub::Keep);
            let got: Vec<&str> = rows
                .iter()
                .filter(|r| r.id.starts_with("sched-run-"))
                .map(|r| r.meta.as_str())
                .collect();
            assert_eq!(
                got,
                want.map(|w| vec![w]).unwrap_or_default(),
                "{seconds} {statuses:?}"
            );
        }
        let daily = schedule(|x| {
            x.id = "s3".into();
            x.definition.title = "Daily".into();
            x.definition.timing = Timing::Weekly {
                hour: 9,
                minute: 0,
                days: vec![0],
            };
        });
        let mut nightly = schedule(|x| {
            x.id = "s2".into();
            x.definition.title = "Nightly".into();
            x.definition.message = String::new();
            x.definition.kind = ScheduleKind::Script;
            x.definition.destination = Destination::NewChat;
            x.definition.chat_id = String::new();
            x.next_run_at = None;
        });
        nightly.definition.timing = Timing::Interval {
            seconds: 3600,
            start_at: None,
        };
        let mut runs: Vec<Run> = vec![run(|r| {
            r.schedule_id = "s1".into();
            r.status = RunStatus::Failed;
            r.error = Some("The program dropped.".into());
            r.started_at = NOW - 60_000;
            r.scheduled_at = NOW - 60_000;
        })];
        runs.extend(
            history("s1", &[RunStatus::Failed, RunStatus::Failed])
                .into_iter()
                .map(|mut r| {
                    r.scheduled_at -= 600_000;
                    r
                }),
        );
        runs.push(run(|r| {
            r.schedule_id = "s3".into();
            r.status = RunStatus::Blocked;
            r.started_at = NOW - 180_000;
        }));
        runs.push(run(|r| {
            r.schedule_id = "s2".into();
            r.status = RunStatus::Done;
            r.started_at = NOW - 120_000;
        }));
        let rows = schedule_rows(
            ok(vec![schedule(|_| {}), nightly, daily]),
            ok(runs),
            NOW,
            Scrub::Keep,
        );
        assert_eq!(rows[0].tone, Tone::Danger);
        assert_eq!(rows[0].meta, "Failed");
        assert_eq!(rows[0].title, "Check-in");
        assert!(rows[0]
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("The program dropped.")));
        assert_eq!(rows[1].meta, "Chat unavailable");
        assert_eq!(rows[1].tone, Tone::Warn);
        assert!(
            rows[2].id.starts_with("sched-approval-"),
            "a program without one waits on the person"
        );
        assert_eq!(rows[2].tone, Tone::Warn);
        assert!(rows[2].id.ends_with("s2"), "the row leads to the approval");
        assert_eq!(rows[3].meta, "3 on");
        assert!(rows[3]
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("Next: Check-in in 1h")));
        // Runs that could not be read are said, not hidden.
        let unread = schedule_rows(ok(vec![schedule(|_| {})]), fail(), NOW, Scrub::Keep);
        assert!(unread
            .last()
            .unwrap()
            .sub
            .as_deref()
            .is_some_and(|s| s.contains("could not be read")));
        assert_eq!(
            row(
                &schedule_rows(fail(), ok(vec![]), NOW, Scrub::Keep),
                "schedules"
            )
            .meta,
            "Could not look"
        );
        // None on: says where to turn one on.
        let none = schedule_rows(
            ok(vec![schedule(|x| x.state = ScheduleState::Paused)]),
            ok(vec![]),
            NOW,
            Scrub::Keep,
        );
        assert_eq!(none.last().unwrap().meta, "None on");
    }

    #[test]
    fn the_service_group_says_what_the_look_said() {
        // A list or a look that failed says so in one row of its own.
        let rows = service_rows(
            ok((
                vec![svc("a")],
                vec![],
                Some("Looking took too long.".into()),
            )),
            Scrub::Keep,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "services");
        assert_eq!(rows[0].meta, "Could not look");
        assert_eq!(rows[0].sub.as_deref(), Some("Looking took too long."));
        // A source that could not be had at all says so too.
        let failed = service_rows(
            fail::<(Vec<Service>, Vec<serde_json::Value>, Option<String>)>(),
            Scrub::Keep,
        );
        assert_eq!(failed[0].id, "services");
        assert_eq!(failed[0].meta, "Could not look");
        // No services listed: no rows; the place says there are none yet.
        assert!(service_rows(ok((vec![], vec![], None)), Scrub::Keep).is_empty());
        // One row per service, its card's words in it.
        let looks = vec![json!({"name": "a", "up": true, "ramBytes": 1024u64 * 1024})];
        let rows = service_rows(ok((vec![svc("a")], looks, None)), Scrub::Keep);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "service-0");
        assert_eq!(rows[0].title, "a");
        assert_eq!(rows[0].meta, "Up");
        assert_eq!(rows[0].sub.as_deref(), Some("RAM 1 MB"));
    }

    #[test]
    fn the_tool_s_answer_holds_no_reason_that_did_not_come_from_helm() {
        const SECRET: &str = "sk-FAKE-0000-abcdef";
        const PATH: &str = "C:/Users/someone/secret-token.txt";
        let why = format!("could not read {PATH}: {SECRET}");
        // Every source's error, holding a made-up secret and a path.
        let connection = Look::Value(RelayConnectionView {
            state: "offline".into(),
            line_refusal: why.clone(),
            config_problem: why.clone(),
            ..Default::default()
        });
        let models = Look::Value(vec![ServerView {
            reachable: Some(false),
            note: Some(why.clone()),
            ..server(|_| {})
        }]);
        let statuses = Look::Value(vec![status(ServerState::Failed, |st| {
            st.error = Some(why.clone())
        })]);
        // A repeat that needs one finished run to be in trouble, so the row carries the error.
        let schedules = Look::Value(vec![schedule(|x| {
            x.definition.timing = Timing::Interval {
                seconds: 86_400,
                start_at: None,
            }
        })]);
        let runs = Look::Value(vec![run(|r| {
            r.status = RunStatus::Failed;
            r.error = Some(why.clone());
        })]);
        let services = Look::Value((vec![svc("a")], vec![], Some(why.clone())));
        let rows = |scrub: Scrub| -> Vec<HealthRow> {
            let mut out: Vec<HealthRow> = Vec::new();
            out.extend(hub_rows(
                connection.clone(),
                Look::Why(why.clone()),
                Look::Why(why.clone()),
                Look::Why(why.clone()),
                scrub,
            ));
            out.extend(model_rows(models.clone(), scrub));
            out.extend(tool_rows(
                Look::Value(vec![mcp_server(|_| {})]),
                statuses.clone(),
                Look::Value(vec![]),
                scrub,
            ));
            out.extend(schedule_rows(schedules.clone(), runs.clone(), NOW, scrub));
            out.extend(service_rows(services.clone(), scrub));
            out
        };
        let text = serde_json::to_string(&rows(Scrub::Fixed)).unwrap();
        assert!(!text.contains(SECRET), "{text}");
        assert!(!text.contains("secret-token"), "{text}");
        // The control: the window's own answer keeps the words as they came.
        let kept = serde_json::to_string(&rows(Scrub::Keep)).unwrap();
        assert!(kept.contains(SECRET), "{kept}");
    }
}
