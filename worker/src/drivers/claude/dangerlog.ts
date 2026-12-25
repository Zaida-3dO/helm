// A trail for a process that ended without warning. A shell command that could take down Helm or
// every chat's worker leaves one line in the worker's log. It never blocks: refusing a kill by
// name is the long-command rule's job (longcmd.ts).

import type { Json } from "../../protocol/types.ts";

const DANGER_COMMANDS: [RegExp, string][] = [
  // The /IM flag in any of its spellings (`/IM`, `//IM`, `-im`) and at any position, as in
  // `taskkill /F /IM node.exe`.
  [/\btaskkill\b[^&|;]*?(?:\/{1,2}|-)?im\b/i, "taskkill /IM"],
  [/\bstop-process\s+-name\b/i, "Stop-Process -Name"],
  [/\bpkill\b/i, "pkill"],
  [/\bhelm\.exe\b/i, "helm.exe"],
  [/\bnode\.exe\b/i, "node.exe"],
];

/**
 * The line for one shell call, or undefined when its command names nothing dangerous. Only the
 * matched names are in it, never the command: a command can hold a secret.
 */
export function dangerLine(chatId: string, tool: string, input: Json, now = new Date()): string | undefined {
  const command = typeof input.command === "string" ? input.command : "";
  const names = DANGER_COMMANDS.filter(([re]) => re.test(command)).map(([, name]) => name);
  if (names.length === 0) return undefined;
  return `danger log: chat ${chatId}'s ${tool} command names ${names.join(", ")} at ${now.toISOString()}; logged only, never blocked here`;
}
