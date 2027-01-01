//! What a chat has must reach the other PC and the next session.
//!
//! Each check reads a list the code already has. Every entry is either carried or named here with
//! why it stays where it is, so a new one fails until someone decides.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

/// Ops the window sends with a chat's id that are not carried to the PC that runs the chat.
const OPS_STAY: &[(&str, &str)] = &[
    (
        "attachment_discard",
        "another PC's chat stages files here with devices_attach",
    ),
    (
        "attachment_list",
        "another PC's chat stages files here with devices_attach",
    ),
    (
        "attachment_put",
        "another PC's chat stages files here with devices_attach",
    ),
    (
        "attachment_recover",
        "another PC's chat stages files here with devices_attach",
    ),
    (
        "attachment_ref",
        "another PC's chat stages files here with devices_attach",
    ),
    (
        "attachment_text_put",
        "another PC's chat stages files here with devices_attach",
    ),
    (
        "chat_discard_untouched",
        "only drops a chat this PC has just made",
    ),
    (
        "chat_find",
        "another PC's chat is searched with stack_find, which is carried",
    ),
    (
        "chat_set_folder",
        "the folder picker would offer this PC's folders",
    ),
    (
        "consent_list",
        "cards cross as they are raised, and are answered through devices_",
    ),
    (
        "es_chat_set",
        "the Spanish chip is not offered on another PC's chat",
    ),
    (
        "es_english",
        "Spanish help is offered only on chats that run here",
    ),
    (
        "es_span",
        "Spanish help is offered only on chats that run here",
    ),
    (
        "es_state",
        "Spanish help is offered only on chats that run here",
    ),
    (
        "library_send_to_chat",
        "the library's files are this PC's; it lists chats here",
    ),
    (
        "mcp_chat_problems",
        "a sign-in can only be done on the PC that runs the chat",
    ),
    (
        "page_link_chat",
        "a pinned page is this PC's, and is not linked to a chat elsewhere",
    ),
    (
        "page_open",
        "the page opens here without naming the other PC's chat",
    ),
    (
        "page_pin",
        "the page is pinned here without naming the other PC's chat",
    ),
    ("pet_open", "the pet opens this PC's own chats"),
    (
        "queue_action",
        "another PC's queue is acted on with devices_submission_action",
    ),
    (
        "search_open_record",
        "what is opened here ranks this PC's search",
    ),
    ("sidebar_rows", "this PC's own list"),
    (
        "triage_retry",
        "another PC's rows in the inbox have no actions",
    ),
    ("workmode_get", "read by this PC's settings page"),
    (
        "paid_run_get",
        "the card names the PC that made the clips and has their files",
    ),
    (
        "paid_run_stop",
        "the card names the PC that made the clips and has their files",
    ),
];

/// Events the window listens for that a PC watching the chat is not sent.
const EVENTS_STAY: &[(&str, &str)] = &[
    ("afk", "this PC's own away mode"),
    ("board_sync", "this PC's copy of the board"),
    ("build_queue_changed", "builds are queued per PC"),
    ("claude_token", "this PC's sign-in"),
    ("claude_update", "this PC's install"),
    ("closing", "this app is closing"),
    (
        "completion",
        "the PC that runs the chat announces it; the record carries unread",
    ),
    (
        "device_changed",
        "announced to other PCs through their device list",
    ),
    ("dictation", "this PC's microphone"),
    ("dictation_live", "this PC's microphone"),
    ("external_settings", "this PC's settings"),
    ("file_drop", "a file dropped on this window"),
    (
        "gate",
        "the gatekeeper of this PC, shown in its own settings",
    ),
    ("image_gen", "this PC's picture maker"),
    ("live_transcript", "this PC's microphone"),
    ("local_lock", "this PC's graphics card"),
    ("local_models", "this PC's model servers"),
    ("mcp_config", "this PC's servers"),
    (
        "mcp_status",
        "a sign-in can only be done on the PC that runs the chat",
    ),
    ("memindex", "this PC's memory index"),
    ("pages_changed", "pinned pages are read per PC"),
    ("paid", "this PC's keys and spending"),
    (
        "panel_open",
        "the transcript's own row opens the file or page on the watching PC",
    ),
    ("petworld_body", "this PC's pet"),
    ("plan_usage", "this PC's sign-in"),
    ("point_talk", "this PC's microphone"),
    ("preferences", "this PC's settings"),
    (
        "profiles_changed",
        "announced to other PCs as news of the device",
    ),
    ("project", "another PC's projects come with its chat list"),
    ("login_notice", "the saved logins are this PC's"),
    ("logins", "the saved logins are this PC's"),
    (
        "login_cards",
        "a shared login's card is on the PC that holds it, which is the one that runs the chat",
    ),
    ("quitting", "this app is closing"),
    ("relay_speaker", "this PC's speaker"),
    (
        "relay_telegram",
        "announced to other PCs through their device list",
    ),
    ("relay_telegram_groups", "this PC's Telegram"),
    (
        "relay_voice",
        "announced to other PCs through their device list",
    ),
    ("repositories", "this PC's folders"),
    ("runtime_notice", "this PC's install"),
    ("saved", "saved items belong to the PC they were saved on"),
    (
        "saved_due",
        "saved items belong to the PC they were saved on",
    ),
    ("schedules", "this PC's schedules"),
    ("shell_open_attention", "this PC's tray and toasts"),
    ("shell_open_settings", "this PC's settings"),
    (
        "spanish",
        "Spanish help is offered only on chats that run here",
    ),
    ("terminal", "terminals run on the PC you are at"),
    ("terminal_exit", "terminals run on the PC you are at"),
    ("update", "this PC's install"),
    ("web_search", "this PC's settings"),
    ("workmode", "read by this PC's settings page"),
];

/// Tables about a chat that its roll-over successor starts without.
const TABLES_NOT_ROLLED: &[(&str, &str)] = &[
    (
        "login_links",
        "the answer to its card follows the chat's next sessions when it is told",
    ),
    (
        "afk_digests",
        "what happened in that session while the user was away",
    ),
    (
        "afk_events",
        "what happened in that session while the user was away",
    ),
    ("agent_feedback", "a note on that session's turns"),
    ("build_queue", "the queue follows chat_succession"),
    (
        "chat_channels",
        "follow::inherit gives it to the next session",
    ),
    (
        "chat_folder_changes",
        "what happened to that session, kept so it can be put back",
    ),
    (
        "chat_agent_moves",
        "the gatekeeper carries it: agent_mode_carried",
    ),
    (
        "chat_attention",
        "about what was said or done in that session",
    ),
    (
        "chat_build_sweep",
        "when that session's build folders were swept",
    ),
    (
        "chat_completions",
        "about what was said or done in that session",
    ),
    ("chat_failures", "a retry of that session's run"),
    ("chat_finished_sweep", "when that session was handed over"),
    ("chat_forks", "where that session was forked from"),
    ("chat_groups", "the successor is created on the same board"),
    (
        "chat_moved_rows",
        "row numbers of that session before a move",
    ),
    ("chat_moves_out", "a record of a chat that left this PC"),
    ("chat_mutes", "crate::mute::inherit copies it"),
    (
        "chat_profiles",
        "only read to give chats of an older database an owner",
    ),
    ("chat_retry_markers", "a retry of that session's run"),
    ("chat_start_sizes", "what that session cost or weighed"),
    (
        "chat_startup",
        "the project's startup carries on through chat_succession",
    ),
    (
        "chat_startup_sent",
        "the project's startup carries on through chat_succession",
    ),
    (
        "chat_stop_holds",
        "held only while that session's turn end is judged",
    ),
    (
        "chat_summary",
        "about what was said or done in that session",
    ),
    ("chat_triage", "about what was said or done in that session"),
    ("chat_turn_usage", "what that session cost or weighed"),
    ("consent_asks", "an approval is given to one session"),
    ("consent_records", "an approval is given to one session"),
    (
        "draft_queue_slots",
        "the draft's place among that session's queued messages",
    ),
    ("entries", "that session's history"),
    (
        "es_chat_hist",
        "the switch is carried in es_chat, and holds from the new session's start",
    ),
    ("es_event", "where a Spanish word was practised"),
    ("es_phone", "which message of that session a phone was sent"),
    ("es_rendering", "the Spanish of that session's messages"),
    ("feedback_deleted", "records which session filed it"),
    ("feedback_entries", "records which session filed it"),
    ("feedback_events", "records which session filed it"),
    ("feedback_items", "records which session filed it"),
    ("fork_carry", "text for that session's first message"),
    ("gate_stop_chains", "counts the nudges of one session"),
    (
        "mirror_attachments",
        "a copy of another PC's chat, which rolls over there",
    ),
    (
        "mirror_chats",
        "a copy of another PC's chat, which rolls over there",
    ),
    (
        "mirror_rows",
        "a copy of another PC's chat, which rolls over there",
    ),
    (
        "option_boards",
        "cards and files in that session's transcript",
    ),
    ("paid_open", "an answer being written in that session"),
    (
        "paid_runs",
        "its note and its tool find the newest session of the chat",
    ),
    ("paid_spend", "what that session cost or weighed"),
    (
        "panel_context_sent",
        "the successor has been sent nothing yet",
    ),
    ("panel_tab_sets", "the window moves the side panel over"),
    ("pending_edits", "an edit of a message in that session"),
    (
        "picture_picks",
        "points at a gallery in that session's transcript",
    ),
    (
        "picture_variations",
        "points at a gallery in that session's transcript",
    ),
    (
        "pinned_pages",
        "a page finds the newest session of its chat when it sends",
    ),
    (
        "project_archive_members",
        "what archiving a project took with it",
    ),
    ("queued_submissions", "nothing reads it"),
    ("remote_sends", "sends from here to another PC's chat"),
    (
        "restart_continuations",
        "a continuation of that session's run",
    ),
    ("saved_items", "points at where something was said"),
    ("schedule_reminders", "schedules follow chat_succession"),
    ("schedule_runs", "a history of what was sent"),
    ("search_opens", "ranks the search"),
    (
        "settings_changes",
        "the history of what that session changed",
    ),
    (
        "shown_files",
        "cards and files in that session's transcript",
    ),
    (
        "shown_galleries",
        "cards and files in that session's transcript",
    ),
    (
        "shown_images",
        "cards and files in that session's transcript",
    ),
    ("unread_marks", "a mark on the session the user was reading"),
];

/// Tables about a chat that stay behind when the chat moves to another PC.
const TABLES_NOT_MOVED: &[(&str, &str)] = &[
    (
        "login_links",
        "a held login stays on the PC that holds it, for a day at most",
    ),
    (
        "afk_digests",
        "what happened while the user was away from this PC",
    ),
    (
        "afk_events",
        "what happened while the user was away from this PC",
    ),
    ("agent_feedback", "this PC's feedback list"),
    (
        "agent_waits",
        "a chat that waits for something does not move",
    ),
    ("build_queue", "this PC's queue"),
    ("chat_activity", "written again as the chat works"),
    ("chat_agent_moves", "names a board by this PC's id"),
    ("chat_build_sweep", "this PC's build folders"),
    (
        "chat_dispatch_holds",
        "a chat with a message held back does not move",
    ),
    (
        "chat_finished_sweep",
        "this PC's clean-up of finished chats",
    ),
    ("chat_forks", "names message rows by this PC's numbers"),
    ("chat_groups", "the parcel's place names the board"),
    ("chat_moved_rows", "written by the move itself"),
    ("chat_moves_out", "the old PC's record of the move"),
    ("chat_parents_elsewhere", "the parcel carries the parent"),
    ("chat_profiles", "the parcel carries the owner"),
    ("chat_retry_markers", "a retry waiting on this PC"),
    ("chat_shares", "the parcel carries who it is shared with"),
    (
        "chat_stop_holds",
        "held only while a turn end is judged here",
    ),
    ("consent_asks", "approvals stay on the PC that gave them"),
    ("consent_records", "approvals stay on the PC that gave them"),
    (
        "consent_requests",
        "approvals stay on the PC that gave them",
    ),
    ("draft_queue_slots", "the draft's place in this PC's queue"),
    ("entries", "the session log goes as a file"),
    (
        "es_chat_hist",
        "the switch is carried in es_chat, and holds from the start there",
    ),
    ("es_event", "this PC's learner history"),
    ("es_phone", "about this PC"),
    ("es_rendering", "this PC's cache of Spanish text"),
    ("feedback_deleted", "this PC's feedback list"),
    ("feedback_entries", "this PC's feedback list"),
    ("feedback_events", "this PC's feedback list"),
    ("feedback_items", "this PC's feedback list"),
    (
        "gate_stop_chains",
        "counts nudges since the last start here",
    ),
    ("messages", "built again from the session log"),
    ("mirror_attachments", "this PC's copy of another PC's chat"),
    ("mirror_chats", "this PC's copy of another PC's chat"),
    ("mirror_rows", "this PC's copy of another PC's chat"),
    ("paid_open", "what is being spent with this PC's keys"),
    (
        "paid_runs",
        "the clips, their files and the key are this PC's",
    ),
    ("paid_spend", "what was spent with this PC's keys"),
    ("panel_context_sent", "the chat is sent the panel again"),
    ("panel_tab_sets", "open panel tabs are about this PC"),
    ("pending_edits", "a chat with an edit open does not move"),
    ("pinned_pages", "pinned pages are about this PC"),
    ("project_archive_members", "this PC's project archive"),
    ("queued_submissions", "nothing reads it"),
    ("remote_sends", "sends from this PC"),
    ("restart_continuations", "a continuation waiting on this PC"),
    (
        "saved_items",
        "saved items belong to the PC they were saved on",
    ),
    ("schedule_reminders", "schedules stay on their PC"),
    ("schedule_runs", "schedules stay on their PC"),
    ("search_opens", "ranks this PC's search"),
    ("settings_changes", "what can be undone on this PC"),
];

/// Columns of a chat's own row that its roll-over successor does not take.
const COLUMNS_NOT_ROLLED: &[(&str, &str)] = &[
    ("created_by_chat", "crate::mute::inherit copies it"),
    ("harness", "there is only one"),
    ("host_device_id", "the successor is made on the same PC"),
    (
        "import_source",
        "where that session's history was imported from",
    ),
    ("provider", "chosen with the model, which is passed on"),
    ("scroll_anchor", "a place in that session's transcript"),
    ("started_by", "crate::starter::inherit copies it"),
    ("thinking", "the effort, which is passed on"),
    ("week_pct", "crate::starter::inherit copies it"),
    ("week_until", "crate::starter::inherit copies it"),
];

/// Fields of a send or a new chat made here that do not cross the wire under their own name.
const FIELDS: &[(&str, &str, &str)] = &[
    ("ChatSendArgs", "submission_id", "crosses as client_id"),
    ("ChatSendArgs", "action", "crosses as mode"),
    ("ChatSendArgs", "draft_revision", "the draft is this PC's"),
    ("ChatSendArgs", "origin", "a page's send crosses as page"),
    ("ChatSendArgs", "page_title", "crosses in page"),
    ("ChatSendArgs", "page_overview", "crosses in page"),
    (
        "ChatSendArgs",
        "english",
        "Spanish help is offered only on chats that run here",
    ),
    ("ChatCreateArgs", "cwd", "the project there says the folder"),
    (
        "ChatCreateArgs",
        "board_id",
        "the project there says the board",
    ),
    (
        "ChatCreateArgs",
        "start_in_last_mode",
        "the window sets the mode right after",
    ),
    ("ChatCreateArgs", "profile_id", "crosses as person_id"),
    (
        "ChatCreateArgs",
        "source",
        "the far PC knows it came from another one",
    ),
    (
        "ChatSetPermissionModeArgs",
        "chat_only",
        "the far PC always keeps it to that chat",
    ),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path))
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .replace("\r\n", "\n")
}

fn walk(dir: &Path, ends: &[&str], out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("a source folder").flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !["generated", "dev", "node_modules", "target"].contains(&name.as_str()) {
                walk(&path, ends, out);
            }
        } else if ends.iter().any(|e| name.ends_with(e)) && !name.contains(".test.") {
            out.push(path);
        }
    }
}

/// The text of every source file under `dir`, with the unit tests cut off.
fn sources(dir: &str, ends: &[&str]) -> Vec<String> {
    let mut files = Vec::new();
    walk(&root().join(dir), ends, &mut files);
    files
        .into_iter()
        .map(|f| {
            let text = fs::read_to_string(f)
                .expect("a source file")
                .replace("\r\n", "\n");
            without_tests(&text).to_owned()
        })
        .collect()
}

fn without_tests(text: &str) -> &str {
    text.split("#[cfg(test)]\nmod ").next().unwrap_or_default()
}

fn all(pattern: &str, text: &str) -> Vec<String> {
    Regex::new(pattern)
        .expect("a pattern")
        .captures_iter(text)
        .map(|c| c[1].to_owned())
        .collect()
}

/// What sits between `from` and the first `to` after it.
fn between<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let rest = text.split_once(from).unwrap_or_else(|| panic!("{from}")).1;
    rest.split_once(to).unwrap_or_else(|| panic!("{to}")).0
}

/// The text inside the bracket that opens just before `start`.
fn bracketed(text: &str, start: usize) -> &str {
    let mut depth = 1;
    for (i, c) in text[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &text[start..start + i];
        }
    }
    &text[start..]
}

/// Every name in `found` is carried or excused, and every excuse is still needed.
fn decided(
    what: &str,
    found: &BTreeSet<String>,
    carried: impl Fn(&str) -> bool,
    stays: &[(&str, &str)],
    problems: &mut Vec<String>,
) {
    let excused: BTreeMap<&str, &str> = stays.iter().copied().collect();
    for name in found {
        if !carried(name) && !excused.contains_key(name.as_str()) {
            problems.push(format!("{what}: {name} is neither carried nor excused"));
        }
    }
    for name in excused.keys() {
        if !found.contains(*name) || carried(name) {
            problems.push(format!("{what}: {name} is excused but no longer needs it"));
        }
    }
}

fn nothing(problems: Vec<String>) {
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

#[test]
fn what_the_window_asks_about_a_chat_reaches_the_pc_that_runs_it() {
    let call = Regex::new(r"\b(?:api|call)(?:<(?:[^()]|\([^()]*\))*?>)?\(\s*'([a-z][a-z0-9_]+)'")
        .expect("a pattern");
    let chat_id = Regex::new(r"\bchatId\b").expect("a pattern");
    let mut asked = BTreeSet::new();
    for text in sources("ui/src", &[".ts", ".tsx"]) {
        for found in call.captures_iter(&text) {
            let whole = found.get(0).expect("the call");
            let line = text[..whole.start()].rfind('\n').map_or(0, |i| i + 1);
            // From the start of the line: the function's own arguments often name the chat.
            let open = whole.start() + whole.as_str().rfind('(').expect("its bracket") + 1;
            let end = open + bracketed(&text, open).len();
            if chat_id.is_match(&text[line..end]) && !found[1].starts_with("devices_") {
                asked.insert(found[1].to_owned());
            }
        }
    }
    assert!(asked.len() > 80, "the window was read: {}", asked.len());

    let remote = read("host/crates/chats/src/remote.rs");
    let route = between(&remote, "async fn route(", "_ => Err(");
    let mut routed: BTreeSet<String> = all(r#""([a-z_]+)""#, route).into_iter().collect();
    routed.extend(["message_output_save", "model_catalogue", "saved_save"].map(String::from));
    // Kept on this PC first; the app's own loop then carries the link to the chat's PC.
    routed.insert("login_link_keep".to_owned());
    let mut problems = Vec::new();
    decided(
        "op",
        &asked,
        |op| routed.contains(op),
        OPS_STAY,
        &mut problems,
    );

    // Listed for the other PC is not enough: something there has to answer it.
    let sent_on = between(
        route,
        "remote.draft_save(parse(args)?).await,",
        "=> remote.chat_op(&op, args).await",
    );
    let mirror = read("host/crates/devices/src/route.rs");
    let whole = [
        helm_devices::wire::CHAT_READS,
        helm_devices::wire::CHAT_WRITES,
    ]
    .concat();
    for op in all(r#""([a-z_]+)""#, sent_on) {
        if !whole.contains(&op.as_str()) && !mirror.contains(&format!("\"{op}\"")) {
            problems.push(format!(
                "op: {op} is routed but the other PC has no answer for it"
            ));
        }
    }
    for op in whole {
        if !routed.contains(op) {
            problems.push(format!(
                "op: {op} can run on the other PC but is never sent there"
            ));
        }
    }
    nothing(problems);
}

/// A default body answers for a port that forgot the method. The hub's wrapper has its own check
/// that it passes every method on.
#[test]
fn this_pcs_port_answers_every_call_itself() {
    let serve = read("host/crates/devices/src/serve.rs");
    let asked = between(&serve, "pub trait ChatPort", "\n}\n");
    let answered = read("host/crates/devices/src/host.rs");
    let answered = between(&answered, "impl ChatPort for HostPort {", "\n}\n");
    let method = r"(?m)^    fn (\w+)";
    let has: BTreeSet<String> = all(method, answered).into_iter().collect();
    let asked = all(method, asked);
    assert!(asked.len() > 50, "the trait was read: {}", asked.len());
    let missing: Vec<_> = asked.into_iter().filter(|m| !has.contains(m)).collect();
    assert!(missing.is_empty(), "left to the default: {missing:?}");
}

#[test]
fn what_the_window_hears_about_a_chat_reaches_a_pc_watching_it() {
    let mut heard = BTreeSet::new();
    for text in sources("ui/src", &[".ts", ".tsx"]) {
        heard.extend(all(r"bus\.on\(\s*'(\w+)'", &text));
    }
    // Events the watching PC raises itself from what the other one tells it.
    heard.retain(|kind| !kind.starts_with("devices_"));
    assert!(heard.len() > 40, "the window was read: {}", heard.len());

    let serve = read("host/crates/devices/src/serve.rs");
    let passed = between(&serve, "            \"chat\"\n", "if !lock(");
    let mut passed: BTreeSet<String> = all(r#""(\w+)""#, passed).into_iter().collect();
    passed.insert("chat".to_owned());
    let mut problems = Vec::new();
    decided(
        "event",
        &heard,
        |k| passed.contains(k),
        EVENTS_STAY,
        &mut problems,
    );

    // Passed on is not enough: the watching PC has to take it in.
    let mirror = read("host/crates/devices/src/mirror.rs");
    for kind in &passed {
        if !mirror.contains(&format!("\"{kind}\"")) {
            problems.push(format!(
                "event: {kind} is sent but the watching PC drops it"
            ));
        }
    }
    nothing(problems);
}

#[test]
fn what_a_chat_keeps_goes_to_its_next_session_and_with_it_to_another_pc() {
    let create = Regex::new(r"CREATE TABLE(?: IF NOT EXISTS)? (\w+)\s*\(").expect("a pattern");
    let chat_id = Regex::new(r"\bchat_id\b").expect("a pattern");
    let mut tables = BTreeSet::new();
    let mut columns = BTreeSet::new();
    for text in sources("host/crates", &[".rs"]) {
        for found in create.captures_iter(&text) {
            let body = bracketed(&text, found.get(0).expect("the statement").end());
            if chat_id.is_match(body) {
                tables.insert(found[1].to_owned());
            }
            if &found[1] == "chats" {
                columns.extend(all(r"(?m)^\s*(\w+)\s+(?:TEXT|INTEGER)\b", body));
            }
        }
        // The ways a column is added to a chat's row later.
        columns.extend(all(r"ALTER TABLE chats ADD COLUMN (\w+)", &text));
        columns.extend(all(r#"(?:\(|add\()"chats", "(\w+)""#, &text));
        for list in all(
            r"for column in \[([^\]]*)\] \{(?:[^}]|\}\)?\?;)*?pragma_table_info\('chats'\)",
            &text,
        ) {
            columns.extend(all(r#""(\w+)""#, &list));
        }
    }
    assert!(tables.len() > 60, "the tables were read: {}", tables.len());
    assert!(
        columns.len() > 25,
        "the columns were read: {}",
        columns.len()
    );

    let roll = read("host/crates/chats/src/rollover.rs");
    let roll = without_tests(&roll);
    let named = |name: &str| {
        Regex::new(&format!(r"\b{name}\b"))
            .expect("a pattern")
            .is_match(roll)
    };
    let moving = read("host/crates/chats/src/moving.rs");
    let moved: BTreeSet<String> = all(r#"\("(\w+)", BY_"#, &moving).into_iter().collect();
    let mut problems = Vec::new();
    decided(
        "roll over, table",
        &tables,
        named,
        TABLES_NOT_ROLLED,
        &mut problems,
    );
    decided(
        "move, table",
        &tables,
        |t| moved.contains(t),
        TABLES_NOT_MOVED,
        &mut problems,
    );
    decided(
        "roll over, column",
        &columns,
        named,
        COLUMNS_NOT_ROLLED,
        &mut problems,
    );
    nothing(problems);
}

#[test]
fn a_send_and_a_new_chat_keep_every_field_on_the_way() {
    let types = read("host/crates/chats/src/types.rs") + &read("host/crates/chats/src/submit.rs");
    let wire = read("host/crates/devices/src/wire.rs");
    let fields = |text: &str, name: &str| -> Vec<String> {
        let body = between(text, &format!("pub struct {name} {{\n"), "\n}\n");
        all(r"(?m)^    pub (\w+):", body)
    };
    let mut problems = Vec::new();
    for (local, far) in [
        ("ChatSendArgs", "SendArgs"),
        ("ChatSetModelArgs", "SetModelArgs"),
        ("ChatCreateArgs", "CreateArgs"),
        ("ChatSetPermissionModeArgs", "SetPermissionArgs"),
    ] {
        let found = fields(&types, local).into_iter().collect();
        let carried = fields(&wire, far);
        let stays: Vec<_> = FIELDS
            .iter()
            .filter(|f| f.0 == local)
            .map(|f| (f.1, f.2))
            .collect();
        decided(
            local,
            &found,
            |f| carried.iter().any(|c| c == f),
            &stays,
            &mut problems,
        );
    }
    nothing(problems);
}
