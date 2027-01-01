// The dev fake host's pay-as-you-go ops: Settings → Pay as you go, the picker's section and the card
// of a run of clips and pictures. A key is kept only as a flag, like the real host, which never
// returns it. Nothing is sent anywhere and nothing costs anything. Dev builds only.

import { ApiError } from '../api/client.ts';
import type { PaidModelInfo, PaidRun, PaidRunItem, PaidService, PaidView } from '../api/paid.ts';
import type { FileView } from '../api/panel.ts';
import type { FakeOpHandler } from './fakeHost.ts';

type Emit = (payload: unknown) => void;
type Listed = Omit<PaidModelInfo, 'id' | 'ready'>;

const MODELS: Record<string, Listed> = {
  'openrouter/z-ai/glm-5.2': { name: 'GLM 5.2', maker: 'Z.ai', inputUsdPerM: 1.4, outputUsdPerM: 4.4, contextTokens: 202_752, vision: false },
  'openrouter/moonshotai/kimi-k3': { name: 'Kimi K3', maker: 'Moonshot AI', inputUsdPerM: 0.6, outputUsdPerM: 2.5, contextTokens: 262_144, vision: true },
  'openrouter/openai/gpt-5.5': { name: 'GPT-5.5', maker: 'OpenAI', inputUsdPerM: 2.5, outputUsdPerM: 15, contextTokens: 1_050_000, vision: true },
  'openrouter/google/gemini-3.5-flash': { name: 'Gemini 3.5 Flash', maker: 'Google', inputUsdPerM: 0.3, outputUsdPerM: 2.5, contextTokens: 1_048_576, vision: true },
  'openrouter/deepseek/deepseek-v4': { name: 'DeepSeek V4', maker: 'DeepSeek', inputUsdPerM: 0.28, outputUsdPerM: 0.42, contextTokens: 163_840, vision: false },
  'openrouter/mistralai/devstral-3-small': { name: 'Devstral 3 Small', maker: 'Mistral', inputUsdPerM: 0.075, outputUsdPerM: 0.3, contextTokens: 131_072, vision: false },
  'openrouter/qwen/qwen4-coder': { name: 'Qwen4 Coder', maker: 'Qwen', inputUsdPerM: 0.22, outputUsdPerM: 0.95, contextTokens: 262_144, vision: false },
  'openrouter/x-ai/grok-5-fast': { name: 'Grok 5 Fast', maker: 'xAI', inputUsdPerM: 0.2, outputUsdPerM: 1.5, contextTokens: 2_000_000, vision: true },
};

const PICTURE = `<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="960" viewBox="0 0 1280 960"><defs><linearGradient id="s" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#28466b"/><stop offset=".6" stop-color="#e39a63"/></linearGradient></defs><rect width="1280" height="960" fill="url(#s)"/><circle cx="860" cy="560" r="90" fill="#ffe3b0"/><rect y="600" width="1280" height="360" fill="#1d3a4f"/><path d="M420 640h260l-50 70H470zM545 360v270h-120zM560 400v230h90z" fill="#f4ead8"/></svg>`;

/** A two-second moving clip drawn in the page, so the player has something real to play. */
let clip: Promise<string> | null = null;
function demoClip(): Promise<string> {
  clip ??= new Promise((resolve) => {
    const canvas = Object.assign(document.createElement('canvas'), { width: 640, height: 360 });
    const g = canvas.getContext('2d')!;
    const recorder = new MediaRecorder(canvas.captureStream(30), { mimeType: 'video/webm' });
    const parts: Blob[] = [];
    recorder.ondataavailable = (e) => parts.push(e.data);
    recorder.onstop = () => resolve(URL.createObjectURL(new Blob(parts, { type: 'video/webm' })));
    const began = performance.now();
    const draw = () => {
      const t = (performance.now() - began) / 2000;
      g.fillStyle = '#28466b';
      g.fillRect(0, 0, 640, 360);
      g.fillStyle = '#ffe3b0';
      g.beginPath();
      g.arc(80 + t * 480, 190 - Math.sin(t * Math.PI) * 90, 34, 0, 7);
      g.fill();
      g.fillStyle = '#1d3a4f';
      g.fillRect(0, 230, 640, 130);
      if (t < 1) requestAnimationFrame(draw);
      else recorder.stop();
    };
    recorder.start();
    draw();
  });
  return clip;
}

export interface PaidFake {
  prefixes: string[];
  handler: FakeOpHandler;
  /** The picker's section. */
  catalogue: () => PaidModelInfo[];
  /** A run a chat asked for, moving by itself from waiting to done. "waiting", "making", "declined"
   *  or "stopped" in the prompt leaves it there; "fail" fails one item, "one" makes a single clip. */
  start: (chatId: string, prompt: string, emit: Emit) => { runId: string; state: PaidRun['state']; priceUsd: number };
  /** A finished file of a run, as the side panel's file_read answers it; null for any other path. */
  file: (path: string) => Promise<FileView> | null;
  /** The bytes of a finished picture; null for any other path. */
  picture: (path: string) => { mime: string; bytes: string } | null;
}

const FOLDERS = { video: 'C:\\Users\\you\\Videos\\Helm', image: 'C:\\Users\\you\\Pictures\\Helm' } as const;
const isOurs = (path: string) => Object.values(FOLDERS).some((f) => path.startsWith(`${f}\\`));

export function paidFakeOps(): PaidFake {
  const keys = { openrouter: false, fal: false };
  const state = { limit: 25, chatsMayUse: false, folder: '', models: Object.keys(MODELS).slice(0, 6) };
  const runs = new Map<string, { chatId: string; run: PaidRun; timers: ReturnType<typeof setTimeout>[] }>();
  const info = (id: string): PaidModelInfo => ({ id, ...MODELS[id]!, ready: keys.openrouter });
  const view = (): PaidView => ({
    hasTextKey: keys.openrouter,
    hasMediaKey: keys.fal,
    monthlyLimitUsd: state.limit,
    spentUsd: keys.openrouter || keys.fal ? 3.2 : 0,
    reservedUsd: 0,
    chatsMayUse: state.chatsMayUse,
    models: state.models.map(info),
    outputFolder: state.folder,
    defaultVideoFolder: FOLDERS.video,
    defaultPictureFolder: FOLDERS.image,
    recent:
      keys.openrouter || keys.fal
        ? [
            { at: Date.now() - 12 * 60_000, what: 'Kling 4, 5 s at 1080p', usd: 1.18, estimated: false, chatId: 'fake', chatTitle: 'Harbour film' },
            { at: Date.now() - 3 * 3_600_000, what: 'GLM 5.2', usd: 0.042, estimated: true, chatId: 'fake', chatTitle: 'Overnight board cleanup' },
            { at: Date.now() - 26 * 3_600_000, what: 'Seedream 5.5, 2K', usd: 0.0525, estimated: false },
          ]
        : [],
  });
  const service = (v: unknown): PaidService => (v === 'fal' ? 'fal' : 'openrouter');
  const own = (a: Record<string, unknown>) => {
    const r = runs.get(String(a.runId));
    if (!r || r.chatId !== a.chatId) throw new ApiError('not_found', 'That run is gone.');
    return r;
  };

  const start: PaidFake['start'] = (chatId, prompt, emit) => {
    const runId = `fake-run-${runs.size + 1}`;
    const item = (index: number, kind: PaidRunItem['kind'], modelName: string, resolution: string, priceUsd: number, text: string, seconds?: number): PaidRunItem => ({ index, kind, modelName, prompt: text, resolution, priceUsd, state: 'waiting', ...(seconds ? { seconds } : {}) });
    const all = [
      item(0, 'video', 'Kling 4', '1080p', 1.18, 'The boat drifts out of the harbour as the sun comes up, slow push in, gulls crossing left to right', 5),
      item(1, 'image', 'Seedream 5.5', '2K', 0.05, 'The harbour at dawn, painted in soft gouache'),
      item(2, 'video', 'Seedance 2.6', '720p', 2.02, 'A fisher coils a rope on the quay, handheld', 4),
      item(3, 'video', 'Kling 4 Flash', '720p', 0.47, 'Waves against the harbour wall, close', 5),
    ];
    const items = /\bone\b/i.test(prompt) ? all.slice(0, 1) : /\bpair\b/i.test(prompt) ? all.slice(0, 2) : all;
    const run: PaidRun = { runId, title: 'Harbour at dawn', state: 'waiting', priceUsd: items.reduce((sum, i) => sum + i.priceUsd, 0), items };
    const timers: ReturnType<typeof setTimeout>[] = [];
    runs.set(runId, { chatId, run, timers });
    const later = (ms: number, change: () => void) =>
      timers.push(
        setTimeout(() => {
          change();
          emit({ kind: 'paid', chatId });
        }, ms),
      );
    const finish = (i: PaidRunItem) => {
      const failed = /fail/i.test(prompt) && i.index === items.length - 1;
      i.state = failed ? 'failed' : 'ready';
      i.endedAt = Date.now();
      if (failed) i.error = `${i.modelName} refused the start picture: its shorter side is under 300 pixels. Nothing was charged.`;
      else i.path = `${FOLDERS[i.kind]}\\harbour-${i.index + 1}.${i.kind === 'video' ? 'webm' : 'png'}`;
      if (items.every((x) => x.state === 'ready' || x.state === 'failed')) run.state = 'done';
    };
    if (/waiting/i.test(prompt)) return { runId, state: run.state, priceUsd: run.priceUsd };
    if (/declined/i.test(prompt)) {
      later(50, () => (run.state = 'declined'));
      return { runId, state: 'waiting', priceUsd: run.priceUsd };
    }
    const holds = /making|stopped/i.test(prompt);
    later(1500, () => {
      run.state = 'making';
      items.forEach((i, n) => {
        i.state = n === 3 ? 'queued' : n === 2 ? 'uploading' : 'making';
        i.startedAt = Date.now() - (holds ? 83_000 : 0);
      });
    });
    items.forEach((i, n) => {
      if (!holds || n === 1) later(3000 + n * 700, () => finish(i));
    });
    if (/stopped/i.test(prompt)) later(4500, () => stop(run));
    return { runId, state: 'waiting', priceUsd: run.priceUsd };
  };
  const stop = (run: PaidRun) => {
    run.state = 'stopped';
    for (const i of run.items) if (i.state !== 'ready' && i.state !== 'failed') i.state = 'stopped';
  };

  const handler: FakeOpHandler = (op, a, ctx) => {
    const changed = () => {
      ctx.emit({ kind: 'paid' });
      return view();
    };
    switch (op) {
      case 'paid_get':
        return view();
      case 'paid_save':
        if (typeof a.monthlyLimitUsd === 'number') state.limit = a.monthlyLimitUsd;
        if (typeof a.chatsMayUse === 'boolean') state.chatsMayUse = a.chatsMayUse;
        if (Array.isArray(a.models)) state.models = (a.models as string[]).filter((id) => MODELS[id]);
        if (typeof a.outputFolder === 'string') {
          if (a.outputFolder.startsWith('\\\\')) throw new ApiError('bad_args', 'Choose a folder on this PC, not a network share.');
          state.folder = a.outputFolder;
        }
        return changed();
      case 'paid_set_key':
        if (!/^\S{8,300}$/.test(String(a.key ?? ''))) throw new ApiError('bad_args', 'That does not look like a key: it should be one run of letters and digits with no spaces.');
        keys[service(a.service)] = true;
        return changed();
      case 'paid_forget_key':
        keys[service(a.service)] = false;
        return changed();
      case 'paid_test':
        return service(a.service) === 'fal' ? { ok: true, message: 'fal.ai accepted the key.' } : { ok: true, message: 'OpenRouter accepted the key. $18.40 of credit is left.' };
      case 'paid_models_search': {
        const q = String(a.query ?? '').toLowerCase();
        return { models: Object.keys(MODELS).filter((id) => `${id} ${MODELS[id]!.name} ${MODELS[id]!.maker}`.toLowerCase().includes(q)).map(info) };
      }
      case 'paid_run_get':
        return structuredClone(own(a).run);
      case 'paid_run_stop': {
        const r = own(a);
        r.timers.forEach(clearTimeout);
        stop(r.run);
        ctx.emit({ kind: 'paid', chatId: r.chatId });
        return structuredClone(r.run);
      }
      default:
        throw new ApiError('unknown_op', op);
    }
  };
  return {
    prefixes: ['paid_'],
    handler,
    catalogue: () => state.models.map(info),
    start,
    file: (path) => (isOurs(path) && path.endsWith('.webm') ? demoClip().then((url) => ({ path, kind: 'video', size: 1, mime: 'video/webm', url, truncated: false })) : null),
    picture: (path) => (isOurs(path) ? { mime: 'image/svg+xml', bytes: btoa(PICTURE) } : null),
  };
}
