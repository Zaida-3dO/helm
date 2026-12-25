// Keeps git worktrees in one place, `<root>/<repository>/<name>`. The host names the root in
// HELM_WORKTREE_ROOT; a Bash call that would add a worktree anywhere else is refused, with the same
// right path named in the answer. A command that cannot be followed is let through, and so
// is a path only the shell can work out: Helm lists worktrees that ended up elsewhere.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { Json } from "../../protocol/types.ts";
import { tokenize, type Word } from "./shellwords.ts";

export const WORKTREE_PLACE_HOOK_ID = "helm-worktree-place";
export const WORKTREE_ROOT_ENV = "HELM_WORKTREE_ROOT";
/** In front of a command, says the user asked for a worktree somewhere else. */
const ANYWHERE = "HELM_WORKTREE_ANYWHERE=1";
const MAX_DEPTH = 8;

/** The PreToolUse registration for Bash. */
export function worktreePlaceHook(): Json {
  return { matcher: "Bash", hookCallbackIds: [WORKTREE_PLACE_HOOK_ID] };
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
const LEADING = new Set(["!", "do", "then", "else", "elif", "if", "while", "until"]);
const WRAPPERS = new Set(["time", "env", "command", "exec", "nohup", "sudo", "timeout"]);
const SHELLS = new Set(["bash", "sh", "zsh", "dash"]);
/** Git's own options that take the next word as their value. */
const GIT_VALUE = new Set(["-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--attr-source"]);

/** Holds something only the shell can work out: a variable, a substitution, a glob, braces. */
function isOpen(w: Word): boolean {
  return w.subs.length > 0 || /[$*?[{]/.test(w.text);
}

/** The words of a simple command without its redirections. */
function withoutRedirections(words: Word[]): Word[] {
  let target = false;
  return words.filter(({ text }) => {
    const skip = target || /^(\d*[<>]|&>)/.test(text);
    target = !target && /^(\d*[<>]+[&|]?|&>+)$/.test(text); // `> file`: the next word goes too
    return !skip;
  });
}

/** Where the command's program stands, past variables, keywords and wrappers. */
function programAt(words: Word[]): number {
  let wrapped = false;
  const at = words.findIndex(({ text }) => {
    if (WRAPPERS.has(text)) return !(wrapped = true);
    if (wrapped && /^(-|\d+[smhd]?$)/.test(text)) return false; // `timeout 60`, `env -i`
    return !LEADING.has(text) && !/^[A-Za-z_]\w*=/.test(text);
  });
  return at === -1 ? words.length : at;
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
  const from = (at: string | undefined, to: Word): string | undefined => (isOpen(to) ? undefined : resolveIn(p, at, to.text));
  const outer: (string | undefined)[] = []; // the folders to come back to when a subshell ends
  let dir = cwd;
  let words: Word[] = [];

  /** One simple command: refused, or followed for the folder it leaves the line in. */
  const run = (): string | undefined => {
    const all = withoutRedirections(words);
    words = [];
    const at = programAt(all);
    const args = all.slice(at + 1);
    const name = (all[at]?.text ?? "").replace(/^.*[\\/]/, "").replace(/\.exe$/i, "");
    // Set for one command, on its own or exported, it speaks for the rest of the line as well.
    if ((name === "export" ? args : all.slice(0, at)).some((w) => w.text === ANYWHERE)) anywhere = true;
    if (anywhere) return undefined;
    if (name === "cd" || name === "pushd") {
      const to = args.find((w) => w.text === "-" || !w.text.startsWith("-"));
      dir = to?.text === "-" ? undefined : to ? from(dir, to) : os.homedir();
    } else if (name === "popd") dir = undefined;
    else if (SHELLS.has(name)) {
      const c = args.findIndex((w) => /^-\w*c$/.test(w.text));
      if (c >= 0 && args[c + 1]) return refusalIn(args[c + 1].text, dir, root, depth + 1);
    } else if (name === "git") {
      const add = worktreeAdd(args);
      if (!add || isOpen(add.target)) return undefined;
      const base = add.dirs.reduce(from, dir);
      const target = from(base, add.target);
      if (target === undefined || inPlace(p, root, target)) return undefined;

      const given = add.target.text;
      const last = given.split(/[\\/]+/).filter(Boolean).pop() ?? "";
      const repo = (base !== undefined && repositoryName(p, base)) || "<repository>";
      // `C:wx` is `C:\w\x` typed without quotes: what the name was to be cannot be told.
      const wanted = /^[A-Za-z]:(?![\\/])/.test(given) ? "" : slug(last, 32) || slug(p.basename(target), 32);
      const place = `${root.replace(/[\\/]+$/, "").replace(/\\/g, "/")}/${repo}/${wanted || "<name>"}`;
      const right = /[^\w:./-]/.test(place) ? `"${place}"` : place;
      return `Helm: git worktrees go in ${p.join(root, "<repository>", "<name>")}, and ${given} is not there. Run the same command with ${right} in place of ${given}. If the user asked for this other place, run your command again with ${ANYWHERE} in front.`;
    }
    return undefined;
  };

  let anywhere = false;
  for (const t of [...tokenize(command), { kind: "op" as const, op: ";" }]) {
    if (t.kind === "word") {
      // What a substitution runs, it runs before the command that holds it.
      for (const sub of t.word.subs) {
        const inner = refusalIn(sub, dir, root, depth + 1);
        if (inner && !anywhere) return inner;
      }
      words.push(t.word);
      continue;
    }
    const said = run();
    if (said) return said;
    if (t.op === "(") outer.push(dir);
    else if (t.op === ")" && outer.length > 0) dir = outer.pop();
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
