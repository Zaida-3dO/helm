// The Claude Code driver: one claude CLI child per worker, spoken to over its stream-json control
// channel. Submissions, stop, model/effort, interactions and process control.

import { spawn, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { HostChannel, ResponseBody } from "../../protocol/channel.ts";
import { describeFault, LineReader, MAX_RECORD_BYTES } from "../../protocol/lines.ts";
import type { Driver } from "../../protocol/server.ts";
import { markLaunch, markPrompt } from "../../protocol/timing.ts";
import { DEFAULT_EFFORT, isEffort, type Json, type Launch, type UiResponse } from "../../protocol/types.ts";
import { isAlive, treeKill } from "../../process/kill.ts";
import { appendText, buildClaudeArgs, modelTakesEffort } from "./args.ts";
import { buildClaudeEnv, contextRefusalNote, localExtraBody, localThinkingTokens } from "./env.ts";
import { HELPER_RULES_HOOK_ID, helperRulesHook, helperRulesReply } from "./helperrules.ts";
import { Interactions } from "./interactions.ts";
import { BUDGET_HOOK_ID, SubagentBudget, subagentRule } from "./limits.ts";
import { killRefusal, SHELL_TOOLS_MATCHER } from "./killbyname.ts";
import { SHARE_HOOK_ID, SHARE_MATCHER, ShareGuard } from "./shareguard.ts";
import { HELPER_STOP_HOOK_ID, HelperWaits, helperStopHook, MOVED_COMMAND_HOOK_ID } from "./longcmd.ts";
import { dangerLine } from "./dangerlog.ts";
import { RULE_NOTES_HOOK_ID, RuleNotes } from "./rulenotes.ts";
import { OutputRedactor, PLACEHOLDER_HOOK_ID, PLACEHOLDER_MATCHER, REDACT_OUTPUT_HOOK_ID, REDACT_OUTPUT_MATCHER } from "./outputredact.ts";
import { SelfArchiveHold } from "./selfarchive.ts";
import { agentsArg, appendMode, cliVersion } from "./cliversion.ts";
import { assertNotShim, resolveClaude, type Resolved } from "./resolve.ts";
import { NATIVE_SCHEDULE_MATCHER, SCHEDULE_REDIRECT_HOOK_ID, scheduleRedirect } from "./schedulecalls.ts";
import { SUBAGENT_MODEL_HOOK_ID, SUBAGENT_MODEL_MATCHER, SubagentModelGuard } from "./subagentmodel.ts";
import { SHELL_CHANGES_HOOK_ID, ShellChangeCapture } from "./shellchanges.ts";
import { StreamTranslator } from "./translate.ts";
import { Attribution } from "../../hosttools/attribution.ts";
import { fileSaver, DEFAULT_MAX_CHARS } from "../../hosttools/cap.ts";
import { IMAGE_READ_HOOK_ID, imageReadHook, imageReadRefusal } from "./imageread.ts";
import { decideStop, STARTUP_STOP_HOOK_ID, startupWanted, stopHook } from "./startupstop.ts";
import { askEndCheck, CHECK_TIMEOUT_MS, decideEndCheck, endCheckHook, END_CHECK_HOOK_ID, type EndCheckStop } from "./endcheck.ts";
import { RequestChannel } from "../../hosttools/channel.ts";
import { HostToolServer, SERVER_NAME, sdkMcpConfig, toolPrefix } from "../../hosttools/server.ts";
import { planUsageFromRateLimit } from "../../usage/rateLimit.ts";
import { usageAnswer } from "../../usage/normalise.ts";
import { applyConfigLine, applyOauthHeaderLine, applyLoginTicketLine, applyOwnerGrantLine, asHostToolBridge, createMcpBridge, duplicateMcpRefusal, nativeFromInit, type McpBridge } from "../../mcp/index.ts";

/** The largest prompt text the worker will submit. */
export const MAX_SUBMISSION_TEXT_BYTES = 2 * 1024 * 1024;
const STDERR_KEEP = 16 * 1024;
const DEFAULTS = {
  promptAckMs: 30_000,
  stopSettleMs: 30_000,
  controlTimeoutMs: 60_000,
  modelAckMs: 10_000,
  shutdownGraceMs: 3_000,
  /** How long a tool call waits for a rule note; it only informs, so this is short. */
  ruleNoteTimeoutMs: 1_500,
};
/** Short limits for the send-behaviour controls: a slow answer must not hold up the host. */
const QUICK_CONTROL_MS = 5_000;
/** The modes the composer's picker sends; Claude Code's `set_permission_mode` takes them. */
const PERMISSION_MODES = ["bypassPermissions", "default", "acceptEdits", "plan"];
const VERSION_PROBE_MS = 3_000;
/** A stop_tool line older than this is refused. */
const STOP_TOOL_MAX_AGE_MS = 5_000;
const DEFAULT_MIN_RUN_MS = 10_000;
/** The callback id of the PreToolUse hook that refuses a kill by name. */
export const KILL_HOOK_ID = "helm-kill-by-name";
/** PreToolUse hook on Helm's own tools: attributes each call to the agent or a subagent. */
export const HOST_TOOL_HOOK_ID = "helm-host-tools";
/** PreToolUse hook on every MCP tool: refuses Claude Code's copy of a server Helm also has. */
export const DUPLICATE_MCP_HOOK_ID = "helm-duplicate-mcp";

/** Told to every chat: its tool list holds only the common Helm tools, and the rest stay one
 * group search and one call away. */
export const OTHER_TOOLS_RULE =
  "Helm's other tools (settings, MCP servers, schedules, feedback, saved items, pages, projects, usage, attention…) are not in your list: find them with app_list_tools (no argument lists the groups), call them with app_mcp_call, and read how with app_help.";

/** Told to a chat on a local model, last in its instructions where a smaller model weighs it most:
 * local models tend to narrate each step in the message body, and what a response says before its
 * tool calls lands in the chat as a message the person reads. The transcript folds such text into
 * the turn's work as well; this keeps it out at the source and saves the tokens. */
export const LOCAL_PROSE_RULE =
  "Keep your working thoughts in your thinking. Text you write before a tool call reaches the person as a message in the chat, so do not use it to acknowledge what arrived, say what you will do next, or restate what a call returned: call the tool with no text before it. Write text only for a result, a real milestone or a question for the person, and end your turn with the answer.";

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

interface Submission {
  id: string;
  /** The uuid written to Claude: the id itself, or a fresh one when a dropped message is sent again. */
  wire: string;
  state: "dispatching" | "accepted" | "uncertain" | "rejected";
  result: Promise<ResponseBody>;
  settle?: (b: ResponseBody) => void;
  timer?: NodeJS.Timeout;
  text: string;
  /** Claude has read it (lifecycle `started`, or the echo on a CLI without lifecycle records). */
  delivered: boolean;
  /** Withdrawn by the user, or dropped by the CLI on an interrupt. */
  dropped: boolean;
  /** The prompt's response has been written to the host. */
  answered: boolean;
  /** Read before the response went out: `submission_delivered` waits for the response. */
  deliveryHeld: boolean;
}

/** A root tool call that is running. */
interface LiveTool {
  id: string;
  name: string;
  startedAt: number;
  /** Set once the CLI has registered the call as a foreground task (about 3–4 s in). */
  taskId?: string;
  taskKind?: "shell" | "agent";
  background: boolean;
  command?: string;
}

interface BackgroundTask {
  id: string;
  title: string;
  command?: string;
  kind: "shell" | "agent";
  startedAt: number;
}

interface PendingControl {
  resolve: (r: Json) => void;
  reject: (e: Error) => void;
  timer: NodeJS.Timeout;
}

/** The file in the worker's folder that carries the chat's appended prompt, beside its launch.json. */
export const APPEND_FILE_NAME = "system-append.md";
/** The appended prompt text an older CLI (without the file flag) still takes on the command line.
 * Past this the start says so plainly instead of failing in the spawn with an over-long line. */
export const INLINE_APPEND_MAX = 24_000;
/** A Windows command line tops out at 32,767 characters; stay well clear of it and say which
 * argument grew too long, rather than letting an unexplained ENAMETOOLONG surface. */
const SPAWN_ARG_LIMIT = 30_000;

/**
 * Carry a chat's appended prompt: write it into the worker folder and return the path when the CLI
 * understands `--append-system-prompt-file` (an unknown version is trusted with the file), else
 * return undefined and the text goes inline. Rewritten at every start, so a resumed chat never
 * runs stale rules, and marked owner-only: the file holds this chat's rules.
 */
export function appendFileFor(text: string, version: string | undefined, cliPath: string, folder: string | undefined): string | undefined {
  if (!text) return undefined;
  if (appendMode(version) === "file" && folder) {
    const file = path.join(folder, APPEND_FILE_NAME);
    fs.writeFileSync(file, text, { mode: 0o600 });
    return file;
  }
  if (text.length > INLINE_APPEND_MAX) {
    throw new Error(`the rules are too long for claude ${version ?? "unknown version"} at ${cliPath}: update claude`);
  }
  return undefined;
}

/** Refuse a spawn whose arguments outgrow a command line, naming the argument that is too long. */
function checkSpawnArgs(args: string[], cliPath: string): void {
  const total = args.reduce((n, a) => n + a.length, 0) + Math.max(args.length - 1, 0);
  if (total <= SPAWN_ARG_LIMIT) return;
  let worst = 0;
  for (let i = 1; i < args.length; i++) if (args[i].length > args[worst].length) worst = i;
  const flag = worst > 0 && args[worst - 1].startsWith("-") ? args[worst - 1] : `argument ${worst}`;
  throw new Error(`the arguments for claude at ${cliPath} come to ${total} characters, past the ${SPAWN_ARG_LIMIT} limit: ${flag} carries ${args[worst].length} of them`);
}

export interface DriverDeps {
  env: Record<string, string | undefined>;
  /** The local model server's key, taken from the worker's environment at start-up (never logged). */
  localKey?: string;
  /** The saved Claude token, taken from the worker's environment at start-up (never logged). */
  claudeToken?: string;
  /** The worker's own folder — the one holding its launch.json. The appended prompt file lives beside it. */
  workerFolder?: string;
  diag: (msg: string) => void;
  /** Called after a fatal error has been reported; the worker should exit with this code. */
  onFatal: (code: number) => void;
}

/** What kind of call holds a message back: Helm's server can answer its own calls early, the CLI can move shells and sub-agents, nothing moves the rest. */
function blockerKind(t: LiveTool): string {
  if (t.name.startsWith(toolPrefix)) return "helm";
  if (t.name.startsWith("mcp__")) return "mcp";
  if (t.taskKind === "agent") return "agent";
  if (t.taskKind === "shell" || t.name === "Bash" || t.name === "PowerShell") return "shell";
  return "native";
}

export class ClaudeDriver implements Driver {
  private readonly launch: Launch;
  private readonly ch: HostChannel;
  private readonly deps: DriverDeps;
  private readonly limits: typeof DEFAULTS & { maxRecordBytes: number };
  private child: ChildProcess | undefined;
  private exited: Promise<void> = Promise.resolve();
  private readyP: Promise<Json> | undefined;
  private stderrTail = "";
  private nextControl = 1;
  private readonly controls = new Map<string, PendingControl>();
  private readonly subs = new Map<string, Submission>();
  /** Submissions by the uuid written to Claude, only where it differs from the id (a re-send). */
  private readonly wireAliases = new Map<string, string>();
  /** Stop and withdraw calls in flight: they report the messages Claude cancels themselves. */
  private cancelling = 0;
  private readonly translator: StreamTranslator;
  private readonly interactions: Interactions;
  private turnOpen = false;
  private stopping = false;
  private stopTimer: NodeJS.Timeout | undefined;
  private shuttingDown = false;
  private dead = false;
  private sessionId: string | undefined;
  private model: string | undefined;
  private effort: string;
  /** The chat runs on a local model server. */
  private readonly isLocal: boolean;
  private pendingModel: string | undefined;
  private pendingEffort: string | undefined;
  /** The composer's permission-mode pick, waiting for the turn to end. */
  private pendingPermission: string | undefined;
  /** The mode in force since the user's first pick (undefined: never picked, the launch mode rules). */
  private pickedMode: string | undefined;
  /** The permission mode the host last heard from this worker. */
  private reportedMode: string | undefined;
  private resolved: Resolved | undefined;
  private readonly liveTools = new Map<string, LiveTool>();
  /** Tool calls of this turn that ended with an error. */
  private readonly failedTools = new Set<string>();
  /** Holds back the interrupt a self-archive asks for until the rest of its step has returned. */
  private readonly selfArchive: SelfArchiveHold;
  /** task id → tool call id, from task_started. */
  private readonly taskTools = new Map<string, string>();
  /** Tool call ids that belong to subagents → the Agent call their records name. */
  private readonly subagentTools = new Map<string, string>();
  private readonly backgroundTasks = new Map<string, BackgroundTask>();
  /** Sub-agents that wait for a command of theirs that was moved to the background. */
  private readonly outputRedactor = new OutputRedactor();
  private readonly helperWaits = new HelperWaits(
    (id) => this.backgroundTasks.has(id),
    (id) => this.subagentTools.get(id),
  );
  /** When the model last had no tool running (the turn opened or a tool returned). */
  private quietSince = 0;
  /** A send-now interrupt is in flight: the turn ends superseded, not stopped by the user. */
  private superseding = false;
  /** The chat archived itself, and the interrupt that ends its turn is on its way: that turn is finished, not cut short. */
  private selfEnding: { finishedBy: string | undefined } | undefined;
  private compacting: { boundary: boolean } | undefined;
  /** The CLI began a compaction of its own (not our /compact) and has not reported the boundary yet. */
  private autoCompacting = false;
  /** Helm's in-process MCP server, when the launch lists host tools. */
  private readonly hostTools: HostToolServer | undefined;
  /** A local chat's parse-only tool-name body (`CLAUDE_CODE_EXTRA_BODY`), when it has host tools. */
  private readonly localExtraBody: string | undefined;
  /** Helm's own MCP client (the bridge), reached through the helm server's tools. */
  private readonly mcp: McpBridge | undefined;
  private readonly attribution = new Attribution(toolPrefix);
  /** Sub-agent turn and context limits (off when the launch sets none). */
  private readonly budget: SubagentBudget;
  /** Rule notes (rulenotes.ts): asks the host before tool calls a rule trigger names. */
  private readonly ruleNotes: RuleNotes | undefined;
  /** The matcher this chat's rules asked for; absent until one does, and fixed at worker start. */
  private readonly ruleMatcher: string | undefined;
  /** The channel the Stop hook asks on, while the chat owes its project's startup (startupstop.ts). */
  private readonly stopChannel: RequestChannel | undefined;
  /** The channel the end-of-turn check's command is asked for on (endcheck.ts). */
  private readonly checkChannel: RequestChannel | undefined;
  /** Ends the end-of-turn check that runs now, when one does. */
  private stopEndCheck: EndCheckStop | undefined;
  /** The command of the check that has sent the running turn back once. */
  private endCheckBlocked: string | undefined;
  /** The checks a local chat has been told to ask Claude about. */
  private readonly endCheckAsked = new Set<string>();
  /** Finds the files each Bash call changed, when the launch asks for it and has a folder. */
  private readonly shellChanges: ShellChangeCapture | undefined;
  /** Refuses a sub-agent that asks for a Claude model in a local chat (local chats only). */
  private readonly subagentModel: SubagentModelGuard | undefined;

  /** Holds bulk work on a network share once (Windows only; shareguard.ts). */
  private readonly shares: ShareGuard | undefined;

  constructor(launch: Launch, channel: HostChannel, deps: DriverDeps) {
    this.launch = launch;
    this.ch = channel;
    this.deps = deps;
    this.limits = { ...DEFAULTS, maxRecordBytes: MAX_RECORD_BYTES, ...stripUndefined(launch.limits ?? {}) };
    const c = launch.claude ?? {};
    this.model = c.model;
    this.effort = isEffort(c.effort) ? c.effort : DEFAULT_EFFORT;
    this.isLocal = c.local !== undefined;
    this.subagentModel = this.isLocal ? new SubagentModelGuard({ agentsFile: c.agentsFile, cwd: launch.cwd, home: os.homedir() }) : undefined;
    this.shares = process.platform === "win32" ? new ShareGuard(c.shareHosts) : undefined;
    this.budget = new SubagentBudget({ softTurns: typeof c.subagentSoftTurns === "number" && c.subagentSoftTurns > 0 ? c.subagentSoftTurns : 0, hardStop: c.subagentHardStop === true });
    if (c.shellChanges === true) this.shellChanges = new ShellChangeCapture();
    this.translator = new StreamTranslator({ emit: (e) => this.onTranslated(e), diag: deps.diag });
    this.selfArchive = new SelfArchiveHold(
      {
        open: () => this.liveTools.keys(),
        stepOf: (id) => this.translator.stepOf(id),
        streaming: () => this.translator.streaming,
        failed: (id) => this.failedTools.has(id),
      },
      (finishedBy) => {
        if (!this.turnOpen) return;
        this.selfEnding = { finishedBy };
        this.control({ subtype: "interrupt" }, this.limits.controlTimeoutMs).catch((e: Error) => this.deps.diag(`self-archive interrupt failed: ${e.message}`));
      },
    );
    const skip = c.skipPermissions === true;
    const autoAllow = () => skip && (this.pickedMode === undefined || this.pickedMode === "bypassPermissions");
    this.interactions = new Interactions({
      emit: (e) => this.ch.emit(e),
      reply: (requestId, response) => this.controlReply(requestId, response),
      onStopTurn: () => this.markStopping(),
      // Skip permission prompts allows tool requests itself, until the user picks a mode that asks
      // (the composer's mode picker); then the CLI's requests become approval cards.
      get skipPermissions() {
        return autoAllow();
      },
    });
    if (Array.isArray(launch.hostTools) && typeof launch.chatToolsDirectory === "string" && launch.chatToolsDirectory) {
      const channel = new RequestChannel({ dir: launch.chatToolsDirectory, emit: (rec) => this.ch.emit(rec) });
      this.mcp = createMcpBridge((l) => this.ch.emit(l), {
        cwd: launch.cwd,
        // The bridge's asks answered by the host: the current Authorization header for a
        // signed-in server, and the browser hold reports (flag + Telegram ask) for the broker.
        hostRequest: (operation, args, o) => channel.call(operation, args, { limitBytes: o.limitBytes ?? 8 * 1024, timeoutMs: o.timeoutMs, mutating: o.mutating === true, caller: { child: false } }),
      });
      if (startupWanted(deps.env)) this.stopChannel = channel;
      this.checkChannel = channel;
      this.hostTools = new HostToolServer({
        bridge: asHostToolBridge(this.mcp),
        hostTools: launch.hostTools,
        local: this.isLocal,
        outputCap: c.toolOutputCap === true ? { maxChars: DEFAULT_MAX_CHARS, save: fileSaver(launch.chatId) } : undefined,
        channel,
        notify: (text) => this.ch.emit({ type: "notice", text }),
        // A successful self-archive ends the turn, once the other calls of its step have returned.
        onEndTurn: (toolCallId) => this.selfArchive.request(toolCallId),
      });
      // A local model server is told the whole surface as parse-only names: a reply that writes a
      // call for a tool the chat was not shown should be understood, not printed. It rides every
      // request as an extra body field; a server that does not know the field ignores it. A paid
      // model is not one of these servers.
      if (c.local && c.local.paid !== true) this.localExtraBody = localExtraBody(this.hostTools.surfaceNames());
    }
    // Rule notes ride on their own: a chat needs host tools for neither the hook nor the answer.
    if (typeof c.ruleMatcher === "string" && c.ruleMatcher) {
      this.ruleMatcher = c.ruleMatcher;
      this.ruleNotes = new RuleNotes({ emit: (l) => this.ch.emit(l), diag: deps.diag, timeoutMs: this.limits.ruleNoteTimeoutMs });
    }
  }

  // ---- lifecycle -------------------------------------------------------------------------

  ready(): Promise<Json> {
    if (!this.readyP) this.readyP = this.start();
    return this.readyP;
  }

  private async start(): Promise<Json> {
    const c = this.launch.claude ?? {};
    let command: string;
    if (c.command) {
      command = assertNotShim(c.command, "launch claude.command");
      this.resolved = { path: command, source: "launch" };
    } else {
      this.resolved = resolveClaude({ env: this.deps.env });
      command = this.resolved.path;
    }
    // The CLI's version decides both file-carrying flags: an older CLI gets the agents inline (or
    // the spawn fails here naming its version and path), and the appended prompt rides a file on
    // any CLI new enough to take one.
    const version = cliVersion(command);
    const agents = c.agentsFile ? agentsArg(c.agentsFile, version, command) : undefined;
    const promptRule = this.promptRule();
    const appendFile = appendFileFor(appendText(c, promptRule), version, command, this.deps.workerFolder);
    const args = [
      ...(c.commandArgs ?? []),
      ...buildClaudeArgs(c, { promptRule, appendFile, mcpConfig: this.hostTools ? sdkMcpConfig() : undefined, agentsArg: agents, localExtraBody: this.localExtraBody }),
    ];
    checkSpawnArgs(args, command);
    const env = buildClaudeEnv(this.deps.env, { apiKeyMode: c.apiKeyMode === true, chatId: this.launch.chatId, local: c.local, localKey: this.deps.localKey, claudeToken: this.deps.claudeToken, effort: this.effort, localExtraBody: this.localExtraBody, lean: c.lean === true });
    const child = spawn(command, args, {
      cwd: this.launch.cwd ?? process.cwd(),
      env,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
      detached: process.platform !== "win32", // own process group on POSIX for tree kill
    });
    this.child = child;
    markLaunch("claudeSpawned");
    this.exited = new Promise((resolve) => child.once("exit", () => resolve()));
    child.once("error", (e) => this.fatal(`could not start claude (${command}): ${e.message}`));
    // "close" (not "exit"): fires after stdout has drained, so a torn last line is reported as
    // such rather than as a bare unexpected exit.
    child.once("close", (code, signal) => {
      if (this.shuttingDown || this.dead) return;
      const tail = this.stderrTail.trim();
      this.fatal(`claude exited unexpectedly (code ${code ?? "none"}${signal ? `, signal ${signal}` : ""})${tail ? `: ${tail.slice(-2000)}` : ""}`);
    });
    child.stderr?.on("data", (d: Buffer) => {
      this.stderrTail = (this.stderrTail + d.toString("utf8")).slice(-STDERR_KEEP);
    });
    const reader = new LineReader(
      {
        onRecord: (r) => this.onClaudeRecord(r),
        onFault: (f) => this.fatal(`claude sent a bad record: ${describeFault(f)}`),
      },
      this.limits.maxRecordBytes,
    );
    child.stdout?.on("data", (d: Buffer) => reader.push(d));
    child.stdout?.on("end", () => reader.end());
    child.stdin?.on("error", (e) => this.deps.diag(`claude stdin: ${e.message}`));

    const initRequest: Json = { subtype: "initialize" };
    const preToolUse: Json[] = [{ matcher: SHELL_TOOLS_MATCHER, hookCallbackIds: [KILL_HOOK_ID] }];
    if (this.shares) preToolUse.push({ matcher: SHARE_MATCHER, hookCallbackIds: [SHARE_HOOK_ID] });
    if (this.hostTools) {
      preToolUse.push({ matcher: `${toolPrefix}.*`, hookCallbackIds: [HOST_TOOL_HOOK_ID] });
      if (this.mcp) preToolUse.push({ matcher: "mcp__.*", hookCallbackIds: [DUPLICATE_MCP_HOOK_ID] });
      initRequest.sdkMcpServers = [SERVER_NAME];
    }
    if (this.ruleNotes && this.ruleMatcher) preToolUse.push({ matcher: this.ruleMatcher, hookCallbackIds: [RULE_NOTES_HOOK_ID] });
    if (this.budget.enabled) preToolUse.push({ matcher: ".*", hookCallbackIds: [BUDGET_HOOK_ID] });
    if (this.shellChanges) preToolUse.push({ matcher: "Bash", hookCallbackIds: [SHELL_CHANGES_HOOK_ID] });
    if (this.launch.claude?.scheduleTools === true) preToolUse.push({ matcher: NATIVE_SCHEDULE_MATCHER, hookCallbackIds: [SCHEDULE_REDIRECT_HOOK_ID] });
    if (this.subagentModel) preToolUse.push({ matcher: SUBAGENT_MODEL_MATCHER, hookCallbackIds: [SUBAGENT_MODEL_HOOK_ID] });
    // A local model that cannot view pictures: a Read of a picture file is refused before it runs.
    if (this.launch.claude?.local?.vision === false) preToolUse.push(imageReadHook());
    preToolUse.push({ matcher: PLACEHOLDER_MATCHER, hookCallbackIds: [PLACEHOLDER_HOOK_ID] });
    const hooks: Json = {
      PreToolUse: preToolUse,
      PostToolUse: [
        { matcher: SHELL_TOOLS_MATCHER, hookCallbackIds: [MOVED_COMMAND_HOOK_ID] },
        { matcher: REDACT_OUTPUT_MATCHER, hookCallbackIds: [REDACT_OUTPUT_HOOK_ID] },
      ],
      SubagentStop: [helperStopHook()],
    };
    // The turn-end checks: a chat that owes its project's startup, and the end-of-turn check of the
    // chat's job. The second is always registered, since a job can be given one at any time.
    const stops: Json[] = [];
    if (this.stopChannel) stops.push(stopHook());
    if (this.checkChannel) stops.push(endCheckHook());
    if (stops.length > 0) hooks.Stop = stops;
    if (this.launch.claude?.helperRules) hooks.SubagentStart = [helperRulesHook()];
    initRequest.hooks = hooks;
    const init = await this.control(initRequest, this.limits.controlTimeoutMs);
    markLaunch("initialized");
    const models = Array.isArray(init.models)
      ? (init.models as Json[]).map((m) => ({ id: m.value ?? m.id, name: m.displayName ?? m.value, description: m.description }))
      : [];
    // Not named cliVersion: that would shadow the import used above and throw before this line.
    let binaryVersion: string | null = null;
    try {
      const v = await this.control({ subtype: "get_binary_version" }, VERSION_PROBE_MS);
      if (typeof v.version === "string") binaryVersion = v.version;
    } catch {
      // An older CLI without the request: the version stays unknown.
    }
    markLaunch("versioned");
    return {
      harness: "claude",
      executable: this.resolved.path,
      executableSource: this.resolved.source,
      cliVersion: binaryVersion,
      model: this.model ?? null,
      // A local model has no effort setting, but its effort still sets the thinking budget.
      effort: this.isLocal || modelTakesEffort(this.model) ? this.effort : null,
      models,
      // The CLI's own commands and skills, invoked as "/name" at the start of a message.
      skills: Array.isArray(init.commands)
        ? (init.commands as Json[])
            .filter((c) => typeof c.name === "string" && c.name)
            .slice(0, 500)
            .map((c) => ({ name: String(c.name), description: typeof c.description === "string" ? c.description.slice(0, 500) : "" }))
        : [],
      // All four were observed working on claude 2.1.289 (worker/PROTOCOL-NOTES.md, "Observed CLI
      // behaviour"); stop_task on one subagent too ("Native subagents").
      capabilities: { withdraw: true, deliverNow: true, stopTool: true, compact: true, stopSubagent: true },
    };
  }

  /** Events from the translator, with the tool bookkeeping the send-behaviour controls need. */
  private onTranslated(e: Json): void {
    // The CLI's mode reports are read first-hand in onRecord (noteCliMode); the translator's copy is
    // a duplicate unless it says something the host has not heard.
    if (e.type === "permission_mode") {
      if (e.mode === this.reportedMode) return;
      this.reportedMode = typeof e.mode === "string" ? e.mode : undefined;
    }
    if (e.type === "tool_execution_start") {
      const id = String(e.toolCallId);
      const args = obj(e.args);
      this.liveTools.set(id, {
        id,
        name: String(e.toolName ?? ""),
        startedAt: Date.now(),
        background: false,
        command: typeof args.command === "string" ? args.command : undefined,
      });
      this.ch.emit({ ...e, stoppable: false });
      this.selfArchive.check();
      return;
    }
    if (e.type === "tool_execution_end") {
      const t = this.liveTools.get(String(e.toolCallId));
      if (t?.taskId) this.taskTools.delete(t.taskId);
      this.liveTools.delete(String(e.toolCallId));
      if (e.isError === true) this.failedTools.add(String(e.toolCallId));
      this.quietSince = Date.now();
      this.reportShellChanges(String(e.toolCallId));
      this.selfArchive.check();
    }
    if (e.type === "message_end") this.selfArchive.check();
    if (e.type === "compaction_start") {
      if (this.compacting || this.autoCompacting) return;
      this.autoCompacting = true;
    }
    if (e.type === "compaction_end") {
      this.autoCompacting = false;
      if (this.compacting) this.compacting.boundary = true;
      // A compaction reopens every rule context: the notes start again in the new one.
      this.ruleNotes?.compacted();
      this.ch.emit({ ...e, ok: true });
      return;
    }
    this.ch.emit(e);
  }

  /** After a Bash call: tell the host which files it changed, if the snapshots found any. */
  private reportShellChanges(id: string): void {
    const capture = this.shellChanges;
    if (!capture) return;
    void capture.finish(id).then((paths) => {
      if (paths.length > 0) this.ch.emit({ type: "shell_changes", toolCallId: id, paths });
    });
  }

  /** `mcp_config` from the host, or the composer's `set_permission_mode` pick. */
  hostLine(cmd: Json): boolean {
    if (cmd.type === "set_permission_mode") return this.setPermissionMode(cmd);
    if (cmd.type === "rule_verdict") return this.ruleNotes?.onVerdict(cmd) ?? false;
    if (cmd.type === "mcp_oauth_header") return this.mcp ? applyOauthHeaderLine(this.mcp, cmd) : false;
    if (cmd.type === "mcp_owner_grant") return this.mcp ? applyOwnerGrantLine(this.mcp, cmd) : false;
    if (cmd.type === "mcp_login_ticket") return this.mcp ? applyLoginTicketLine(this.mcp, cmd) : false;
    return this.mcp ? applyConfigLine(this.mcp, cmd) : false;
  }

  /** Home: the composer's mode picker. Applied now when no turn is open, else before the next prompt. */
  private setPermissionMode(cmd: Json): boolean {
    const mode = typeof cmd.mode === "string" ? cmd.mode : "";
    if (!PERMISSION_MODES.includes(mode)) {
      this.deps.diag(`set_permission_mode ignored: unknown mode ${JSON.stringify(cmd.mode)}`);
      return true;
    }
    this.pendingPermission = mode;
    if (!this.turnOpen) void this.applyPermissionMode();
    return true;
  }

  private async applyPermissionMode(): Promise<void> {
    const mode = this.pendingPermission;
    if (!mode) return;
    this.pendingPermission = undefined;
    try {
      await this.control({ subtype: "set_permission_mode", mode }, this.limits.modelAckMs);
      this.pickedMode = mode;
      this.reportedMode = mode;
      this.ch.emit({ type: "permission_mode", mode });
      // The host's kept mode follows too: a report from earlier in the turn may have moved it.
      this.ch.emit({ type: "permission_mode_kept", mode });
    } catch (e) {
      this.ch.emit({ type: "notice", text: `Could not change the permission mode to ${mode}: ${(e as Error).message}` });
      // The host forgets the refused pick (or goes back to the last one that took), so the chat's
      // next worker does not try it again.
      this.ch.emit({ type: "permission_mode_kept", mode: this.pickedMode ?? null });
    }
  }

  /**
   * A mode Claude Code reported itself (system init or status). After a pick it is the mode in
   * force, and the host keeps it for the chat's next worker (leaving plan mode is not undone).
   */
  private noteCliMode(mode: string): void {
    if (this.pickedMode !== undefined && mode !== this.pickedMode) {
      this.pickedMode = mode;
      this.ch.emit({ type: "permission_mode_kept", mode });
    }
    if (mode !== this.reportedMode) {
      this.reportedMode = mode;
      this.ch.emit({ type: "permission_mode", mode });
    }
  }

  async shutdown(reason: string): Promise<void> {
    if (this.shuttingDown) return this.exited;
    this.shuttingDown = true;
    this.stopEndCheck?.();
    this.mcp?.close();
    this.ruleNotes?.close();
    this.deps.diag(`claude driver shutting down: ${reason}`);
    clearTimeout(this.stopTimer);
    for (const s of this.subs.values()) {
      if (s.state === "dispatching") this.settleSub(s, { success: false, uncertain: true, error: "worker shut down before Claude acknowledged the message" }, "uncertain");
    }
    const child = this.child;
    if (!child || child.exitCode !== null || this.dead) return;
    if (this.turnOpen) this.write({ type: "control_request", request_id: this.newId(), request: { subtype: "interrupt" } });
    child.stdin?.end();
    const timeout = new Promise<"timeout">((r) => setTimeout(() => r("timeout"), this.limits.shutdownGraceMs).unref());
    const how = await Promise.race([this.exited.then(() => "exited" as const), timeout]);
    if (how === "timeout" || isAlive(child.pid)) treeKill(child.pid);
    await Promise.race([this.exited, new Promise((r) => setTimeout(r, 2000).unref())]);
  }

  /** Reports a fatal error once, ends the harness tree, and asks the worker to exit. */
  private fatal(message: string): void {
    if (this.dead || this.shuttingDown) return;
    this.dead = true;
    clearTimeout(this.stopTimer);
    this.selfArchive.clear();
    this.translator.abandon("The worker lost Claude Code before this finished.");
    this.interactions.dismissAll();
    for (const c of this.controls.values()) {
      clearTimeout(c.timer);
      c.reject(new Error(message));
    }
    this.controls.clear();
    for (const s of this.subs.values()) {
      if (s.state === "dispatching") this.settleSub(s, { success: false, uncertain: true, error: message }, "uncertain");
    }
    if (this.turnOpen) {
      this.turnOpen = false;
      this.ch.emit({ type: "agent_settled", outcome: "interrupted", error: message });
    }
    this.ch.emit({ type: "worker_error", error: message });
    if (this.child && this.child.exitCode === null) treeKill(this.child.pid);
    // Let pending responses (resolved above) reach the channel before the worker exits.
    setImmediate(() => this.deps.onFatal(1));
  }

  // ---- wire helpers ----------------------------------------------------------------------

  private newId(): string {
    return `helm-${this.nextControl++}`;
  }

  private write(rec: Json): void {
    const stdin = this.child?.stdin;
    if (!stdin || stdin.destroyed || this.dead) throw new Error("claude is not running");
    stdin.write(JSON.stringify(rec) + "\n");
  }

  private control(request: Json, timeoutMs: number): Promise<Json> {
    const request_id = this.newId();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.controls.delete(request_id);
        reject(new Error(`claude did not answer ${String(request.subtype)} within ${timeoutMs} ms`));
      }, timeoutMs);
      this.controls.set(request_id, { resolve, reject, timer });
      try {
        this.write({ type: "control_request", request_id, request });
      } catch (e) {
        clearTimeout(timer);
        this.controls.delete(request_id);
        reject(e as Error);
      }
    });
  }

  private controlReply(requestId: string, response: Json): void {
    try {
      this.write({ type: "control_response", response: { subtype: "success", request_id: requestId, response } });
    } catch (e) {
      this.deps.diag(`could not answer ${requestId}: ${(e as Error).message}`);
    }
  }

  private controlError(requestId: string, error: string): void {
    try {
      this.write({ type: "control_response", response: { subtype: "error", request_id: requestId, error } });
    } catch (e) {
      this.deps.diag(`could not answer ${requestId}: ${(e as Error).message}`);
    }
  }

  // ---- inbound from claude ---------------------------------------------------------------

  private onClaudeRecord(rec: Json): void {
    if (this.dead) return;
    if (typeof rec.session_id === "string" && rec.session_id && rec.session_id !== this.sessionId) {
      this.sessionId = rec.session_id;
      this.ch.emit({ type: "native_session", sessionId: this.sessionId });
    }
    switch (rec.type) {
      case "control_response":
        return this.onControlResponse(obj(rec.response));
      case "control_request":
        return this.onControlRequest(String(rec.request_id ?? ""), obj(rec.request));
      case "control_cancel_request":
        return this.interactions.cancel(String(rec.request_id ?? ""));
      case "user":
        if (this.onUserEcho(rec)) return;
        if (rec.parent_tool_use_id) this.helperWaits.stepTaken(String(rec.parent_tool_use_id));
        this.openTurnIfNeeded();
        this.translator.handle(rec);
        return;
      case "rate_limit_event": {
        // Plan usage: forwarded to the host, which keeps the newest per window.
        const usage = planUsageFromRateLimit(rec, Date.now());
        if (usage) this.ch.emit(usage);
        return;
      }
      case "result":
        return this.onResult(rec);
      case "command_lifecycle":
        return this.onLifecycle(rec);
      case "system":
        if (rec.subtype === "init" && typeof rec.model === "string") this.model = rec.model;
        // The servers Claude Code loads itself: a URL here can tie one to a Helm server.
        if (rec.subtype === "init") this.mcp?.noteNative(nativeFromInit(rec));
        if ((rec.subtype === "init" || rec.subtype === "status") && typeof rec.permissionMode === "string") this.noteCliMode(rec.permissionMode);
        this.onTaskRecord(rec);
        this.translator.handle(rec);
        return;
      case "stream_event":
      case "assistant":
        if (rec.parent_tool_use_id) {
          this.noteSubagentTools(rec);
          this.budget.noteAssistant(rec);
        }
        else this.openTurnIfNeeded();
        this.translator.handle(rec);
        return;
      default:
        this.translator.handle(rec);
    }
  }

  private onControlResponse(r: Json): void {
    const id = String(r.request_id ?? "");
    const p = this.controls.get(id);
    if (!p) return;
    this.controls.delete(id);
    clearTimeout(p.timer);
    if (r.subtype === "success") p.resolve(obj(r.response));
    else p.reject(new Error(String(r.error ?? "control request failed")));
  }

  private onControlRequest(requestId: string, req: Json): void {
    switch (req.subtype) {
      case "can_use_tool":
        if (this.stopping) return this.controlReply(requestId, { behavior: "deny", message: "The turn is stopping." });
        // Helm's own tools are pre-approved; their gates run in the host.
        if (this.hostTools && typeof req.tool_name === "string" && req.tool_name.startsWith(toolPrefix)) {
          return this.controlReply(requestId, { behavior: "allow", updatedInput: obj(req.input) });
        }
        return this.interactions.onCanUseTool(requestId, req);
      case "mcp_message":
        return this.onMcpMessage(requestId, req);
      case "hook_callback":
        return this.onHook(requestId, req);
      case "elicitation":
        return this.controlReply(requestId, { action: "decline" });
      default:
        return this.controlError(requestId, `unsupported control request: ${String(req.subtype)}`);
    }
  }

  /**
   * A replayed user message carrying one of our submission ids. The CLI only replays a message
   * when it reads it, so on a CLI without lifecycle records the echo is both ack and delivery.
   */
  private onUserEcho(rec: Json): boolean {
    const uuid = typeof rec.uuid === "string" ? rec.uuid : undefined;
    if (!uuid) return false;
    const sub = this.subByWire(uuid);
    if (!sub) return false;
    this.ackSub(sub);
    this.deliverSub(sub);
    return true;
  }

  /** `command_lifecycle`: queued is the acknowledgement, started is the read (worker/PROTOCOL-NOTES.md). */
  private onLifecycle(rec: Json): void {
    const sub = this.subByWire(String(rec.command_uuid ?? ""));
    if (!sub) return; // internal messages (/compact) and uuids we never sent
    switch (rec.state) {
      case "queued":
        return this.ackSub(sub);
      case "started":
        this.ackSub(sub);
        return this.deliverSub(sub);
      case "cancelled":
        // Cancelled by a Stop or a withdrawal of ours: that answer carries it. Anything else
        // (Claude dropped it on its own) is told to the host, or the message would stay
        // "read by nobody" and keep the chat running.
        if (!sub.dropped && !sub.delivered && this.cancelling === 0) {
          this.ch.emit({ type: "submission_cancelled", submissionId: sub.id });
        }
        sub.dropped = true;
        return;
      default:
        return;
    }
  }

  /** The submission Claude's record names by the uuid we wrote (a stale uuid from a dropped send names nothing). */
  private subByWire(uuid: string): Submission | undefined {
    const sub = this.subs.get(this.wireAliases.get(uuid) ?? uuid);
    return sub && sub.wire === uuid ? sub : undefined;
  }

  private ackSub(sub: Submission): void {
    if (sub.state !== "dispatching") return;
    this.settleSub(sub, { success: true, data: { submissionId: sub.id, state: "accepted" } }, "accepted");
  }

  /** Claude has read the message: its user row goes into the transcript here, in reading order. */
  private deliverSub(sub: Submission): void {
    if (sub.delivered || sub.dropped) return;
    sub.delivered = true;
    this.selfArchive.clear();
    this.openTurnIfNeeded();
    this.ch.emit({ type: "message_start", message: { id: sub.id, role: "user", content: [] } });
    this.ch.emit({ type: "message_end", message: { id: sub.id, role: "user", content: [{ type: "text", text: sub.text }], status: "complete", submissionId: sub.id } });
    // The host only moves an accepted submission to delivered, so the acknowledgement must reach
    // it first; for a turn-opening prompt the read can land in the same tick as the ack.
    if (sub.answered) this.ch.emit({ type: "submission_delivered", submissionId: sub.id });
    else sub.deliveryHeld = true;
  }

  promptAnswered(submissionId: unknown): void {
    const sub = typeof submissionId === "string" ? this.subs.get(submissionId) : undefined;
    if (!sub || sub.answered) return;
    sub.answered = true;
    if (sub.deliveryHeld) {
      sub.deliveryHeld = false;
      this.ch.emit({ type: "submission_delivered", submissionId: sub.id });
    }
  }

  /** task_started / task_updated / task_notification / background_tasks_changed (worker/PROTOCOL-NOTES.md, "Observed CLI behaviour"). */
  private onTaskRecord(rec: Json): void {
    switch (rec.subtype) {
      case "task_started": {
        const taskId = String(rec.task_id ?? "");
        const toolId = String(rec.tool_use_id ?? "");
        const t = this.liveTools.get(toolId);
        if (!taskId || !t) return;
        t.taskId = taskId;
        t.taskKind = rec.task_type === "local_agent" ? "agent" : "shell";
        t.background = rec.is_backgrounded === true;
        this.taskTools.set(taskId, toolId);
        if (!t.background && t.taskKind === "shell") this.ch.emit({ type: "tool_execution_update", toolCallId: toolId, stoppable: true });
        return;
      }
      case "task_updated": {
        const toolId = this.taskTools.get(String(rec.task_id ?? ""));
        const t = toolId ? this.liveTools.get(toolId) : undefined;
        if (t && obj(rec.patch).is_backgrounded === true && !t.background) {
          t.background = true;
          if (t.taskKind === "shell") this.ch.emit({ type: "tool_execution_update", toolCallId: t.id, stoppable: false });
        }
        return;
      }
      case "task_notification":
        return this.helperWaits.commandEnded(rec);
      case "background_tasks_changed": {
        const now = Date.now();
        const next = new Map<string, BackgroundTask>();
        for (const raw of Array.isArray(rec.tasks) ? rec.tasks : []) {
          const x = obj(raw);
          if (x.ambient === true) continue;
          const id = String(x.task_id ?? "");
          if (!id) continue;
          const prev = this.backgroundTasks.get(id);
          const toolId = this.taskTools.get(id);
          next.set(id, {
            id,
            title: String(x.description ?? ""),
            command: prev?.command ?? (toolId ? this.liveTools.get(toolId)?.command : undefined),
            kind: x.task_type === "local_agent" ? "agent" : "shell",
            startedAt: prev?.startedAt ?? now,
          });
        }
        this.backgroundTasks.clear();
        for (const [k, v] of next) this.backgroundTasks.set(k, v);
        this.ch.emit({ type: "background_tasks", tasks: [...next.values()] });
        return;
      }
      default:
        return;
    }
  }

  private noteSubagentTools(rec: Json): void {
    if (rec.type !== "assistant") return;
    const content = obj(rec.message).content;
    for (const b of Array.isArray(content) ? content : []) {
      const block = obj(b);
      if (block.type === "tool_use" && typeof block.id === "string") this.subagentTools.set(block.id, String(rec.parent_tool_use_id));
    }
  }

  /** A JSON-RPC message for an SDK MCP server; only `helm` is ours. */
  private onMcpMessage(requestId: string, req: Json): void {
    const server = this.hostTools;
    if (!server || req.server_name !== SERVER_NAME) return this.controlError(requestId, `unknown MCP server: ${String(req.server_name)}`);
    const msg = obj(req.message);
    const reply = (r: Json | null) => this.controlReply(requestId, { mcp_response: r ?? { jsonrpc: "2.0", result: {} } });
    const work = async () => {
      const params = obj(msg.params);
      const caller = msg.method === "tools/call" ? await this.attribution.take(String(params.name ?? ""), params.arguments ?? {}) : { child: false };
      return server.handle(msg, caller);
    };
    work().then(reply, (e: Error) => {
      this.deps.diag(`helm MCP server: ${e.message}`);
      reply({ jsonrpc: "2.0", id: (msg.id as string | number | null) ?? null, error: { code: -32603, message: "Helm's tool server failed." } });
    });
  }

  /** The rules appended to the chat's own agent's instructions: sub-agent limits, where Helm's other tools are and, on a local model, where working thoughts go. */
  private promptRule(): string | undefined {
    const local = this.launch.claude?.local !== undefined;
    const parts = [
      this.budget.enabled ? subagentRule(this.budget.softTurns) : "",
      this.hostTools ? OTHER_TOOLS_RULE : "",
      local ? LOCAL_PROSE_RULE : "",
    ].filter(Boolean);
    return parts.length > 0 ? parts.join("\n\n") : undefined;
  }

  private onHook(requestId: string, req: Json): void {
    const input = obj(req.input);
    if (req.callback_id === SUBAGENT_MODEL_HOOK_ID && this.subagentModel) {
      const reason = this.subagentModel.decide(obj(input.tool_input));
      return this.controlReply(requestId, reason ? { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } } : {});
    }
    if (req.callback_id === SHARE_HOOK_ID && this.shares) {
      const cwd = typeof input.cwd === "string" && input.cwd !== "" ? input.cwd : this.launch.cwd || undefined;
      void this.shares.decide({ tool: String(input.tool_name ?? ""), input: obj(input.tool_input), cwd }).then((reason) =>
        this.controlReply(requestId, reason ? { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } } : {}),
      );
      return;
    }
    if (req.callback_id === HELPER_RULES_HOOK_ID) return this.controlReply(requestId, helperRulesReply(this.launch.claude?.helperRules));
    if (req.callback_id === IMAGE_READ_HOOK_ID) {
      const reason = imageReadRefusal(obj(input.tool_input));
      return this.controlReply(requestId, reason ? { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } } : {});
    }
    if (req.callback_id === BUDGET_HOOK_ID) {
      const d = this.budget.decide(input, String(req.tool_use_id ?? input.tool_use_id ?? ""));
      if (d.kind === "note") return this.controlReply(requestId, { hookSpecificOutput: { hookEventName: "PreToolUse", additionalContext: d.text } });
      if (d.kind === "deny") return this.controlReply(requestId, { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: d.text } });
      return this.controlReply(requestId, {});
    }
    if (req.callback_id === RULE_NOTES_HOOK_ID && this.ruleNotes) {
      // The agent the hook names owns its own notes and refusals at the host; a sub-agent call it
      // cannot name counts as the root's.
      const agentId = typeof input.agent_id === "string" && input.agent_id !== "" ? input.agent_id : undefined;
      const call = {
        tool: String(input.tool_name ?? ""),
        input: obj(input.tool_input),
        cwd: typeof input.cwd === "string" && input.cwd !== "" ? input.cwd : undefined,
        root: this.launch.cwd || undefined,
        agentId,
      };
      void this.ruleNotes.decide(call).then((reply) => this.controlReply(requestId, reply));
      return;
    }
    if (req.callback_id === HOST_TOOL_HOOK_ID) {
      this.attribution.noteHook({ ...input, tool_use_id: req.tool_use_id ?? input.tool_use_id });
      return this.controlReply(requestId, {});
    }
    if (req.callback_id === STARTUP_STOP_HOOK_ID && this.stopChannel) {
      void decideStop(this.stopChannel, input).then((r) => this.controlReply(requestId, r));
      return;
    }
    if (req.callback_id === END_CHECK_HOOK_ID && this.checkChannel) {
      const notice = (text: string) => this.ch.emit({ type: "notice", text });
      // A stop that follows no block is a new turn's first.
      if (input.stop_hook_active !== true) this.endCheckBlocked = undefined;
      // A turn stopped while the host is still being asked runs no check.
      let stopped = false;
      let own: EndCheckStop = () => (stopped = true);
      this.stopEndCheck = own;
      const asked = Date.now();
      void askEndCheck(this.checkChannel, notice)
        .then(async (command) => {
          if (stopped || !command) return {};
          // The question's time comes off the check's, so the two stay inside the hook's window.
          const limitMs = CHECK_TIMEOUT_MS - (Date.now() - asked);
          const r = await decideEndCheck(input, command, this.launch.cwd, notice, { limitMs, blocked: this.endCheckBlocked === command, asked: this.isLocal ? this.endCheckAsked : undefined, running: (stop) => (this.stopEndCheck = own = stop) });
          if ((r as { decision?: string }).decision === "block") this.endCheckBlocked = command;
          return r;
        })
        .then((r) => {
          if (this.stopEndCheck === own) this.stopEndCheck = undefined;
          this.controlReply(requestId, r);
        });
      return;
    }
    if (req.callback_id === DUPLICATE_MCP_HOOK_ID) {
      const id = String(req.tool_use_id ?? input.tool_use_id ?? "");
      const child = (typeof input.agent_id === "string" && input.agent_id !== "") || this.subagentTools.has(id);
      const reason = duplicateMcpRefusal(String(input.tool_name ?? ""), this.mcp, child);
      return this.controlReply(requestId, reason ? { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } } : {});
    }
    if (req.callback_id === SHELL_CHANGES_HOOK_ID) {
      // The snapshot is taken before the command is allowed to start; it never refuses anything.
      const id = String(req.tool_use_id ?? input.tool_use_id ?? "");
      const background = obj(input.tool_input).run_in_background === true;
      // A sub-agent's call never gets an end of its own here, so it is not tracked; neither is a
      // background one. The folder is the one the command runs in.
      const sub = Boolean(input.agent_id) || this.subagentTools.has(id);
      const cwd = typeof input.cwd === "string" && input.cwd !== "" ? input.cwd : this.launch.cwd;
      if (!this.shellChanges || !id || background || sub || !cwd) return this.controlReply(requestId, {});
      void this.shellChanges.begin(id, cwd).then(() => this.controlReply(requestId, {}));
      return;
    }
    if (req.callback_id === SCHEDULE_REDIRECT_HOOK_ID) {
      const reason = scheduleRedirect(String(input.tool_name ?? ""), input.tool_input);
      return this.controlReply(requestId, { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } });
    }
    if (req.callback_id === MOVED_COMMAND_HOOK_ID) return this.controlReply(requestId, this.helperWaits.afterCall(input));
    if (req.callback_id === REDACT_OUTPUT_HOOK_ID) return this.controlReply(requestId, this.outputRedactor.afterCall(input));
    if (req.callback_id === PLACEHOLDER_HOOK_ID) {
      const cwd = typeof input.cwd === "string" && input.cwd !== "" ? input.cwd : this.launch.cwd || undefined;
      const reason = this.outputRedactor.beforeWrite(input, cwd);
      return this.controlReply(requestId, reason ? { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } } : {});
    }
    if (req.callback_id === HELPER_STOP_HOOK_ID) {
      void this.helperWaits.beforeStop(String(input.agent_id ?? "")).then((r) => this.controlReply(requestId, r));
      return;
    }
    if (req.callback_id !== KILL_HOOK_ID) return this.controlReply(requestId, {});
    const danger = dangerLine(this.launch.chatId, String(input.tool_name ?? ""), obj(input.tool_input));
    if (danger) this.deps.diag(danger);
    const reason = killRefusal(obj(input.tool_input));
    return this.controlReply(requestId, reason ? { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } } : {});
  }

  private openTurnIfNeeded(): void {
    if (this.turnOpen) return;
    this.turnOpen = true;
    this.mcp?.turn(true);
    this.quietSince = Date.now();
    this.ch.emit({ type: "agent_start" });
  }

  private onResult(rec: Json): void {
    const wasStopping = this.stopping;
    const superseded = this.superseding && !wasStopping;
    const selfEnded = wasStopping || superseded ? undefined : this.selfEnding;
    this.superseding = false;
    this.selfEnding = undefined;
    const outcome = this.translator.onResult(rec, wasStopping || superseded ? "stopped" : selfEnded);
    clearTimeout(this.stopTimer);
    this.stopping = false;
    this.interactions.dismissAll();
    this.shellChanges?.clear();
    this.attribution.clear();
    this.autoCompacting = false;
    if (this.compacting) {
      if (!this.compacting.boundary) this.ch.emit({ type: "compaction_end", trigger: "manual", ok: false });
      this.compacting = undefined;
    }
    const wasOpen = this.turnOpen;
    this.turnOpen = false;
    this.mcp?.turn(false);
    this.selfArchive.clear();
    this.failedTools.clear();
    if (!wasOpen && !wasStopping) return;
    const e: Json = { type: "agent_settled", outcome };
    // Send now ended the turn: the host shows it as superseded by the user's message.
    if (superseded) e.superseded = true;
    if (outcome === "error") {
      let err = typeof rec.result === "string" && rec.result ? rec.result : String(rec.subtype ?? "error");
      // A too-long refusal against a local model names its window and points at the roll over:
      // "Continue" alone would just re-send the same oversized prompt and fail the same way.
      const note = contextRefusalNote(err, this.launch.claude?.local?.contextTokens);
      if (note) err += note;
      e.error = err;
    }
    if (this.sessionId) e.sessionId = this.sessionId;
    this.ch.emit(e);
  }

  private settleSub(s: Submission, body: ResponseBody, state: Submission["state"]): void {
    s.state = state;
    clearTimeout(s.timer);
    const settle = s.settle;
    s.settle = undefined;
    settle?.(body);
  }

  // ---- host commands ---------------------------------------------------------------------

  async prompt(cmd: Json): Promise<ResponseBody> {
    if (this.shuttingDown || this.dead) return { success: false, error: "task is finishing, send again in a moment" };
    const sid = typeof cmd.submissionId === "string" ? cmd.submissionId : undefined;
    if (!sid || !UUID_RE.test(sid)) return { success: false, error: "prompt needs a submissionId that is a UUID" };
    const existing = this.subs.get(sid);
    // Idempotent: never sent twice. The exception is a message Claude dropped unread (a Stop with
    // the queue cancelled, a withdrawal): the host sends it again as the next turn, and it has to
    // reach Claude again, under a fresh uuid in case Claude remembers the old one. So does one the
    // host marks `again`: Claude read it, but the turn it opened never got to answer it.
    const again = cmd.again === true;
    if (existing && !again && !(existing.dropped && !existing.delivered)) return existing.result;
    if (existing) this.wireAliases.delete(existing.wire);
    const wire = existing || again ? randomUUID() : sid;
    const text = typeof cmd.text === "string" ? cmd.text : "";
    if (Buffer.byteLength(text, "utf8") > MAX_SUBMISSION_TEXT_BYTES) {
      return { success: false, error: "message text is over the 2 MB limit" };
    }

    const content: Json[] = [];
    if (text) content.push({ type: "text", text });
    // The panel-context block: its own content block after the text.
    if (typeof cmd.context === "string" && cmd.context.length > 0) content.push({ type: "text", text: cmd.context });
    for (const img of Array.isArray(cmd.images) ? (cmd.images as Json[]) : []) {
      if (typeof img.data === "string") {
        content.push({ type: "image", source: { type: "base64", media_type: String(img.mimeType ?? "image/png"), data: img.data } });
      }
    }
    if (content.length === 0) return { success: false, error: "prompt has no text or images" };

    let settle!: (b: ResponseBody) => void;
    const result = new Promise<ResponseBody>((r) => (settle = r));
    const sub: Submission = { id: sid, wire, state: "dispatching", result, settle, text, delivered: false, dropped: false, answered: false, deliveryHeld: false };
    this.subs.set(sid, sub);
    if (wire !== sid) this.wireAliases.set(wire, sid);

    if (!this.turnOpen) await this.applyPendingSettings();

    const msg: Json = {
      type: "user",
      message: { role: "user", content },
      parent_tool_use_id: null,
      session_id: this.sessionId ?? "",
      uuid: wire,
    };
    const now = cmd.priority === "now";
    if (now) msg.priority = "now";
    try {
      this.write(msg);
      markPrompt(sid, "written");
      // The CLI's priority alone did not interrupt a running tool (observed live): a plain interrupt
      // ends the turn and this message, still queued, opens the next one.
      if (now && this.turnOpen && !this.stopping) this.sendNowInterrupt();
    } catch (e) {
      // Nothing reached Claude: a plain refusal, not uncertain.
      this.subs.delete(sid);
      this.settleSub(sub, { success: false, error: (e as Error).message }, "rejected");
      return result;
    }
    sub.timer = setTimeout(() => {
      if (sub.state !== "dispatching") return;
      // Never resent: the host marks it uncertain for manual recovery.
      this.settleSub(sub, { success: false, uncertain: true, error: `Claude did not acknowledge the message within ${this.limits.promptAckMs / 1000} s` }, "uncertain");
    }, this.limits.promptAckMs);
    return result;
  }

  async abort(_cmd: Json): Promise<ResponseBody> {
    if (this.dead || !this.child) return { success: true, data: { state: "idle", cancelledSubmissionIds: [] } };
    const inFlight = [...this.subs.values()].some((s) => s.state === "dispatching");
    if (!this.turnOpen && !inFlight) return { success: true, data: { state: "idle", cancelledSubmissionIds: [] } };
    this.markStopping();
    // An interrupt waits for a running foreground shell (observed live); move those out of the way
    // first by sending running shells to the background.
    if ([...this.liveTools.values()].some((t) => t.taskId && !t.background)) {
      try {
        await this.control({ subtype: "background_tasks" }, QUICK_CONTROL_MS);
      } catch (e) {
        this.deps.diag(`background before stop failed: ${(e as Error).message}`);
      }
    }
    const cancelledSubmissionIds: string[] = [];
    this.cancelling++;
    try {
      const r = await this.control({ subtype: "interrupt", cancel_queued: true }, this.limits.controlTimeoutMs);
      for (const id of Array.isArray(r.cancelled) ? r.cancelled : []) {
        const sub = this.subByWire(String(id));
        if (!sub || sub.delivered) continue; // ignore uuids we never sent (the CLI may list its own)
        sub.dropped = true;
        cancelledSubmissionIds.push(sub.id);
      }
    } catch (e) {
      this.deps.diag(`interrupt failed: ${(e as Error).message}`);
    } finally {
      this.cancelling--;
    }
    return { success: true, data: { state: "stopping", cancelledSubmissionIds } };
  }

  private sendNowInterrupt(): void {
    this.superseding = true;
    this.stopEndCheck?.();
    this.control({ subtype: "interrupt" }, this.limits.controlTimeoutMs).catch((e: Error) => this.deps.diag(`send-now interrupt failed: ${e.message}`));
  }

  /** The plan's usage figures from the running harness; the host starts a process of its own only
   *  when no chat can answer. */
  async readUsage(): Promise<ResponseBody> {
    if (this.dead || this.launch.claude.local) return { success: false, error: "no plan usage here" };
    try {
      const answer = await this.control({ subtype: "get_usage", skip_behaviors: true }, QUICK_CONTROL_MS);
      return { success: true, data: { ...usageAnswer(answer, null) } };
    } catch (e) {
      return { success: false, error: (e as Error).message };
    }
  }

  /** The wait limit and Send now (worker/PROTOCOL-NOTES.md, "Delivery, steering and tool control"). */
  async deliverNow(cmd: Json): Promise<ResponseBody> {
    const sid = typeof cmd.submissionId === "string" ? cmd.submissionId : "";
    const reason = cmd.reason === "send_now" ? "send_now" : "wait_limit";
    const minRunMs = typeof cmd.minRunMs === "number" && cmd.minRunMs >= 0 ? cmd.minRunMs : DEFAULT_MIN_RUN_MS;
    if (this.dead || !this.turnOpen || this.stopping) return { success: true, data: { result: "stopped" } };
    const sub = this.subs.get(sid);
    if (!sub || sub.state !== "accepted" || sub.delivered || sub.dropped) return { success: true, data: { result: "nothing_waiting" } };
    // Never act while the task waits on the user (approval, question or plan).
    if (this.interactions.size > 0) return { success: true, data: { result: "waiting", blockers: this.blockers() } };
    const now = Date.now();
    const old = (t: LiveTool) => !t.background && now - t.startedAt >= minRunMs;
    const moved: string[] = [];
    // A call through Helm's own server is answered early; its request carries on in the background.
    for (const t of this.liveTools.values()) {
      if (old(t) && t.name.startsWith(toolPrefix) && this.hostTools?.background(t.id)) {
        t.background = true;
        moved.push(t.id);
      }
    }
    const eligible = [...this.liveTools.values()].filter((t) => t.taskId && old(t));
    if (eligible.length === 0 && moved.length === 0) {
      if (reason === "send_now") {
        this.sendNowInterrupt();
        return { success: true, data: { result: "delivering" } };
      }
      return { success: true, data: { result: "waiting", blockers: this.blockers() } };
    }
    for (const t of eligible) {
      try {
        const r = await this.control({ subtype: "background_tasks", tool_use_id: t.id }, QUICK_CONTROL_MS);
        if (r.backgrounded === true) {
          t.background = true;
          moved.push(t.id);
        }
      } catch (e) {
        this.deps.diag(`background_tasks for ${t.id} failed: ${(e as Error).message}`);
      }
    }
    return { success: true, data: moved.length > 0 ? { result: "unblocked", moved } : { result: "waiting", blockers: this.blockers() } };
  }

  /** What a waiting message is held behind, for the host's log: the open card, the running calls, or the model itself. */
  private blockers(): Json[] {
    const now = Date.now();
    if (this.interactions.size > 0) return [{ kind: "user", runningMs: 0 }];
    const live = [...this.liveTools.values()].filter((t) => !t.background);
    if (live.length === 0) return [{ kind: "model", runningMs: now - this.quietSince }];
    return live.map((t) => ({ toolCallId: t.id, name: t.name, kind: blockerKind(t), runningMs: now - t.startedAt }));
  }

  /** Takes back a steer Claude has not read yet (cancel async message). */
  async withdraw(cmd: Json): Promise<ResponseBody> {
    const sub = this.subs.get(typeof cmd.submissionId === "string" ? cmd.submissionId : "");
    if (!sub || sub.delivered || sub.dropped || this.dead) return { success: true, data: { withdrawn: false } };
    this.cancelling++;
    try {
      const r = await this.control({ subtype: "cancel_async_message", message_uuid: sub.wire }, QUICK_CONTROL_MS);
      if (r.cancelled === true && !sub.delivered) {
        sub.dropped = true;
        this.ackSub(sub); // written and now withdrawn: the prompt itself succeeded
        return { success: true, data: { withdrawn: true } };
      }
      return { success: true, data: { withdrawn: false } };
    } catch (e) {
      return { success: false, error: (e as Error).message };
    } finally {
      this.cancelling--;
    }
  }

  /** Stops one running foreground Bash call, or one running subagent by its Agent call id (stop_task). */
  async stopTool(cmd: Json): Promise<ResponseBody> {
    const sentAt = typeof cmd.sentAtMs === "number" ? cmd.sentAtMs : NaN;
    if (!(Date.now() - sentAt <= STOP_TOOL_MAX_AGE_MS)) return { success: false, error: "stop_tool line is missing sentAtMs or is more than 5 s old" };
    const id = typeof cmd.toolCallId === "string" ? cmd.toolCallId : "";
    // A running subagent, by its Agent call id: stop that one agent.
    const agentTask = this.dead ? undefined : this.translator.subagentTaskId(id);
    const t = this.liveTools.get(id);
    const taskId = agentTask ?? (t && t.taskId && !t.background && t.taskKind === "shell" && !this.dead ? t.taskId : undefined);
    if (!taskId) return { success: true, data: { stopped: false } };
    try {
      await this.control({ subtype: "stop_task", task_id: taskId }, QUICK_CONTROL_MS);
      return { success: true, data: { stopped: true } };
    } catch (e) {
      return { success: false, error: (e as Error).message };
    }
  }

  /** Manual compaction: an internal /compact message, refused while a turn runs. */
  async compact(_cmd: Json): Promise<ResponseBody> {
    if (this.shuttingDown || this.dead) return { success: false, error: "task is finishing" };
    const inFlight = [...this.subs.values()].some((s) => s.state === "dispatching");
    if (this.turnOpen || inFlight || this.compacting) return { success: false, error: "cannot compact while a turn is running" };
    this.compacting = { boundary: false };
    this.ch.emit({ type: "compaction_start" });
    try {
      this.write({ type: "user", message: { role: "user", content: [{ type: "text", text: "/compact" }] }, parent_tool_use_id: null, session_id: this.sessionId ?? "", uuid: randomUUID() });
    } catch (e) {
      this.compacting = undefined;
      this.ch.emit({ type: "compaction_end", trigger: "manual", ok: false });
      return { success: false, error: (e as Error).message };
    }
    return { success: true, data: { state: "compacting" } };
  }

  /** Stop requested (abort, or Stop turn on an approval). Arms the settle deadline. */
  private markStopping(): void {
    if (this.stopping) return;
    this.stopping = true;
    this.stopEndCheck?.();
    if (!this.turnOpen) this.turnOpen = true; // still starting: the settle below must still be reported
    this.interactions.dismissAll();
    clearTimeout(this.stopTimer);
    this.stopTimer = setTimeout(() => this.stopDeadline(), this.limits.stopSettleMs);
  }

  /** Claude never settled after a stop: close it; the run ends interrupted. */
  private stopDeadline(): void {
    if (!this.stopping || this.dead) return;
    this.deps.diag("claude did not settle after interrupt; ending its process tree");
    this.stopping = false;
    this.translator.abandon("Stopped; Claude Code did not finish cleanly.");
    this.turnOpen = false;
    this.ch.emit({ type: "agent_settled", outcome: "interrupted", error: "Claude Code did not settle after Stop, so it was closed." });
    this.fatal("Claude Code did not settle after Stop and was closed; the chat needs a new worker.");
  }

  /**
   * Claude Code reads the model and effort afresh for every model request, also in the middle of
   * a turn, so a change is sent at once: the step after the tool calls now running already uses it,
   * and so does every message still waiting. Only while a Stop settles is it kept for the next prompt.
   * The exception is a local chat's thinking budget: Claude Code keeps the one a turn started with
   * to the turn's end, so that answer says `next_turn` (the host carries the turn over for it).
   */
  async setModel(cmd: Json): Promise<ResponseBody> {
    const model = typeof cmd.model === "string" ? cmd.model.trim() : "";
    if (!model) return { success: false, error: "set_model needs a model" };
    if (this.stopping) {
      this.pendingModel = model;
      return { success: true, data: { model, applies: "next_step" } };
    }
    try {
      await this.sendModel(model);
      return { success: true, data: { model, applies: "next_step" } };
    } catch (e) {
      return { success: false, error: (e as Error).message };
    }
  }

  async setThinkingLevel(cmd: Json): Promise<ResponseBody> {
    const level = cmd.level;
    if (!isEffort(level)) return { success: false, error: `unknown effort ${JSON.stringify(level)}; use low, medium, high, xhigh or max` };
    const applies = this.isLocal && this.turnOpen ? "next_turn" : "next_step";
    if (this.stopping) {
      this.effort = level;
      this.pendingEffort = level;
      return { success: true, data: { effort: level, applies } };
    }
    try {
      await this.applyEffort(level);
      return { success: true, data: { effort: level, applies } };
    } catch (e) {
      return { success: false, error: (e as Error).message };
    }
  }

  /** A model that takes effort after one that did not (an older Haiku) gets the chat's effort with it. */
  private async sendModel(model: string): Promise<void> {
    const hadEffort = modelTakesEffort(this.model);
    await this.control({ subtype: "set_model", model }, this.limits.modelAckMs);
    this.model = model;
    this.pendingModel = undefined;
    if (!this.isLocal && !hadEffort && modelTakesEffort(model)) await this.applyEffort(this.effort);
  }

  private async applyEffort(level: string): Promise<void> {
    this.effort = level;
    this.pendingEffort = undefined;
    if (this.launch.claude?.local) {
      // No effort setting on a local model: the effort is the thinking budget.
      await this.control({ subtype: "set_max_thinking_tokens", max_thinking_tokens: localThinkingTokens(this.launch.claude.local, level) }, this.limits.modelAckMs);
      return;
    }
    if (!modelTakesEffort(this.model)) return; // remembered for when the model changes
    await this.control({ subtype: "apply_flag_settings", settings: { effortLevel: level } }, this.limits.modelAckMs);
  }

  /** Changes made while a Stop settled, and the permission-mode pick, apply before the next prompt. */
  private async applyPendingSettings(): Promise<void> {
    if (this.pendingModel) {
      const model = this.pendingModel;
      this.pendingModel = undefined;
      try {
        await this.sendModel(model);
      } catch (e) {
        // The pick was answered as taken when the Stop was settling, so the failure goes with this
        // line: the host moves the chat on when the model is one Claude Code no longer has.
        const modelError = (e as Error).message;
        this.ch.emit({ type: "notice", text: `Could not switch to model ${model}: ${modelError}`, modelError });
      }
    }
    if (this.pendingPermission) await this.applyPermissionMode();
    if (this.pendingEffort) {
      const level = this.pendingEffort;
      try {
        await this.applyEffort(level);
      } catch (e) {
        this.ch.emit({ type: "notice", text: `Could not change effort to ${level}: ${(e as Error).message}` });
      }
    }
  }

  uiResponse(resp: UiResponse): void {
    this.interactions.onResponse(resp);
  }
}

function obj(v: unknown): Json {
  return v && typeof v === "object" && !Array.isArray(v) ? (v as Json) : {};
}

function stripUndefined<T extends object>(o: T): Partial<T> {
  return Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined)) as Partial<T>;
}
