// The meter's UI store: holds the host's snapshot and applies the `plan_usage` event. The host
// reads the numbers on its own schedule; Refresh asks for a read now.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { usageOps, type UsageSnapshot } from '../api/usage.ts';

type Listener = () => void;

export interface UsageStoreDeps {
  api: Api;
  bus: EventBus;
}

export class UsageStore {
  private snap: UsageSnapshot | null = null;
  private failure: string | null = null;
  private readonly listeners = new Set<Listener>();
  private readonly ops: ReturnType<typeof usageOps>;
  private readonly deps: UsageStoreDeps;
  private off: (() => void) | undefined;
  private started = false;

  constructor(deps: UsageStoreDeps) {
    this.deps = deps;
    this.ops = usageOps(deps.api);
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  get snapshot(): UsageSnapshot | null {
    return this.snap;
  }

  /** Why the last ask of the host failed (the host itself being unreachable), if it did. */
  get error(): string | null {
    return this.failure;
  }

  private set(s: UsageSnapshot): void {
    this.snap = s;
    this.failure = null;
    for (const l of [...this.listeners]) l();
  }

  /** Begin: listen for the event and read the stored snapshot. */
  start(): void {
    if (this.started) return;
    this.started = true;
    this.off = this.deps.bus.on('plan_usage', (e) => {
      const { kind: _kind, ...rest } = e;
      this.set(rest as unknown as UsageSnapshot);
    });
    void this.ops.get().then((s) => (this.snap ? undefined : this.set(s)), (e) => this.fail(e));
  }

  stop(): void {
    this.off?.();
    this.started = false;
  }

  private fail(e: unknown): void {
    this.failure = String((e as Error)?.message ?? e);
    for (const l of [...this.listeners]) l();
  }

  async refresh(): Promise<void> {
    try {
      this.set(await this.ops.refresh());
    } catch (e) {
      this.fail(e);
    }
  }
}

const stores = new WeakMap<Api, UsageStore>();

/** The one store per app (keyed by its api). */
export function usageStoreFor(api: Api, bus: EventBus): UsageStore {
  let s = stores.get(api);
  if (!s) {
    s = new UsageStore({ api, bus });
    stores.set(api, s);
  }
  return s;
}
