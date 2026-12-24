// The dev fake host's local model ops (Settings → Local models and the model picker in a plain
// browser). Like the real host it asks no server until told to: `local` in the catalogue stays
// empty until a refresh, and the keys are kept only as flags. Nothing here makes a network call.
// Dev builds only.

import { ApiError } from '../api/client.ts';
import type { LocalModelInfo, OffServer } from '../api/types.ts';
import type { LocalModelsState, ServerView, SourceModels } from '../settings/localmodels/model.ts';
import type { FakeOpHandler } from './fakeHost.ts';

type Server = Omit<ServerView, 'reachable' | 'note'>;

/** What each made-up server lists, and whether it answers. The "office" one never does. */
/** `embeddingOnly` marks a model its server says cannot chat. */
type Shelved = Omit<LocalModelInfo, 'server' | 'kind' | 'reachable' | 'startable' | 'hidden' | 'bestFor'> & { embeddingOnly?: boolean };
const SHELF: Record<string, { answers: boolean; models: Shelved[] }> = {
  strata: {
    answers: true,
    models: [
      { id: 'local/strata/qwen3.8-flash-next-iq3_s', model: 'qwen3.8-flash-next-iq3_s', name: 'Qwen 3.8 Flash Next', contextTokens: 262144, loaded: true },
      { id: 'local/strata/qwen3.8-coder-iq3_s', model: 'qwen3.8-coder-iq3_s', name: 'Qwen 3.8 Coder', contextTokens: 131072, loaded: false },
    ],
  },
  ollama: {
    answers: true,
    models: [
      { id: 'local/ollama/llama3.2:3b', model: 'llama3.2:3b', name: 'Llama 3.2 3B', contextTokens: 131072, sizeBytes: 2_000_000_000, loaded: false },
      { id: 'local/ollama/qwen3.5:4b', model: 'qwen3.5:4b', name: 'Qwen 3.5 4B', contextTokens: 65536, sizeBytes: 3_400_000_000, loaded: false },
      { id: 'local/ollama/nomic-embed-text', model: 'nomic-embed-text', name: 'Nomic Embed Text', contextTokens: 8192, sizeBytes: 274_000_000, loaded: false, embeddingOnly: true },
    ],
  },
  office: { answers: false, models: [{ id: 'local/office/qwen3:30b-a3b', model: 'qwen3:30b-a3b', name: 'Qwen 3 30B', contextTokens: 40960 }] },
  // A llama.cpp server Helm starts when a chat needs it: down until then, its model offered as startable.
  llama: { answers: false, models: [{ id: 'local/llama/example-30b-q4_k_m', model: 'example-30b-q4_k_m', name: 'Example 30B', contextTokens: 131072, loaded: false }] },
};

/** The line Helm ships for the models it was written for, as the host does: Qwen 4 and newer at 14B
 *  or more (or no size given), and Glimmer. The picker says "Runs on this PC" for the rest. */
const defaultBestFor = (model: string): string | undefined => {
  const qwen = /^qwen(\d+)(?:\.\d+)?\b(?:.*?(\d+(?:\.\d+)?)b\b)?/i.exec(model);
  if (qwen && Number(qwen[1]) >= 4 && (qwen[2] === undefined || Number(qwen[2]) >= 14)) return 'Best for coding and long-running tasks';
  return /^glimmer/i.test(model) ? 'Best for everyday tasks' : undefined;
};

/** A llama.cpp server Helm starts itself: set to, with its program and model file named. */
const managed = (s: { kind: string; autoStart: boolean; program?: string; modelFile?: string }) => s.kind === 'llamacpp' && s.autoStart && !!s.program && !!s.modelFile;

/** Launch options the host refuses: Helm sets the model, address and key itself, and never lets a server download. */
const refusedOption = (args: string) => args.split(/\s+/).find((w) => /^(-m|-md|-mu|-dr|--host|--port|--api-key(-file)?|-hf\S*|--hf\S*|--model\S*)(=|$)/.test(w) || /^LLAMA_ARG_\S*(PORT|HOST|MODEL|HF|URL)\S*=/.test(w));

const here = (url: string) => /^http:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?(\/|$)/.test(url.trim());

/** The local models as the catalogue holds them: nothing until a refresh has asked the servers. */
export interface LocalCatalogue {
  local(): LocalModelInfo[];
  /** The servers that are set up but switched off: the picker names each in one greyed row. */
  off(): OffServer[];
}

/** What the graphics-card lock fake (fake-gpu.ts) reads from these settings. */
export interface GpuSource {
  anyLocal(): boolean;
  liftMinutes(): number;
  restartTask(): string | undefined;
}

export function localModelsFakeOps(): { prefixes: string[]; handler: FakeOpHandler; catalogue: LocalCatalogue; gpu: GpuSource } {
  const servers: Server[] = [
    { id: 'strata', name: 'Strata', kind: 'strata', baseUrl: 'http://127.0.0.1:8081', enabled: true, model: 'qwen3.8-flash', autoStart: true, hasKey: false },
    { id: 'ollama', name: 'Ollama', kind: 'ollama', baseUrl: 'http://127.0.0.1:8082', enabled: true, autoStart: true, hasKey: false },
    { id: 'office', name: 'Ollama (office)', kind: 'ollama', baseUrl: 'http://127.0.0.1:8083', enabled: true, autoStart: true, hasKey: false },
    { id: 'llama', name: 'llama.cpp', kind: 'llamacpp', baseUrl: 'http://127.0.0.1:8084', enabled: true, autoStart: true, hasKey: false, program: 'C:/llama/llama-server.exe', modelFile: 'C:/models/example-30b-q4_k_m.gguf' },
  ];
  const settings = { ollamaContext: 65536, keepAliveMinutes: 15, strataNeedGb: 12, tools: 'lean' as const, compareWith: 'sonnet' as 'opus' | 'sonnet' | 'haiku', games: [] as string[], gameLiftMinutes: 5, restartTask: undefined as string | undefined, pauseFile: undefined as string | undefined };
  /** The names the user gave models, by id. */
  const aliases = new Map<string, string>();
  /** What each model works well up to (tokens), and which model to suggest when a chat outgrows it; both only as the user set them. */
  const comfort = new Map<string, number>();
  const ceilings = new Map<string, number>();
  const bestFor = new Map<string, string>();
  const stepUp = new Map<string, string>();
  /** The hide list, and each model's two scripts (none until one is set). */
  let hidden: string[] = [];
  /** The models each place a chat starts from opens on, in order, with the effort each runs at. */
  let sourceModels: SourceModels = { app: [], telegram: [], speakers: [], voice: [], schedules: [] };
  const scripts = new Map<string, { before: string; after: string }>();
  const norm = (n: string) => n.trim().toLowerCase().replace(/:latest$/, '');
  const hiddenBy = (m: Shelved, name: string): 'list' | 'cannot-chat' | undefined =>
    hidden.some((h) => [m.id, m.model, name].some((n) => norm(n) === norm(h))) ? 'list' : m.embeddingOnly ? 'cannot-chat' : undefined;
  const ranges = {
    chatCapRange: { min: 0, max: 12, default: 3 },
    ollamaContextRange: { min: 8192, max: 262144, default: 65536 },
    keepAliveRange: { min: 1, max: 240, default: 15 },
    strataNeedRange: { min: 4, max: 48, default: 12 },
    gameLiftRange: { min: 1, max: 60, default: 5 },
    comfortRange: { min: 1000, max: 2000000, default: 0 },
    ceilingRange: { min: 4096, max: 2000000, default: 0 },
  };
  /** Which servers have been asked, and what they said; empty until a refresh or a test. */
  const asked = new Map<string, boolean>();
  let cached: LocalModelInfo[] = [];

  const view = (): LocalModelsState => ({
    servers: servers.map((s) => {
      const answered = asked.get(s.id);
      const note = managed(s) ? `${s.name} is not running. Helm starts it when a chat needs it.` : 'Nothing answered at that address. Check that the server is running.';
      return { ...s, ...(answered === undefined ? {} : { reachable: answered }), ...(answered === false ? { note } : {}) };
    }),
    ...settings,
    ...ranges,
    modelNames: allRows().map((m) => {
      const shelved = SHELF[m.id.split('/')[1]!]?.models.find((x) => x.id === m.id);
      const by = shelved ? hiddenBy(shelved, m.name) : undefined;
      return { id: m.id, model: m.model, server: m.server, defaultName: shelved?.name ?? m.model, ...(aliases.has(m.id) ? { alias: aliases.get(m.id)! } : {}), ...(comfort.has(m.id) ? { comfortTokens: comfort.get(m.id)! } : {}), ...(stepUp.has(m.id) ? { stepUp: stepUp.get(m.id)! } : {}), ...(ceilings.has(m.id) ? { ceilingTokens: ceilings.get(m.id)! } : {}), ...(bestFor.has(m.id) ? { bestFor: bestFor.get(m.id)! } : {}), defaultBestFor: defaultBestFor(m.model) ?? '', hidden: by !== undefined, ...(by ? { hiddenBy: by } : {}), beforeScript: scripts.get(m.id)?.before ?? '', afterScript: scripts.get(m.id)?.after ?? '' };
    }),
    aliasMax: 40,
    bestForMax: 80,
    hidden,
    sourceModels,
    sourceMax: 4,
    scriptMax: 4000,
  });

  const allRows = (): LocalModelInfo[] => rows();

  const rows = (): LocalModelInfo[] =>
    servers
      .filter((s) => s.enabled)
      .flatMap((s) =>
        (SHELF[s.id]?.models ?? []).map(({ embeddingOnly: _embeddingOnly, ...m }) => ({
          ...m,
          hidden: hiddenBy(SHELF[s.id]!.models.find((x) => x.id === m.id)!, aliases.get(m.id) ?? m.name) !== undefined,
          ...(comfort.has(m.id) ? { comfortTokens: comfort.get(m.id)! } : {}),
          ...(stepUp.has(m.id) ? { stepUp: stepUp.get(m.id)! } : {}),
          name: aliases.get(m.id) ?? m.name,
          bestFor: bestFor.get(m.id) ?? defaultBestFor(m.model) ?? 'Runs on this PC',
          server: s.name,
          kind: s.kind,
          reachable: SHELF[s.id]?.answers === true,
          // A Strata, or a llama.cpp server Helm starts, keeps its rows choosable while it is down.
          startable: ((s.kind === 'strata' && s.autoStart) || managed(s)) && SHELF[s.id]?.answers !== true,
        })),
      );

  const handler: FakeOpHandler = (op, a, ctx) => {
    const changed = () => ctx.emit({ kind: 'local_models' });
    switch (op) {
      case 'local_models_state':
        return view();
      case 'local_models_refresh':
        for (const s of servers) if (s.enabled) asked.set(s.id, SHELF[s.id]?.answers === true);
        cached = rows();
        return { models: cached, notes: [] };
      // The model picker's check: the same answer after a moment, so its "checking" line shows.
      // Nothing in the fake starts a server either way.
      case 'local_models_check':
        for (const s of servers) if (s.enabled) asked.set(s.id, SHELF[s.id]?.answers === true);
        cached = rows();
        return new Promise((resolve) => setTimeout(() => resolve({ models: cached, notes: [] }), 700));
      case 'local_models_save': {
        if (Array.isArray(a.servers)) {
          const next: Server[] = [];
          for (const x of a.servers as Partial<Server>[]) {
            const old = servers.find((s) => s.id === x.id);
            if (old && x.kind && x.kind !== old.kind) throw new ApiError('refused', `${old.name} is ${old.kind}; a server's kind cannot be changed. Remove it and add a new one.`);
            if (!String(x.name ?? '').trim()) throw new ApiError('refused', 'Every server needs a name.');
            if (!here(String(x.baseUrl ?? ''))) throw new ApiError('refused', 'A local model server must be on this machine and use plain http (127.0.0.1, localhost or ::1).');
            if (x.kind === 'llamacpp') {
              if (x.program && !/^[a-z]:[\\/].*\.exe$/i.test(x.program)) throw new ApiError('refused', "The program must be a full path to the server's .exe on this machine.");
              if (x.program && !x.modelFile) throw new ApiError('refused', 'A llama.cpp server Helm starts needs its model file as well as its program.');
              if (x.modelFile && !/^[a-z]:[\\/].*\.gguf$/i.test(x.modelFile)) throw new ApiError('refused', 'The model file must be a full path to a .gguf file on this machine.');
              const bad = x.args ? refusedOption(x.args) : undefined;
              if (bad) throw new ApiError('refused', `The launch options can't hold ${bad.split('=')[0]}: Helm sets the model, address and key itself, and never lets a server download a model.`);
            }
            const id = old?.id ?? String(x.name).toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') + (servers.some((s) => s.id === String(x.name).toLowerCase()) ? '-2' : '');
            next.push({
              id,
              name: String(x.name).trim(),
              kind: x.kind ?? 'ollama',
              baseUrl: String(x.baseUrl).trim(),
              enabled: x.enabled !== false,
              autoStart: x.autoStart !== false,
              hasKey: old?.hasKey ?? false,
              ...(x.model ? { model: x.model } : {}),
              ...('folder' in x && x.folder ? { folder: x.folder } : {}),
              ...('preset' in x && x.preset ? { preset: x.preset } : {}),
              ...(x.chatCap != null ? { chatCap: Number(x.chatCap) } : {}),
              ...(x.kind === 'llamacpp' && x.program ? { program: x.program } : {}),
              ...(x.kind === 'llamacpp' && x.modelFile ? { modelFile: x.modelFile } : {}),
              ...(x.kind === 'llamacpp' && x.draftFile ? { draftFile: x.draftFile } : {}),
              ...(x.kind === 'llamacpp' && x.args ? { args: x.args } : {}),
              ...(x.kind === 'llamacpp' && x.needGb != null ? { needGb: Number(x.needGb) } : {}),
            });
          }
          servers.splice(0, servers.length, ...next);
          for (const id of [...asked.keys()]) if (!servers.some((s) => s.id === id)) asked.delete(id);
        }
        const num = (v: unknown, r: { min: number; max: number }, what: string) => {
          if (typeof v !== 'number' || v < r.min || v > r.max) throw new ApiError('refused', `${what} must be between ${r.min} and ${r.max}.`);
          return v;
        };
        if (a.ollamaContext !== undefined) settings.ollamaContext = num(a.ollamaContext, ranges.ollamaContextRange, 'The context size');
        if (a.keepAliveMinutes !== undefined) settings.keepAliveMinutes = num(a.keepAliveMinutes, ranges.keepAliveRange, 'The keep-alive time');
        if (a.strataNeedGb !== undefined) settings.strataNeedGb = num(a.strataNeedGb, ranges.strataNeedRange, 'The memory figure');
        if (a.tools === 'lean' || a.tools === 'full') settings.tools = a.tools as 'lean';
        if (a.compareWith === 'opus' || a.compareWith === 'sonnet' || a.compareWith === 'haiku') settings.compareWith = a.compareWith;
        if (Array.isArray(a.games)) {
          const games = (a.games as unknown[]).map((g) => String(g).trim()).filter(Boolean);
          if (games.length > 20) throw new ApiError('refused', 'At most 20 games can be listed.');
          if (games.some((g) => /[\\/]/.test(g))) throw new ApiError('refused', 'List a game by its program name, such as game.exe, not a path.');
          const named = games.map((g) => (/\.exe$/i.test(g) ? g : `${g}.exe`));
          settings.games = named.filter((g, i) => named.findIndex((x) => x.toLowerCase() === g.toLowerCase()) === i);
        }
        if (a.aliases && typeof a.aliases === 'object') {
          for (const [id, text] of Object.entries(a.aliases as Record<string, unknown>)) {
            const name = String(text).trim();
            if (!id.startsWith('local/')) throw new ApiError('refused', 'That is not a local model.');
            if (name.length > 40) throw new ApiError('refused', "A model's name must be one line of text, up to 40 characters.");
            if (name) aliases.set(id, name);
            else aliases.delete(id);
          }
          cached = cached.length ? rows() : cached;
        }
        if (a.comfort && typeof a.comfort === 'object') {
          for (const [id, v] of Object.entries(a.comfort as Record<string, unknown>)) {
            const n = Number(v);
            if (!id.startsWith('local/')) throw new ApiError('refused', 'That is not a local model.');
            if (!Number.isInteger(n) || (n !== 0 && (n < 1000 || n > 2000000))) throw new ApiError('refused', 'The size a model works well up to must be between 1000 and 2000000 (0 clears it).');
            if (n === 0) comfort.delete(id);
            else comfort.set(id, n);
          }
          cached = cached.length ? rows() : cached;
        }
        if (a.ceilings && typeof a.ceilings === 'object') {
          for (const [id, v] of Object.entries(a.ceilings as Record<string, unknown>)) {
            const n = Number(v);
            if (!id.startsWith('local/')) throw new ApiError('refused', 'That is not a local model.');
            if (!Number.isInteger(n) || (n !== 0 && (n < 4096 || n > 2000000))) throw new ApiError('refused', 'The largest context a model can hold must be a whole number from 4096 to 2000000 (0 clears it).');
            if (n === 0) ceilings.delete(id);
            else ceilings.set(id, n);
          }
          cached = cached.length ? rows() : cached;
        }
        if (a.bestFor && typeof a.bestFor === 'object') {
          for (const [id, text] of Object.entries(a.bestFor as Record<string, unknown>)) {
            const line = String(text).trim();
            if (!id.startsWith('local/')) throw new ApiError('refused', 'That is not a local model.');
            if (line.length > 80) throw new ApiError('refused', 'What a model is best for must be one line of text, up to 80 characters.');
            if (line) bestFor.set(id, line);
            else bestFor.delete(id);
          }
          cached = cached.length ? rows() : cached;
        }
        if (a.stepUp && typeof a.stepUp === 'object') {
          for (const [id, t] of Object.entries(a.stepUp as Record<string, unknown>)) {
            const target = String(t).trim();
            if (!id.startsWith('local/')) throw new ApiError('refused', 'That is not a local model.');
            if (target && !target.startsWith('local/')) throw new ApiError('refused', 'A suggested model must be a local model id, like local/<server>/<model>.');
            if (target === id) throw new ApiError('refused', 'A model cannot be suggested in place of itself.');
            if (target) stepUp.set(id, target);
            else stepUp.delete(id);
          }
          cached = cached.length ? rows() : cached;
        }
        if (a.gameLiftMinutes !== undefined) settings.gameLiftMinutes = num(a.gameLiftMinutes, ranges.gameLiftRange, 'The wait after a game closes');
        if (Array.isArray(a.hidden)) {
          const names = (a.hidden as unknown[]).map((n) => String(n).trim()).filter(Boolean);
          if (names.length > 64) throw new ApiError('refused', 'At most 64 names can be hidden.');
          hidden = names.filter((n, i) => names.findIndex((x) => norm(x) === norm(n)) === i);
          cached = cached.length ? rows() : cached;
        }
        if (a.sourceModels !== undefined) {
          // The whole set is replaced together, as the host does: a source left out is emptied.
          if (!a.sourceModels || typeof a.sourceModels !== 'object') throw new ApiError('refused', 'localSourceModels is an object of {app, telegram, speakers, voice, schedules}.');
          const given = a.sourceModels as Record<string, unknown>;
          const next: SourceModels = { app: [], telegram: [], speakers: [], voice: [], schedules: [] };
          for (const key of Object.keys(next) as (keyof SourceModels)[]) {
            const list = (Array.isArray(given[key]) ? given[key] : []) as { model?: unknown; effort?: unknown }[];
            if (list.length > 4) throw new ApiError('refused', `At most 4 models can be listed for ${key}.`);
            for (const e of list) {
              const model = String(e?.model ?? '').trim();
              if (!model || /\s/.test(model) || (model.startsWith('local/') && !/^local\/[^/]+\/.+/.test(model)))
                throw new ApiError('refused', `A model listed for ${key} must be a Claude model id or a local model id (local/<server>/<model>), not "${model}".`);
              const effort = e.effort == null ? null : String(e.effort);
              if (effort !== null && !['low', 'medium', 'high', 'xhigh', 'max'].includes(effort)) throw new ApiError('refused', `An effort listed for ${key} must be low, medium, high, xhigh or max, not "${effort}".`);
              const server = model.startsWith('local/') ? model.split('/')[1]! : null;
              if (server && !servers.some((x) => x.id === server)) throw new ApiError('refused', `There is no local model server "${server}" for a model listed for ${key}.`);
              if (!next[key].some((x) => x.model === model)) next[key].push({ model, effort });
            }
          }
          sourceModels = next;
        }
        if (a.scripts && typeof a.scripts === 'object') {
          for (const [id, v] of Object.entries(a.scripts as Record<string, { before?: unknown; after?: unknown }>)) {
            if (!id.startsWith('local/')) throw new ApiError('refused', 'That is not a local model.');
            const [before, after] = [String(v.before ?? ''), String(v.after ?? '')];
            if (before.length > 4000 || after.length > 4000) throw new ApiError('refused', 'A script must be text of up to 4000 characters, without control characters other than line breaks.');
            if (before.trim() || after.trim()) scripts.set(id, { before, after });
            else scripts.delete(id);
          }
        }
        if (typeof a.restartTask === 'string') settings.restartTask = a.restartTask.trim() || undefined;
        if (typeof a.pauseFile === 'string') {
          const f = a.pauseFile.trim();
          if (f && !/^([a-z]:[\\/]|\\\\)/i.test(f)) throw new ApiError('refused', 'The pause file needs a full path on this computer.');
          settings.pauseFile = f || undefined;
        }
        changed();
        return view();
      }
      case 'local_server_key_set': {
        const s = servers.find((x) => x.id === a.serverId);
        if (!s) throw new ApiError('not_found', 'No such server.');
        if (!String(a.key ?? '').trim()) throw new ApiError('refused', 'Paste the key first.');
        s.hasKey = true;
        changed();
        return view();
      }
      case 'local_server_key_forget': {
        const s = servers.find((x) => x.id === a.serverId);
        if (!s) throw new ApiError('not_found', 'No such server.');
        s.hasKey = false;
        changed();
        return view();
      }
      case 'local_server_test': {
        const s = servers.find((x) => x.id === a.serverId);
        if (!s) throw new ApiError('not_found', 'No such server.');
        const shelf = SHELF[s.id];
        asked.set(s.id, shelf?.answers === true);
        changed();
        return shelf?.answers
          ? { ok: true, message: `${s.name} answered and lists ${shelf.models.length} model${shelf.models.length === 1 ? '' : 's'}.`, models: shelf.models.length }
          : { ok: false, message: `Nothing answered at ${s.baseUrl}. Check that ${s.name} is running.` };
      }
      default:
        throw new ApiError('unknown_op', op);
    }
  };
  return {
    prefixes: ['local_models_', 'local_server_'],
    handler,
    catalogue: { local: () => cached, off: () => servers.filter((s) => !s.enabled).map((s) => ({ id: s.id, name: s.name })) },
    gpu: { anyLocal: () => servers.some((s) => s.enabled), liftMinutes: () => settings.gameLiftMinutes, restartTask: () => settings.restartTask },
  };
}
