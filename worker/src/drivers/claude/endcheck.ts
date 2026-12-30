// The end-of-turn check of a chat whose job declares one: at every turn end this hook asks the host
// for the chat's command (so a changed or cleared one counts at once) and runs it. The point is to
// prove a job finished. A check that fails sends the turn back once, with the check's own output and
// a correction for the one way a local model fails to run a step (the call written as message text
// instead of a tool call). A stop that already follows a block is never blocked again: the second
// failure ends the turn with a notice saying the job is not proven, so a job that cannot pass its
// check is flagged, not looped on.

import { spawn } from "node:child_process";

import type { RequestChannel } from "../../hosttools/channel.ts";
import { treeKill } from "../../process/kill.ts";
import type { Json } from "../../protocol/types.ts";
import { buildClaudeEnv } from "./env.ts";

export const END_CHECK_HOOK_ID = "helm-end-check";
export const END_CHECK_OPERATION = "app_end_check_command";
const ANSWER_TIMEOUT_MS = 5_000;
// Kept under a minute: a Stop hook that outlives the CLI's own hook window is read as a pass.
export const CHECK_TIMEOUT_MS = 55_000;
// A program the check left behind (a build server) keeps the output open after the command ends.
const LINGER_MS = 1_000;
const TAIL_CHARS = 8_192;

/** The Stop registration. */
export function endCheckHook(): Json {
  return { hookCallbackIds: [END_CHECK_HOOK_ID] };
}

/**
 * The command the chat's job is checked with now; empty when none. A question the host cannot
 * answer lets the turn end, with a notice, so that a check never goes missing unseen.
 */
export async function askEndCheck(channel: Pick<RequestChannel, "call">, emit: (text: string) => void): Promise<string> {
  try {
    const r = await channel.call(END_CHECK_OPERATION, {}, { limitBytes: 32 * 1024, timeoutMs: ANSWER_TIMEOUT_MS, mutating: false, caller: { child: false } });
    if (r.ok) {
      const command = (r.result as Json | undefined)?.command;
      return typeof command === "string" ? command.trim() : "";
    }
  } catch {
    // Said below.
  }
  emit("Helm could not read this chat's end-of-turn check, so none ran at this turn end.");
  return "";
}

/** Ends the check that runs now, and lets its turn end. */
export type EndCheckStop = () => void;

/**
 * Run the check once: whether it passed, and the tail of what it printed. At the limit, or when
 * the turn is stopped, everything the command started is ended and the answer goes out at once: a
 * program left behind would keep the output open, and the turn with it.
 */
function run(command: string, cwd: string, limitMs: number, running?: (stop: EndCheckStop) => void): Promise<{ ok: boolean; tail: string }> {
  return new Promise((resolve) => {
    const child = spawn(command, {
      shell: true,
      cwd,
      env: buildClaudeEnv(process.env, {}),
      // A group of its own on POSIX, so the whole group can be ended.
      detached: process.platform !== "win32",
      windowsHide: true,
    });
    let out = "";
    let over = false;
    let linger: NodeJS.Timeout | undefined;
    const end = (ok: boolean, tail: string) => {
      if (over) return;
      over = true;
      clearTimeout(timer);
      clearTimeout(linger);
      resolve({ ok, tail });
    };
    const kill = () => {
      treeKill(child.pid);
      child.stdout?.destroy();
      child.stderr?.destroy();
    };
    const keep = (d: Buffer) => {
      out = (out + d.toString()).slice(-TAIL_CHARS);
    };
    const timer = setTimeout(() => {
      const said = out.trim();
      end(false, `it took longer than ${Math.round(limitMs / 1000)} seconds and was stopped${said === "" ? "" : `, after printing: ${said}`}`);
      kill();
    }, limitMs);
    child.stdout?.on("data", keep);
    child.stderr?.on("data", keep);
    child.on("error", () => end(false, "the check command could not start"));
    child.on("close", (code) => end(code === 0, out.trim()));
    child.on("exit", (code) => {
      linger = setTimeout(() => {
        end(code === 0, out.trim());
        child.stdout?.destroy();
        child.stderr?.destroy();
      }, LINGER_MS);
    });
    running?.(() => {
      if (over) return;
      end(true, "");
      kill();
    });
  });
}

/**
 * The hook's answer: `{}` lets the turn end. A failing check blocks the stop once, with the
 * check's output and the correction; a stop that already follows this check's block
 * ends the turn with a notice instead, so the cap holds. The command's output is all this ever
 * carries — never the environment.
 */
export async function decideEndCheck(
  input: Json,
  command: string,
  cwd: string,
  emit: (text: string) => void,
  { limitMs = CHECK_TIMEOUT_MS, running, blocked = true }: { limitMs?: number; running?: (stop: EndCheckStop) => void; blocked?: boolean } = {},
): Promise<Json> {
  const { ok, tail } = await run(command, cwd, limitMs, running);
  if (ok) return {};
  const detail = tail === "" ? "(no output)" : tail;
  // `stop_hook_active` follows any hook's block: `blocked` says whether this check's was one.
  if (input.stop_hook_active === true && blocked) {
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
