// Settings → Local models: the shapes the host answers with (generated bindings, re-exported here)
// and the pure helpers the pane renders with. The key of a server is write-only: `ServerView` only
// says whether one is set.

import type { CompareModel, LocalModelsState, ModelNameView, Range, ServerView, ToolsSetup } from '../../api/generated/localmodels/index.ts';

export type { CompareModel, LocalModelsState, ModelNameView, Range, ServerView, ToolsSetup };
export type { RefreshResult, TestResult } from '../../api/generated/localmodels/index.ts';

/** The "Suggest instead" pick for one model: every other listed model by its display name. A
 * step-up is a choice the user makes here — nothing else in Helm suggests one. */
export function stepUpOptions(models: readonly ModelNameView[], excludeId: string): { value: string; title: string }[] {
  return models.filter((m) => m.id !== excludeId).map((m) => ({ value: m.id, title: `${m.alias ?? m.defaultName} (${m.server})` }));
}

export const TOOLS_OPTIONS: { value: ToolsSetup; title: string; subtitle: string }[] = [
  { value: 'lean', title: 'Lean', subtitle: "Helm's own tools only; your Claude Code MCP servers stay off" },
  { value: 'full', title: 'Full', subtitle: 'The same tools and MCP servers as a Claude chat' },
];

export const COMPARE_OPTIONS: { value: CompareModel; title: string }[] = [
  { value: 'opus', title: 'Opus' },
  { value: 'sonnet', title: 'Sonnet' },
  { value: 'haiku', title: 'Haiku' },
];

/** One server as the pane edits it. `id` is empty for a server that has not been saved yet. */
export interface ServerDraft {
  /** Identifies the card while editing, including before the host has given the server an id. */
  key: string;
  id: string;
  name: string;
  kind: 'strata' | 'ollama' | 'llamacpp';
  baseUrl: string;
  enabled: boolean;
  /** Strata and llama.cpp: the model to offer when the server does not list its models or is not running. */
  model: string;
  /** Strata and llama.cpp: start the server when a chat needs it and it is not running. */
  autoStart: boolean;
  /** Strata only: the install folder; empty means the standard place. */
  folder: string;
  /** Strata only: the launch preset; empty means the default. */
  preset: string;
  /** How many of our chats may work on this server at once; null follows the global default, 0 switches the cap off. */
  chatCap: number | null;
  /** llama.cpp only: the server program Helm starts; empty means Helm only talks to it. */
  program: string;
  /** llama.cpp only: the .gguf model file, and an optional smaller draft model. */
  modelFile: string;
  draftFile: string;
  /** llama.cpp only: the launch options, one line. */
  args: string;
  /** llama.cpp only: the graphics memory it takes (GB); null works it out from the model file. */
  needGb: number | null;
}

/** What each kind is called on its card and its Add button. */
export const KIND_LABEL: Record<ServerDraft['kind'], string> = { strata: 'Strata', ollama: 'Ollama', llamacpp: 'llama.cpp' };

/** The launch options llama.cpp servers are usually started with, shown as the field's example. */
export const LLAMA_ARGS_EXAMPLE = '-ngl 999 -fa on --jinja -c 131072 -ctk q8_0 -ctv q8_0 --reasoning-effort high';

export function toDraft(s: ServerView): ServerDraft {
  return {
    key: s.id,
    id: s.id,
    name: s.name,
    kind: s.kind,
    baseUrl: s.baseUrl,
    enabled: s.enabled,
    model: s.model ?? '',
    autoStart: s.autoStart ?? true,
    folder: s.folder ?? '',
    preset: s.preset ?? '',
    chatCap: s.chatCap ?? null,
    program: s.program ?? '',
    modelFile: s.modelFile ?? '',
    draftFile: s.draftFile ?? '',
    args: s.args ?? '',
    needGb: s.needGb ?? null,
  };
}

let fresh = 0;
/** A server the user is adding: no id until the host saves it, and no address (the host refuses anything but this machine). */
export function newDraft(kind: ServerDraft['kind']): ServerDraft {
  fresh += 1;
  return {
    key: `new-${fresh}`,
    id: '',
    name: KIND_LABEL[kind],
    kind,
    baseUrl: '',
    enabled: true,
    model: '',
    autoStart: true,
    folder: '',
    preset: '',
    chatCap: null,
    program: '',
    modelFile: '',
    draftFile: '',
    args: '',
    needGb: null,
  };
}

const FIELDS = ['id', 'name', 'kind', 'baseUrl', 'enabled', 'model', 'autoStart', 'folder', 'preset', 'chatCap', 'program', 'modelFile', 'draftFile', 'args', 'needGb'] as const;

/** Whether two lists would save the same servers (the cards' keys do not count). */
export function sameDrafts(a: readonly ServerDraft[], b: readonly ServerDraft[]): boolean {
  return a.length === b.length && a.every((x, i) => FIELDS.every((f) => x[f] === b[i]![f]));
}

/** What `local_models_save` takes for the server list; it replaces the whole list. */
export function savePayload(drafts: readonly ServerDraft[]): {
  id: string;
  name: string;
  kind: ServerDraft['kind'];
  baseUrl: string;
  enabled: boolean;
  model?: string;
  autoStart: boolean;
  folder?: string;
  preset?: string;
  chatCap?: number;
  program?: string;
  modelFile?: string;
  draftFile?: string;
  args?: string;
  needGb?: number;
}[] {
  return drafts.map((d) => {
    const llama = d.kind === 'llamacpp';
    const text = (on: boolean, field: 'model' | 'folder' | 'preset' | 'program' | 'modelFile' | 'draftFile' | 'args') => (on && d[field].trim() ? { [field]: d[field].trim() } : {});
    return {
      id: d.id,
      name: d.name.trim(),
      kind: d.kind,
      baseUrl: d.baseUrl.trim(),
      enabled: d.enabled,
      autoStart: d.autoStart,
      ...text(d.kind !== 'ollama', 'model'),
      ...text(d.kind === 'strata', 'folder'),
      ...text(d.kind === 'strata', 'preset'),
      ...(d.chatCap != null ? { chatCap: d.chatCap } : {}),
      ...text(llama, 'program'),
      ...text(llama, 'modelFile'),
      ...text(llama, 'draftFile'),
      ...text(llama, 'args'),
      ...(llama && d.needGb != null ? { needGb: d.needGb } : {}),
    };
  });
}

/** Launch options Helm sets itself (the model, address and key) or that would make the server fetch
 * a model: the host refuses them on save, and the card names them before Save. */
const REFUSED_OPTIONS = ['-m', '-md', '-mu', '-mmu', '-dr', '--host', '--port', '--api-key', '--api-key-file', '--docker-repo', '--mmproj-url'];
const REFUSED_OPTION_PREFIXES = ['-hf', '--hf', '--model', '--spec-draft-model', '--spec-draft-hf'];

/** The first launch option (or leading NAME=value word) the host would refuse, or null. */
export function refusedLaunchOption(args: string): string | null {
  const words = args.trim().split(/\s+/).filter(Boolean).map((w) => w.replace(/^["']|["']$/g, ''));
  let i = 0;
  for (; i < words.length; i++) {
    const m = /^([A-Z_][A-Z0-9_]*)=/.exec(words[i]!);
    if (!m) break;
    const name = m[1]!;
    const arg = name.startsWith('LLAMA_ARG_') ? name.slice('LLAMA_ARG_'.length) : null;
    if (name === 'LLAMA_API_KEY' || name === 'HF_TOKEN' || name.startsWith('HF_')) return name;
    if (arg !== null && (arg.includes('API_KEY') || arg.split('_').some((p) => ['MODEL', 'MODELS', 'HOST', 'PORT', 'HF', 'URL', 'DOCKER'].includes(p)))) return name;
  }
  for (; i < words.length; i++) {
    const flag = words[i]!.split('=')[0]!;
    if (REFUSED_OPTIONS.includes(flag) || REFUSED_OPTION_PREFIXES.some((p) => flag.startsWith(p))) return flag;
  }
  return null;
}

/** A full path on this computer: a drive path (C:\... or C:/...), or a path from / on Linux. */
const fullPath = (p: string) => /^[a-z]:[\\/]/i.test(p) || p.startsWith('/');

/** The field a draft's problem is about, so the card can say it under that field. */
export type DraftField = 'name' | 'baseUrl' | 'program' | 'modelFile' | 'draftFile' | 'args' | 'needGb';

/**
 * A problem with a draft that can be seen without asking the host, and the field it is about: no
 * name, an address that is not plain http to this machine, or a llama.cpp field the host would
 * refuse. The host refuses the same on save; this only saves a round trip.
 */
export function draftIssue(d: ServerDraft): { field: DraftField; text: string } | null {
  const at = (field: DraftField, text: string) => ({ field, text });
  if (!d.name.trim()) return at('name', 'Give the server a name.');
  const url = d.baseUrl.trim();
  if (!url) return at('baseUrl', 'Give the address, for example http://127.0.0.1:8080.');
  let u: URL;
  try {
    u = new URL(url);
  } catch {
    return at('baseUrl', 'That address is not a valid URL.');
  }
  const here = u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '[::1]';
  if (u.protocol !== 'http:' || !here) return at('baseUrl', 'A local model server must be on this machine and use plain http (127.0.0.1, localhost or ::1).');
  if (d.kind === 'llamacpp') {
    const program = d.program.trim();
    const model = d.modelFile.trim();
    const draft = d.draftFile.trim();
    if (program && (!fullPath(program) || /\.(cmd|bat|ps1|vbs|js|sh)$/i.test(program))) return at('program', 'The program must be the full path of the server program, such as C:\\llama.cpp\\llama-server.exe (not a .cmd, .bat or script).');
    if (program && !model) return at('modelFile', 'Give the model file too: Helm starts the server with it.');
    if (model && (!fullPath(model) || !/\.gguf$/i.test(model))) return at('modelFile', 'The model file must be the full path of a .gguf file.');
    if (draft && (!fullPath(draft) || !/\.gguf$/i.test(draft))) return at('draftFile', 'The draft model file must be the full path of a .gguf file.');
    if (d.args.length > 1000) return at('args', 'The launch options can be at most 1000 characters.');
    const refused = refusedLaunchOption(d.args);
    if (refused) return at('args', `The launch options can't hold ${refused}: Helm sets the model, address and key from their own fields, and never lets a server download a model.`);
    if (d.needGb != null && (d.needGb < 1 || d.needGb > 256)) return at('needGb', 'The memory it needs must be from 1 to 256 GB.');
  }
  return null;
}

/** [`draftIssue`]'s sentence alone. */
export function draftProblem(d: ServerDraft): string | null {
  return draftIssue(d)?.text ?? null;
}

/** What the card says about whether the server answered. */
export function reachText(s: ServerView | undefined): { text: string; tone: 'ok' | 'bad' | 'idle' } {
  if (!s || s.reachable === undefined) return { text: 'Not checked yet', tone: 'idle' };
  if (s.reachable) return { text: 'Answering', tone: 'ok' };
  return { text: s.note || 'Did not answer', tone: 'bad' };
}

/** A typed number kept inside its range; `null` when it is not a number at all. */
export function clampTo(range: Range, text: string): number | null {
  const n = Number(text.replace(/[,\s_]/g, ''));
  if (!text.trim() || !Number.isFinite(n)) return null;
  return Math.min(range.max, Math.max(range.min, Math.round(n)));
}

/** The most programs the list may hold; the host refuses more. */
export const MAX_GAMES = 20;

/** The games text area as a list: one program per line, trimmed, blank lines dropped, repeats kept once (any case, with or without the `.exe` the host adds). */
export function parseGames(text: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const line of text.split(/\r?\n/)) {
    const g = line.trim();
    const key = /\.exe$/i.test(g) ? g.toLowerCase() : `${g.toLowerCase()}.exe`;
    if (g && !seen.has(key)) {
      seen.add(key);
      out.push(g);
    }
  }
  return out;
}

/** A problem with the game list that can be seen before asking the host, or null. */
export function gamesProblem(games: readonly string[]): string | null {
  if (games.length > MAX_GAMES) return `List at most ${MAX_GAMES} games.`;
  if (games.some((g) => /[\\/]/.test(g))) return 'List each game by its program name, such as game.exe, not a path.';
  return null;
}

/** A model name compared the way the host does: any case, without a trailing `:latest`. */
function sameName(a: string, b: string): boolean {
  const n = (x: string) => x.trim().toLowerCase().replace(/:latest$/, '');
  return n(a) === n(b);
}

/** The hide list as the text area shows it: one name per line, trimmed, repeats kept once. */
export function parseNames(text: string): string[] {
  const out: string[] = [];
  for (const line of text.split(/\r?\n/)) {
    const n = line.trim();
    if (n && !out.some((x) => sameName(x, n))) out.push(n);
  }
  return out;
}

/** The hide list with this model added (nothing changes when it is on already). */
export function hide(list: readonly string[], m: Pick<ModelNameView, 'model'>): string[] {
  return list.some((x) => sameName(x, m.model)) ? [...list] : [...list, m.model];
}

/** The hide list without any name that stands for this model: its server's name, its id, the name it goes by in the app. */
export function show(list: readonly string[], m: Pick<ModelNameView, 'id' | 'model' | 'alias' | 'defaultName'>): string[] {
  return list.filter((x) => ![m.model, m.id, m.alias ?? '', m.defaultName].some((n) => n && sameName(x, n)));
}

/** A change to the routine-work list: add a model at the end, move one up or down a place, or take one off. */
export type RoutineEdit = { add: string } | { up: string } | { down: string } | { remove: string };

/** The routine-work list after one change. Adding a model already on it, or past `max`, changes nothing. */
export function routineEdit(list: readonly string[], edit: RoutineEdit, max: number): string[] {
  const out = [...list];
  if ('add' in edit) return out.includes(edit.add) || out.length >= max ? out : [...out, edit.add];
  if ('remove' in edit) return out.filter((x) => x !== edit.remove);
  const id = 'up' in edit ? edit.up : edit.down;
  const i = out.indexOf(id);
  const j = 'up' in edit ? i - 1 : i + 1;
  if (i < 0 || j < 0 || j >= out.length) return out;
  [out[i], out[j]] = [out[j]!, out[i]!];
  return out;
}

/** What can be added to the routine-work list: the listed models that can chat and are not on it yet. */
export function routineOptions(models: readonly ModelNameView[], list: readonly string[]): { value: string; title: string }[] {
  return models.filter((m) => m.hiddenBy !== 'cannot-chat' && !list.includes(m.id)).map((m) => ({ value: m.id, title: `${m.alias ?? m.defaultName} (${m.server})` }));
}

/** How a routine-work entry reads: the model's name and server, or its id and a note when the servers no longer list it. */
export function routineLabel(id: string, models: readonly ModelNameView[]): { title: string; description: string } {
  const m = models.find((x) => x.id === id);
  return m ? { title: m.alias ?? m.defaultName, description: m.server } : { title: id, description: "Not on any server's last list: Check servers, or take it off" };
}

/** What a model's row says about being hidden, or null when it is shown. */
export function hiddenText(m: Pick<ModelNameView, 'hidden' | 'hiddenBy'>): string | null {
  if (!m.hidden) return null;
  return m.hiddenBy === 'cannot-chat' ? 'hidden: only makes embeddings (memory search still uses it)' : 'hidden: on your list';
}

/** "Between 8,192 and 262,144 (default 65,536)". */
export function rangeText(range: Range, unit = ''): string {
  const f = (n: number) => `${n.toLocaleString('en-US')}${unit}`;
  return `Between ${f(range.min)} and ${f(range.max)} (default ${f(range.default)})`;
}
