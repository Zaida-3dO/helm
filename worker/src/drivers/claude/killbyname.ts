// Refuses, every time, a shell command that ends Node or Claude Code by name (`taskkill /IM
// node.exe`, `Stop-Process -Name node`, `pkill node`): every chat's worker is a node.exe and every
// chat's agent a claude.exe, so such a command ends all of them, not only the process the agent
// meant. It covers every Bash and PowerShell call, a sub-agent's too.
//
// The parse is deliberately forgiving: a command it cannot follow is let through.

/** The tools the hook is registered for: every shell that can end processes by name. */
export const SHELL_TOOLS_MATCHER = "Bash|PowerShell";

const MAX_DEPTH = 16;

const KILL_TEXT =
  "Helm: this command ends processes by name (REASON). Every Helm chat on this computer runs its own node.exe worker and claude.exe agent, so it would end the other chats' work too, not only yours. End only the process you started, by its process ID: note the PID when you start it (or find it with netstat -ano, tasklist or Get-Process), then run taskkill /PID <pid> /F or Stop-Process -Id <pid>.";

// ---- tokenising -------------------------------------------------------------------------

interface Word {
  text: string;
  /** Command substitutions found inside the word ($(...) or backticks), parsed separately. */
  subs: string[];
}

type Tok = { kind: "word"; word: Word } | { kind: "op"; op: string };

class ParseError extends Error {}

/** Splits a command line into words and operators, following quotes, escapes and substitutions. */
function tokenize(src: string): Tok[] {
  const toks: Tok[] = [];
  let i = 0;
  let cur: Word | undefined;
  const pendingHeredocs: { delim: string; strip: boolean }[] = [];
  const push = () => {
    if (cur) toks.push({ kind: "word", word: cur });
    cur = undefined;
  };
  const word = () => (cur ??= { text: "", subs: [] });

  const readSubst = (open: string, close: string): string => {
    // i points just after the opening; returns the inner text with nesting handled.
    let depth = 1;
    const start = i;
    while (i < src.length) {
      const c = src[i];
      if (c === "\\") {
        i += 2;
        continue;
      }
      if (c === "'" && open === "(") {
        const end = src.indexOf("'", i + 1);
        if (end === -1) throw new ParseError("unterminated quote");
        i = end + 1;
        continue;
      }
      if (open === "(" && c === "(") depth++;
      else if (c === close) {
        depth--;
        if (depth === 0) {
          const inner = src.slice(start, i);
          i++;
          return inner;
        }
      }
      i++;
    }
    throw new ParseError("unterminated substitution");
  };

  while (i < src.length) {
    const c = src[i];
    if (c === "\n") {
      push();
      toks.push({ kind: "op", op: ";" });
      i++;
      // Heredoc bodies follow the line that opened them: skip to each delimiter line.
      for (const h of pendingHeredocs.splice(0)) {
        for (;;) {
          const nl = src.indexOf("\n", i);
          const line = src.slice(i, nl === -1 ? src.length : nl);
          i = nl === -1 ? src.length : nl + 1;
          if ((h.strip ? line.replace(/^\t+/, "") : line).trim() === h.delim) break;
          if (nl === -1) break;
        }
      }
      continue;
    }
    if (c === " " || c === "\t" || c === "\r") {
      push();
      i++;
      continue;
    }
    if (c === "#" && !cur) {
      while (i < src.length && src[i] !== "\n") i++;
      continue;
    }
    if (c === "\\") {
      if (i + 1 < src.length && src[i + 1] !== "\n") word().text += src[i + 1];
      i += 2;
      continue;
    }
    if (c === "'") {
      const end = src.indexOf("'", i + 1);
      if (end === -1) throw new ParseError("unterminated quote");
      word().text += src.slice(i + 1, end);
      i = end + 1;
      continue;
    }
    if (c === '"') {
      const w = word();
      i++;
      for (;;) {
        if (i >= src.length) throw new ParseError("unterminated quote");
        const d = src[i];
        if (d === '"') {
          i++;
          break;
        }
        if (d === "\\" && i + 1 < src.length) {
          // Inside double quotes a backslash only escapes $ ` " \ and a newline.
          const n = src[i + 1];
          w.text += '$`"\\\n'.includes(n) ? n : d + n;
          i += 2;
          continue;
        }
        if (d === "$" && src[i + 1] === "(") {
          i += 2;
          w.subs.push(readSubst("(", ")"));
          continue;
        }
        if (d === "`") {
          i++;
          w.subs.push(readSubst("`", "`"));
          continue;
        }
        w.text += d;
        i++;
      }
      continue;
    }
    if (c === "$" && src[i + 1] === "(") {
      i += 2;
      word().subs.push(readSubst("(", ")"));
      continue;
    }
    if (c === "`") {
      i++;
      word().subs.push(readSubst("`", "`"));
      continue;
    }
    if (c === "<" && src[i + 1] === "<" && src[i + 2] !== "<") {
      push();
      i += 2;
      const strip = src[i] === "-";
      if (strip) i++;
      while (src[i] === " ") i++;
      const m = /^\\?(['"]?)([A-Za-z0-9_\-.]+)\1/.exec(src.slice(i));
      if (m) {
        pendingHeredocs.push({ delim: m[2], strip });
        i += m[0].length;
      }
      continue;
    }
    const two = src.slice(i, i + 2);
    if (two === "&&" || two === "||" || two === ";;") {
      push();
      toks.push({ kind: "op", op: two });
      i += 2;
      continue;
    }
    if (c === "&" && (src[i + 1] === ">" || src[i - 1] === ">")) {
      // &> and >& are redirections, not backgrounding.
      word().text += c;
      i++;
      continue;
    }
    if (c === ";" || c === "|" || c === "&" || c === "(" || c === ")" || c === "{" || c === "}") {
      if ((c === "{" || c === "}") && cur) {
        word().text += c;
        i++;
        continue;
      }
      push();
      toks.push({ kind: "op", op: c });
      i++;
      continue;
    }
    word().text += c;
    i++;
  }
  push();
  return toks;
}

interface SimpleCommand {
  words: string[];
  /** Its output is piped into the next command. */
  piped: boolean;
}

function splitCommands(toks: Tok[], subs: string[]): SimpleCommand[] {
  const out: SimpleCommand[] = [];
  let words: string[] = [];
  const end = (piped: boolean) => {
    if (words.length) out.push({ words, piped });
    words = [];
  };
  for (const t of toks) {
    if (t.kind === "word") {
      words.push(t.word.text);
      subs.push(...t.word.subs);
    } else end(t.op === "|");
  }
  end(false);
  return out;
}

// ---- ending shared processes by name ----------------------------------------------------

/** Processes every chat shares: a kill by one of these names ends every chat's worker or agent. */
const SHARED_NAMES = new Set(["node", "claude"]);

/** The shared name a process-name argument picks out (`node.exe`, `"node*"`, `Claude`), if any. */
function sharedName(w: string | undefined): string | undefined {
  if (!w) return undefined;
  const name = w
    .replace(/^["']|["']$/g, "")
    .toLowerCase()
    .replace(/\*$/, "")
    .replace(/\.exe$/, "");
  return SHARED_NAMES.has(name) ? name : undefined;
}

function killHit(name: string, how: string): string {
  return `ends every ${name} process by name (${how})`;
}

/** `taskkill /IM node.exe`, `Stop-Process -Name node`, `pkill node`, `killall node.exe`, `wmic
 *  process where name="node.exe" delete`, in any of their usual spellings. */
function killByName(cmd: string, args: string[]): string | undefined {
  if (cmd === "taskkill") {
    // Flags are case-free and may start with /, // (Git Bash) or -.
    const flags = args.map((a) => a.replace(/^(\/\/|\/|-)/, "").toLowerCase());
    for (let k = 0; k < args.length; k++) {
      if (flags[k] === "im") {
        const name = sharedName(args[k + 1]);
        if (name) return killHit(name, "taskkill /IM");
      }
      if (flags[k] === "fi") {
        const m = /imagename\s+eq\s+(\S+)/i.exec(args[k + 1] ?? "");
        const name = sharedName(m?.[1]);
        if (name) return killHit(name, "taskkill /FI");
      }
    }
    return undefined;
  }
  if (cmd === "stop-process" || cmd === "spps" || cmd === "kill") {
    for (let k = 0; k < args.length; k++) {
      if (/^-(name|processname)$/i.test(args[k])) {
        const names = (args[k + 1] ?? "").split(",");
        const name = names.map(sharedName).find(Boolean);
        if (name) return killHit(name, `${cmd} -Name`);
      }
    }
    return undefined;
  }
  if (cmd === "pkill" || cmd === "killall") {
    const name = args.filter((a) => !a.startsWith("-")).map(sharedName).find(Boolean);
    return name ? killHit(name, cmd) : undefined;
  }
  if (cmd === "wmic" && args.some((a) => /^(delete|terminate)$/i.test(a))) {
    const m = args.map((a) => /name\s*=\s*['"]?([^'"\s]+)/i.exec(a)).find(Boolean);
    const name = sharedName(m?.[1]);
    return name ? killHit(name, "wmic ... delete") : undefined;
  }
  return undefined;
}

/** `Get-Process node | Stop-Process`: a process list by a shared name piped into a kill. */
function pipedKill(from: SimpleCommand, into: SimpleCommand | undefined): string | undefined {
  if (!from.piped || !into) return undefined;
  const cmd = baseName(from.words[0] ?? "");
  if (cmd !== "get-process" && cmd !== "gps" && cmd !== "ps") return undefined;
  const target = baseName(into.words[0] ?? "");
  if (target !== "stop-process" && target !== "spps" && target !== "kill") return undefined;
  // The kill takes its processes from the pipe, not from an id of its own.
  if (into.words.slice(1).some((a) => !a.startsWith("-"))) return undefined;
  // `Get-Process node`, `Get-Process -Name node,claude`: every name it lists.
  const names = from.words.slice(1).filter((a) => !a.startsWith("-")).flatMap((a) => a.split(","));
  const name = names.map(sharedName).find(Boolean);
  return name ? killHit(name, `${cmd} | ${target}`) : undefined;
}

// ---- finding the command that runs ------------------------------------------------------

const WRAPPERS = new Set(["sudo", "env", "time", "command", "exec", "nice", "call", "&", "."]);
/** Shell keywords that may precede a command in the same simple command (`do pkill node`). */
const KEYWORDS = new Set(["do", "then", "else", "elif", "if", "while", "until", "!", "time"]);
/** Flags that take a separate value, per wrapper, so the value is not mistaken for the command. */
const VALUE_FLAGS: Record<string, Set<string>> = {
  sudo: new Set(["-u", "-g", "-h", "-p", "-C"]),
  timeout: new Set(["-s", "--signal", "-k", "--kill-after"]),
  nice: new Set(["-n"]),
};
const SHELLS_WITH_C = new Set(["bash", "sh", "zsh", "dash", "cmd", "powershell", "pwsh"]);

/** The command name without path, extension or case: `C:\x\taskkill.exe` → `taskkill`. */
export function baseName(w: string): string {
  const last = w.split(/[\\/]/).pop() ?? w;
  return last.replace(/\.(exe|cmd|bat|ps1|sh)$/i, "").toLowerCase();
}

/** The index of the first word at or after `i` that is not a flag of `wrapper`. */
function skipFlags(wrapper: string, words: string[], i: number): number {
  while (i < words.length && words[i].startsWith("-")) i += VALUE_FLAGS[wrapper]?.has(words[i]) ? 2 : 1;
  return i;
}

/** `words` from its command-position word on: assignments, keywords and wrappers skipped. */
export function commandWords(words: string[]): string[] {
  let i = 0;
  while (i < words.length) {
    const wrapper = baseName(words[i]);
    if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(words[i]) || KEYWORDS.has(words[i])) i++;
    else if (WRAPPERS.has(wrapper)) i = skipFlags(wrapper, words, i + 1);
    else if (wrapper === "timeout") i = skipFlags("timeout", words, i + 1) + 1;
    else break;
  }
  return words.slice(i);
}

/** The command string a shell is given (`bash -c '…'`, `cmd /c …`), if `words` starts one. */
function shellString(words: string[]): string | undefined {
  const shell = baseName(words[0]);
  if (!SHELLS_WITH_C.has(shell)) return undefined;
  const args = words.slice(1);
  // `-lc`, `-ic`: bash takes its flags together. PowerShell does not, and its `-Exec` ends in c too.
  const flag = /^(cmd|powershell|pwsh)$/.test(shell) ? /^(-c|\/c|\/k|-c?ommand)$/i : /^-[a-z]*c$/i;
  const k = args.findIndex((a) => flag.test(a));
  return k !== -1 && args[k + 1] !== undefined ? args.slice(k + 1).join(" ") : undefined;
}

/** Every simple command of a line, in order, then those of its substitutions; nested shells opened.
 *  `pipedInto`: it reads from a pipe. Throws on a line it cannot follow. */
export function commandsIn(line: string, depth = 0): { words: string[]; pipedInto: boolean }[] {
  if (depth > MAX_DEPTH) throw new ParseError("nested too deeply");
  const subs: string[] = [];
  const out: { words: string[]; pipedInto: boolean }[] = [];
  let pipedInto = false;
  for (const c of splitCommands(tokenize(line), subs)) {
    const words = commandWords(c.words);
    const inner = words.length ? shellString(words) : undefined;
    if (inner !== undefined) out.push(...commandsIn(inner, depth + 1));
    else out.push({ words: c.words, pipedInto });
    pipedInto = c.piped;
  }
  for (const s of subs) out.push(...commandsIn(s, depth + 1));
  return out;
}

/** The words of one command from the one that runs: wrappers skipped, unless that would turn a
 *  lookup (`command -v env`) or a sourced file (`. "$HOME/.cargo/env"`) into the command itself.
 *  A command that is nothing but wrappers (a bare `env`) keeps its words. */
function ruleWords(words: string[]): string[] {
  const run = commandWords(words);
  if (!run.length) return words;
  const skipped = words.slice(0, words.length - run.length);
  if (skipped.at(-1) === ".") return [".", ...run];
  const lookup = skipped.some((w, i) => w === "command" && /^-[a-z]*v/i.test(skipped[i + 1] ?? ""));
  return lookup ? words : run;
}

/** PowerShell as the POSIX-minded parser can read it: the backslash is a path separator, and its
 *  here-strings, block comments and backtick escapes are taken out so no text in them reads as a
 *  command. */
function fromPowerShell(command: string): string {
  return command
    .replace(/@(['"])\r?\n[\s\S]*?\r?\n\1@/g, "''")
    .replace(/<#[\s\S]*?#>/g, " ")
    .replace(/`\r?\n/g, " ")
    .replace(/`./g, "_")
    .replaceAll("\\", "/");
}

/** Every command a shell line runs, as words, for the host's rules to match. A line that cannot be
 *  followed gives none, so no rule fires on a guess. */
export function callWords(command: string, powershell: boolean): string[][] {
  try {
    return commandsIn(powershell ? fromPowerShell(command) : command).map((c) => ruleWords(c.words));
  } catch {
    return [];
  }
}

function killInWords(words: string[], depth: number): string | undefined {
  const [first, ...args] = commandWords(words);
  if (first === undefined) return undefined;
  // A shell given a command string: look at what it runs.
  const inner = shellString([first, ...args]);
  if (inner !== undefined) return killInLine(inner, depth + 1);
  return killByName(baseName(first), args);
}

function killInLine(line: string, depth: number): string | undefined {
  if (depth > MAX_DEPTH) throw new ParseError("nested too deeply");
  const subs: string[] = [];
  const commands = splitCommands(tokenize(line), subs);
  for (let k = 0; k < commands.length; k++) {
    const hit = pipedKill(commands[k], commands[k + 1]) ?? killInWords(commands[k].words, depth);
    if (hit) return hit;
  }
  for (const s of subs) {
    const hit = killInLine(s, depth + 1);
    if (hit) return hit;
  }
  return undefined;
}

/** The refusal for a shell call that ends shared processes by name; undefined lets the call through. */
export function killRefusal(input: { command?: unknown }): string | undefined {
  if (typeof input.command !== "string") return undefined;
  let hit: string | undefined;
  try {
    hit = killInLine(input.command, 0);
  } catch {
    return undefined; // a parse failure never blocks a tool
  }
  return hit && KILL_TEXT.replace("REASON", hit);
}
