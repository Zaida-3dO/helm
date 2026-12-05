// The Schedules pane's store: holds the host's list and re-reads when the `schedules` event says
// something changed (a tick claimed a run, a schedule was paused, ...). Changes go through the
// host; the store never edits its copy by hand.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { scheduleOps, type CreateArgs, type Reminder, type Reopened, type Schedule, type ScheduleList, type UpdateArgs } from './api.ts';
import { freshEnded, freshReminders } from './model.ts';

type Listener = () => void;

export class ScheduleStore {
  private data: ScheduleList | null = null;
  private pending: Reminder[] = [];
  /** Reminder ids already seen; null until the first read, which announces nothing. */
  private seen: Set<string> | null = null;
  private readonly reminderListeners = new Set<(r: Reminder) => void>();
  /** Each schedule's finish reason (null while it goes on) at the last read; null until the first read, which announces nothing. */
  private ended: Map<string, string | null> | null = null;
  private readonly endedListeners = new Set<(s: Schedule) => void>();
  private failure: string | null = null;
  private readonly listeners = new Set<Listener>();
  private readonly ops: ReturnType<typeof scheduleOps>;
  private off: (() => void) | undefined;
  private started = false;
  /** Bumped per read so a slow older answer cannot overwrite a newer one. */
  private reads = 0;

  private readonly deps: { api: Api; bus: EventBus };

  constructor(deps: { api: Api; bus: EventBus }) {
    this.deps = deps;
    this.ops = scheduleOps(deps.api);
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  get list(): ScheduleList | null {
    return this.data;
  }

  /** Reminders that came due and have not been dismissed, newest first. */
  get reminders(): Reminder[] {
    return this.pending;
  }

  /** Called once for each reminder that arrives after the first read. */
  onReminder = (l: (r: Reminder) => void): (() => void) => {
    this.reminderListeners.add(l);
    return () => {
      this.reminderListeners.delete(l);
    };
  };

  /** Called once for each schedule that finishes after the first read (its end time came, its last run was made, a check said so, its agent ended it). */
  onEnded = (l: (s: Schedule) => void): (() => void) => {
    this.endedListeners.add(l);
    return () => {
      this.endedListeners.delete(l);
    };
  };

  get error(): string | null {
    return this.failure;
  }

  private emit(): void {
    for (const l of [...this.listeners]) l();
  }

  /** Read now, then follow the `schedules` event. Safe to call twice. */
  start(): void {
    if (this.started) return;
    this.started = true;
    this.off = this.deps.bus.on('schedules', () => void this.refresh());
    void this.refresh();
  }

  stop(): void {
    this.off?.();
    this.started = false;
  }

  async refresh(): Promise<void> {
    const n = ++this.reads;
    try {
      const list = await this.ops.list(true);
      if (n !== this.reads) return;
      this.data = list;
      this.failure = null;
      const fresh = freshEnded(this.ended, list.schedules);
      this.ended = new Map(list.schedules.map((x) => [x.id, x.endedReason ?? null]));
      for (const x of fresh) for (const l of [...this.endedListeners]) l(x);
    } catch (e) {
      if (n !== this.reads) return;
      this.failure = String((e as Error)?.message ?? e);
    }
    await this.refreshReminders(n);
    this.emit();
  }

  private async refreshReminders(n: number): Promise<void> {
    try {
      const out = await this.ops.reminders();
      if (n !== this.reads || !Array.isArray(out?.reminders)) return;
      const fresh = freshReminders(this.seen, out.reminders);
      this.pending = out.reminders;
      this.seen = new Set(out.reminders.map((r) => r.id));
      for (const r of fresh) for (const l of [...this.reminderListeners]) l(r);
    } catch {
      // The schedule list is what the pane needs; a failed reminder read just leaves the last one.
    }
  }

  runs(scheduleId: string) {
    return this.ops.runs(scheduleId);
  }

  async create(a: CreateArgs): Promise<Schedule> {
    const s = await this.ops.create(a);
    await this.refresh();
    return s;
  }

  async update(a: UpdateArgs): Promise<Schedule> {
    const s = await this.ops.update(a);
    await this.refresh();
    return s;
  }

  /** Undo of an ending. The answer says what was dropped so it does not end again at once. */
  async reopen(s: Pick<Schedule, 'id' | 'revision'>): Promise<Reopened> {
    const out = await this.ops.reopen(s.id, s.revision);
    await this.refresh();
    return out;
  }

  async dismiss(reminderId?: string): Promise<void> {
    await this.ops.dismiss(reminderId);
    await this.refresh();
  }

  async cancel(s: Pick<Schedule, 'id' | 'revision'>): Promise<Schedule> {
    const out = await this.ops.cancel(s.id, s.revision);
    await this.refresh();
    return out;
  }
}

const stores = new WeakMap<object, ScheduleStore>();

/** One store per event bus (the app's). */
export function scheduleStoreFor(api: Api, bus: EventBus): ScheduleStore {
  let s = stores.get(bus);
  if (!s) {
    s = new ScheduleStore({ api, bus });
    stores.set(bus, s);
  }
  return s;
}
