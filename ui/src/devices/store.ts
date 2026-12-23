// The devices store: which computers share the hub, which one's chats the sidebar shows, and the
// chat list of another computer. The choice is a host preference (`selectedDevice`), so it
// survives a reload; a choice that names a computer no longer on the hub falls back to this PC.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import { ALL_DEVICES, deviceOps, type DeviceInfo, type DeviceOps, type DevicesList, type RemoteChatRecord, type RemoteProject } from './api.ts';
import { remoteDevice, remoteList, resolveSelected } from './model.ts';

type Listener = () => void;

export function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

export interface DevicesSnapshot {
  loaded: boolean;
  /** `null` until read, and when the host has no device list (the sidebar then shows this PC). */
  list: DevicesList | null;
  /** The stored choice, as the host has it. */
  stored: string | null;
  /** The computer whose chats show: the stored choice, this PC when that one is gone, or `all`. */
  selected: string | null;
  /** The selected computer when it is not this one (and not "every computer"). */
  remote: DeviceInfo | null;
  /** True when the choice is every computer on the hub, this one included. */
  allDevices: boolean;
  /** This computer's uid, read once, so a chat that runs elsewhere is known even while the list is missing. */
  selfUid: string | null;
}

const EMPTY: DevicesSnapshot = { loaded: false, list: null, stored: null, selected: null, remote: null, allDevices: false, selfUid: null };

export interface DevicesDeps {
  api: Api;
  bus: EventBus;
}

/** The shortest gap between two reads started because the window came back. */
export const FOCUS_READ_MS = 10_000;

export class DevicesStore {
  readonly ops: DeviceOps;
  private readonly deps: DevicesDeps;
  private snap: DevicesSnapshot = EMPTY;
  private readonly listeners = new Set<Listener>();
  private started = false;
  private seq = 0;
  private offs: (() => void)[] = [];
  private lastFocusRead = 0;

  constructor(deps: DevicesDeps) {
    this.deps = deps;
    this.ops = deviceOps(deps.api);
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  get snapshot(): DevicesSnapshot {
    return this.snap;
  }

  private set(patch: { loaded?: boolean; list?: DevicesList | null; stored?: string | null; selfUid?: string | null }): void {
    const next = { ...this.snap, ...patch };
    const selected = resolveSelected(next.stored, next.list);
    this.snap = { ...next, selected, remote: remoteDevice(next.list, selected), allDevices: selected === ALL_DEVICES };
    for (const l of [...this.listeners]) l();
  }

  /** Read everything once and follow the host's events. Safe to call again. */
  start(): void {
    if (this.started) return;
    this.started = true;
    this.lastFocusRead = Date.now();
    void this.reload();
    this.ops.self().then(
      (d) => this.set({ selfUid: d.uid || null }),
      () => undefined,
    );
    this.offs = [this.deps.bus.on('devices_changed', () => void this.reload()), this.deps.bus.on('preferences', () => void this.reloadSelected())];
    // A window that comes back re-reads the list at once: a PC that woke up or reconnected shows
    // without a restart, but not more than once per FOCUS_READ_MS.
    if (typeof window !== 'undefined') {
      const onFocus = () => void this.readOnFocus();
      const onVisible = () => {
        if (document.visibilityState === 'visible') void this.readOnFocus();
      };
      window.addEventListener('focus', onFocus);
      document.addEventListener('visibilitychange', onVisible);
      this.offs.push(() => {
        window.removeEventListener('focus', onFocus);
        document.removeEventListener('visibilitychange', onVisible);
      });
    }
  }

  /** The window came back: re-read the list unless the last such read is younger than
   *  FOCUS_READ_MS. Answers whether it read. */
  readOnFocus(now: number = Date.now()): boolean {
    if (now - this.lastFocusRead < FOCUS_READ_MS) return false;
    this.lastFocusRead = now;
    void this.reload();
    // Waking the window is also the moment to wake the hub line: after a sleep the line can
    // be sitting between retries, and an open window should catch up on another PC's chats
    // at once instead of waiting for someone to type. While the line is up this does nothing
    // (`relay_reconnect` only wakes a line that is down or off), and a hub that is not set
    // up at all answers "refused", which is as before.
    this.deps.api('relay_reconnect', {}).catch(() => undefined);
    return true;
  }

  stop(): void {
    this.offs.forEach((o) => o());
    this.offs = [];
    this.started = false;
  }

  /**
   * The list and the stored choice. A read that a newer one overtook is dropped; a read that fails
   * keeps the list it had, so a chat on another device never passes for one that runs here.
   */
  async reload(): Promise<void> {
    const mine = ++this.seq;
    const [list, stored] = await Promise.allSettled([this.ops.list(), this.ops.selected()]);
    if (mine !== this.seq) return;
    this.set({
      loaded: true,
      list: list.status === 'fulfilled' ? list.value : this.snap.list,
      stored: stored.status === 'fulfilled' ? stored.value : null,
    });
  }

  private async reloadSelected(): Promise<void> {
    try {
      this.set({ stored: await this.ops.selected() });
    } catch {
      /* the choice stays as it was */
    }
  }

  /** Show a computer's chats. The sidebar follows at once; a refusal puts the old choice back. */
  async select(uid: string): Promise<void> {
    const before = this.snap.stored;
    this.set({ stored: uid });
    try {
      await this.ops.select(uid);
    } catch (e) {
      this.set({ stored: before });
      throw e;
    }
  }
}

const stores = new WeakMap<Api, DevicesStore>();

/** The one store per app (keyed by its api). */
export function devicesStoreFor(api: Api, bus: EventBus): DevicesStore {
  let s = stores.get(api);
  if (!s) {
    s = new DevicesStore({ api, bus });
    stores.set(api, s);
  }
  return s;
}

// ---- another computer's chat list ----

export const REMOTE_PAGE = 200;

export interface RemoteListSnapshot {
  rows: SidebarRow[];
  projects: ProjectNode[];
  /** Each shown chat and the computer it runs on, for a merged view that also holds local chats. */
  hosts: ReadonlyMap<string, string>;
  /** The full records behind the rows, for the chat menu (who a chat belongs to and is shared with). */
  chats: ReadonlyMap<string, RemoteChatRecord>;
  /** Groups the list only knows from a chat's own stamp: the computer did not list them. */
  unlisted: ReadonlySet<string>;
  more: boolean;
  loading: boolean;
  error: string | null;
}

export interface RemoteQuery {
  /** One computer, or `all` for every computer this PC keeps a copy of. */
  deviceUid: string;
  /** The profile whose chats show; null asks for every person's. */
  profileId: string | null;
  archived: boolean;
}

const BLANK: RemoteListSnapshot = { rows: [], projects: [], hosts: new Map(), chats: new Map(), unlisted: new Set(), more: false, loading: false, error: null };

/** How long a computer's projects stand before a list that looks incomplete reads them again. */
export const PROJECTS_REREAD_MS = 60_000;

/** The chats of one other computer for one profile, a page at a time. */
export class RemoteList {
  private snap: RemoteListSnapshot = BLANK;
  private readonly listeners = new Set<Listener>();
  private chats = new Map<string, RemoteChatRecord>();
  private projects = new Map<string, RemoteProject>();
  private query: RemoteQuery | null = null;
  private seq = 0;

  private readonly ops: Pick<DeviceOps, 'chats'> & Partial<Pick<DeviceOps, 'refreshProjects'>>;
  /** When each computer's projects were last read again for this list. */
  private readAt = new Map<string, number>();

  constructor(ops: Pick<DeviceOps, 'chats'> & Partial<Pick<DeviceOps, 'refreshProjects'>>) {
    this.ops = ops;
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  get snapshot(): RemoteListSnapshot {
    return this.snap;
  }

  private publish(patch: Partial<RemoteListSnapshot>, rebuild = false): void {
    const built = rebuild ? remoteList([...this.chats.values()], [...this.projects.values()]) : null;
    const hosts = rebuild
      ? new Map([...this.chats].map(([id, c]) => [id, c.hostDeviceId ?? this.query?.deviceUid ?? '']))
      : null;
    const chats = rebuild ? new Map(this.chats) : null;
    this.snap = { ...this.snap, ...patch, ...(built ?? {}), ...(hosts ? { hosts } : {}), ...(chats ? { chats } : {}) };
    for (const l of [...this.listeners]) l();
  }

  /** Forget everything (no other computer is showing). */
  clear(): void {
    this.seq++;
    this.query = null;
    this.chats = new Map();
    this.projects = new Map();
    this.readAt = new Map();
    this.snap = BLANK;
    for (const l of [...this.listeners]) l();
  }

  /** Read the first page again; a different query empties the list first. */
  async load(q: RemoteQuery): Promise<void> {
    const same = this.query && this.query.deviceUid === q.deviceUid && this.query.profileId === q.profileId && this.query.archived === q.archived;
    this.query = q;
    const mine = ++this.seq;
    if (!same) {
      this.chats = new Map();
      this.projects = new Map();
      this.publish({ ...BLANK, loading: true }, false);
    } else {
      this.publish({ loading: true, error: null });
    }
    try {
      const page = await this.ops.chats({ ...q, offset: 0, limit: REMOTE_PAGE });
      if (mine !== this.seq) return;
      // A refresh replaces what was held: the first page is the freshest word on it.
      this.chats = new Map(page.chats.map((c) => [c.id, c]));
      this.projects = new Map(page.projects.map((p) => [p.id, p]));
      this.publish({ more: page.more, loading: false, error: null }, true);
      void this.rereadProjects(mine, !same);
    } catch (e) {
      if (mine === this.seq) this.publish({ loading: false, error: errorText(e) });
    }
  }

  /** A computer says its projects when this PC connects to it and nothing pushes a change after, so
   *  a board it made or gave a folder since then would read as having none here. Ask it again,
   *  without holding the list up: for a newly chosen list, and for one that shows a board whose
   *  folder is not known, no more than once a minute. */
  private async rereadProjects(mine: number, fresh: boolean): Promise<void> {
    const reread = this.ops.refreshProjects;
    if (!reread || !this.query) return;
    const incomplete = this.snap.projects.some((p) => p.kind === 'board' && (this.snap.unlisted.has(p.id) || !p.primaryFolderProjectId));
    const now = Date.now();
    const uids = this.query.deviceUid === ALL_DEVICES ? [...new Set(this.snap.hosts.values())].filter((u) => u) : [this.query.deviceUid];
    const due = uids.filter((u) => fresh || (incomplete && now - (this.readAt.get(u) ?? 0) >= PROJECTS_REREAD_MS));
    if (due.length === 0) return;
    for (const u of due) this.readAt.set(u, now);
    const lists = await Promise.all(due.map((u) => reread(u).catch(() => null)));
    if (mine !== this.seq) return;
    let changed = false;
    for (const p of lists.flat()) {
      if (!p) continue;
      const had = this.projects.get(p.id);
      if (!had || JSON.stringify(had) !== JSON.stringify(p)) {
        this.projects.set(p.id, p);
        changed = true;
      }
    }
    if (changed) this.publish({}, true);
  }

  /** The next page ("Load more chats"). */
  async loadMore(): Promise<void> {
    const q = this.query;
    if (!q || this.snap.loading || !this.snap.more) return;
    const mine = ++this.seq;
    this.publish({ loading: true, error: null });
    try {
      const page = await this.ops.chats({ ...q, offset: this.chats.size, limit: REMOTE_PAGE });
      if (mine !== this.seq) return;
      for (const c of page.chats) this.chats.set(c.id, c);
      for (const p of page.projects) this.projects.set(p.id, p);
      this.publish({ more: page.more, loading: false, error: null }, true);
    } catch (e) {
      if (mine === this.seq) this.publish({ loading: false, error: errorText(e) });
    }
  }
}
