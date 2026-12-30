// The UI store for Gather only: each chat's switch state. The host's `gather_mode {chatId}` event
// is a signal; this store re-reads through the ops, so the composer also sees a change the chat's
// own agent made. Nothing is shown optimistically: the switch changes when the host's answer comes
// back.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { gatherOps, type GatherOps, type GatherView } from './api.ts';

type Listener = () => void;

export class GatherStore {
  private readonly views = new Map<string, GatherView>();
  private readonly asked = new Set<string>();
  private readonly errors = new Map<string, string>();
  private readonly listeners = new Set<Listener>();
  readonly ops: GatherOps;
  private started = false;
  /** Bumped on every change so a React snapshot read sees a new value. */
  version = 0;

  private readonly deps: { api: Api; bus: EventBus };

  constructor(deps: { api: Api; bus: EventBus }) {
    this.deps = deps;
    this.ops = gatherOps(deps.api);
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

  view(chatId: string): GatherView | undefined {
    return this.views.get(chatId);
  }

  /** The host's refusal for the last click, if it refused. */
  error(chatId: string): string | undefined {
    return this.errors.get(chatId);
  }

  start(): void {
    if (this.started) return;
    this.started = true;
    this.deps.bus.on('gather_mode', (e) => {
      const id = e.chatId;
      if (typeof id === 'string' && this.asked.has(id)) void this.load(id);
    });
    // A copy of another PC's chat that caught up may have missed a change there.
    this.deps.bus.on('refresh', (e) => {
      const id = e.chatId;
      if (typeof id === 'string' && this.asked.has(id)) void this.load(id);
    });
  }

  /** Read a chat's switch state (the composer calls this each time it mounts: a chat that runs
   *  on another PC sends no news while it is closed, and may not have answered last time). */
  ensure(chatId: string): void {
    this.start();
    this.asked.add(chatId);
    void this.load(chatId);
  }

  private async load(chatId: string): Promise<void> {
    try {
      this.views.set(chatId, await this.ops.get(chatId));
      this.bump();
    } catch {
      // No such chat, or gather-only is absent in this build: leave the switch hidden.
    }
  }

  /** The user clicked. Returns the host's view of the switch, or undefined when it refused. */
  async set(chatId: string, on: boolean): Promise<GatherView | undefined> {
    try {
      const v = await this.ops.set(chatId, on);
      this.views.set(chatId, v);
      this.errors.delete(chatId);
      this.bump();
      return v;
    } catch (e) {
      this.errors.set(chatId, String((e as { message?: unknown })?.message ?? e));
      this.bump();
      return undefined;
    }
  }
}

const stores = new WeakMap<object, GatherStore>();

/** One store per event bus (the app's). */
export function gatherStoreFor(api: Api, bus: EventBus): GatherStore {
  let s = stores.get(bus);
  if (!s) {
    s = new GatherStore({ api, bus });
    stores.set(bus, s);
  }
  return s;
}
