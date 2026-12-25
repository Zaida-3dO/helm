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
// and hands it the outcome to finish its work with (worker/PROTOCOL-NOTES.md, "Long commands").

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
  /** Sub-agents held at the end of their turn. */
  private readonly held = new Map<string, (outcome: string) => void>();

  private readonly running: (taskId: string) => boolean;

  /** `running`: whether Claude Code lists this background task now. */
  constructor(running: (taskId: string) => boolean) {
    this.running = running;
  }

  /** The PostToolUse answer for a shell call: the note, when its command was moved and ends with the sub-agent. */
  afterCall(input: Json): Json {
    const agent = String(input.agent_id ?? "");
    const result = (input.tool_response ?? {}) as Json;
    const task = String(result.backgroundTaskId ?? "");
    const asked = ((input.tool_input ?? {}) as Json).run_in_background === true;
    if (!agent || asked || result.backgroundEndsWithFinalResponse !== true || !this.running(task)) return {};
    this.moved.set(agent, (this.moved.get(agent) ?? new Set()).add(task));
    return { hookSpecificOutput: { hookEventName: "PostToolUse", additionalContext: WAIT_NOTE } };
  }

  /** The SubagentStop answer: at once when nothing of the sub-agent's is running, else when a command has ended. */
  async beforeStop(agent: string): Promise<Json> {
    if (!this.moved.has(agent)) return {};
    const outcome = await new Promise<string>((resolve) => this.held.set(agent, resolve));
    return { decision: "block", reason: `${outcome} Carry on with its result, then give your final response.` };
  }

  /** A command ended (or was stopped): lets go of the sub-agent that is held for it. */
  commandEnded(task: Json): void {
    const id = String(task.task_id ?? "");
    for (const [agent, ids] of this.moved) {
      if (!ids.delete(id)) continue;
      if (ids.size === 0) this.moved.delete(agent);
      const release = this.held.get(agent);
      this.held.delete(agent);
      const output = typeof task.output_file === "string" && task.output_file ? ` Its output is in ${task.output_file}.` : "";
      // Claude Code's summary of a stopped command is only its description.
      const how = task.status === "stopped" ? "The command you were waiting for was stopped before it finished" : String(task.summary || "The command you were waiting for has ended");
      release?.(`${how}.${output}`);
    }
  }
}
