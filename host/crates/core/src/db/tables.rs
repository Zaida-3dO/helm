//! The table-level settings class registry, beside the
//! preference keys' `CLASSIFIED`. Every SQLite table any crate creates is listed here with who may
//! change it:
//!
//! - `Tool`: rows an agent may change, only through that feature's own host tool or through the
//!   settings tools (`app_update_settings`, or `app_stage_settings` when the key needs approval).
//! - `Data`: the app's own records (chats, messages, projects, caches), never a setting.
//!
//! The app's `every_table_is_classified` test opens a database with every registered migration and
//! fails on any table missing from this list. A crate adding a table adds one line here.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableClass {
    Tool,
    Data,
}

use TableClass::*;

pub const CLASSIFIED_TABLES: &[(&str, TableClass)] = &[
    // Core.
    ("counters", Data),
    ("preferences", Data), // classified per key in prefs::classes
    ("projects", Data),
    ("chats", Data),
    ("chat_summary", Data),
    ("chat_finished_sweep", Data),
    ("chat_finished_sweep_start", Data),
    ("chat_build_sweep", Data),
    ("chat_build_sweep_start", Data),
    ("messages", Data),
    ("submissions", Data),
    ("runs", Data),
    ("entries", Data),
    // Chats.
    ("chat_completions", Data),
    ("chat_file_cleanup", Data),
    ("chat_retry_markers", Data),
    ("chat_titles", Data),
    // When a chat last answered a card, so a roll over never cuts an answered question short.
    ("chat_card_answers", Data),
    ("message_records", Data),
    ("draft_queue_slots", Data),
    ("queued_submissions", Data),
    ("restart_continuations", Data),
    ("submission_context", Data),
    ("submission_meta", Data),
    ("submission_sender", Data),
    ("unread_marks", Data),
    ("chat_activity", Data),
    // A turn start held for capacity, changed only through the queue's own ops and tools.
    ("chat_dispatch_holds", Tool),
    ("chat_forks", Data),
    ("fork_carry", Data),
    // A chat that followed its project's folder: what it was, and the channel it answers on.
    ("chat_folder_changes", Data),
    ("chat_channels", Data),
    ("chat_folder_changeover", Data),
    ("folder_rows_removed", Data),
    // A chat moved to another PC: its old message row ids, and the moves that let it go.
    ("chat_moved_rows", Data),
    ("chat_moves_out", Data),
    ("pending_edits", Data),
    ("chat_attachments", Data),
    ("shown_galleries", Data),
    ("shown_images", Data),
    // The files a chat asked to show, which a PC watching it may read.
    ("shown_files", Data),
    ("option_boards", Data),
    // How many pictures a picture chat makes per message (the composer's count).
    ("picture_counts", Data),
    // The count last chosen before any picture chat existed to hold it.
    ("picture_last_count", Data),
    // The picture a picture chat's next round starts from ("Edit this"), and the rounds asked
    // for with "More like this" until they start.
    ("picture_picks", Data),
    ("picture_variations", Data),
    ("chat_attachment_refs", Data), // file, folder and chat references
    ("chat_attention", Data),
    ("chat_triage", Data),
    ("chat_flags", Data),
    // What went wrong in a chat, how it was tried again and how that ended.
    ("chat_failures", Data),
    // The Claude model a chat was on before the plan's limit moved it to a local one.
    ("chat_limit_moves", Data),
    // A turn end the stop judge is holding while it decides (cleared on every exit and at start-up).
    ("chat_stop_holds", Data),
    ("chat_turn_usage", Data),
    ("chat_start_sizes", Data),
    ("chat_start_warned", Data),
    // What a roll-over successor continues, and what a chat was told and reported of its project's
    // startup instructions (the instructions themselves are a column of project_local).
    ("chat_succession", Data),
    // The features waiting to be run one after another, started by the host from the queue panel.
    ("build_queue", Data),
    ("chat_startup", Data),
    ("chat_startup_sent", Data),
    ("agent_waits", Data),
    ("saved_items", Data),
    ("saved_item_notes", Data),
    ("chat_mutes", Tool),
    // The chat search index (an FTS5 table and its shadow tables).
    ("message_search", Data),
    ("message_search_data", Data),
    ("message_search_idx", Data),
    ("message_search_docsize", Data),
    ("message_search_config", Data),
    // Claude Code's own chat records: Helm's index of them (an FTS5 table and its shadows).
    ("claude_chat_records", Data),
    ("claude_chat_search", Data),
    ("claude_chat_search_content", Data),
    ("claude_chat_search_data", Data),
    ("claude_chat_search_idx", Data),
    ("claude_chat_search_docsize", Data),
    ("claude_chat_search_config", Data),
    // Projects.
    ("board_projects", Data),
    ("board_sync_state", Data),
    ("chat_groups", Data),
    ("chat_parents_elsewhere", Data),
    ("project_archive_members", Data),
    ("project_local", Data),
    ("project_parents", Data),
    ("project_pins", Data),
    ("project_top_level", Data),
    ("repositories", Tool),
    ("repo_checkouts", Tool),
    ("repo_ignored", Data),
    ("repo_push_guard", Tool),
    ("repo_worktree_settings", Tool),
    ("worktree_config", Tool),
    ("project_notes", Tool),
    ("board_connection", Tool),
    // Panel.
    ("panel_tab_sets", Data),
    ("panel_context", Tool),
    ("panel_context_sent", Data),
    ("review_comments", Data),
    ("panel_vaults", Tool),
    ("panel_vault_default", Tool),
    // Search.
    ("search_opens", Data),
    // Actions.
    ("action_sets", Tool),
    // Consent.
    ("consent_requests", Data),
    ("consent_asks", Data),
    ("consent_records", Data),
    // Host tools: the "Changed by chats" ring with Undo.
    ("settings_changes", Data),
    // A chat's own reply length; follows the chat's deletion.
    ("chat_verbosity", Data),
    ("agent_feedback", Data),
    // The retired feedback store: its rows are kept, and nothing reads or writes them.
    ("feedback_items", Data),
    ("feedback_entries", Data),
    ("feedback_events", Data),
    ("feedback_deleted", Data),
    // Usage: the last plan-usage reading.
    ("plan_usage", Data),
    // Item links: which chats work on which board item. Stored only in Helm.
    ("item_chat_links", Data),
    // Schedules: saved prompts and their run receipts.
    ("schedules", Tool),
    ("schedule_runs", Data),
    ("schedule_progress", Data),
    ("schedule_reminders", Data),
    // AFK.
    ("afk_settings", Tool),
    ("afk_spans", Data),
    ("afk_digests", Data),
    ("afk_events", Data),
    // The question gatekeeper: its settings and its audit trail of the asks it looked at.
    ("gate_settings", Tool),
    ("gate_asks", Data),
    // The run of nudges a chat is on (the gatekeeper's own count), and a board's working mode.
    ("gate_stop_chains", Data),
    // Chats another chat placed on a board, which keep the mode they had there.
    ("chat_agent_moves", Data),
    ("board_working_modes", Tool),
    // Gather only per chat: the user's composer switch, or the chat's own agent via app_gather_mode.
    ("chat_gather_modes", Tool),
    // The Spanish layer: the word list copy, what each person knows and did, their settings and
    // each chat's own switch. A person's words change only through the layer's own ops.
    ("es_lemma", Data),
    ("es_strength", Data),
    ("es_event", Data),
    ("es_grammar", Data),
    ("es_written", Data),
    ("es_profile", Data),
    ("es_settings", Tool),
    ("es_chat", Tool),
    // When each of those two changed; written with them.
    ("es_settings_hist", Data),
    ("es_chat_hist", Data),
    ("es_meta", Data),
    // The Spanish layer's renderings, translated selections and the phone messages they went to: a
    // cache beside the chats, kept by the layer alone.
    ("es_rendering", Data),
    ("es_span", Data),
    ("es_phone", Data),
    ("es_word", Data),
    // The lessons, and what the reader thought of them.
    ("es_lesson", Data),
    ("es_vote", Data),
    // Local model servers: the addresses, switches and numbers around them.
    ("local_model_settings", Tool),
    // Which Ollama variants Helm made for chat windows; written and pruned by Helm alone.
    ("local_model_variants", Data),
    // Whether local models are unloaded and kept off, and since when.
    ("local_model_lock", Tool),
    // The GPU hold a chat sets while it uses the card (app_gpu hold and release).
    ("local_model_hold", Tool),
    // The llama.cpp processes Helm started, so a stop ends exactly those; written by Helm alone.
    ("local_launched", Data),
    // Web search: the Claude-chats switch (agents may change it through the settings tools) and
    // the last settings file imported from. The Brave key is in the credential store, not here.
    ("web_search_settings", Tool),
    // Image generation: the ComfyUI address, the folder and the image models (agents may change it
    // through the settings tools).
    ("image_gen_settings", Tool),
    // Profiles (the people who use Helm) and the label each chat carries; chats never change them.
    ("profiles", Tool),
    ("chat_profiles", Tool),
    ("chat_shares", Tool),
    ("chat_tags", Tool),
    // A person the user unlinked or deleted stays so until they link them on purpose.
    ("declined_people", Data),
    // Messages other devices sent here, kept a week so a repeat runs once.
    ("remote_sends", Data),
    // This PC's copy of the other devices of the household and the chats they run: what the hub
    // and those devices said, never a setting.
    ("devices", Data),
    ("mirror_projects", Data),
    ("mirror_chats", Data),
    ("mirror_rows", Data),
    ("mirror_cursor", Data),
    // Staged images and files waiting to cross to a chat another device runs.
    ("mirror_attachments", Data),
    // Which PC a chat was last typed on, so what it opens opens there.
    ("device_typed_on", Data),
    // This install's own device id and name; written by Helm and the user's rename alone.
    ("device_self", Tool),
    // Sealed pages: pins are made through app_pin_page; a page's saved state is its own.
    ("pinned_pages", Tool),
    ("page_state", Data),
    ("page_seen", Data),
    // Memory indexing: what is uploaded to the hub's search index is the user's decision (agents
    // go through app_memory_index and the Allow card); the doc rows are only a record of what was sent.
    ("memindex_sources", Tool),
    ("memindex_settings", Tool),
    ("memindex_docs", Data),
    // Dictation: which speech-to-text server the microphone button sends audio to.
    ("dictation_settings", Tool),
    // The Telegram gate ledger: what wants telling a person, and what their Telegram chat decided;
    // written by the host and that chat's tool alone, and its one-line-per-day digest stamps.
    ("tg_gate_rows", Data),
    ("tg_gate_digest_days", Data),
    // What Helm put on a person's phone, and the lines of their pinned standing message; written
    // by the host and that person's Telegram chat's own tools alone.
    ("tg_sent", Data),
    ("tg_standing", Data),
    // Chats lately started from the phone, so the same request sent again finds its chat.
    ("phone_started", Data),
    // This PC's mirror of the hub's household Library: the items, the albums and their links, the
    // sync state, the fetched file cache and the undo rows — what the hub said and the files kept
    // for it, never a setting. A chat changes the shelf only through the library's own tool, which
    // goes to the hub and the mirror follows.
    ("library_items", Data),
    ("library_albums", Data),
    ("library_item_albums", Data),
    ("library_state", Data),
    ("library_files", Data),
    ("library_undo", Data),
    // Pay as you go: the settings a chat changes through the payAsYouGo key, and what was spent and
    // made, which only Helm writes.
    ("paid_settings", Tool),
    ("paid_spend", Data),
    ("paid_open", Data),
    ("paid_runs", Data),
    ("paid_run_items", Data),
    // Saved website logins: a chat turns one off or removes it only through app_logins.
    ("saved_logins", Tool),
    ("saved_login_uses", Data),
    // Logins shared as a link, waiting for the user's card: only Helm's own window answers it.
    ("login_links", Data),
];

/// The class of a table, or None when it is unclassified.
pub fn table_class(name: &str) -> Option<TableClass> {
    CLASSIFIED_TABLES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (n, _) in CLASSIFIED_TABLES {
            assert!(seen.insert(*n), "{n} is listed twice");
        }
        assert_eq!(table_class("chats"), Some(Data));
        assert_eq!(table_class("nope"), None);
    }
}
