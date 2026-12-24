// The orchestrator workflow's dispatch, message and edit gates, asked of the host before an agent
// spawn, a message to an agent or a main-thread file edit.
//
// The hooks are registered only when the launch carries HELM_WORKFLOW_GATES=1, which the host sets
// for a chat whose Orchestrator may be on; every other chat launches exactly as before. The Stop
// hook alone is also registered for HELM_STARTUP_GATE=1, which the host sets while a chat owes the
// report of its project's startup instructions. The host
// decides from its own records and answers allow wherever no workflow task is active. These gates
// are soft: a call the host cannot answer in time, or any other failure, is let through.

import type { RequestChannel } from "../../hosttools/channel.ts";
import type { Json } from "../../protocol/types.ts";

export const WORKFLOW_GATE_HOOK_ID = "helm-workflow-gates";
export const WORKFLOW_STOP_HOOK_ID = "helm-workflow-stop";
export const GATES_ENV = "HELM_WORKFLOW_GATES";
export const GATE_OPERATION = "app_workflow_gate";
export const TURN_END_OPERATION = "app_workflow_turn_end";
// A chat told its project's startup instructions: the host sets this until the chat reports them done.
export const STARTUP_ENV = "HELM_STARTUP_GATE";
export const STARTUP_TURN_END_OPERATION = "app_startup_turn_end";
export const SPAWN_TOOLS = ["Agent", "Task"];
export const MESSAGE_TOOLS = ["SendMessage"];
export const EDIT_TOOLS = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
export const GATE_TIMEOUT_MS = 5_000;

export function gatesWanted(env: Record<string, string | undefined>): boolean {
  return env[GATES_ENV] === "1";
}

/** The launch asks the host whether the turn may end before the project's startup is reported. */
export function startupWanted(env: Record<string, string | undefined>): boolean {
  return env[STARTUP_ENV] === "1";
}

/** The PreToolUse registration for the gated tools. */
export function gateHook(): Json {
  return { matcher: [...SPAWN_TOOLS, ...MESSAGE_TOOLS, ...EDIT_TOOLS].join("|"), hookCallbackIds: [WORKFLOW_GATE_HOOK_ID] };
}

/** The Stop registration: asked when the orchestrator's turn is about to end. */
export function stopHook(): Json {
  return { hookCallbackIds: [WORKFLOW_STOP_HOOK_ID] };
}

function obj(v: unknown): Json {
  return v && typeof v === "object" && !Array.isArray(v) ? (v as Json) : {};
}

/** Only what the host decides on: never a prompt or a file's content. */
function slim(tool: string, input: Json): Json {
  const keep = SPAWN_TOOLS.includes(tool)
    ? ["subagent_type", "isolation", "run_in_background"]
    : MESSAGE_TOOLS.includes(tool)
      ? ["to"]
      : ["file_path", "notebook_path"];
  const out: Json = {};
  for (const k of keep) if (input[k] !== undefined) out[k] = input[k];
  return out;
}

/** The hook's answer for one PreToolUse input: `{}` lets the call through. */
export async function decideGate(channel: Pick<RequestChannel, "call">, input: Json, child: boolean): Promise<Json> {
  const tool = String(input.tool_name ?? "");
  const asksHost = SPAWN_TOOLS.includes(tool) || MESSAGE_TOOLS.includes(tool);
  if (!asksHost && !(EDIT_TOOLS.includes(tool) && !child)) return {};
  const args: Json = { tool, input: slim(tool, obj(input.tool_input)), child };
  if (typeof input.cwd === "string" && input.cwd) args.cwd = input.cwd;
  try {
    const r = await channel.call(GATE_OPERATION, args, { limitBytes: 32 * 1024, timeoutMs: GATE_TIMEOUT_MS, mutating: false, caller: { child: false } });
    const res = r.ok ? obj(r.result) : {};
    if (res.allow === false && typeof res.reason === "string" && res.reason) {
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: res.reason } };
    }
  } catch {
    // Soft: an unanswered gate lets the call through.
  }
  return {};
}

/**
 * The Stop hook's answer. The host says whether the turn would end with approved changes nobody
 * handed off, and blocks the stop once per set of tips with the words to tell the agent. A stop
 * that is already the continuation of a block (`stop_hook_active`) is never blocked again, and an
 * unanswered question lets the turn end: the host's Needs you row is the fallback.
 *
 * `asks` names what the launch switched on. The startup question comes first, then the workflow's;
 * the first block wins, and a question that fails or times out is skipped, not the ones after it.
 */
export async function decideStop(
  channel: Pick<RequestChannel, "call">,
  input: Json,
  asks: { startup?: boolean; workflow?: boolean } = { workflow: true },
): Promise<Json> {
  if (input.stop_hook_active === true) return {};
  const operations = [...(asks.startup ? [STARTUP_TURN_END_OPERATION] : []), ...(asks.workflow ? [TURN_END_OPERATION] : [])];
  for (const operation of operations) {
    try {
      const r = await channel.call(operation, {}, { limitBytes: 32 * 1024, timeoutMs: GATE_TIMEOUT_MS, mutating: false, caller: { child: false } });
      const res = r.ok ? obj(r.result) : {};
      if (res.block === true && typeof res.reason === "string" && res.reason) return { decision: "block", reason: res.reason };
    } catch {
      // Soft: an unanswered question lets the turn end.
    }
  }
  return {};
}

// A chat whose local model cannot view pictures: a Read of a picture file would put an image in the
// next request, which the model's server refuses, and Claude Code retries that request again and
// again. The hook is registered only for such a chat, and the worker decides alone: no host call.

export const IMAGE_READ_HOOK_ID = "helm-image-read";
/** The picture files Claude Code's Read hands to the model as an image. */
export const IMAGE_EXTENSIONS = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

/** The PreToolUse registration for Read. */
export function imageReadHook(): Json {
  return { matcher: "Read", hookCallbackIds: [IMAGE_READ_HOOK_ID] };
}

/** The refusal for a Read of a picture file, naming the file; null lets any other Read through. */
export function imageReadRefusal(input: Json): string | null {
  const file = typeof input.file_path === "string" ? input.file_path.trim() : "";
  if (!file || !IMAGE_EXTENSIONS.some((e) => file.toLowerCase().endsWith(e))) return null;
  return `${file} is a picture, and the model this chat runs on cannot view pictures: reading it would put an image in a request its server refuses. Work from the file's path and name instead, or ask the person what it shows.`;
}
