// The Stop hook of a chat that owes the report of its project's startup instructions. The host sets
// HELM_STARTUP_GATE=1 on such a launch; the hook then asks it whether the turn may end. The
// question is soft: one the host cannot answer in time, or any other failure, lets the turn end.

import type { RequestChannel } from "../../hosttools/channel.ts";
import type { Json } from "../../protocol/types.ts";

export const STARTUP_STOP_HOOK_ID = "helm-startup-stop";
export const STARTUP_ENV = "HELM_STARTUP_GATE";
export const STARTUP_TURN_END_OPERATION = "app_startup_turn_end";
const ANSWER_TIMEOUT_MS = 5_000;

/** The launch asks the host whether the turn may end before the project's startup is reported. */
export function startupWanted(env: Record<string, string | undefined>): boolean {
  return env[STARTUP_ENV] === "1";
}

/** The Stop registration. */
export function stopHook(): Json {
  return { hookCallbackIds: [STARTUP_STOP_HOOK_ID] };
}

/**
 * The hook's answer: `{}` lets the turn end. A stop that is already the continuation of a block
 * (`stop_hook_active`) is never blocked again.
 */
export async function decideStop(channel: Pick<RequestChannel, "call">, input: Json): Promise<Json> {
  if (input.stop_hook_active === true) return {};
  try {
    const r = await channel.call(STARTUP_TURN_END_OPERATION, {}, { limitBytes: 32 * 1024, timeoutMs: ANSWER_TIMEOUT_MS, mutating: false, caller: { child: false } });
    const res = (r.ok ? r.result : undefined) as Json | undefined;
    if (res?.block === true && typeof res.reason === "string" && res.reason) return { decision: "block", reason: res.reason };
  } catch {
    // Soft: an unanswered question lets the turn end.
  }
  return {};
}
