// Keeps git worktrees in one place, `<root>/<repository>/<name>`. The host names the root in
// HELM_WORKTREE_ROOT; a Bash call that would add a worktree anywhere else is refused, with the same
// command and the right path in the answer. A command that cannot be followed is let through, and so
// is a path only the shell can work out: Helm lists worktrees that ended up elsewhere.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { Json } from "../../protocol/types.ts";

export const WORKTREE_PLACE_HOOK_ID = "helm-worktree-place";
export const WORKTREE_ROOT_ENV = "HELM_WORKTREE_ROOT";
/** In front of a command, says the user asked for a worktree somewhere else. */
const ANYWHERE = "HELM_WORKTREE_ANYWHERE=1";
const MAX_DEPTH = 8;

/** The PreToolUse registration for Bash. */
export function worktreePlaceHook(): Json {
  return { matcher: "Bash", hookCallbackIds: [WORKTREE_PLACE_HOOK_ID] };
}

// ---- reading a command line ---------------------------------------------------------------

interface Word {
  text: string;
  /** Where the word stands: from `start` to `end` in `src`. */
  src: string;
  start: number;
  end: number;
  /** Holds something only the shell can work out: a variable, a substitution, a glob, braces. */
  open: boolean;
}

/** One simple command's words, or the start or end of a subshell. */
type Step = Word[] | "enter" | "leave";

/** The simple commands of a Bash command line, in the order they run. Comments, heredoc bodies and
 * redirections are left out. Throws on an unfinished quote or substitution. */
function commandsOf(src: string): Step[] {
  const steps: Step[] = [];
  const heredocs: { end: string; tabs: boolean }[] = [];
  let i = 0;

  const closing = (mark: string, from: number, escapes: boolean): number => {
    for (let k = from; k < src.length; k++) {
      if (escapes && src[k] === "\\") k++;
      else if (src.startsWith(mark, k)) return k;
    }
    throw new Error(`no closing ${mark}`);
  };

  /** At a `$` or a backtick: takes the whole expansion into the word. Commands inside it run first. */
  const expansion = (word: Word): void => {
    const from = i;
    if (src[i] === "`") {
      const end = closing("`", i + 1, true);
      steps.push("enter", ...commandsOf(src.slice(i + 1, end).replace(/\\([`\\$])/g, "$1")), "leave");
      i = end + 1;
    } else if (src.startsWith("$((", i)) i = closing("))", i, false) + 2;
    else if (src.startsWith("$(", i)) {
      i += 2;
      subshell();
    } else if (src.startsWith("${", i)) i = closing("}", i, true) + 1;
    else i++;
    word.text += src.slice(from, i);
    word.open = true;
  };

  const subshell = (): void => {
    steps.push("enter");
    commands(")");
    steps.push("leave");
  };

  const skipHeredocs = (): void => {
    for (const h of heredocs.splice(0)) {
      while (i < src.length) {
        const nl = src.indexOf("\n", i);
        const line = src.slice(i, nl === -1 ? src.length : nl).replace(/\r$/, "");
        i = nl === -1 ? src.length : nl + 1;
        if ((h.tabs ? line.replace(/^\t+/, "") : line) === h.end) break;
      }
    }
  };

  const commands = (closer?: ")"): void => {
    let words: Word[] = [];
    let cur: Word | undefined;
    let redirected = false; // the next word is a redirection's target, not the command's
    const word = (): Word => (cur ??= { text: "", src, start: i, end: i, open: false });
    const endWord = (): void => {
      if (!cur) return;
      cur.end = i;
      if (!redirected) words.push(cur);
      redirected = false;
      cur = undefined;
    };
    const endCommand = (): void => {
      endWord();
      if (words.length > 0) steps.push(words);
      words = [];
      redirected = false;
    };

    while (i < src.length) {
      const c = src[i];
      if (c === closer) {
        endCommand();
        i++;
        return;
      }
      if (c === "\n") {
        endCommand();
        i++;
        skipHeredocs();
      } else if (/\s/.test(c)) {
        endWord();
        i++;
      } else if (c === "#" && !cur) {
        while (i < src.length && src[i] !== "\n") i++;
      } else if (c === "\\") {
        if (src[i + 1] !== "\n") word().text += src[i + 1] ?? "";
        i += 2;
      } else if (c === "'") {
        const end = closing("'", i + 1, false);
        word().text += src.slice(i + 1, end);
        i = end + 1;
      } else if (c === '"') {
        const w = word();
        i++;
        while (src[i] !== '"') {
          if (i >= src.length) throw new Error('no closing "');
          if (src[i] === "$" || src[i] === "`") expansion(w);
          else {
            // Here a backslash escapes only these; in front of anything else it stays.
            if (src[i] === "\\" && '$`"\\'.includes(src[i + 1] ?? " ")) i++;
            w.text += src[i++];
          }
        }
        i++;
      } else if (c === "$" || c === "`") {
        expansion(word());
      } else if (c === "<" || c === ">") {
        if (cur && /^\d+$/.test(cur.text)) cur = undefined; // the 2 of `2>file`
        endWord();
        const here = /^<<(-?)[ \t]*(?:'([^'\n]*)'|"([^"\n]*)"|\\?([^\s;&|<>()'"]+))/.exec(src.slice(i));
        if (src.startsWith("<<<", i)) {
          i += 3;
          redirected = true;
        } else if (here) {
          heredocs.push({ end: here[2] ?? here[3] ?? here[4], tabs: here[1] === "-" });
          i += here[0].length;
        } else if (src[i + 1] === "(") i++;
        else {
          i += /[>&|]/.test(src[i + 1] ?? "") ? 2 : 1;
          redirected = true;
        }
      } else if (c === "&" && src[i + 1] === ">") {
        endWord();
        i++;
      } else if (c === "(" && cur?.text.endsWith("=")) {
        // An array's elements are words, not commands.
        const kept = steps.length;
        i++;
        commands(")");
        steps.length = kept;
      } else if (c === "(") {
        endCommand();
        i++;
        subshell();
      } else if (";&|)".includes(c)) {
        endCommand();
        i++;
      } else {
        const w = word();
        w.text += c;
        if ("*?[{".includes(c)) w.open = true;
        i++;
      }
    }
    if (closer) throw new Error("no closing )");
    endCommand();
  };

  commands();
  return steps;
}

// ---- paths --------------------------------------------------------------------------------

type PathRules = path.PlatformPath;

/** `text` as a full path, from `dir` when it is relative; undefined when `dir` is not known.
 * `/c/w` is Git Bash's way to write `C:\w`. */
function resolveIn(p: PathRules, dir: string | undefined, text: string): string | undefined {
  let t = text.replace(/^~(?=\/|$)/, () => os.homedir());
  if (p === path.win32) {
    t = t.replace(/^\/([A-Za-z])(?:\/|$)/, "$1:/");
    if (/^[A-Za-z]:(?![\\/])/.test(t)) return t; // `C:\w\x` with no quotes: Bash took the backslashes
  }
  if (p.isAbsolute(t)) return p.normalize(t);
  return dir !== undefined && p.isAbsolute(dir) ? p.resolve(dir, t) : undefined;
}

/** Whether `target` is at least two folders into `root`: a repository's folder and a name. */
function inPlace(p: PathRules, root: string, target: string): boolean {
  if (!p.isAbsolute(target)) return false;
  const rel = p.relative(root, target);
  const parts = rel.split(p.sep).filter(Boolean);
  return !p.isAbsolute(rel) && parts[0] !== ".." && parts.length >= 2;
}

/** Free text as a worktree or repository folder name, by the host's rules for them. */
function slug(text: string, max: number): string {
  const name = text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-/, "")
    .slice(0, max)
    .replace(/-$/, "");
  return /^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/.test(name) ? `${name}-wt` : name;
}

/** The short name of the repository `dir` is in: its GitHub name, else its clone's folder name. */
function repositoryName(p: PathRules, dir: string): string | undefined {
  for (let at = dir; ; at = p.dirname(at)) {
    const git = p.join(at, ".git");
    const kind = fs.statSync(git, { throwIfNoEntry: false });
    if (kind) {
      // A linked worktree's `.git` is a file naming a folder inside its clone's.
      const linked = kind.isFile() ? /^gitdir:\s*(.+?)[\\/]\.git[\\/]worktrees[\\/]/m.exec(fs.readFileSync(git, "utf8")) : null;
      const clone = linked ? p.resolve(at, linked[1]) : at;
      let config = "";
      try {
        config = fs.readFileSync(p.join(clone, ".git", "config"), "utf8");
      } catch {
        // No readable config: the folder's name serves.
      }
      const url = /^\[remote "origin"\][^[]*?^\s*url\s*=\s*(\S+)/m.exec(config)?.[1] ?? "";
      const name = /github\.com[:/][^/]+\/([^/]+?)(?:\.git)?\/?$/i.exec(url)?.[1] ?? p.basename(clone);
      return slug(name, 12) || "repo";
    }
    if (p.dirname(at) === at) return undefined;
  }
}

// ---- the check ----------------------------------------------------------------------------

/** Words that may stand before a command and leave it the same command. */
const LEADING = new Set(["{", "!", "do", "then", "else", "elif", "if", "while", "until"]);
const WRAPPERS = new Set(["time", "env", "command", "exec", "nohup", "sudo", "timeout"]);
const SHELLS = new Set(["bash", "sh", "zsh", "dash"]);
/** Git's own options that take the next word as their value. */
const GIT_VALUE = new Set(["-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--attr-source"]);

/** The command's name without folder or `.exe`. */
function programName(w: Word): string {
  return w.text.replace(/^.*[\\/]/, "").replace(/\.exe$/i, "");
}

/** The words of a simple command from its program on, past variables, keywords and wrappers. */
function programWords(words: Word[]): Word[] {
  let wrapped = false;
  const at = words.findIndex((w) => {
    if (WRAPPERS.has(w.text)) return !(wrapped = true);
    if (wrapped && /^(-|\d+[smhd]?$)/.test(w.text)) return false; // `timeout 60`, `env -i`
    return !LEADING.has(w.text) && !/^[A-Za-z_]\w*=/.test(w.text);
  });
  return at === -1 ? [] : words.slice(at);
}

/** The `-C` folders and the path of a `git worktree add`; undefined for any other git command. */
function worktreeAdd(args: Word[]): { dirs: Word[]; target: Word } | undefined {
  const dirs: Word[] = [];
  let i = 0;
  for (; args[i]?.text.startsWith("-"); i++) {
    if (args[i].text === "-C" && args[i + 1]) dirs.push(args[++i]);
    else if (GIT_VALUE.has(args[i].text)) i++;
  }
  if (args[i]?.text !== "worktree" || args[i + 1]?.text !== "add") return undefined;
  for (i += 2; i < args.length; i++) {
    const t = args[i].text;
    if (t === "--") i++;
    // `-b name`, also at the end of a cluster (`-fb name`), and `--reason text`.
    else if (t === "--reason" || /^-[^-bB]*[bB]$/.test(t)) {
      i++;
      continue;
    } else if (t.startsWith("-")) continue;
    return args[i] && { dirs, target: args[i] };
  }
  return undefined;
}

function refusalIn(command: string, cwd: string | undefined, root: string, depth: number): string | undefined {
  if (depth > MAX_DEPTH) return undefined;
  const p = /^[A-Za-z]:/.test(root) ? path.win32 : path.posix;
  const outer: (string | undefined)[] = [];
  let dir = cwd;
  for (const step of commandsOf(command)) {
    if (step === "enter") outer.push(dir);
    else if (step === "leave") dir = outer.pop();
    if (typeof step === "string") continue;

    const words = programWords(step);
    const leading = step.slice(0, step.length - words.length);
    const name = words[0] ? programName(words[0]) : "";
    // Set for one command, on its own or exported, it speaks for the rest of the line as well.
    if ((name === "export" ? words : leading).some((w) => w.text === ANYWHERE)) return undefined;

    const from = (at: string | undefined, to: Word): string | undefined => (to.open ? undefined : resolveIn(p, at, to.text));
    if (name === "cd" || name === "pushd") {
      const to = words.slice(1).find((w) => w.text === "-" || !w.text.startsWith("-"));
      dir = to?.text === "-" ? undefined : to ? from(dir, to) : os.homedir();
    } else if (name === "popd") dir = undefined;
    else if (SHELLS.has(name)) {
      const at = words.findIndex((w) => /^-\w*c$/.test(w.text));
      const inner = at > 0 && words[at + 1] ? refusalIn(words[at + 1].text, dir, root, depth + 1) : undefined;
      if (inner) return inner;
    } else if (name === "git") {
      const add = worktreeAdd(words.slice(1));
      if (!add || add.target.open) continue;
      const at = add.dirs.reduce(from, dir);
      const target = from(at, add.target);
      if (target === undefined || inPlace(p, root, target)) continue;

      const { src, start, end } = add.target;
      const given = src.slice(start, end);
      const last = given.replace(/['"]/g, "").split(/[\\/]+/).filter(Boolean).pop() ?? "";
      const repo = (at !== undefined && repositoryName(p, at)) || "<repository>";
      const place = `${root.replace(/[\\/]+$/, "").replace(/\\/g, "/")}/${repo}/${slug(last, 32) || slug(p.basename(target), 32) || "<name>"}`;
      const right = /[^\w:./-]/.test(place) ? `"${place}"` : place;
      const instead = src.slice(words[0].start, start) + right + src.slice(end, words[words.length - 1].end);
      const rest = instead === command.trim() ? "" : ", and use that path in the rest of the command";
      return `Helm: git worktrees go in ${p.join(root, "<repository>", "<name>")}, and ${given} is not there. Run \`${instead}\` instead${rest}. If the user asked for this other place, run your command again with ${ANYWHERE} in front.`;
    }
  }
  return undefined;
}

/** The refusal for a Bash call that would add a worktree outside `<root>/<repository>/<name>`;
 * undefined lets the call through. `cwd` serves when the hook's input names no folder. */
export function worktreePlaceRefusal(input: Json, cwd: string | undefined, root: string | undefined): string | undefined {
  const command = (input.tool_input as Json | undefined)?.command;
  if (!root || typeof command !== "string" || !command.includes("worktree")) return undefined;
  try {
    return refusalIn(command, typeof input.cwd === "string" && input.cwd !== "" ? input.cwd : cwd, root, 0);
  } catch {
    return undefined;
  }
}
