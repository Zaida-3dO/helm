// The end-of-turn check of a chat whose job declares one: the host carries the command in the
// launch's environment (HELM_END_CHECK), and this hook runs it at the end of every turn. The
// point is to prove a job finished. A check that fails sends the turn back once, with the
// check's own output and a correction for the one way a local model fails to run a step (the
// call written as message text instead of a tool call). A stop that already follows a block is
// never blocked again: the second failure ends the turn with a notice saying the job is not
// proven, so a job that cannot pass its check is flagged, not looped on.

import { spawn } from "node:child_process";

import type { Json } from "../../protocol/types.ts";

export const END_CHECK_ENV = "HELM_END_CHECK";
export const END_CHECK_HOOK_ID = "helm-end-check";
// Kept under a minute: a Stop hook that outlives the CLI's own hook window is read as a pass.
const CHECK_TIMEOUT_MS = 55_000;
const TAIL_CHARS = 8_192;

/** The launch carries a check command for this chat's job. */
export function checkWanted(env: Record<string, string | undefined>): boolean {
  return (env[END_CHECK_ENV] ?? "").trim() !== "";
}

/** The Stop registration. */
export function endCheckHook(): Json {
  return { hookCallbackIds: [END_CHECK_HOOK_ID] };
}

/** Run the check once: whether it passed, and the tail of what it printed. */
function run(command: string, cwd: string): Promise<{ ok: boolean; tail: string }> {
  return new Promise((resolve) => {
    const child = spawn(command, {
      shell: true,
      cwd,
      timeout: CHECK_TIMEOUT_MS,
      windowsHide: true,
    });
    let out = "";
    child.stdout?.on("data", (d: Buffer) => {
      out += d.toString();
    });
    child.stderr?.on("data", (d: Buffer) => {
      out += d.toString();
    });
    child.on("error", () => resolve({ ok: false, tail: "the check command could not start" }));
    child.on("close", (code) => {
      const tail = out.length > TAIL_CHARS ? out.slice(out.length - TAIL_CHARS) : out;
      resolve({ ok: code === 0, tail: tail.trim() });
    });
  });
}

/**
 * The hook's answer: `{}` lets the turn end. A failing check blocks the stop once, with the
 * check's output and the correction; a stop that already follows a block (`stop_hook_active`)
 * ends the turn with a notice instead, so the cap holds. The command's output is all this ever
 * carries — never the environment.
 */
export async function decideEndCheck(
  input: Json,
  command: string,
  cwd: string,
  emit: (text: string) => void,
): Promise<Json> {
  const { ok, tail } = await run(command, cwd);
  if (ok) return {};
  const detail = tail === "" ? "(no output)" : tail;
  if (input.stop_hook_active === true) {
    emit(`The job's end-of-turn check failed twice; the job is not proven: ${detail}`);
    return {};
  }
  return {
    decision: "block",
    reason:
      `The job's own check failed at the end of the turn: ${detail}. ` +
      "If your last message contained a tool call as text, the harness never ran it: " +
      "make the call again as a real tool call, then run the check yourself and report its output.",
  };
}