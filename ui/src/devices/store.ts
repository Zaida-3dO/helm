// The devices store: which computers share the hub, the one each profile's new chats start on, and
// the chats of the other computers as one list.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import { ALL_DEVICES, deviceOps, type DeviceOps, type DevicesList, type RemoteChatRecord, type RemoteProject } from './api.ts';
import { remoteList } from './model.ts';

type Listener = () => void;

export function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

export interface DevicesSnapshot {
  loaded: boolean;
  /** `null` until read, and when the host has no device list. */
  list: DevicesList | null;
  /** The computer each profile's new chats start on, by profile id. */
  newChatPcs: Readonly<Record<string, string>>;
  /** This computer's uid, read once, so a chat that runs elsewhere is known even while the list is missing. */
  selfUid: string | null;
}

const EMPTY: DevicesSnapshot = { loaded: false, list: null, newChatPcs: {}, selfUid: null };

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

  private set(patch: Partial<DevicesSnapshot>): void {
    this.snap = { ...this.snap, ...patch };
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
    this.offs = [this.deps.bus.on('devices_changed', () => void this.reload()), this.deps.bus.on('preferences', () => void this.reloadNewChatPcs())];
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
   * The list and the new-chat computers. A read that a newer one overtook is dropped; a read that fails
   * keeps the list it had, so a chat on another device never passes for one that runs here.
   */
  async reload(): Promise<void> {
    const mine = ++this.seq;
    const [list, pcs] = await Promise.allSettled([this.ops.list(), this.ops.newChatPcs()]);
    if (mine !== this.seq) return;
    this.set({
      loaded: true,
      list: list.status === 'fulfilled' ? list.value : this.snap.list,
      newChatPcs: pcs.status === 'fulfilled' ? pcs.value : this.snap.newChatPcs,
    });
  }

  private async reloadNewChatPcs(): Promise<void> {
    try {
      this.set({ newChatPcs: await this.ops.newChatPcs() });
    } catch {
      /* what was read before stands */
    }
  }

  /** Start a profile's new chats on a computer (null for this one). A refusal puts the old one back. */
  async setNewChatPc(profileId: string, uid: string | null): Promise<void> {
    const before = this.snap.newChatPcs;
    const next = { ...before };
    if (uid === null) delete next[profileId];
    else next[profileId] = uid;
    this.set({ newChatPcs: next });
    try {
      await this.ops.setNewChatPcs(next);
    } catch (e) {
      this.set({ newChatPcs: before });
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

// ---- the other computers' chats ----

export const REMOTE_PAGE = 200;

export interface RemoteListSnapshot {
  rows: SidebarRow[];
  /** The projects only other computers have, and those known from a chat's own stamp alone. */
  projects: ProjectNode[];
  /** The computer whose id each listed project carries: what is changed in it is changed there. */
  owners: ReadonlyMap<string, string>;
  /** Each shown chat and the computer it runs on. */
  hosts: ReadonlyMap<string, string>;
  /** The full records behind the rows, for the chat menu (who a chat belongs to and is shared with). */
  chats: ReadonlyMap<string, RemoteChatRecord>;
  more: boolean;
  loading: boolean;
  error: string | null;
}

export interface RemoteQuery {
  /** The profile whose chats show; null asks for every person's. */
  profileId: string | null;
  archived: boolean;
}

const BLANK: RemoteListSnapshot = { rows: [], projects: [], owners: new Map(), hosts: new Map(), chats: new Map(), more: false, loading: false, error: null };

/** How long a computer's projects stand before a list that looks incomplete reads them again. */
export const PROJECTS_REREAD_MS = 60_000;

/** The chats every other computer runs for one profile, a page at a time. */
export class RemoteList {
  private snap: RemoteListSnapshot = BLANK;
  private readonly listeners = new Set<Listener>();
  private chats = new Map<string, RemoteChatRecord>();
  private projects: RemoteProject[] = [];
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
    const built = rebuild
      ? {
          ...remoteList([...this.chats.values()].filter((c) => !c.listHidden), this.projects),
          hosts: new Map([...this.chats].map(([id, c]) => [id, c.hostDeviceId ?? ''])),
          chats: new Map(this.chats),
        }
      : {};
    this.snap = { ...this.snap, ...patch, ...built };
    for (const l of [...this.listeners]) l();
  }

  /** Forget everything (no other computer is showing). */
  clear(): void {
    this.seq++;
    this.query = null;
    this.chats = new Map();
    this.projects = [];
    this.readAt = new Map();
    this.snap = BLANK;
    for (const l of [...this.listeners]) l();
  }

  /** Read again as many chats as were held; a different query empties the list first. */
  async load(q: RemoteQuery): Promise<void> {
    const same = this.query !== null && this.query.profileId === q.profileId && this.query.archived === q.archived;
    this.query = q;
    const mine = ++this.seq;
    if (!same) {
      this.chats = new Map();
      this.projects = [];
      this.publish({ ...BLANK, loading: true });
    } else {
      this.publish({ loading: true, error: null });
    }
    try {
      const chats = new Map<string, RemoteChatRecord>();
      let page;
      do {
        page = await this.ops.chats({ deviceUid: ALL_DEVICES, ...q, offset: chats.size, limit: REMOTE_PAGE });
        if (mine !== this.seq) return;
        for (const c of page.chats) chats.set(c.id, c);
      } while (page.more && page.chats.length > 0 && chats.size < this.chats.size);
      this.chats = chats;
      this.projects = page.projects;
      this.publish({ more: page.more, loading: false, error: null }, true);
      void this.rereadProjects(mine, q, !same);
    } catch (e) {
      if (mine === this.seq) this.publish({ loading: false, error: errorText(e) });
    }
  }

  /** A computer says its projects when this PC connects to it and nothing pushes a change after, so
   *  a board it made or gave a folder since then would read as having none here. Ask again, without
   *  holding the list up: for a newly shown list, and for one with a board whose folder is not
   *  known, no more than once a minute; then read the list with the answers in it. */
  private async rereadProjects(mine: number, q: RemoteQuery, fresh: boolean): Promise<void> {
    const reread = this.ops.refreshProjects;
    if (!reread) return;
    const incomplete = this.snap.projects.some((p) => p.kind === 'board' && !p.primaryFolderProjectId);
    const now = Date.now();
    const uids = [...new Set(this.snap.hosts.values())].filter((u) => u);
    const due = uids.filter((u) => now - (this.readAt.get(u) ?? 0) >= PROJECTS_REREAD_MS && (fresh || incomplete));
    if (due.length === 0) return;
    for (const u of due) this.readAt.set(u, now);
    const lists = await Promise.all(due.map((u) => reread(u).catch(() => null)));
    if (mine === this.seq && lists.some((l) => l !== null)) void this.load(q);
  }

  /** The next page ("Load more chats"). */
  async loadMore(): Promise<void> {
    const q = this.query;
    if (!q || this.snap.loading || !this.snap.more) return;
    const mine = ++this.seq;
    this.publish({ loading: true, error: null });
    try {
      const page = await this.ops.chats({ deviceUid: ALL_DEVICES, ...q, offset: this.chats.size, limit: REMOTE_PAGE });
      if (mine !== this.seq) return;
      for (const c of page.chats) this.chats.set(c.id, c);
      this.projects = page.projects;
      this.publish({ more: page.more, loading: false, error: null }, true);
    } catch (e) {
      if (mine === this.seq) this.publish({ loading: false, error: errorText(e) });
    }
  }
}
