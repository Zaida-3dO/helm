// Secrets in what Claude Code's own tools print (a Read, a shell command, a Grep) are hidden
// before the model sees them, by the same shape rules as a server's output. The result keeps its
// structure, which the CLI requires of a replacement.

import { existsSync, readFileSync, statSync } from "node:fs";
import { resolve } from "node:path";
import { REDACTED, redactShapes } from "../../mcp/redact.ts";

type Json = Record<string, unknown>;

export const REDACT_OUTPUT_HOOK_ID = "helm-redact-output";
export const REDACT_OUTPUT_MATCHER = "Read|Bash|PowerShell|Grep";
const PRINTS = new Set(REDACT_OUTPUT_MATCHER.split("|"));
export const PLACEHOLDER_HOOK_ID = "helm-redacted-write";
export const PLACEHOLDER_MATCHER = "Write|Edit|MultiEdit|NotebookEdit";

export const HIDDEN_NOTE =
  `Helm hid what looks like a secret in this result (shown as ${REDACTED}); the file or command it came from is unchanged. ` +
  `Do not write ${REDACTED} back into a file. To use a hidden value in a command, let the shell read it itself instead of printing it.`;

/** Names and binary data: rewriting them would break the call or the picture. */
const AS_IS = new Set(["type", "filePath", "filenames", "base64", "data", "image", "images", "image_data", "persistedOutputPath", "backgroundTaskId"]);
/** The largest file looked into for a placeholder it already holds. */
const LOOK_BYTES = 4 * 1024 * 1024;

/**
 * A result as the chat's own card shows it. The CLI's stream carries what the tool returned, not
 * what the model was given, and a failed call reaches no hook that can replace it.
 */
export function hideInCard<T>(tool: string, result: T): T {
  return PRINTS.has(tool) ? (walk(result, 0, () => {}) as T) : result;
}

function walk(v: unknown, depth: number, hit: () => void): unknown {
  if (depth > 32) return v;
  if (typeof v === "string") {
    const out = redactShapes(v, { mixedOnly: true });
    if (out !== v) hit();
    return out;
  }
  if (Array.isArray(v)) return v.map((x) => walk(x, depth + 1, hit));
  if (!v || typeof v !== "object") return v;
  return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, AS_IS.has(k) ? x : walk(x, depth + 1, hit)]));
}

export class OutputRedactor {
  private hidden = false;
  /** Files whose write has been refused once. */
  private readonly warned = new Set<string>();

  /** The PostToolUse answer: the result with its secrets hidden, or nothing when it holds none. */
  afterCall(input: Json): Json {
    const result = input.tool_response;
    if (!result || (result as Json).isImage === true) return {};
    let found = false;
    const updated = walk(result, 0, () => (found = true));
    if (!found) return {};
    this.hidden = true;
    return { hookSpecificOutput: { hookEventName: "PostToolUse", updatedToolOutput: updated, additionalContext: HIDDEN_NOTE } };
  }

  /**
   * Why a write is held back: it puts the placeholder into a file that did not have it, after one
   * was shown. Once per file, so a write that means it goes through on the second try.
   */
  beforeWrite(input: Json, cwd: string | undefined): string | undefined {
    if (!this.hidden) return;
    const call = (input.tool_input ?? {}) as Json;
    const edits = Array.isArray(call.edits) ? (call.edits as Json[]).map((e) => e.new_string) : [];
    if (![call.content, call.new_string, call.new_source, ...edits].some((t) => typeof t === "string" && t.includes(REDACTED))) return;
    const named = String(call.file_path ?? call.notebook_path ?? "");
    const path = resolve(cwd ?? ".", named);
    if (this.warned.has(path)) return;
    try {
      if (existsSync(path) && statSync(path).size <= LOOK_BYTES && readFileSync(path, "utf8").includes(REDACTED)) return;
    } catch {
      // A file that cannot be read is treated as one without it.
    }
    this.warned.add(path);
    return `This would write ${REDACTED} into ${named}. Helm put that placeholder where it hid a secret, so writing it would destroy the real value. Edit only the other lines. If you do mean the word itself, make the same call again.`;
  }
}
