// Moving a chat to another PC: what this window asked for, how far it is, and what it says about it.
// The host does the work (`devices_move_chat`) and goes on with this window closed; the store
// outlives the row and the menu the move was started from, because the chat leaves this PC's list.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { ToastSpec } from '../ui/toasts.ts';
import { deviceOps, MOVES_CHANGED, type ChatMove, type DeviceOps, type MoveLanding } from './api.ts';
import { errorText } from './store.ts';

/** The chat the dialog is about, and the PC it runs on. */
export interface MovingChat {
  chatId: string;
  title: string;
  from: string;
}

export interface MovesSnapshot {
  asking: MovingChat | null;
  /** The move of that chat, once it has begun. */
  move: ChatMove | null;
}

const over = (m: ChatMove) => m.phase === 'done' || m.phase === 'failed';

export class MovesStore {
  readonly ops: Pick<DeviceOps, 'moveCheck' | 'moveChat' | 'moves'>;
  private snap: MovesSnapshot = { asking: null, move: null };
  private readonly listeners = new Set<() => void>();
  /** Moves this window asked for, and the last phase heard of every one. */
  private readonly mine = new Set<string>();
  private readonly phases = new Map<string, ChatMove['phase']>();

  constructor(ops: Pick<DeviceOps, 'moveCheck' | 'moveChat' | 'moves'>) {
    this.ops = ops;
  }

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  get snapshot(): MovesSnapshot {
    return this.snap;
  }

  private set(patch: Partial<MovesSnapshot>): void {
    this.snap = { ...this.snap, ...patch };
    for (const l of [...this.listeners]) l();
  }

  /** Open the dialog for a chat; one that is on its way already shows how far it is. */
  async ask(chat: MovingChat): Promise<void> {
    this.set({ asking: chat, move: null });
    const { moves } = await this.ops.moves().catch(() => ({ moves: [] as ChatMove[] }));
    const now = moves.find((m) => m.chatId === chat.chatId && !over(m));
    if (now && this.snap.asking === chat && !this.snap.move) this.set({ move: now });
  }

  close(): void {
    this.set({ asking: null, move: null });
  }

  /** Back to the choice of PC after a move that failed. */
  again(): void {
    this.set({ move: null });
  }

  async start(chatId: string, deviceUid: string): Promise<void> {
    const m = await this.ops.moveChat({ chatId, deviceUid });
    this.mine.add(m.moveId);
    // Its end may have been heard before this answer.
    if (this.snap.asking?.chatId === chatId && this.snap.move?.moveId !== m.moveId) this.set({ move: m });
  }

  /** News of a move. Answers the notice to show: none while the dialog shows it, or when nobody
   *  at this PC asked. */
  heard(m: ChatMove, openChat: (chatId: string) => void, fail: (text: string) => void): ToastSpec | null {
    const before = this.phases.get(m.moveId);
    this.phases.set(m.moveId, m.phase);
    if (this.snap.asking?.chatId === m.chatId) {
      this.set({ move: m });
      return null;
    }
    // A chat that left the other PC and does not open here is said to whoever is here.
    const lost = m.phase === 'failed' && before === 'opening';
    if (!over(m) || before === m.phase || !(this.mine.has(m.moveId) || m.byChat || lost)) return null;
    const key = `move:${m.chatId}`;
    const title = m.title || 'Untitled chat';
    if (m.phase === 'failed') return { kind: 'error', key, text: `“${title}” did not move to ${m.toName}`, detail: m.problem ?? undefined };
    const back = () => void this.start(m.chatId, m.from).catch((e) => fail(errorText(e)));
    return {
      kind: 'info',
      key,
      text: `“${title}” moved to ${m.toName}`,
      detail: m.land.same ? undefined : landingText(m.land, m.toName),
      open: () => openChat(m.chatId),
      ...(m.byChat ? { action: { label: 'Move back', run: back } } : {}),
    };
  }
}

const stores = new WeakMap<Api, MovesStore>();

/** The one store per app (keyed by its api). */
export function movesStoreFor(api: Api): MovesStore {
  let s = stores.get(api);
  if (!s) stores.set(api, (s = new MovesStore(deviceOps(api))));
  return s;
}

/** Follow the host's news of moves. */
export function followMoves(bus: EventBus, heard: (m: ChatMove) => void): () => void {
  return bus.on(MOVES_CHANGED, (e) => {
    const m = e.move as ChatMove | undefined;
    if (m && typeof m.moveId === 'string') heard(m);
  });
}

/** Where the chat opens on the other PC. */
export function landingText(l: MoveLanding, toName: string): string {
  return l.same ? `It opens in the folder ${l.name}.` : `${toName} has no folder called ${l.was}, so it opens in ${l.name}.`;
}

function mb(bytes: number): string {
  const n = bytes / 1_000_000;
  return n < 10 ? n.toFixed(1) : String(Math.round(n));
}

/** How far a move is, in one line. */
export function moveText(m: ChatMove): string {
  switch (m.phase) {
    case 'copying':
      return m.total >= 1_000_000 ? `Copying ${mb(m.done)} of ${mb(m.total)} MB to ${m.toName}` : `Copying to ${m.toName}`;
    case 'waiting':
      return `${m.fromName} cannot be reached. The chat opens on ${m.toName} when ${m.fromName} is back.`;
    case 'opening':
      return `Opening on ${m.toName}`;
    case 'done':
      return `This chat runs on ${m.toName} now, in the folder ${m.land.name}.`;
    case 'failed':
      return m.problem ?? 'The chat did not move.';
  }
}
