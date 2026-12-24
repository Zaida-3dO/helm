// Composes the claude CLI flags. One function owns every flag so later features
// add theirs here rather than scattering them.

import { DEFAULT_EFFORT, isEffort, type ClaudeLaunch } from "../../protocol/types.ts";
import { localPinnedEnv } from "./env.ts";
import { gatesWanted } from "./gates.ts";

/** The generation in a full Haiku id, after the family (`claude-haiku-4-5`) or before it in the older names (`claude-3-5-haiku-...`). */
const HAIKU_GENERATION = /haiku-(\d{1,2})(?!\d)|(?:^|\D)(\d{1,2})(?:-\d{1,2})?-haiku/i;

/**
 * Haiku takes an effort from generation 5 on; the bare alias means the newest one, so it does too.
 * A local model takes none: its effort is a thinking budget instead. The model picker shows the
 * effort stops by the same rule (`effortKind` in `ui/src/composer/modelEffort.ts`).
 */
export function modelTakesEffort(model: string | undefined, local = false): boolean {
  if (local) return false;
  const m = HAIKU_GENERATION.exec(model ?? "");
  return !m || Number(m[1] ?? m[2]) >= 5;
}

/**
 * Native tools the app replaces: schedules and wakeups belong to the
 * app's schedules, folders to its worktrees. Names read from claude 2.1.289's init tool list.
 */
export const DISALLOWED_TOOLS = ["CronCreate", "CronDelete", "CronList", "ScheduleWakeup", "RemoteTrigger", "EnterWorktree", "ExitWorktree"] as const;

/**
 * Built-ins a local chat does not need. Claude Code's web search runs on Anthropic's servers,
 * which a local model server cannot do; Helm's own search tool takes its place. Helm has its own
 * chat messaging and orchestrator workflow, so Claude Code's are not needed either. Notebooks are
 * rarely used and large. A local chat cannot enter Plan mode on its own, but keeps the way out:
 * the user can still put the chat there from the composer, and only ExitPlanMode ends it. Each
 * schema is sent whole in every request on a local server (it cannot expand tool-search results),
 * so anything a small model will not use costs it.
 */
const LOCAL_DISALLOWED_TOOLS = ["WebSearch", "SendMessage", "Workflow", "EnterPlanMode", "NotebookEdit", "ReportFindings", "ListAgents"];

/**
 * Built-ins only the orchestrator and review work uses, and among the largest schemas Claude Code
 * sends: its own workflow runner, the review findings report and the agent listing. Every chat
 * without Orchestrator on loses them; a chat with it on keeps ReportFindings and ListAgents (its
 * workflow runner is already off there, see below).
 */
const ORCHESTRATOR_ONLY_TOOLS = ["Workflow", "ReportFindings", "ListAgents"];

/** Claude Code's own worktree tools; kept off unless the user lets them through. */
const WORKTREE_TOOLS = ["EnterWorktree", "ExitWorktree"];

/** Claude Code's own schedule tools; offered only when the user lets them be (every call is then redirected). */
const SCHEDULE_TOOLS = ["CronCreate", "CronDelete", "CronList", "ScheduleWakeup", "RemoteTrigger"];

/**
 * Tools that run work outside the orchestrator workflow's checks: Claude Code's own workflow
 * runner and its REPL (which can reach every other tool without the hooks seeing it). They are off
 * in a chat whose Orchestrator may be on, which is the chat a launch carries the gate switch for.
 */
const TASK_CHAT_DISALLOWED_TOOLS = ["Workflow", "REPL"];

/**
 * The tools to disallow. The worktree tools come off the list only when the launch asks for them
 * and no repository has worktrees switched off (Helm then sets HELM_WORKTREE_OFF_LIST for the chat).
 * The schedule tools come off it when the launch asks for them. A chat the workflow gates may act
 * in (`HELM_WORKFLOW_GATES`) also loses the workflow runner and the REPL.
 */
export function disallowedTools(c: ClaudeLaunch, env: Record<string, string | undefined> = process.env): string[] {
  const allowWorktrees = c.worktreeTools === true && !env.HELM_WORKTREE_OFF_LIST;
  const allowSchedules = c.scheduleTools === true;
  const off: string[] = DISALLOWED_TOOLS.filter((t) => !(allowWorktrees && WORKTREE_TOOLS.includes(t)) && !(allowSchedules && SCHEDULE_TOOLS.includes(t)));
  if (gatesWanted(env)) off.push(...TASK_CHAT_DISALLOWED_TOOLS);
  if (c.orchestrator !== true) off.push(...ORCHESTRATOR_ONLY_TOOLS);
  else off.push("Workflow");
  // A local chat loses more; a name already removed is not listed twice.
  return [...new Set(c.local ? [...off, ...LOCAL_DISALLOWED_TOOLS] : off)];
}

export interface ArgOptions {
  /** The long-command rule, appended to the main chat's instructions when the rule is on. */
  promptRule?: string;
  /**
   * A file holding the appended prompt (what `appendText` joins), passed to
   * `--append-system-prompt-file` in place of the text itself. The rules addendum runs to
   * 32 KiB, and a command line that long does not spawn on Windows at all.
   */
  appendFile?: string;
  /** Register Helm's in-process `helm` MCP server (`--mcp-config` with the SDK entry). */
  mcpConfig?: string;
  /** What to pass to `--agents` in place of the launch's file path (the file's JSON, for an older CLI). */
  agentsArg?: string;
  /** The local chat's `CLAUDE_CODE_EXTRA_BODY` JSON (see `localExtraBody` in env.ts), pinned in
   * the settings `env` block so a user or project settings file cannot replace it. */
  localExtraBody?: string;
}

/**
 * The text appended to the chat's instructions: the launch's addendum (its rules and guidance),
 * then the worker's own prompt rule. Both may be absent.
 */
export function appendText(c: ClaudeLaunch, promptRule?: string): string {
  return [c.appendSystemPrompt, promptRule].filter((x): x is string => typeof x === "string" && x.length > 0).join("\n\n");
}

/** Pre-approves every tool of Helm's own server. */
export const HELM_ALLOWED = "mcp__helm";

export function buildClaudeArgs(c: ClaudeLaunch, opts: ArgOptions = {}): string[] {
  const args = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    // Echoes each user message (with our uuid) back on stdout: that echo is the submission ack.
    "--replay-user-messages",
    // Permission prompts come to the worker over the control channel (can_use_tool).
    "--permission-prompt-tool",
    "stdio",
    "--setting-sources",
    (c.settingSources ?? ["user", "project", "local"]).join(","),
    "--disallowedTools",
    [...disallowedTools(c), ...(c.disabledMcpServers ?? []).filter((n) => /^[A-Za-z0-9_-]{1,64}$/.test(n) && n !== "helm").map((n) => `mcp__${n}`)].join(","),
  ];
  // Native MCP stays on by default; Helm's server is added beside the user's own.
  if (opts.mcpConfig) args.push("--mcp-config", opts.mcpConfig, "--allowedTools", HELM_ALLOWED);
  if (c.strictMcpConfig === true) args.push("--strict-mcp-config");
  // A lean chat has the model's tools only through Helm's server, and a prompt that is its own.
  if (c.lean === true) args.push("--tools", "");
  if (c.systemPrompt) args.push("--system-prompt", c.systemPrompt);
  if (c.model) args.push("--model", c.model);
  const effort = isEffort(c.effort) ? c.effort : DEFAULT_EFFORT;
  if (modelTakesEffort(c.model, c.local !== undefined)) args.push("--effort", effort);
  if (c.skipPermissions) args.push("--permission-mode", "bypassPermissions", "--allow-dangerously-skip-permissions");
  if (c.resumeSessionId) args.push("--resume", c.resumeSessionId);
  if (c.resumeSessionId && c.forkSession === true) args.push("--fork-session");
  // Helm-managed plugin folders (its own skills): loaded whatever the project's setting sources are.
  for (const dir of c.pluginDirs ?? []) args.push("--plugin-dir", dir);
  // Helm-managed agent definitions, by plain name: one file of them.
  if (c.agentsFile) args.push("--agents", opts.agentsArg ?? c.agentsFile);
  if (c.lean === true) {
    // Nothing is appended to a lean chat's prompt: it is the persona and the channel prompt alone.
  } else if (opts.appendFile) args.push("--append-system-prompt-file", opts.appendFile);
  else {
    const append = appendText(c, opts.promptRule);
    if (append) args.push("--append-system-prompt", append);
  }
  // fastMode is always explicit: the launch's own field is its only owner.
  const { fastMode: _dropped, ...custom } = c.settings ?? {};
  void _dropped;
  // Held repository servers are also switched off for the CLI's .mcp.json loader.
  const held = (c.disabledMcpServers ?? []).filter((n) => /^[A-Za-z0-9_-]{1,64}$/.test(n) && n !== "helm");
  const extra = held.length > 0 ? { disabledMcpjsonServers: held } : {};
  // WebFetch checks each domain with a call to Anthropic's servers first; a local chat does not
  // send the sites it reads there (and the fetch would fail whenever that check cannot be reached).
  // Its `env` block pins where the requests go (address, gateway mode, every model slot, other
  // providers off) over anything a user or project settings file sets; the token is not in it.
  const customEnv = custom.env && typeof custom.env === "object" && !Array.isArray(custom.env) ? custom.env : {};
  const localSettings = c.local ? { skipWebFetchPreflight: true, env: { ...customEnv, ...localPinnedEnv(c.local), ...(opts.localExtraBody ? { CLAUDE_CODE_EXTRA_BODY: opts.localExtraBody } : {}) } } : {};
  args.push("--settings", JSON.stringify({ ...custom, ...extra, ...localSettings, fastMode: c.fastMode === true }));
  if (c.extraArgs) args.push(...c.extraArgs);
  return args;
}
