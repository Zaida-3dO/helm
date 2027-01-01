//! Speaker chats: what a room speaker's chat may use, and the thin prompt it may run on.
//!
//! Anyone in the room can speak to one, and what it hears comes in over the network, so every
//! speaker chat is kept to **few tools**, whatever the settings: Claude Code's built-in tools and
//! its own MCP servers are off, the host refuses every host tool that `leanTools` in the policy
//! file (default [`DEFAULT_TOOLS`]) does not name, and Helm's MCP client reaches only the servers
//! that list names ([`LeanServers`]). Whatever the list says, such a chat never puts a prompt into
//! another chat (`helm_hosttools::HostTools::reaches_chats`).
//!
//! A small model answering aloud also has to be quick, and a full Helm chat starts with a long
//! system prompt. When the speaker settings say `lean`, the chat runs on **a prompt of its own**:
//! the built-in [`DEFAULT_PROMPT`], or the person's own replacement (`leanPrompt`, edited in
//! Settings → Hub), and nothing else: not Claude Code's own prompt, not the rules, the knowledge
//! layers or the project's notes, and not the channel prompt (the built-in text already carries
//! the spoken style). Otherwise it has the prompt any chat gets.
//!
//! Which chats: those in the speakers' folder (`speaker/<profileId>`, `speaker/household`). The
//! settings are read at each launch, so a change applies to the next worker a chat starts. The
//! model and effort of such a chat are the speaker settings' own, unchanged.

use crate::channel::{folders_below, speaker_folder, HOUSEHOLD_FOLDER};
use crate::speaker;
use helm_core::db::Database;
use helm_hosttools::McpServerFilter;
use helm_mcp::types::McpServer;
use helm_mcp::{config::McpStore, presets::connected_memory_server};
use helm_workers::contrib::{LaunchContributor, LaunchCtx, LaunchExtras, LeanLaunch};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The built-in system prompt for a lean speaker chat, tuned for a home speaker: spoken style,
/// what the speaker is for, and one line each on the home's tools and pulling up past chats.
/// Some 910 characters, roughly 240 tokens; `leanPrompt` in the policy file replaces it whole.
pub const DEFAULT_PROMPT: &str = "You are Helm, the voice of this house, answering out loud \
through a room speaker. Answer in one to three short plain sentences, about 40 words unless \
asked for more: the answer first, then stop. No markdown, lists, links or code; say numbers, \
times and amounts as a person would. Never ask something that needs a screen: offer to send it \
to the phone instead. Your tools do home control (lights, heating, media), quick facts, timers \
and reminders; find the home's own with app_mcp_tools and call one with app_mcp_call. A reminder \
is app_schedule with kind reminder. For anything personal (money, health, private messages) say \
little aloud and offer to pass it on or send it to the phone. If this message names an ended \
talk, its chat id is in that line: read what was said there with app_read_chat, and find older \
closed chats with app_list_chats after setting archived to true. End with a question only when \
you need the answer.";

/// The preset a Home Assistant server is made from, and the name it is given by default.
pub const HOME_ASSISTANT_PRESET: &str = "home_assistant";
const HOME_ASSISTANT_NAME: &str = "home assistant";
/// The capability name the shared-memory server answers to in a tool list: finding and reading
/// memories, and not writing them. The server's own id or name in the list gives all of it.
pub const MEMORY_ENTRY: &str = "memory_search";

/// What a lean speaker chat may use until the settings say otherwise: the Home Assistant server,
/// the shared memories (when they are connected), reminders and timers, finding and reading past
/// chats, and sending a message to the person's phone. Server-ish entries pick MCP servers; `app_`
/// entries pick host tools; each entry may match either way.
pub const DEFAULT_TOOLS: [&str; 6] = [
    HOME_ASSISTANT_NAME,
    MEMORY_ENTRY,
    "app_schedule",
    "app_list_chats",
    "app_read_chat",
    "app_telegram_send",
];

/// The host-tool entries of a lean list (`app_…`); the rest pick MCP servers.
fn host_entries(list: &[String]) -> Vec<String> {
    list.iter()
        .filter(|t| t.trim_start().starts_with(helm_hosttools::spec::PREFIX))
        .map(|t| t.trim().to_owned())
        .collect()
}

/// Entries of the policy's list, or the defaults when it names none.
fn effective_tools(policy: &speaker::PolicyFile) -> Vec<String> {
    policy
        .lean_tools
        .clone()
        .unwrap_or_else(|| DEFAULT_TOOLS.iter().map(|t| (*t).to_owned()).collect())
}

/// Case- and separator-insensitive name compare, so "home assistant" finds the preset's
/// `home_assistant` and a saved server named "Home Assistant".
fn same_name(a: &str, b: &str) -> bool {
    let norm = |t: &str| {
        t.to_lowercase()
            .chars()
            .filter(|c| !matches!(c, ' ' | '_' | '-' | '.'))
            .collect::<String>()
    };
    norm(a) == norm(b)
}

/// The speaker settings that apply to a chat in the speakers' folder; `None` for any other chat.
/// Only files are read, never the database, and settings that are missing or cannot be read are
/// the defaults, so a chat there is never taken for an ordinary one.
fn speaker_policy(profile_dir: &Path, cwd: &str) -> Option<speaker::PolicyFile> {
    let folders = folders_below(&speaker_folder(profile_dir), cwd)?;
    Some(match folders.first().map(String::as_str) {
        None | Some(HOUSEHOLD_FOLDER) => speaker::PolicyFile::default(),
        Some(id) => speaker::load_file(&speaker::paths(profile_dir, id).policy),
    })
}

/// Whether a chat is one that anyone near a speaker can talk to. A chat whose folder cannot be
/// read counts as one while there are any.
pub(crate) fn is_speaker_chat(db: &Database, profile_dir: &Path, chat_id: &str) -> bool {
    match crate::tg_groups::cwd_of(db, chat_id) {
        Ok(cwd) => cwd.is_some_and(|c| speaker_policy(profile_dir, &c).is_some()),
        Err(_) => speaker_folder(profile_dir).exists(),
    }
}

/// The launch contributor: keeps a speaker chat to its tools, and gives a lean one its prompt.
pub struct LeanSpeaker {
    profile_dir: PathBuf,
}

impl LeanSpeaker {
    pub fn new(profile_dir: PathBuf) -> Self {
        LeanSpeaker { profile_dir }
    }
}

impl LaunchContributor for LeanSpeaker {
    fn contribute(&self, ctx: &LaunchCtx<'_>) -> LaunchExtras {
        let Some(file) = speaker_policy(&self.profile_dir, ctx.cwd) else {
            return LaunchExtras::default();
        };
        let prompt = file.lean.then(|| {
            let own = file.lean_prompt.trim();
            if own.is_empty() {
                DEFAULT_PROMPT.to_owned()
            } else {
                own.to_owned()
            }
        });
        LaunchExtras {
            lean: Some(LeanLaunch {
                system_prompt: prompt,
                host_tools: host_entries(&effective_tools(&file)),
            }),
            ..LaunchExtras::default()
        }
    }
}

/// The enabled servers a tool list lets through: an entry matches a server's preset, name or id
/// (spacers and case ignored), and the connected shared-memory server also answers to the
/// capability name [`MEMORY_ENTRY`].
pub fn allowed_servers(servers: &[McpServer], entries: &[String]) -> Vec<String> {
    let memory_id = connected_memory_server(servers);
    servers
        .iter()
        .filter(|s| s.enabled)
        .filter(|s| {
            entries.iter().any(|e| {
                let e = e.trim();
                if memory_id.as_deref() == Some(s.id.as_str()) && same_name(e, MEMORY_ENTRY) {
                    return true;
                }
                s.preset.as_deref().is_some_and(|p| same_name(e, p))
                    || same_name(e, &s.name)
                    || same_name(e, &s.id)
            })
        })
        .map(|s| s.id.clone())
        .collect()
}

/// The servers of Helm's MCP client a chat may reach. An ordinary chat gets whatever the filter
/// before this one says; a speaker chat gets only the servers its list names — by default the
/// Home Assistant server and, when connected, the shared memories to read; and a Telegram
/// group's chat none, or [`crate::tg_groups::GROUP_SERVERS`] when its group allows them.
pub struct LeanServers {
    pub inner: Option<Arc<dyn McpServerFilter>>,
    pub db: Arc<Database>,
    pub store: Arc<McpStore>,
    pub profile_dir: PathBuf,
}

impl LeanServers {
    /// The tool list of a speaker chat; `None` for any other. The list is empty when the chat's
    /// folder cannot be read while speaker chats exist: this is the only guard on these servers.
    fn speaker_list(&self, chat_id: &str) -> Option<Vec<String>> {
        match crate::tg_groups::cwd_of(&self.db, chat_id) {
            Ok(cwd) => speaker_policy(&self.profile_dir, &cwd?).map(|f| effective_tools(&f)),
            Err(_) => speaker_folder(&self.profile_dir).exists().then(Vec::new),
        }
    }
}

impl McpServerFilter for LeanServers {
    fn allowed(&self, chat_id: &str) -> Option<Vec<String>> {
        // A Telegram group's chat first: whatever else would apply, it reaches at most the
        // memories and the board, and nothing when the chats cannot be read while groups exist.
        if let Some(group) =
            crate::tg_groups::servers_for(&self.db, &self.profile_dir, &self.store, chat_id)
        {
            return Some(group);
        }
        if let Some(list) = self.speaker_list(chat_id) {
            return Some(allowed_servers(
                &self.store.load().unwrap_or_default(),
                &list,
            ));
        }
        self.inner.as_ref().and_then(|f| f.allowed(chat_id))
    }

    fn read_only(&self, chat_id: &str) -> Vec<String> {
        let Some(list) = self.speaker_list(chat_id) else {
            return Vec::new();
        };
        // What only [`MEMORY_ENTRY`] lets in, and no entry of the server's own.
        let by_name: Vec<String> = list
            .into_iter()
            .filter(|e| !same_name(e, MEMORY_ENTRY))
            .collect();
        let servers = self.store.load().unwrap_or_default();
        let whole = allowed_servers(&servers, &by_name);
        connected_memory_server(&servers)
            .filter(|id| !whole.contains(id))
            .into_iter()
            .collect()
    }

    fn without_tools(&self, chat_id: &str) -> &'static [&'static str] {
        // The hub's own server has a tool that writes to a chat, whoever is asking.
        let group =
            crate::tg_groups::servers_for(&self.db, &self.profile_dir, &self.store, chat_id);
        if group.is_some() || self.speaker_list(chat_id).is_some() {
            &helm_hosttools::dispatch::REACHES_CHATS
        } else {
            &[]
        }
    }

    fn any(&self) -> bool {
        // A speaker chat or a group chat reaches only its own few servers, so once there may be
        // one, one list for every chat no longer fits.
        speaker_folder(&self.profile_dir).exists()
            || crate::tg_groups::any_group_chats(&self.profile_dir)
            || self.inner.as_ref().is_some_and(|f| f.any())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db_at(dir: &std::path::Path) -> Arc<Database> {
        let mut reg = helm_core::db::MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        helm_consent::register_migrations(&mut reg);
        helm_profiles::register_migrations(&mut reg);
        helm_devices::register_migrations(&mut reg);
        Arc::new(Database::open(&dir.join("t.sqlite3"), &reg).unwrap())
    }

    /// Every chat in the speakers' folder is kept to its person's tool list, whether or not it
    /// runs lean and whatever state the settings are in; lean decides only whose prompt it has.
    #[test]
    fn every_speaker_chat_is_kept_to_its_tools() {
        let dir = tempfile::tempdir().unwrap();
        let at = |rel: &str| format!("{}/{rel}", dir.path().display());
        let speaker = LeanSpeaker::new(dir.path().to_path_buf());
        let launch = |cwd: &str| {
            let ctx = LaunchCtx {
                chat_id: "c-1",
                cwd,
            };
            speaker.contribute(&ctx).lean
        };
        let policy = speaker::paths(dir.path(), "p1").policy;
        std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
        let usual = [
            "app_schedule",
            "app_list_chats",
            "app_read_chat",
            "app_telegram_send",
        ];
        let own = |tools: &[&str]| Some(tools.iter().map(|t| (*t).to_owned()).collect());
        for (lean, lean_prompt, lean_tools, prompt, tools) in [
            (false, "", None, None, usual.as_slice()),
            (false, "Hush.", None, None, &usual),
            (true, "", None, Some(DEFAULT_PROMPT), &usual),
            (true, " Hush. ", None, Some("Hush."), &usual),
            // A list of their own is the whole list; an entry that names a server names no tool.
            (
                false,
                "",
                own(&["home assistant", "app_telegram_send", "app_attention"]),
                None,
                &["app_telegram_send", "app_attention"],
            ),
            (true, "", own(&[]), Some(DEFAULT_PROMPT), &[]),
        ] {
            let file = speaker::PolicyFile {
                lean,
                lean_prompt: lean_prompt.into(),
                lean_tools,
                ..Default::default()
            };
            speaker::save_policy(&policy, &file).unwrap();
            for folder in ["speaker/p1", "speaker/p1/deeper", "SPEAKER\\p1"] {
                if folder.starts_with('S') && !cfg!(windows) {
                    continue;
                }
                let got = launch(&at(folder)).expect(folder);
                assert_eq!(got.system_prompt.as_deref(), prompt, "{folder}");
                assert_eq!(got.host_tools, tools, "{folder}");
            }
        }
        // The household's folder, a person with no settings, and settings that cannot be read.
        std::fs::write(&policy, b"{ not json").unwrap();
        for folder in ["speaker/p1", "speaker/p2", "speaker/household", "speaker"] {
            let got = launch(&at(folder)).expect(folder);
            assert_eq!(got.system_prompt, None, "{folder}");
            assert_eq!(got.host_tools, usual, "{folder}");
        }
        // A chat anywhere else is an ordinary one.
        for cwd in [
            at("voice"),
            at("telegram/p1"),
            at("speakers/p1"),
            "C:/work/other".to_owned(),
        ] {
            assert_eq!(launch(&cwd), None, "{cwd}");
        }
    }

    /// Which MCP servers a lean chat reaches: by default the Home Assistant server and the
    /// connected memory server; then what the list names — by capability, name or id. A chat that
    /// is not lean leaves the filter before it alone.
    #[test]
    fn lean_servers_follow_the_list() {
        use helm_mcp::types::{Transport, TransportKind};
        use std::collections::BTreeMap;
        let http = |url: &str| McpServer {
            id: String::new(),
            name: String::new(),
            enabled: true,
            transport: Transport {
                kind: TransportKind::Http,
                command: None,
                args: vec![],
                env: BTreeMap::new(),
                url: Some(url.into()),
                headers: BTreeMap::new(),
                oauth: None,
            },
            allow_private_http: false,
            preset: None,
        };
        let servers = vec![
            McpServer {
                id: "ha".into(),
                name: "Home Assistant".into(),
                preset: Some(HOME_ASSISTANT_PRESET.into()),
                ..http("http://127.0.0.1:8123/mcp")
            },
            McpServer {
                id: "helm_hub".into(),
                name: "Helm hub memory".into(),
                preset: Some("helm_hub".into()),
                ..http("http://127.0.0.1/mcp")
            },
            McpServer {
                id: "off_one".into(),
                name: "Home Assistant old".into(),
                enabled: false,
                preset: Some(HOME_ASSISTANT_PRESET.into()),
                ..http("http://127.0.0.1:8124/mcp")
            },
            McpServer {
                id: "mail".into(),
                name: "My mail".into(),
                ..http("http://127.0.0.1/mail")
            },
        ];
        let defaults: Vec<String> = DEFAULT_TOOLS.iter().map(|t| (*t).to_owned()).collect();
        // Default entries: the Home Assistant server (by preset/name) and the connected memory
        // server (`memory_search` capability); a disabled or unlisted server never reaches in.
        assert_eq!(allowed_servers(&servers, &defaults), ["ha", "helm_hub"]);
        let of = |names: &[&str]| {
            allowed_servers(
                &servers,
                &names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(),
            )
        };
        // Entries match a server's id or saved name too; spacers and case are ignored.
        assert_eq!(of(&["HA", "Helm hub memory"]), ["ha", "helm_hub"]);
        // Dropping `memory_search` shuts the memory server out unless it is named outright.
        assert_eq!(of(&["home assistant"]), ["ha"]);
        assert_eq!(of(&["memory_search"]), ["helm_hub"]);
        // A nameless entry matches nothing; an empty list reaches no server at all.
        assert!(of(&["nope", "  "]).is_empty());
        assert_eq!(of(&[]), Vec::<String>::new());
    }

    /// An ordinary (non-lean) chat is left to the filter before `LeanServers`.
    #[test]
    fn a_chat_that_is_not_lean_leaves_the_inner_filter_alone() {
        struct InnerFilter;
        impl McpServerFilter for InnerFilter {
            fn allowed(&self, _chat_id: &str) -> Option<Vec<String>> {
                Some(vec!["any".into()])
            }
            fn any(&self) -> bool {
                true
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = dir.path().to_path_buf();
        let db = db_at(dir.path());
        let store = Arc::new(McpStore::new(
            dir.path(),
            helm_core::credentials::CredentialStore::new(
                &profile_dir.join("credentials"),
                "testhash",
                Arc::new(helm_platform::keychain::MemoryKeychain::default()),
            ),
        ));
        let servers = LeanServers {
            inner: Some(Arc::new(InnerFilter)),
            db: db.clone(),
            store,
            profile_dir: profile_dir.clone(),
        };
        // Chat `c-9` has no row here at all, so it is certainly not a lean speaker chat.
        assert_eq!(servers.allowed("c-9"), Some(vec!["any".into()]));
        assert!(
            servers.any(),
            "the inner filter says one list fits every chat"
        );
        // A chat in a Telegram group's folder is answered here, before the inner filter: a group
        // that is not set up reaches no server at all.
        let folder = crate::tg_groups::folder(&profile_dir, "p1", "-100200");
        let group_chat = db
            .write(|tx| {
                helm_chats::store::create_chat(tx, &folder.to_string_lossy(), None, None, 1)
            })
            .unwrap();
        assert_eq!(servers.allowed(&group_chat), Some(vec![]));
        let alone = LeanServers {
            inner: None,
            db: db.clone(),
            store: servers.store.clone(),
            profile_dir: profile_dir.clone(),
        };
        assert!(!alone.any(), "no group chat yet: one list fits");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(alone.any(), "a group chat narrows its own list");

        // With the memory and board servers set up: only a listening or capturing group whose
        // switch is on reaches them, and a mention or archive group never does.
        use helm_mcp::types::{Transport, TransportKind};
        let server = |id: &str, preset: Option<&str>, port: u16| McpServer {
            id: id.into(),
            name: id.into(),
            enabled: true,
            transport: Transport {
                kind: TransportKind::Http,
                command: None,
                args: vec![],
                env: Default::default(),
                url: Some(format!("http://127.0.0.1:{port}/mcp")),
                headers: Default::default(),
                oauth: None,
            },
            allow_private_http: false,
            preset: preset.map(str::to_owned),
        };
        servers
            .store
            .mutate(None, |list| {
                list.push(server("helm_hub", Some("helm_hub"), 7001));
                list.push(server("agent_standup", None, 7002));
                list.push(server("mail", None, 7003));
                Ok(())
            })
            .unwrap();
        let groups = crate::tg_groups::groups_path(&profile_dir, "p1");
        let set = |mode: crate::tg_groups::GroupMode, memory_and_board: bool| {
            crate::tg_groups::save_groups(
                &groups,
                &[crate::tg_groups::TelegramGroup {
                    group_id: "-100200".into(),
                    name: "Team".into(),
                    mode,
                    instructions: String::new(),
                    enabled: true,
                    memory_and_board,
                    note_log: None,
                }],
            )
            .unwrap();
        };
        use crate::tg_groups::GroupMode::{Archive, Capture, Listen, Mention};
        let both = vec!["helm_hub".to_owned(), "agent_standup".to_owned()];
        for (mode, on, want) in [
            (Mention, true, vec![]),
            (Mention, false, vec![]),
            (Listen, false, vec![]),
            (Listen, true, both.clone()),
            (Capture, true, both.clone()),
            (Archive, true, vec![]),
            (Archive, false, vec![]),
        ] {
            set(mode, on);
            assert_eq!(servers.allowed(&group_chat), Some(want), "{mode:?} {on}");
        }

        // A speaker chat reaches the servers its person's list names, and may only read the
        // memories unless the list names that server itself.
        let speaker_folder = speaker_folder(&profile_dir).join("p1");
        let policy = speaker::paths(&profile_dir, "p1").policy;
        std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
        let speaker_chat = db
            .write(|tx| {
                helm_chats::store::create_chat(tx, &speaker_folder.to_string_lossy(), None, None, 1)
            })
            .unwrap();
        let hub = || vec!["helm_hub".to_owned()];
        for (lean, list, reaches, reads) in [
            (false, None, hub(), hub()),
            (true, None, hub(), hub()),
            (
                false,
                Some(vec!["memory_search", "helm_hub"]),
                hub(),
                vec![],
            ),
            (false, Some(vec!["mail"]), vec!["mail".to_owned()], vec![]),
            (true, Some(vec![]), vec![], vec![]),
        ] {
            let file = speaker::PolicyFile {
                lean,
                lean_tools: list
                    .clone()
                    .map(|l| l.into_iter().map(str::to_owned).collect()),
                ..Default::default()
            };
            speaker::save_policy(&policy, &file).unwrap();
            assert_eq!(servers.allowed(&speaker_chat), Some(reaches), "{list:?}");
            let reads: Vec<String> = reads;
            // What is marked beyond the servers reached makes no difference.
            let marked = servers.read_only(&speaker_chat);
            let reached = servers.allowed(&speaker_chat).unwrap();
            let marked: Vec<_> = marked.into_iter().filter(|m| reached.contains(m)).collect();
            assert_eq!(marked, reads, "{list:?}");
        }
        assert!(servers.read_only("c-9").is_empty());
        // Neither kind is offered a server's own way to write to another chat.
        for chat in [&speaker_chat, &group_chat] {
            assert!(servers.without_tools(chat).contains(&"app_send_message"));
        }
        assert!(servers.without_tools("c-9").is_empty());

        // The database cannot be read: while any group chat may exist, a chat reaches no server
        // rather than every one; with no group chats at all, the filter before is asked as ever.
        db.write(|tx| tx.execute("ALTER TABLE projects RENAME TO projects_gone", []))
            .unwrap();
        assert_eq!(servers.allowed(&group_chat), Some(vec![]));
        assert_eq!(servers.allowed("c-9"), Some(vec![]));
        std::fs::remove_dir_all(profile_dir.join(crate::tg_groups::AREA)).unwrap();
        assert_eq!(servers.allowed("c-9"), Some(vec!["any".into()]));
        // The same with the speakers' folder there, which is also enough for a list per chat.
        std::fs::create_dir_all(&speaker_folder).unwrap();
        assert_eq!(servers.allowed("c-9"), Some(vec![]));
        assert!(alone.any(), "a speaker chat narrows its own list");
    }

    /// A chat's id rides in the pointer line of a new talk — and only when the rooms match. The
    /// row for this is in the speaker tests; here the lean prompt says which tools to use with it.
    #[test]
    fn the_prompt_names_the_tools_it_has() {
        for words in [
            "app_mcp_tools",
            "app_mcp_call",
            "app_schedule",
            "app_read_chat",
            "app_list_chats",
        ] {
            assert!(DEFAULT_PROMPT.contains(words), "{words} missing");
        }
    }
}
