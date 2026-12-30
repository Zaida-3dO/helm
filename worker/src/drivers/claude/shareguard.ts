// Holds, once, a command that does bulk work on a network share: git, recursive searches, installs
// and builds, and opening a live SQLite database. Over SMB they run 10 to 100 times slower than on
// the machine that holds the files. It is a nudge, not a wall: the identical call, made again, runs.
// Reading, editing and writing single files on a share are left alone.
//
// Nothing here opens or stats a path: merely touching a UNC path makes Windows contact its server.
// Which drive letters are shares comes from the local list `net use` prints.

import { execFile } from "node:child_process";
import path from "node:path";
import { baseName, commandsIn, commandWords } from "./killbyname.ts";

export const SHARE_HOOK_ID = "helm-network-share";
export const SHARE_MATCHER = "Bash|PowerShell|Grep|Glob";

/** `X:` to `\\host\share` (forward slashes), for every mapped network drive. */
export type Drives = ReadonlyMap<string, string>;

/** `net use` output: a line holding a drive letter and a UNC path, whatever the language. */
export function parseNetUse(out: string): Drives {
  const drives = new Map<string, string>();
  for (const line of out.split(/\r?\n/)) {
    const m = /\s([A-Za-z]):\s+(\\\\[^\\\s]+\\.*?)(?:\s{2,}|\s*$)/.exec(line);
    if (m) drives.set(m[1].toUpperCase(), m[2].replaceAll("\\", "/"));
  }
  return drives;
}

function listDrives(): Promise<Drives> {
  return new Promise((done) => {
    execFile("net.exe", ["use"], { timeout: 4000, windowsHide: true }, (error, stdout) => done(error ? new Map() : parseNetUse(stdout)));
  });
}

/** One line of the `shareHosts` setting: `X:=host:/share/x` or `\\nas\web=host:/share/web`. */
interface ShareHost {
  prefix: string;
  alias: string;
  root: string;
}

function parseShareHost(line: string): ShareHost | undefined {
  const m = /^\s*(.+?)\s*=\s*([^\s=:]+):(\/.*?)\s*$/.exec(line);
  if (!m) return undefined;
  return { prefix: m[1].replaceAll("\\", "/").replace(/\/+$/, ""), alias: m[2], root: m[3].replace(/(?<=.)\/+$/, "") };
}

/** A path as written, made absolute against `base`; undefined when it cannot be told. */
function resolvePath(base: string | undefined, raw: string): string | undefined {
  let p = raw.replaceAll("\\", "/");
  if (p === "" || /[$%`]|^~/.test(p)) return undefined;
  const msys = /^\/([A-Za-z])(\/.*)?$/.exec(p);
  if (msys) p = `${msys[1]}:${msys[2] ?? "/"}`;
  if (p.startsWith("//")) return p;
  if (/^[A-Za-z]:/.test(p)) return `${p[0].toUpperCase()}:/${p.slice(2).replace(/^\/+/, "")}`;
  if (p.startsWith("/")) return p;
  if (base === undefined) return undefined;
  const joined = path.posix.join(base, p);
  return base.startsWith("//") ? `/${joined}` : joined;
}

interface OnShare {
  /** The path, absolute, with forward slashes. */
  path: string;
  /** The drive (`X:`) or `//host/share` it is on. */
  share: string;
  /** Where it is on the machine that holds it, when the setting says. */
  remote?: { alias: string; path: string };
}

const under = (p: string, prefix: string) => p.toLowerCase() === prefix.toLowerCase() || p.toLowerCase().startsWith(`${prefix.toLowerCase()}/`);

function onShare(p: string | undefined, drives: Drives, hosts: ShareHost[]): OnShare | undefined {
  if (p === undefined) return undefined;
  const letter = /^([A-Za-z]):/.exec(p)?.[1].toUpperCase();
  const unc = /^\/\/[^/?.][^/]*\/[^/]+/.exec(p)?.[0];
  const target = letter ? drives.get(letter) : undefined;
  // The same place under each of its names: as written, and through the drive's UNC target.
  const names = [p, ...(target ? [target + p.slice(2)] : [])];
  let remote: OnShare["remote"];
  let matched = 0;
  for (const h of hosts) {
    const name = names.find((n) => under(n, h.prefix));
    if (name === undefined || h.prefix.length <= matched) continue;
    matched = h.prefix.length;
    const rest = name.slice(h.prefix.length).replace(/\/+$/, "");
    remote = { alias: h.alias, path: rest ? h.root.replace(/\/$/, "") + rest : h.root };
  }
  if (!target && !unc && !remote) return undefined;
  return { path: p, share: letter ? `${letter}:` : (unc ?? p), ...(remote ? { remote } : {}) };
}

interface Found {
  what: string;
  at: OnShare;
}

const SEARCH_VALUE_FLAGS = new Set(["-e", "-f", "-g", "-t", "-T", "-m", "-A", "-B", "-C", "-d", "--include", "--exclude", "--exclude-dir", "--glob", "--type", "--max-depth", "--max-count"]);

/** The words that are not flags, nor the value of a flag that takes one. */
function operands(args: string[], valueFlags: ReadonlySet<string> = new Set()): string[] {
  const out: string[] = [];
  for (let k = 0; k < args.length; k++) {
    if (args[k].startsWith("-")) {
      if (valueFlags.has(args[k])) k++;
    } else if (!/^\d*[<>]/.test(args[k])) out.push(args[k]);
    else if (/[<>]$/.test(args[k])) k++;
  }
  return out;
}

/** A path that names one file: it has an extension. Nothing is looked up. */
const namesFile = (p: string) => /[^/\\.]\.[A-Za-z0-9]{1,8}$/.test(p);

const PACKAGE_VERBS: Record<string, RegExp> = {
  npm: /^(install|i|ci|add|update|run|test|t|build|rebuild)$/,
  pnpm: /^(install|i|ci|add|update|run|test|build)$/,
  yarn: /^(install|add|upgrade|run|test|build)$/,
  pip: /^(install|wheel)$/,
  pip3: /^(install|wheel)$/,
  cargo: /^(build|b|test|t|check|c|clippy|run|r|install)$/,
  dotnet: /^(build|restore|publish|test|run)$/,
};

const DB_FILE = /\.(db|db3|sqlite|sqlite3)(-wal|-shm)?$/i;
const DB_OPENERS = new Set(["sqlite3", "sqlite-utils", "litecli", "datasette", "python", "python3", "py", "node", "deno", "bun"]);

interface Where {
  drives: Drives;
  hosts: ShareHost[];
}

function checkCommand(words: string[], piped: boolean, cwd: string | undefined, w: Where): Found | undefined {
  const cmd = baseName(words[0]);
  const args = words.slice(1);
  const at = (raw: string, base = cwd) => onShare(resolvePath(base, raw), w.drives, w.hosts);
  const here = () => onShare(cwd, w.drives, w.hosts);
  const found = (what: string, where: OnShare | undefined) => (where ? { what, at: where } : undefined);
  const first = (what: string, paths: string[]) => {
    for (const p of paths) {
      const where = at(p);
      if (where) return { what, at: where };
    }
    return paths.length === 0 ? found(what, here()) : undefined;
  };

  if (cmd === "git") {
    let dir = cwd;
    let k = 0;
    for (; k < args.length && args[k].startsWith("-"); k++) {
      if (args[k] === "-C") dir = resolvePath(dir, args[++k] ?? "");
      else if (args[k].startsWith("--git-dir") || args[k].startsWith("--work-tree")) {
        const value = args[k].includes("=") ? args[k].slice(args[k].indexOf("=") + 1) : (args[++k] ?? "");
        dir = resolvePath(dir, value);
      } else if (args[k] === "-c") k++;
      else if (args[k] === "--version" || args[k] === "--help") return undefined;
    }
    const verb = args[k];
    if (verb === undefined || verb === "help" || (verb === "config" && args.includes("--global"))) return undefined;
    if (verb === "clone") return found("git", operands(args.slice(k + 1)).map((p) => at(p, dir)).find(Boolean) ?? onShare(dir, w.drives, w.hosts));
    return found("git", onShare(dir, w.drives, w.hosts));
  }
  if (cmd === "rg" || cmd === "grep" || cmd === "egrep" || cmd === "fgrep") {
    const recursive = cmd === "rg" || args.some((a) => /^(-[A-Za-z]*[rR][A-Za-z]*|--recursive|--dereference-recursive)$/.test(a));
    if (!recursive) return undefined;
    const patternGiven = args.some((a) => a === "-e" || a === "-f" || a === "--files");
    const paths = operands(args, SEARCH_VALUE_FLAGS).slice(patternGiven ? 0 : 1);
    if (paths.length === 0 && piped) return undefined;
    if (paths.length > 0 && paths.every(namesFile)) return undefined;
    return first("a recursive search", paths);
  }
  if (cmd === "find") {
    // Windows' own `find "text" file` names no folder to walk.
    const end = args.findIndex((a) => a.startsWith("-") || a === "!" || a === "(");
    const paths = (end === -1 ? args : args.slice(0, end)).filter((a) => !/^\/[a-z]$/i.test(a));
    return first("a recursive search", paths);
  }
  if ((cmd === "ls" && args.some((a) => /^(-[A-Za-z]*R[A-Za-z]*|--recursive)$/.test(a))) || cmd === "du" || cmd === "tree") {
    return first("a recursive listing", operands(args));
  }
  if (["get-childitem", "gci", "dir", "ls"].includes(cmd) && args.some((a) => (cmd === "ls" ? /^-rec[a-z]*$/i : /^(-r|-rec[a-z]*|\/s)$/i).test(a))) {
    return first("a recursive listing", operands(args, new Set(["-Filter", "-Include", "-Exclude", "-Depth"])).filter((a) => !/^\/[a-z]$/i.test(a) && !a.includes("*")));
  }
  if (cmd === "docker" && args.includes("build")) {
    const rest = args.slice(args.indexOf("build") + 1);
    const contexts = operands(rest, new Set(["-t", "--tag", "-f", "--file", "--build-arg", "--platform", "--target", "--progress", "--secret", "-o", "--output"]));
    return first("a docker build", args.includes("compose") ? [] : contexts.slice(-1));
  }
  if (cmd === "docker" && args[0] === "compose" && args.includes("--build")) return found("a docker build", here());
  const python = /^(python3?|py)$/.test(cmd) && args[0] === "-m" && args[1] === "pip";
  const tool = python ? "pip" : cmd;
  const toolArgs = python ? args.slice(2) : args;
  if (tool in PACKAGE_VERBS) {
    const prefix = toolArgs.findIndex((a) => ["--prefix", "--cwd", "--manifest-path", "--target", "-t"].includes(a));
    const named = prefix === -1 ? undefined : at(toolArgs[prefix + 1] ?? "");
    const verb = operands(toolArgs, new Set(["--prefix", "--cwd", "--manifest-path", "--target", "-t", "-w", "--workspace"]))[0];
    if (verb !== undefined && PACKAGE_VERBS[tool].test(verb)) return found("an install or build", named ?? here());
    return undefined;
  }
  if (cmd === "make" || cmd === "msbuild") return found("a build", here());
  if (DB_OPENERS.has(cmd)) {
    // A database named as an argument, or quoted inside the script the program is given.
    const named = args.flatMap((a) => (DB_FILE.test(a) && !/['"]/.test(a) ? [a] : [...a.matchAll(/['"]([^'"\n]+\.(?:db|db3|sqlite|sqlite3)(?:-wal|-shm)?)['"]/gi)].map((m) => m[1])));
    for (const p of named) {
      const where = at(p);
      if (where) return { what: "opening a live SQLite database", at: where };
    }
  }
  return undefined;
}

function checkShell(command: string, powershell: boolean, start: string | undefined, w: Where): Found | undefined {
  // PowerShell's backslash is a path separator, not an escape.
  const line = powershell ? command.replaceAll("\\", "/") : command;
  let cwd = start;
  for (const c of commandsIn(line)) {
    const words = commandWords(c.words);
    if (words.length === 0) continue;
    const cmd = baseName(words[0]);
    if (["cd", "pushd", "set-location", "sl", "chdir"].includes(cmd)) {
      const to = operands(words.slice(1)).filter((a) => !/^\/d$/i.test(a))[0];
      cwd = to === undefined ? undefined : resolvePath(cwd, to);
      continue;
    }
    const hit = checkCommand(words, c.pipedInto, cwd, w);
    if (hit) return hit;
  }
  return undefined;
}

function checkTool(tool: string, input: Record<string, unknown>, cwd: string | undefined, w: Where): Found | undefined {
  const text = (v: unknown) => (typeof v === "string" ? v : "");
  if (tool === "Bash" || tool === "PowerShell") return checkShell(text(input.command), tool === "PowerShell", cwd, w);
  if (tool !== "Grep" && tool !== "Glob") return undefined;
  let root = text(input.path) ? resolvePath(cwd, text(input.path)) : cwd;
  // A Glob may name its root inside the pattern.
  const fixed = tool === "Glob" ? /^[^*?{[]*\//.exec(text(input.pattern).replaceAll("\\", "/"))?.[0] : undefined;
  if (fixed) root = resolvePath(root, fixed);
  if (tool === "Grep" && root !== undefined && namesFile(root)) return undefined;
  const at = onShare(root, w.drives, w.hosts);
  return at ? { what: `a ${tool} over a folder tree`, at } : undefined;
}

const quote = (p: string) => (/^[\w@%+=:,./-]+$/.test(p) ? p : `'${p.replaceAll("'", `'\\''`)}'`);

function message(f: Found, command: string): string {
  const { share, remote } = f.at;
  const head = `Helm held this call once, so you can check it: ${f.what} on the network share ${share} is 10 to 100 times slower than on the machine that holds the files.`;
  const git = /^\s*git\s+([\w-]+[^&|;\n"']{0,60})$/.exec(command)?.[1]?.trim();
  const how = remote
    ? `${f.at.path} is ${remote.path} on host ${remote.alias}: run ssh ${remote.alias} "cd ${quote(remote.path)} && ${git ? `git ${git}` : "<your command>"}" (batch several commands into one ssh call).`
    : `Run it over SSH on the machine that holds the share (batch several commands into one ssh call). No SSH host is set for ${share} yet; once you know it, add a line "${share}=<ssh alias>:<folder there>" to the shareHosts setting (app_update_settings).`;
  return `${head} ${how} Single-file Read, Edit and Write on the share are fine. If it has to run here, make the identical call again and it will run.`;
}

export interface ShareCall {
  tool: string;
  input: Record<string, unknown>;
  cwd: string | undefined;
}

export class ShareGuard {
  private readonly held = new Set<string>();
  private readonly hosts: ShareHost[];
  private readonly list: () => Promise<Drives>;
  private drives: { at: number; value: Promise<Drives> } | undefined;

  constructor(shareHosts: readonly string[] = [], list: () => Promise<Drives> = listDrives) {
    this.hosts = shareHosts.map(parseShareHost).filter((h): h is ShareHost => h !== undefined);
    this.list = list;
  }

  /** The reason to hold this call for, once; undefined lets it run. A failure lets it run. */
  async decide(call: ShareCall): Promise<string | undefined> {
    try {
      const cwd = call.cwd ? resolvePath(undefined, call.cwd) : undefined;
      if (!this.drives || Date.now() - this.drives.at > 60_000) this.drives = { at: Date.now(), value: this.list() };
      const hit = checkTool(call.tool, call.input, cwd, { drives: await this.drives.value, hosts: this.hosts });
      if (!hit) return undefined;
      const { description: _description, timeout: _timeout, ...rest } = call.input;
      const key = JSON.stringify([call.tool, rest, cwd]);
      if (this.held.has(key)) return undefined;
      this.held.add(key);
      return message(hit, typeof call.input.command === "string" ? call.input.command : "");
    } catch {
      return undefined; // a command that cannot be read is let through
    }
  }
}
