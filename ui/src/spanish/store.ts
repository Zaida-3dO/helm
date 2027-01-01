// The UI store for the Spanish layer: each chat's state, each shown row's rendering, the reader's
// per-row toggles, and the batched asking. The host's `spanish` events are signals; this store
// re-reads through the ops. Nothing here is ever written into a chat: a rendering is display only.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { esOps, type EsActive, type EsChatMode, type EsOps, type EsRendering, type EsSettings, type EsWordInfoRow, type EsWordMeaning, type SpanishEvent } from './api.ts';
import { NO_FLAGS, nextFourAm, originalFor, wantsRendering, type RowFlags } from './model.ts';
import { ViewTracker, runTracker } from './views.ts';

type Listener = () => void;

export const BATCH_MS = 150;
export const BATCH_MAX = 20;
/** After a word crosses the known line, the drawn rows are asked again at most this often. */
export const WORDS_MS = 1000;
/** While a row is still pending, it is asked again at this pace: a missed `spanish` event must
 * not leave its wheel spinning for ever (the host answers with the state it is in now). */
export const PENDING_POLL_MS = 4_000;

/** What one batch of ids is asked with: the options go to the host as given. */
export interface AskOptions {
  force?: boolean;
  again?: boolean;
  mode?: 'full';
}

export interface Timers {
  set: (fn: () => void, ms: number) => unknown;
  clear: (handle: unknown) => void;
}

const REAL_TIMERS: Timers = {
  set: (fn, ms) => setTimeout(fn, ms),
  clear: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

/**
 * Collects the rows that want a rendering and sends them in one call per chat and option set:
 * 150 ms after the first, at most 20 ids a call, each id once.
 */
export class RequestBatcher {
  private readonly groups = new Map<string, { chatId: string; opts: AskOptions; ids: Set<number> }>();
  private handle: unknown = null;
  private readonly send: (chatId: string, ids: number[], opts: AskOptions) => void;
  private readonly timers: Timers;
  private readonly delayMs: number;
  private readonly cap: number;

  constructor(send: (chatId: string, ids: number[], opts: AskOptions) => void, timers: Timers = REAL_TIMERS, delayMs: number = BATCH_MS, cap: number = BATCH_MAX) {
    this.send = send;
    this.timers = timers;
    this.delayMs = delayMs;
    this.cap = cap;
  }

  add(chatId: string, id: number, opts: AskOptions = {}): void {
    const key = `${chatId}|${opts.force ? 'f' : ''}${opts.again ? 'a' : ''}${opts.mode ?? ''}`;
    let g = this.groups.get(key);
    if (!g) this.groups.set(key, (g = { chatId, opts, ids: new Set() }));
    g.ids.add(id);
    if (this.handle === null) this.handle = this.timers.set(() => this.flush(), this.delayMs);
  }

  flush(): void {
    if (this.handle !== null) this.timers.clear(this.handle);
    this.handle = null;
    const groups = [...this.groups.values()];
    this.groups.clear();
    for (const g of groups) {
      const ids = [...g.ids];
      for (let i = 0; i < ids.length; i += this.cap) this.send(g.chatId, ids.slice(i, i + this.cap), g.opts);
    }
  }
}

export interface StoreDeps {
  api: Api;
  bus: EventBus;
  timers?: Timers;
  now?: () => number;
}

export class SpanishStore {
  readonly ops: EsOps;
  readonly bus: EventBus;
  readonly views: ViewTracker;
  private readonly now: () => number;
  private readonly states = new Map<string, EsActive>();
  private readonly asked = new Set<string>();
  private settingsNow: EsSettings | null = null;
  private readonly renderings = new Map<number, EsRendering>();
  /** The session each shown row belongs to: the host looks a message up in its own session. */
  private readonly rowChat = new Map<number, string>();
  /** The chat in the window each shown row sits in: its state decides whether to ask. */
  private readonly windowChat = new Map<number, string>();
  private readonly mounted = new Map<number, number>();
  private readonly original = new Set<number>();
  private readonly forcedRows = new Set<number>();
  /** The bundled word table's entries, and what sentences' words mean in them: the word card's
   * memory, so a hover is instant and the same sentence is never asked twice. */
  private readonly infos = new Map<string, EsWordInfoRow[]>();
  private readonly infosPending = new Set<string>();
  private readonly meanings = new Map<string, EsWordMeaning>();
  private readonly rowEnglish = new Map<number, string>();
  private readonly rowRevs = new Map<number, number>();
  private readonly chatRevs = new Map<string, number>();
  private readonly listeners = new Set<Listener>();
  private readonly batcher: RequestBatcher;
  private readonly timers: Timers;
  private wordsPending = false;
  private pollHandle: unknown = null;
  private started = false;
  private stopTracker: (() => void) | null = null;
  /** Bumped on every change so a React snapshot read sees a new value. */
  version = 0;
  private settingsRev = 0;

  constructor(deps: StoreDeps) {
    this.ops = esOps(deps.api);
    this.bus = deps.bus;
    this.now = deps.now ?? Date.now;
    this.timers = deps.timers ?? REAL_TIMERS;
    this.batcher = new RequestBatcher((chatId, ids, opts) => this.send(chatId, ids, opts), this.timers);
    this.views = new ViewTracker((e) => void this.ops.events(e).catch(() => undefined), this.now);
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  private bump(): void {
    this.version++;
    for (const l of [...this.listeners]) l();
  }

  private bumpRow(id: number): void {
    this.rowRevs.set(id, (this.rowRevs.get(id) ?? 0) + 1);
  }

  private bumpChat(chatId: string): void {
    this.chatRevs.set(chatId, (this.chatRevs.get(chatId) ?? 0) + 1);
  }

  /** A string that changes when anything this row or its chat shows changes (a React snapshot). */
  rowKey(rowId: number, windowChatId: string): string {
    return `${this.chatRevs.get(windowChatId) ?? 0}.${this.settingsRev}.${this.rowRevs.get(rowId) ?? 0}`;
  }

  state(chatId: string): EsActive | undefined {
    return this.states.get(chatId);
  }

  settings(): EsSettings | null {
    return this.settingsNow;
  }

  rendering(rowId: number): EsRendering | undefined {
    return this.renderings.get(rowId);
  }

  flags(rowId: number): RowFlags {
    return this.original.has(rowId) || this.forcedRows.has(rowId)
      ? { showOriginal: this.original.has(rowId), forced: this.forcedRows.has(rowId) }
      : NO_FLAGS;
  }

  // ---- Reading state ----

  start(): void {
    if (this.started) return;
    this.started = true;
    this.bus.on('spanish', (e) => this.onEvent(e as unknown as SpanishEvent));
    if (typeof window !== 'undefined') this.stopTracker = runTracker(this.views);
  }

  /** Ask for a chat's state (and the person's settings) once; the composer chip and every row call this. */
  watch(chatId: string): void {
    this.start();
    if (this.asked.has(chatId)) return;
    this.asked.add(chatId);
    if (!this.settingsNow) void this.loadSettings();
    void this.loadState(chatId);
  }

  private async loadSettings(): Promise<void> {
    try {
      this.settingsNow = await this.ops.settingsGet();
      this.settingsRev++;
      this.bump();
    } catch {
      // The layer is absent in this build, or the host refused: the chip stays hidden.
    }
  }

  private async loadState(chatId: string): Promise<void> {
    try {
      const was = this.states.get(chatId);
      const now = await this.ops.state(chatId);
      this.states.set(chatId, now);
      this.bumpChat(chatId);
      // A view that just came on should ask again for rows that were told "off" a moment ago.
      if (!was?.active && now.active) this.forgetUnanswered(chatId);
      this.bump();
      if (now.active) this.askMounted(chatId);
    } catch {
      // No such chat, or the layer is absent: the rows stay English.
    }
  }

  private rowsOf(windowChatId: string): number[] {
    return [...this.mounted.keys()].filter((id) => this.windowOf(id) === windowChatId);
  }

  private windowOf(rowId: number): string | undefined {
    return this.windowChat.get(rowId);
  }

  private forgetUnanswered(chatId: string): void {
    for (const id of this.rowsOf(chatId)) {
      const r = this.renderings.get(id);
      if (r && (r.state === 'off' || r.state === 'waiting' || r.state === 'failed')) {
        this.renderings.delete(id);
        this.bumpRow(id);
      }
    }
  }

  private askMounted(chatId: string): void {
    for (const id of this.rowsOf(chatId)) this.want(id, this.rowChat.get(id) ?? chatId, chatId);
  }

  private onEvent(e: SpanishEvent): void {
    if (e.what === 'state') {
      void this.loadSettings();
      for (const id of this.asked) if (!e.chatId || e.chatId === id) void this.loadState(id);
    } else if (e.what === 'rendering') {
      for (const id of e.ids) {
        if (this.rowChat.has(id)) this.refresh(id);
      }
    } else if (e.what === 'words') {
      // A word crossed the known line (or was marked): underlines are worked out at answer time,
      // so the drawn rows are asked again, once a second at most however many events arrive.
      if (this.wordsPending) return;
      this.wordsPending = true;
      this.timers.set(() => {
        this.wordsPending = false;
        for (const id of this.windowChat.keys()) {
          const chat = this.rowChat.get(id);
          if (this.mounted.has(id) && chat && this.renderings.get(id)?.state === 'ready') this.refresh(id);
        }
      }, WORDS_MS);
    }
  }

  // ---- Asking ----

  /** Ask again without dropping what is shown: the new answer replaces it when it comes. */
  private refresh(rowId: number): void {
    const chat = this.rowChat.get(rowId);
    if (chat) this.batcher.add(chat, rowId, this.forcedRows.has(rowId) ? { force: true } : {});
  }

  /**
   * A row that may show Spanish was drawn: ask for its rendering unless one is already known.
   * `chatId` is the row's own session (what the host looks the message up in); `windowChatId` the
   * chat in the window (whose state decides whether to ask at all).
   */
  want(rowId: number, chatId: string, windowChatId: string): void {
    this.rowChat.set(rowId, chatId);
    this.windowChat.set(rowId, windowChatId);
    if (this.renderings.has(rowId)) return;
    if (!wantsRendering(this.states.get(windowChatId), this.flags(rowId))) return;
    this.batcher.add(chatId, rowId, this.forcedRows.has(rowId) ? { force: true } : {});
  }

  /** The row is drawn (true) or gone (false); only drawn rows are asked again after an event. */
  track(rowId: number, chatId: string, windowChatId: string): () => void {
    this.mounted.set(rowId, (this.mounted.get(rowId) ?? 0) + 1);
    this.rowChat.set(rowId, chatId);
    this.windowChat.set(rowId, windowChatId);
    return () => {
      const n = (this.mounted.get(rowId) ?? 1) - 1;
      if (n <= 0) this.mounted.delete(rowId);
      else this.mounted.set(rowId, n);
    };
  }

  private send(chatId: string, ids: number[], opts: AskOptions): void {
    this.ops
      .render({ chatId, ids, ...opts })
      .then((rs) => this.receive(rs))
      .catch((err: unknown) => {
        console.error('the Spanish layer could not be asked', err);
        // Remember "no answer" so the rows do not ask again in a loop.
        this.receive(ids.map((id) => ({ messageId: id, state: 'off', reason: null, askable: false, mode: null, spanish: null, words: [], fixes: [], version: 0, band: null, check: null, rough: false })));
      });
  }

  private receive(rs: EsRendering[]): void {
    for (const r of rs) {
      const old = this.renderings.get(r.messageId);
      // A rendering that is ready stays on screen while a newer one for the same row is made, or fails to be.
      if (old?.state === 'ready' && (r.state === 'pending' || r.state === 'waiting' || r.state === 'failed')) continue;
      this.renderings.set(r.messageId, r);
      this.bumpRow(r.messageId);
    }
    this.bump();
    if ([...this.renderings.values()].some((r) => r.state === 'pending')) this.schedulePoll();
  }

  /** Look again at the drawn pending rows now and then, so a row whose event never arrives is
   * not left with its wheel for ever. */
  private schedulePoll(): void {
    if (this.pollHandle !== null) return;
    this.pollHandle = this.timers.set(() => {
      this.pollHandle = null;
      for (const [id, r] of this.renderings) {
        if (r.state !== 'pending') continue;
        const chat = this.rowChat.get(id);
        if (chat && this.mounted.has(id)) this.batcher.add(chat, id, this.forcedRows.has(id) ? { force: true } : {});
      }
    }, PENDING_POLL_MS);
  }

  // ---- The reader's choices ----

  chatOfRow(rowId: number): string | undefined {
    return this.rowChat.get(rowId);
  }

  /** The reader translated a selection that touches these rows: their views carry it. */
  noteSpan(rowIds: number[], text: string): void {
    for (const id of rowIds) {
      const chat = this.rowChat.get(id);
      if (chat) this.views.span(chat, id, text);
    }
  }

  /** "Show original": the English, until the chat is closed. */
  showOriginal(rowId: number): void {
    this.original.add(rowId);
    this.bumpRow(rowId);
    this.bump();
  }

  /** "Show in Spanish": back from the original, or a one-off when the view is off for the chat,
   * or when the layer left the row in English because it arrived while the view was off. */
  showSpanish(rowId: number, chatId: string, windowChatId: string): void {
    this.original.delete(rowId);
    const r = this.renderings.get(rowId);
    if (!wantsRendering(this.states.get(windowChatId), NO_FLAGS) || r?.state === 'off') {
      this.forcedRows.add(rowId);
      if (r?.state === 'off') this.renderings.delete(rowId);
    }
    this.bumpRow(rowId);
    this.want(rowId, chatId, windowChatId);
    this.bump();
  }

  /** "Translate again": a fresh rendering whatever is cached; the old one stays on screen meanwhile. */
  again(rowId: number, chatId: string, windowChatId: string, opts: { mode?: 'full' } = {}): void {
    this.original.delete(rowId);
    const forced = this.forcedRows.has(rowId) || !wantsRendering(this.states.get(windowChatId), NO_FLAGS);
    if (forced) this.forcedRows.add(rowId);
    const r = this.renderings.get(rowId);
    if (r?.state !== 'ready') {
      this.renderings.set(rowId, { messageId: rowId, state: 'pending', reason: null, askable: false, mode: null, spanish: null, words: [], fixes: [], version: 0, band: null, check: null, rough: false });
    }
    this.rowChat.set(rowId, chatId);
    this.windowChat.set(rowId, windowChatId);
    const ask: AskOptions = opts.mode ? { mode: opts.mode } : { again: true };
    if (forced) ask.force = true;
    this.batcher.add(chatId, rowId, ask);
    this.bumpRow(rowId);
    this.bump();
  }

  /** "Translate all": the whole reply rather than the summary. */
  translateAll(rowId: number, chatId: string, windowChatId: string): void {
    this.again(rowId, chatId, windowChatId, { mode: 'full' });
  }

  // ---- The word card ----

  /** The English original of a row, as the model's context for a word's meaning in its sentence. */
  noteEnglish(rowId: number, english: string | undefined): void {
    if (english === undefined) this.rowEnglish.delete(rowId);
    else this.rowEnglish.set(rowId, english);
  }

  englishFor(rowId: number): string | undefined {
    return this.rowEnglish.get(rowId);
  }

  /** The English a part of a row was made from, when its Spanish is a translation of all of it (a
   * summary is not, nor is the reader's own Spanish put right). */
  originalOf(rowId: number, drawn: string, from: number, to: number): { text: string; whole: boolean } | null {
    const r = this.renderings.get(rowId);
    const english = this.rowEnglish.get(rowId);
    if (!r?.spanish || !english || (r.mode !== 'full' && r.mode !== 'own')) return null;
    return originalFor(r.spanish, english, drawn, from, to);
  }

  /** The bundled word table's entries for words not yet cached: one call for all of them. A word
   * the table does not know stays uncached, and the card falls back to the rendering's gloss. */
  wordInfoFor(words: string[]): void {
    const missing = [...new Set(words.map((w) => w.trim().toLowerCase()))].filter(
      (w) => w !== '' && !this.infos.has(w) && !this.infosPending.has(w),
    );
    if (missing.length === 0) return;
    for (const w of missing) this.infosPending.add(w);
    // The host answers 60 words a call.
    for (let i = 0; i < missing.length; i += 60) this.fetchInfos(missing.slice(i, i + 60));
  }

  private fetchInfos(missing: string[]): void {
    void this.ops
      .wordInfo(missing)
      .then((rows) => {
        for (const w of missing) this.infosPending.delete(w);
        // A form can be more than one word: its readings, the commonest first.
        for (const w of missing) {
          const mine = rows.filter((r) => r.word.toLowerCase() === w);
          if (mine.length) this.infos.set(w, mine);
        }
        this.bump();
      })
      .catch(() => {
        for (const w of missing) this.infosPending.delete(w);
      });
  }

  readingsFor(word: string): EsWordInfoRow[] {
    return this.infos.get(word.trim().toLowerCase()) ?? [];
  }

  /** What a sentence's words mean in it: the stored answer when every word is there, else a call.
   * The card looks again while it is open, so a `pending` answer fills in without a button. */
  askWord(sentence: string, words: string[], english?: string | null, again?: boolean, chatId?: string): Promise<EsWordMeaning | null> {
    const cached = this.meanings.get(sentence);
    if (cached && !again) {
      // A quick answer may have been replaced since: the host is asked, and answers at once.
      const missing = words.filter((w) => !cached.units.some((u) => !u.rough && u.key.toLowerCase() === w.trim().toLowerCase()));
      // Another word of the sentence may still be on its way; the ones asked about here are final.
      if (missing.length === 0) return Promise.resolve(cached.improving || cached.state !== 'ready' ? { ...cached, state: 'ready', improving: false } : cached);
    }
    return this.ops
      .word({ sentence, words, english: english ?? null, ...(again ? { again: true } : {}), ...(chatId ? { chatId } : {}) })
      .then((m) => {
        this.meanings.set(sentence, m);
        this.bump();
        return m;
      })
      .catch(() => null);
  }

  meaningFor(sentence: string): EsWordMeaning | undefined {
    return this.meanings.get(sentence);
  }

  /** The unit a word belongs to in this sentence, when the answer says so. */
  unitFor(sentence: string, key: string): string | null {
    const u = this.meanings.get(sentence)?.units.find((u) => u.key.toLowerCase() === key.trim().toLowerCase());
    return u?.unit ?? null;
  }

  /** The card open now: its head and the sentence it sits in, so the text can mark the unit's
   * words lightly while the card is open. */
  private cardHead: { head: string; sentence: string | null } | null = null;

  noteCard(head: string, sentence: string | null): void {
    this.cardHead = { head, sentence };
    this.bump();
  }

  clearCard(): void {
    this.cardHead = null;
    this.bump();
  }

  cardState(): { head: string; sentence: string | null } | null {
    return this.cardHead;
  }

  cardStateKey(): string {
    const c = this.cardHead;
    return `${c ? `${c.head}\u0000${c.sentence ?? ''}` : ''}\u0000${this.version}`;
  }

  copySpanish(rowId: number): void {
    const text = this.renderings.get(rowId)?.spanish;
    if (text) void navigator.clipboard?.writeText(text);
  }

  /** The chat was closed: the toggles of its rows go, and its open views end. */
  chatClosed(windowChatId: string): void {
    for (const [id, win] of [...this.windowChat]) {
      if (win !== windowChatId) continue;
      const a = this.original.delete(id);
      const b = this.forcedRows.delete(id);
      if (a || b) this.bumpRow(id);
      // What the closed chat's rows showed is let go, so a long session does not keep every
      // rendering it ever drew; a row still drawn elsewhere keeps its own.
      if (!this.mounted.has(id)) {
        this.renderings.delete(id);
        this.rowChat.delete(id);
        this.windowChat.delete(id);
      }
    }
    this.views.endChat(windowChatId);
    this.bump();
  }

  // ---- The chip's switches ----

  async setChatMode(chatId: string, mode: EsChatMode): Promise<void> {
    const s = await this.ops.chatSet(chatId, mode);
    this.states.set(chatId, s);
    this.bumpChat(chatId);
    this.bump();
  }

  /** "Off for today" (until the next 04:00) or "Back on". */
  async setOffToday(off: boolean): Promise<void> {
    const cur = this.settingsNow ?? (await this.ops.settingsGet());
    this.settingsNow = await this.ops.settingsSave({ ...cur, offUntil: off ? nextFourAm(this.now()) : null });
    this.settingsRev++;
    this.bump();
    for (const id of this.asked) void this.loadState(id);
  }

  dispose(): void {
    this.stopTracker?.();
    this.stopTracker = null;
    if (this.pollHandle !== null) this.timers.clear(this.pollHandle);
    this.pollHandle = null;
  }
}

const stores = new WeakMap<object, SpanishStore>();
let latest: SpanishStore | null = null;

/** One store per event bus (the app's). */
export function spanishStoreFor(api: Api, bus: EventBus): SpanishStore {
  let s = stores.get(bus);
  if (!s) {
    s = new SpanishStore({ api, bus });
    stores.set(bus, s);
  }
  latest = s;
  return s;
}

/** The app's store, once a component has made it; for the slots that run outside React. */
export function currentSpanishStore(): SpanishStore | null {
  return latest;
}
