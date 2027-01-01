//! The launch description (`launch.json`) and what feeds it: the Claude runtime
//! file (`claude-runtime.json`) and the debug-only fake-claude seam.
//!
//! **API-key mode is never set.** `ClaudeLaunch` has no `apiKeyMode` field at all, so the
//! worker always strips the Anthropic credential variables from the claude child.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeLaunch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub skip_permissions: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_session_id: Option<String>,
    /// Launch contributors' system-prompt fragments ([`crate::contrib`]); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system_prompt: Option<String>,
    /// The chat's whole system prompt, in place of Claude Code's own (a lean chat); absent for
    /// every other chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// A lean chat: Claude Code's built-in tools are off. With a system prompt of its own,
    /// nothing is appended to that.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lean: bool,
    /// Claude Code's fast mode from `claude-runtime.json`; always sent (`--settings`).
    pub fast_mode: bool,
    /// Resume `resumeSessionId` as a new session (`--fork-session`); absent unless set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fork_session: bool,
    /// Native Claude Code MCP servers off (`--strict-mcp-config`): only Helm's own server loads.
    /// Absent unless the user turned native MCP off.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub strict_mcp_config: bool,
    /// Native MCP servers the CLI must not use (their tools are disallowed); absent when none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_mcp_servers: Vec<String>,
    /// Claude Code's own worktree tools (EnterWorktree, ExitWorktree) may be offered. Absent
    /// unless the user turned them on in Settings > Runtime.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub worktree_tools: bool,
    /// Turns (tool calls) a sub-agent may make before it is told to hand off and stop; 0 means no
    /// sub-agent limits in this chat.
    pub subagent_soft_turns: u32,
    /// Past 30% over the limit, further sub-agent tool calls are refused (otherwise only noted).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub subagent_hard_stop: bool,
    /// Cut very long outputs of Helm's own tools to a head and a tail.
    pub tool_output_cap: bool,
    /// Claude Code's own schedule tools may be offered (every call is refused with directions to
    /// Helm's schedules). Absent unless the user turned them on in Settings > Runtime.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub schedule_tools: bool,
    /// Where each network share lives for SSH, one `X:=host:/folder` per entry. The worker holds
    /// bulk work on a share once and words the SSH call from these.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub share_hosts: Vec<String>,
    /// The worker compares the checkout before and after each Bash call, to list the files a
    /// shell command changed on the turn's change card.
    pub shell_changes: bool,
    /// The chat runs on a model server on this machine instead of Claude. Absent for a Claude
    /// chat. The server's key is never in this file: it reaches the worker in its environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalSpec>,
    /// Plugin folders passed to the CLI as `--plugin-dir` (one entry: Helm's own skills plugin).
    /// Absent when there is nothing of Helm's to load.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plugin_dirs: Vec<String>,
    /// A file of agent definitions passed to the CLI as `--agents` (Helm's own agents folder).
    /// Absent when that folder has no agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_file: Option<String>,
    /// The Claude Code setting sources the chat may read (`--setting-sources`). Absent leaves the
    /// worker's default of all three (`user`, `project`, `local`); a chat for someone other than
    /// this PC's own person is held to `project` and `local`, so the owner's personal rules,
    /// skills and settings stay out of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting_sources: Option<Vec<String>>,
    /// A Claude Code hook matcher (a regex) for the tool calls a rule trigger cares about; the
    /// worker registers its rule-note hook only when this is set. Absent when no rule needs one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_matcher: Option<String>,
    /// The rules every sub-agent of the chat is given as it starts. Absent when none is marked so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub helper_rules: Option<String>,
    /// Claude Code settings the launch pins (`--settings`), over the chat's own settings files.
    /// Absent when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
}

impl ClaudeLaunch {
    /// Pin one Claude Code setting for this launch.
    pub fn pin(&mut self, key: &str, value: Value) {
        let settings = self
            .settings
            .get_or_insert_with(|| Value::Object(Default::default()));
        settings[key] = value;
    }
}

/// Where a local chat's model lives and how far it may think. `baseUrl` is a loopback address;
/// the worker checks that again before it uses it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSpec {
    pub base_url: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    pub thinking_tokens: u32,
    /// Whether the model can look at pictures; absent when nobody can tell. With `false` the
    /// worker refuses a Read of a picture file, which would put an image in a request the server
    /// cannot take.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    /// A pay-as-you-go model behind Helm's relay, not a server on this PC: the worker keeps Claude
    /// Code's own waits and lets it try a failed request only a few times. Absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paid: bool,
}

/// The worker's environment variable that carries a local server's key. The worker reads it once
/// and removes it from its own environment.
pub const LOCAL_KEY_ENV: &str = "HELM_LOCAL_MODEL_KEY";

/// The variable that carries the person's saved Claude token to a worker or helper that runs
/// Claude. The process reads it once, removes it from its own environment and sets the token on
/// the claude child alone. Never on a command line, never for a local-model chat.
pub const CLAUDE_TOKEN_ENV: &str = "HELM_CLAUDE_TOKEN";

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub chat_id: String,
    pub harness: &'static str,
    pub cwd: String,
    pub claude: ClaudeLaunch,
    /// Test-only worker limits; production launches omit them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Value>,
    /// The host tools this launch lists (`helm_hosttools::CatalogueEntry`); the
    /// worker serves them through its in-process `helm` MCP server. Absent when host tools are
    /// not wired (tests), so such a launch is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_tools: Option<Value>,
    /// The folder the worker makes one private request folder in per host-tool call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_tools_directory: Option<String>,
}

impl Launch {
    /// Write `launch.json` into the chat's worker folder (owner-only, atomic).
    pub fn write(&self, worker_dir: &Path) -> std::io::Result<std::path::PathBuf> {
        helm_core::privfs::create_private_dir_all(worker_dir)?;
        let path = worker_dir.join("launch.json");
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        helm_core::privfs::write_atomic(&path, &bytes)?;
        Ok(path)
    }
}

/// `<profile>/claude-runtime.json` (settings-schema): `{executable, skipPermissions, fastMode, worktreeTools, scheduleTools, lowPriority}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaudeRuntime {
    /// Empty means "discover" (the worker's resolver).
    #[serde(default)]
    pub executable: String,
    #[serde(default = "yes")]
    pub skip_permissions: bool,
    /// Claude Code's fast mode, as the default new chats start with. Off by default: a missing
    /// key means off, an explicit `true` turns it on.
    #[serde(default)]
    pub fast_mode: bool,
    /// Let Claude Code's own worktree tools through. Off by default: a missing key means off.
    #[serde(default)]
    pub worktree_tools: bool,
    /// Whether chats get sub-agent turn and context limits. Off by default: a missing key means
    /// off.
    #[serde(default)]
    pub subagent_limits: SubagentScope,
    /// Refuse a sub-agent's tool calls past the hard limit. Off by default: it is only told.
    #[serde(default)]
    pub subagent_hard_stop: bool,
    /// Turns before a sub-agent is told to hand off (the hard stop comes 30% later).
    #[serde(default = "default_soft_turns")]
    pub subagent_soft_turns: u32,
    /// Cut very long outputs of Helm's own tools. On by default.
    #[serde(default = "yes")]
    pub tool_output_cap: bool,
    /// Let Claude Code's own schedule tools be offered (calls are redirected to Helm's
    /// schedules). Off by default: a missing key means off.
    #[serde(default)]
    pub schedule_tools: bool,
    /// Record which files shell commands change, for the turn's change card. On by default: a
    /// missing key means on.
    #[serde(default = "yes")]
    pub shell_changes: bool,
    /// Run chats' agents, their tools and Helm's helpers at below-normal priority, so games and
    /// the rest of the PC stay responsive. On by default: a missing key means on. It reaches a
    /// chat at its next worker start. It lives in this file, not in preferences; a chat
    /// changes it through the settings tools.
    #[serde(default = "yes")]
    pub low_priority: bool,
    /// Claude Code's own skills left out of the list a chat reads at its start (the person can
    /// still type one as a command). [`CLAUDE_AI_SKILLS`] stands for all those that come with the
    /// Claude account; those are not brought in at all, so they cannot be typed either. A missing key means [`QUIET_SKILLS`].
    #[serde(default = "quiet_skills")]
    pub hidden_claude_skills: Vec<String>,
    /// Connectors of the Claude account that chats do not load, by the names Claude Code gives
    /// them. A missing key means [`QUIET_CONNECTORS`].
    #[serde(default = "quiet_connectors")]
    pub hidden_claude_connectors: Vec<String>,
    /// Where each mapped drive or network share lives for SSH: `X:=host:/folder` or
    /// `\\nas\web=host:/folder`. Empty until the person fills it in.
    #[serde(default)]
    pub share_hosts: Vec<String>,
}

/// Whether one `shareHosts` entry reads as `<drive or \\server\share>=<ssh alias>:<absolute folder>`.
pub fn valid_share_host(line: &str) -> bool {
    let Some((prefix, target)) = line.split_once('=') else {
        return false;
    };
    let prefix = prefix.trim().as_bytes();
    let drive = prefix.len() >= 2 && prefix[0].is_ascii_alphabetic() && prefix[1] == b':';
    let unc = prefix.starts_with(b"\\\\") || prefix.starts_with(b"//");
    let Some((alias, folder)) = target.trim().split_once(':') else {
        return false;
    };
    (drive || unc)
        && !alias.is_empty()
        && !alias.starts_with('-')
        && alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
        && folder.starts_with('/')
        && line.len() <= 500
        && !line.chars().any(char::is_control)
}

/// The entry of `hiddenClaudeSkills` that keeps the account's own skills from being brought in.
pub const CLAUDE_AI_SKILLS: &str = "claude.ai";

/// What `hiddenClaudeSkills` holds until someone changes it: skills whose job Helm does itself, or
/// that only a person asks for. `workflow-authoring` must never join them: once it is hidden,
/// Claude Code sends its whole guide with the tool it belongs to, thousands of tokens more.
pub const QUIET_SKILLS: &[&str] = &[
    CLAUDE_AI_SKILLS,
    "batch",
    "debug",
    "deep-research",
    "doctor",
    "fewer-permission-prompts",
    "keybindings-help",
    "loop",
    "plugin-authoring",
    "run",
    "run-skill-generator",
    "schedule",
    "update-config",
    "verify",
];

/// What `hiddenClaudeConnectors` holds until someone changes it: the account's connectors whose
/// job a chat already has other tools for, and whose tools would only lengthen its start.
pub const QUIET_CONNECTORS: &[&str] = &["claude.ai Claude Docs", "claude.ai Google Drive"];

fn quiet_connectors() -> Vec<String> {
    QUIET_CONNECTORS.iter().map(|s| (*s).to_owned()).collect()
}

fn quiet_skills() -> Vec<String> {
    QUIET_SKILLS.iter().map(|s| (*s).to_owned()).collect()
}

/// Which chats the sub-agent limits apply to. A file may still hold `orchestrator`, a scope that
/// is gone; it reads as off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SubagentScope {
    #[default]
    #[serde(alias = "orchestrator")]
    Off,
    All,
}

impl ClaudeRuntime {
    /// The sub-agent turn limit a chat launches with; 0: none.
    pub fn subagent_turns(&self) -> u32 {
        match self.subagent_limits {
            SubagentScope::Off => 0,
            SubagentScope::All => self
                .subagent_soft_turns
                .clamp(MIN_SOFT_TURNS, MAX_SOFT_TURNS),
        }
    }
}

pub const DEFAULT_SOFT_TURNS: u32 = 100;
pub const MIN_SOFT_TURNS: u32 = 20;
pub const MAX_SOFT_TURNS: u32 = 1000;

fn default_soft_turns() -> u32 {
    DEFAULT_SOFT_TURNS
}

fn yes() -> bool {
    true
}

impl Default for ClaudeRuntime {
    fn default() -> Self {
        Self {
            executable: String::new(),
            skip_permissions: true,
            fast_mode: false,
            worktree_tools: false,
            subagent_limits: SubagentScope::Off,
            subagent_hard_stop: false,
            subagent_soft_turns: DEFAULT_SOFT_TURNS,
            tool_output_cap: true,
            schedule_tools: false,
            shell_changes: true,
            low_priority: true,
            hidden_claude_skills: quiet_skills(),
            hidden_claude_connectors: quiet_connectors(),
            share_hosts: Vec::new(),
        }
    }
}

impl ClaudeRuntime {
    /// Write `claude-runtime.json` (owner-only, atomic). Settings → Runtime saves it; workers read
    /// it at their next start.
    pub fn save(&self, profile_dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        helm_core::privfs::write_atomic(&profile_dir.join("claude-runtime.json"), &bytes)
    }

    /// Read the file strictly. Missing means the defaults; an unreadable or invalid file is
    /// reported and also means the defaults (Settings → Runtime will list the problem later).
    pub fn load(profile_dir: &Path) -> (Self, Option<String>) {
        let path = profile_dir.join("claude-runtime.json");
        match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(e) => (Self::default(), Some(format!("claude-runtime.json: {e}"))),
            Ok(bytes) if bytes.len() > 64 * 1024 => (
                Self::default(),
                Some("claude-runtime.json is larger than 64 KiB".into()),
            ),
            Ok(bytes) => match serde_json::from_slice::<Self>(&bytes) {
                Ok(rt) => (rt, None),
                Err(e) => (Self::default(), Some(format!("claude-runtime.json: {e}"))),
            },
        }
    }
}

/// `HELM_TEST_CLAUDE = {"command": "<node.exe>", "args": ["<fake-claude.ts>", "<scenario.json>"]}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestClaude {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// The fake-claude seam, honoured **only** when `debug` is true (callers pass
/// `cfg!(debug_assertions)`). A release build ignores the variable entirely.
pub fn test_claude(debug: bool, raw: Option<&str>) -> Option<TestClaude> {
    if !debug {
        return None;
    }
    let raw = raw?;
    match serde_json::from_str(raw) {
        Ok(t) => Some(t),
        Err(e) => {
            log::error!("HELM_TEST_CLAUDE is not valid ({e}); ignoring it");
            None
        }
    }
}

/// Fill the claude section from the runtime file and the test seam (the seam wins).
pub fn claude_launch(
    runtime: &ClaudeRuntime,
    test: Option<&TestClaude>,
    model: Option<String>,
    effort: Option<String>,
    resume_session_id: Option<String>,
) -> ClaudeLaunch {
    let mut c = ClaudeLaunch {
        command: (!runtime.executable.is_empty()).then(|| runtime.executable.clone()),
        command_args: None,
        model,
        effort,
        skip_permissions: runtime.skip_permissions,
        resume_session_id,
        append_system_prompt: None,
        system_prompt: None,
        lean: false,
        fast_mode: runtime.fast_mode,
        fork_session: false,
        strict_mcp_config: false,
        disabled_mcp_servers: Vec::new(),
        worktree_tools: runtime.worktree_tools,
        subagent_soft_turns: runtime.subagent_turns(),
        subagent_hard_stop: runtime.subagent_hard_stop,
        tool_output_cap: runtime.tool_output_cap,
        schedule_tools: runtime.schedule_tools,
        share_hosts: runtime.share_hosts.clone(),
        shell_changes: runtime.shell_changes,
        local: None,
        plugin_dirs: Vec::new(),
        agents_file: None,
        setting_sources: None,
        rule_matcher: None,
        helper_rules: None,
        settings: None,
    };
    let (account, hidden): (Vec<&String>, Vec<&String>) = runtime
        .hidden_claude_skills
        .iter()
        .partition(|s| *s == CLAUDE_AI_SKILLS);
    if !account.is_empty() {
        c.pin("syncClaudeAiSkills", Value::Bool(false));
    }
    if !hidden.is_empty() {
        let off = hidden
            .into_iter()
            .map(|s| (s.clone(), Value::from("user-invocable-only")))
            .collect();
        c.pin("skillOverrides", Value::Object(off));
    }
    if !runtime.hidden_claude_connectors.is_empty() {
        let denied = runtime
            .hidden_claude_connectors
            .iter()
            .map(|n| serde_json::json!({"serverName": n}))
            .collect();
        c.pin("deniedMcpServers", Value::Array(denied));
    }
    if let Some(t) = test {
        c.command = Some(t.command.clone());
        c.command_args = Some(t.args.clone());
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_builds_ignore_the_test_seam() {
        let raw = r#"{"command": "node.exe", "args": ["fake.ts", "s.json"]}"#;
        assert_eq!(test_claude(false, Some(raw)), None);
        let t = test_claude(true, Some(raw)).unwrap();
        assert_eq!(t.command, "node.exe");
        assert_eq!(test_claude(true, Some("{nope")), None);
    }

    #[test]
    fn runtime_file_defaults_and_strictness() {
        let dir = tempfile::tempdir().unwrap();
        let (rt, err) = ClaudeRuntime::load(dir.path());
        assert_eq!((rt.clone(), err), (ClaudeRuntime::default(), None));
        assert!(rt.skip_permissions, "skip permission prompts defaults on");
        assert!(!rt.fast_mode, "fast mode defaults off");
        assert!(
            !rt.worktree_tools,
            "Claude Code's worktree tools default off"
        );
        std::fs::write(
            dir.path().join("claude-runtime.json"),
            r#"{"skipPermissions": false}"#,
        )
        .unwrap();
        assert!(!ClaudeRuntime::load(dir.path()).0.skip_permissions);
        std::fs::write(
            dir.path().join("claude-runtime.json"),
            r#"{"skipPermissions": false, "extra": 1}"#,
        )
        .unwrap();
        let (rt, err) = ClaudeRuntime::load(dir.path());
        assert!(rt.skip_permissions, "an invalid file reads as the defaults");
        assert!(err.is_some());
        // A missing key means low priority is on; an explicit false is kept.
        assert!(ClaudeRuntime::load(dir.path()).0.low_priority);
        std::fs::write(
            dir.path().join("claude-runtime.json"),
            r#"{"lowPriority": false}"#,
        )
        .unwrap();
        assert!(!ClaudeRuntime::load(dir.path()).0.low_priority);
        // An explicit false turns fast mode off; a save reads back as written.
        std::fs::write(
            dir.path().join("claude-runtime.json"),
            r#"{"fastMode": false}"#,
        )
        .unwrap();
        let (rt, err) = ClaudeRuntime::load(dir.path());
        assert!(!rt.fast_mode && err.is_none());
        let mine = ClaudeRuntime {
            executable: "C:/tools/claude.exe".into(),
            skip_permissions: false,
            fast_mode: false,
            worktree_tools: true,
            subagent_limits: SubagentScope::Off,
            subagent_hard_stop: true,
            subagent_soft_turns: 40,
            tool_output_cap: false,
            schedule_tools: true,
            shell_changes: false,
            low_priority: false,
            hidden_claude_skills: vec!["loop".into()],
            hidden_claude_connectors: vec![],
            share_hosts: vec!["X:=box:/share/x".into()],
        };
        mine.save(dir.path()).unwrap();
        assert_eq!(ClaudeRuntime::load(dir.path()), (mine.clone(), None));
        // The limits reach the launch: off unless the file says "all", and a value is clamped.
        std::fs::write(
            dir.path().join("claude-runtime.json"),
            r#"{"fastMode": true}"#,
        )
        .unwrap();
        let dflt = ClaudeRuntime::load(dir.path()).0;
        assert_eq!(
            dflt,
            ClaudeRuntime {
                fast_mode: true,
                ..ClaudeRuntime::default()
            },
            "one fastMode key on, the rest default"
        );
        assert_eq!(dflt.subagent_limits, SubagentScope::Off);
        assert!(!dflt.subagent_hard_stop && dflt.tool_output_cap);
        std::fs::write(
            dir.path().join("claude-runtime.json"),
            r#"{"fastMode": true, "subagentLimits": "orchestrator"}"#,
        )
        .unwrap();
        assert_eq!(
            ClaudeRuntime::load(dir.path()),
            (dflt.clone(), None),
            "a scope that is gone reads as off and spoils nothing else in the file"
        );
        let launch = claude_launch(&dflt, None, None, None, None);
        assert_eq!(
            (launch.subagent_soft_turns, launch.subagent_hard_stop),
            (0, false)
        );
        let all = ClaudeRuntime {
            subagent_limits: SubagentScope::All,
            subagent_soft_turns: 5,
            ..mine.clone()
        };
        assert_eq!(all.subagent_turns(), MIN_SOFT_TURNS);
        assert_eq!(mine.subagent_turns(), 0, "off is off");
        let off = claude_launch(&mine, None, None, None, None);
        // The skills left out of the chat's list, as Claude Code settings: the account's own are
        // one switch, the rest are named.
        assert_eq!(
            off.settings,
            Some(serde_json::json!({"skillOverrides": {"loop": "user-invocable-only"}}))
        );
        let quiet = launch.settings.unwrap();
        assert_eq!(quiet["syncClaudeAiSkills"], false);
        assert_eq!(
            quiet["deniedMcpServers"],
            serde_json::json!([
                {"serverName": "claude.ai Claude Docs"},
                {"serverName": "claude.ai Google Drive"},
            ])
        );
        assert!(quiet["skillOverrides"].get(CLAUDE_AI_SKILLS).is_none());
        assert!(quiet["skillOverrides"].get("workflow-authoring").is_none());
        let shown = ClaudeRuntime {
            hidden_claude_skills: vec![],
            ..mine.clone()
        };
        assert_eq!(claude_launch(&shown, None, None, None, None).settings, None);
        assert_eq!(
            (
                off.subagent_soft_turns,
                off.tool_output_cap,
                off.subagent_hard_stop
            ),
            (0, false, true)
        );
    }

    /// Every field of a launch that is named as a key (`localKey`, `apiKeyMode`), at any depth. A
    /// skill's name is a field too, and may only begin like one (`keybindings-help`).
    fn key_fields(v: &serde_json::Value) -> Vec<String> {
        let inner: Vec<&serde_json::Value> = match v {
            serde_json::Value::Object(o) => o.values().collect(),
            serde_json::Value::Array(a) => a.iter().collect(),
            _ => Vec::new(),
        };
        let own = v.as_object().into_iter().flat_map(|o| o.keys());
        own.filter(|k| k.to_lowercase().ends_with("key") || k.to_lowercase().contains("apikey"))
            .cloned()
            .chain(inner.into_iter().flat_map(key_fields))
            .collect()
    }

    #[test]
    fn the_launch_never_carries_api_key_mode() {
        let rt = ClaudeRuntime {
            fast_mode: true,
            ..ClaudeRuntime::default()
        };
        let test = TestClaude {
            command: "node.exe".into(),
            args: vec!["fake.ts".into()],
        };
        let launch = Launch {
            chat_id: "c".into(),
            harness: "claude",
            cwd: "C:/w".into(),
            claude: claude_launch(&rt, Some(&test), Some("opus".into()), None, None),
            limits: None,
            host_tools: None,
            chat_tools_directory: None,
        };
        let v = serde_json::to_value(&launch).unwrap();
        assert_eq!(v["claude"]["command"], "node.exe");
        assert_eq!(v["claude"]["commandArgs"][0], "fake.ts");
        assert_eq!(v["claude"]["skipPermissions"], true);
        assert_eq!(
            v["claude"]["fastMode"], true,
            "fast mode rides the launch explicitly, whatever the default is"
        );
        assert!(!v.to_string().contains("apiKeyMode"));
        assert!(
            v["claude"].get("worktreeTools").is_none(),
            "absent unless the user turned Claude Code's worktree tools on"
        );
        let on = ClaudeRuntime {
            worktree_tools: true,
            ..ClaudeRuntime::default()
        };
        let v = serde_json::to_value(claude_launch(&on, None, None, None, None)).unwrap();
        assert_eq!(v["worktreeTools"], true);
        assert!(
            v.get("scheduleTools").is_none(),
            "absent unless the user turned Claude Code's schedule tools on"
        );
        let on = ClaudeRuntime {
            schedule_tools: true,
            ..ClaudeRuntime::default()
        };
        let v = serde_json::to_value(claude_launch(&on, None, None, None, None)).unwrap();
        assert_eq!(v["scheduleTools"], true);
        assert_eq!(
            v["shellChanges"], true,
            "shell-command change capture is on unless the user turned it off"
        );
        let off = ClaudeRuntime {
            shell_changes: false,
            ..ClaudeRuntime::default()
        };
        let v = serde_json::to_value(claude_launch(&off, None, None, None, None)).unwrap();
        assert_eq!(v["shellChanges"], false);
        assert!(
            !v.to_string().contains("appendSystemPrompt"),
            "absent unless a contributor adds a fragment"
        );
        // A lean chat's own prompt and its switch ride the launch only when it runs lean.
        assert!(v.get("systemPrompt").is_none() && v.get("lean").is_none());
        let mut lean = claude_launch(&off, None, None, None, None);
        lean.system_prompt = Some("Persona.".into());
        lean.lean = true;
        let v = serde_json::to_value(lean).unwrap();
        assert_eq!(
            (v["systemPrompt"].as_str(), v["lean"].as_bool()),
            (Some("Persona."), Some(true))
        );
        // A chat on a local model server: where it is and how far it may think, and no key.
        assert!(v.get("local").is_none(), "absent for a Claude chat");
        let mut local = claude_launch(&rt, None, None, None, None);
        local.local = Some(LocalSpec {
            base_url: "http://127.0.0.1:9101".into(),
            model: "qwen3:8b-helm-64k".into(),
            context_tokens: Some(65_536),
            max_output_tokens: None,
            thinking_tokens: 8192,
            vision: Some(false),
            paid: false,
        });
        let v = serde_json::to_value(&local).unwrap();
        assert_eq!(
            v["local"],
            serde_json::json!({"baseUrl": "http://127.0.0.1:9101", "model": "qwen3:8b-helm-64k",
                               "contextTokens": 65536, "thinkingTokens": 8192, "vision": false})
        );
        local.local.as_mut().unwrap().paid = true;
        let v = serde_json::to_value(&local).unwrap();
        assert_eq!(
            v["local"]["paid"], true,
            "said only of a pay-as-you-go model"
        );
        assert_eq!(key_fields(&v), Vec::<String>::new());
        // Plugin folders reach the CLI only when the spawner put one in (Helm's skills plugin).
        assert!(
            v.get("pluginDirs").is_none(),
            "absent when there is nothing of Helm's to load"
        );
        let mut with_plugin = claude_launch(&rt, None, None, None, None);
        with_plugin.plugin_dirs = vec!["C:/profile/skills".into()];
        let v = serde_json::to_value(&with_plugin).unwrap();
        assert_eq!(v["pluginDirs"], serde_json::json!(["C:/profile/skills"]));
        // The agents file likewise: absent until the spawner names one.
        assert!(v.get("agentsFile").is_none());
        with_plugin.agents_file = Some("C:/profile/agents-launch.json".into());
        let v = serde_json::to_value(&with_plugin).unwrap();
        assert_eq!(v["agentsFile"], "C:/profile/agents-launch.json");
        // The setting sources likewise: absent keeps the worker's default of all three.
        assert!(v.get("settingSources").is_none());
        with_plugin.setting_sources = Some(vec!["project".into(), "local".into()]);
        let v = serde_json::to_value(&with_plugin).unwrap();
        assert_eq!(v["settingSources"], serde_json::json!(["project", "local"]));
    }
}
