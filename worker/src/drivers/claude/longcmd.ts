// No shell command holds a chat up: one still running after ten seconds is moved to the background
// by Claude Code itself, for the chat's own agent and every sub-agent. The two shell time limits below do
// that: the default for a call that names no time, and the ceiling for one that does (a longer time
// asked for becomes the command's time in the background). Claude Code's own answer tells the agent
// that the command is still running, not to start it again, and that it is notified at the end; a
// notification also wakes an agent that has ended its turn.
//
// One agent is not woken: a sub-agent its parent waits for. Its commands are ended with its final
// answer, so ending the turn to wait would lose the result. `HelperWaits` closes that gap: it tells
// such a sub-agent that it may end its turn to wait, holds that end back until the command is over,
// and hands it the outcome to finish its work with. So it does when the command ended while the
// sub-agent was still writing its last words (worker/PROTOCOL-NOTES.md, "Long commands").

import type { Json } from "../../protocol/types.ts";

const FOREGROUND_MS = "10000";
/** Longer than any background command may run (two hours), so a sub-agent's wait is never cut short. */
const HOLD_TIMEOUT_S = 3 * 60 * 60;

/** Pinned in the launch's `--settings`, over any settings file's own. */
export const SHELL_TIME_ENV: Readonly<Record<string, string>> = {
  BASH_DEFAULT_TIMEOUT_MS: FOREGROUND_MS,
  BASH_MAX_TIMEOUT_MS: FOREGROUND_MS,
  // Claude Code ends a sub-agent, and its command, after ten minutes without a step: a held one takes none.
  CLAUDE_ASYNC_AGENT_STALL_TIMEOUT_MS: String(HOLD_TIMEOUT_S * 1000),
};

export const MOVED_COMMAND_HOOK_ID = "helm-moved-command";
export const HELPER_STOP_HOOK_ID = "helm-helper-stop";

/** The SubagentStop registration. */
export function helperStopHook(): Json {
  return { hookCallbackIds: [HELPER_STOP_HOOK_ID], timeout: HOLD_TIMEOUT_S };
}

export const WAIT_NOTE =
  "Helm: to wait for this command, end your turn. Here that is safe, whatever the text above says: the command is not terminated, you are held until it ends, then told how it went so you can finish your work and give your final response. Do not poll it or sleep until then. If you do not need it any more, stop it with TaskStop before your final response.";

export class HelperWaits {
  /** Sub-agent id → its moved commands (task ids) that have not ended. */
  private readonly moved = new Map<string, Set<string>>();
  /** Sub-agent id → how its moved commands ended, until a step of it has carried that. */
  private readonly unheard = new Map<string, string[]>();
  /** Sub-agents held at the end of their turn. */
  private readonly held = new Map<string, () => void>();
  /** The Agent call a sub-agent's records name → the sub-agent's id. */
  private readonly agents = new Map<string, string>();

  private readonly running: (taskId: string) => boolean;
  private readonly callOf: (toolUseId: string) => string | undefined;

  /** `running`: whether Claude Code lists this background task now. `callOf`: the Agent call of the sub-agent that made a tool call. */
  constructor(running: (taskId: string) => boolean, callOf: (toolUseId: string) => string | undefined) {
    this.running = running;
    this.callOf = callOf;
  }

  /** The PostToolUse answer for a shell call: the note, when its command was moved and ends with the sub-agent. */
  afterCall(input: Json): Json {
    const agent = String(input.agent_id ?? "");
    const result = (input.tool_response ?? {}) as Json;
    const task = String(result.backgroundTaskId ?? "");
    const asked = ((input.tool_input ?? {}) as Json).run_in_background === true;
    if (!agent || asked || result.backgroundEndsWithFinalResponse !== true || !this.running(task)) return {};
    this.moved.set(agent, (this.moved.get(agent) ?? new Set()).add(task));
    const call = this.callOf(String(input.tool_use_id ?? ""));
    if (call) this.agents.set(call, agent);
    return { hookSpecificOutput: { hookEventName: "PostToolUse", additionalContext: WAIT_NOTE } };
  }

  /** The SubagentStop answer: at once when nothing of the sub-agent's is running or unheard, else when a command has ended. */
  async beforeStop(agent: string): Promise<Json> {
    if (!this.unheard.has(agent)) {
      if (!this.moved.has(agent)) return {};
      await new Promise<void>((resolve) => this.held.set(agent, resolve));
    }
    const outcome = (this.unheard.get(agent) ?? []).join(" ");
    this.unheard.delete(agent);
    return { decision: "block", reason: `${outcome} Carry on with its result, then give your final response in full.` };
  }

  /** A command ended (or was stopped): lets go of the sub-agent that is held for it. */
  commandEnded(task: Json): void {
    const id = String(task.task_id ?? "");
    for (const [agent, ids] of this.moved) {
      if (!ids.delete(id)) continue;
      if (ids.size === 0) this.moved.delete(agent);
      const output = typeof task.output_file === "string" && task.output_file ? ` Its output is in ${task.output_file}.` : "";
      // Claude Code's summary of a stopped command is only its description.
      const how = task.status === "stopped" ? "The command you were waiting for was stopped before it finished" : String(task.summary || "The command you were waiting for has ended");
      this.unheard.set(agent, [...(this.unheard.get(agent) ?? []), `${how}.${output}`]);
      this.held.get(agent)?.();
      this.held.delete(agent);
    }
  }

  /** A tool of the sub-agent behind `call` returned: Claude Code tells it of what ended until now with that result. */
  stepTaken(call: string): void {
    const agent = this.agents.get(call);
    if (agent) this.unheard.delete(agent);
  }
}
