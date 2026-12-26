// The Library's one store per app: the hub's status for the sidebar's count, the albums with their
// covers, the newest from the phone, the open list with what is chosen in it, and the item whose
// details show. It outlives the place, so closing and reopening the Library keeps where it was.
// Changes go through the host, which answers with an undo token; the Undo notice is shown once per
// token, whether the answer or the host's own notice event arrives first.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { profilesOps, type HubPerson } from '../api/profiles.ts';
import { panelStore } from '../panel/registry.ts';
import { toast } from '../ui/toasts.ts';
import { LIBRARY_EVENTS, libraryOps, libraryUnavailable, type LibraryAlbum, type LibraryAlbums, type LibraryArrivedEvent, type LibraryItem, type LibraryNoticeEvent, type LibraryOps, type LibraryScope, type LibraryStatus, type LibraryUpdateArgs } from './api.ts';
import { ALL_ALBUMS, DEFAULT_FILTER, INBOX, NO_SELECTION, PAGE_SIZE, choose, countWords, listArgs, pruneSelection, selectAll, showsGrid, stepSelect, type LibraryFilter, type Selection } from './model.ts';

/** How long an Undo notice stays: long enough to read what changed and change one's mind. */
export const UNDO_MS = 8_000;

/** How many of the newest from the phone the overview reads: a full-screen row of them. */
const RECENT = 6;

/** At most this many pages are read again after a change, so the grid keeps what was scrolled to. */
const MAX_REREAD_PAGES = 10;

export type TileSize = 'small' | 'large';

export interface LibraryState {
  status: LibraryStatus | null;
  /** False when the host has no Library at all. */
  available: boolean;
  albums: LibraryAlbum[];
  all: LibraryAlbums['all'] | null;
  chats: LibraryAlbums['chats'] | null;
  /** The newest from the phone, for the overview. */
  recent: LibraryItem[];
  /** The albums and the newest have been read once. */
  started: boolean;
  filter: LibraryFilter;
  items: LibraryItem[];
  cursor: string | null;
  loading: boolean;
  /** The first read for the current filter has answered. */
  loaded: boolean;
  error: string | null;
  /** Items that arrived in the last read after a change: they ease in at the top. */
  fresh: ReadonlySet<string>;
  selection: Selection;
  /** The item whose details show. */
  details: string | null;
  /** Files being added: how many are done, of how many. */
  adding: { done: number; of: number } | null;
  size: TileSize;
  people: HubPerson[];
}

function words(e: unknown): string {
  return e instanceof Error ? e.message : typeof e === 'object' && e && 'message' in e ? String((e as { message: unknown }).message) : String(e);
}

const SIZE_KEY = 'helm.library.tileSize';

function readSize(): TileSize {
  try {
    return typeof localStorage !== 'undefined' && localStorage.getItem(SIZE_KEY) === 'large' ? 'large' : 'small';
  } catch {
    return 'small';
  }
}

/** Undo tokens already offered, so the op's answer and the host's event make one notice. */
const offered = new Set<string>();

/** Offer Undo for one change. A token already offered is not offered again. */
export function offerUndo(ops: LibraryOps, text: string, token: string | null | undefined): void {
  if (!token) {
    toast.show({ kind: 'info', text });
    return;
  }
  if (offered.has(token)) return;
  offered.add(token);
  if (offered.size > 200) offered.delete(offered.values().next().value!);
  toast.show({
    kind: 'undo',
    text,
    ttlMs: UNDO_MS,
    action: {
      label: 'Undo',
      run: () => void ops.undo(token).catch((e: unknown) => toast.show({ kind: 'error', text: `Could not undo: ${words(e)}` })),
    },
  });
}

export class LibraryStore {
  readonly ops: LibraryOps;
  private readonly api: Api;
  private s: LibraryState = {
    status: null,
    available: true,
    albums: [],
    all: null,
    chats: null,
    recent: [],
    started: false,
    filter: DEFAULT_FILTER,
    items: [],
    cursor: null,
    loading: false,
    loaded: false,
    error: null,
    fresh: new Set(),
    selection: NO_SELECTION,
    details: null,
    adding: null,
    size: readSize(),
    people: [],
  };
  private readonly listeners = new Set<() => void>();
  /** Bumped by every new list read; an older read's answer is dropped. */
  private gen = 0;
  private shown = false;
  private attached = 0;
  private detach: (() => void) | null = null;
  private peopleAsked = false;

  constructor(api: Api) {
    this.api = api;
    this.ops = libraryOps(api);
  }

  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  snapshot = (): LibraryState => this.s;

  private set(patch: Partial<LibraryState>): void {
    this.s = { ...this.s, ...patch };
    for (const l of [...this.listeners]) l();
  }

  /**
   * Listen for the host's Library events for as long as anything holds the store attached (the
   * sidebar tile does, from start-up): the count follows changes, a chat's change offers Undo and
   * an arrival notice offers to open the Library. Counted, so two holders listen once.
   */
  attach(bus: EventBus): () => void {
    if (this.attached++ === 0) {
      const offs = [
        bus.on(LIBRARY_EVENTS.changed, () => void this.changed()),
        bus.on(LIBRARY_EVENTS.notice, (e) => {
          const n = e as unknown as LibraryNoticeEvent;
          if (typeof n.text === 'string') offerUndo(this.ops, n.text, typeof n.undoToken === 'string' ? n.undoToken : null);
        }),
        bus.on(LIBRARY_EVENTS.arrived, (e) => {
          const a = e as unknown as LibraryArrivedEvent;
          const count = typeof a.count === 'number' ? a.count : 0;
          if (count <= 0) return;
          const where = typeof a.album === 'string' && a.album ? ` in ${a.album}` : ' in the Library';
          toast.show({ kind: 'info', text: `${count} new${where}`, action: { label: 'Open Library', run: () => openLibrary(this) } });
        }),
      ];
      this.detach = () => offs.forEach((off) => off());
    }
    return () => {
      if (--this.attached === 0) {
        this.detach?.();
        this.detach = null;
      }
    };
  }

  async refreshStatus(): Promise<void> {
    try {
      const status = await this.ops.status();
      this.set({ status, available: true });
    } catch (e) {
      if (libraryUnavailable(e)) this.set({ available: false, status: null });
    }
  }

  /** What the overview and the side list show: the albums with their covers, and the newest from the phone. */
  async refreshAlbums(): Promise<void> {
    const { person } = this.s.filter;
    const args = listArgs({ album: INBOX, query: '', person }, null, RECENT);
    try {
      const [a, r] = await Promise.all([this.ops.albums(args.person), this.ops.list(args)]);
      if (person !== this.s.filter.person) return;
      this.set({ albums: a.albums ?? [], all: a.all ?? null, chats: a.chats ?? null, recent: r.items ?? [], started: true, ...(showsGrid(this.s.filter) ? {} : { error: null }) });
    } catch (e) {
      if (person !== this.s.filter.person) return;
      if (libraryUnavailable(e)) this.set({ available: false, started: true });
      // An open list reports its own failure; what was read before stays.
      else if (!showsGrid(this.s.filter)) this.set({ error: words(e), started: true });
    }
  }

  /** The household's people for the person filter, asked once per shown Library. */
  private async loadPeople(): Promise<void> {
    if (this.peopleAsked) return;
    this.peopleAsked = true;
    try {
      this.set({ people: await profilesOps(this.api).hubPeople() });
    } catch {
      this.peopleAsked = false;
    }
  }

  /**
   * Read the list for the current filter. `keep` reads as many items as are already shown (the
   * list after a change), marks the new ones fresh and keeps the selection of those still there.
   */
  async load(keep = false): Promise<void> {
    const gen = ++this.gen;
    const before = keep ? new Set(this.s.items.map((i) => i.id)) : null;
    const want = keep ? Math.max(this.s.items.length, PAGE_SIZE) : PAGE_SIZE;
    this.set({ loading: true, ...(keep ? {} : { error: null }) });
    try {
      let items: LibraryItem[] = [];
      let cursor: string | null = null;
      for (let page = 0; page < MAX_REREAD_PAGES; page++) {
        const r = await this.ops.list(listArgs(this.s.filter, cursor));
        if (gen !== this.gen) return;
        items = items.concat(r.items ?? []);
        cursor = r.cursor ?? null;
        if (!cursor || items.length >= want) break;
      }
      const fresh = before && this.s.loaded ? new Set(items.filter((i) => !before.has(i.id)).map((i) => i.id)) : new Set<string>();
      const order = items.map((i) => i.id);
      this.set({ items, cursor, loading: false, loaded: true, error: null, fresh, available: true, selection: keep ? pruneSelection(this.s.selection, order) : NO_SELECTION });
    } catch (e) {
      if (gen !== this.gen) return;
      if (libraryUnavailable(e)) this.set({ available: false, loading: false, loaded: true, items: [], cursor: null });
      else this.set({ loading: false, loaded: true, error: words(e) });
    }
  }

  async loadMore(): Promise<void> {
    const cursor = this.s.cursor;
    if (!cursor || this.s.loading) return;
    const gen = this.gen;
    this.set({ loading: true });
    try {
      const r = await this.ops.list(listArgs(this.s.filter, cursor));
      if (gen !== this.gen) return;
      const have = new Set(this.s.items.map((i) => i.id));
      this.set({ items: this.s.items.concat((r.items ?? []).filter((i) => !have.has(i.id))), cursor: r.cursor ?? null, loading: false });
    } catch (e) {
      if (gen === this.gen) this.set({ loading: false, error: words(e) });
    }
  }

  /** The Library came into view: read everything and clear the tile's count. */
  show(): void {
    this.shown = true;
    void this.refreshStatus();
    void this.refreshAlbums();
    if (showsGrid(this.s.filter)) void this.load(this.s.loaded);
    void this.loadPeople();
    this.markSeen();
  }

  hide(): void {
    this.shown = false;
  }

  markSeen(): void {
    if (this.s.status && this.s.status.unseen !== 0) this.set({ status: { ...this.s.status, unseen: 0 } });
    void this.ops.seen().catch(() => undefined);
  }

  /** The host's copy changed: the count follows; a shown Library reads again and stays seen. */
  private async changed(): Promise<void> {
    if (!this.shown) {
      await this.refreshStatus();
      return;
    }
    this.markSeen();
    await Promise.all([this.refreshStatus(), this.refreshAlbums(), showsGrid(this.s.filter) ? this.load(true) : undefined]);
  }

  setFilter(patch: Partial<LibraryFilter>): void {
    const person = this.s.filter.person;
    this.set({ filter: { ...this.s.filter, ...patch }, items: [], cursor: null, loaded: false, error: null, selection: NO_SELECTION, details: null, fresh: new Set() });
    if (this.s.filter.person !== person) void this.refreshAlbums();
    if (showsGrid(this.s.filter)) void this.load();
    // A read still under way for the last list must not land on the overview.
    else this.gen++;
  }

  openList(album: string): void {
    this.setFilter({ album, query: '' });
  }

  openOverview(): void {
    this.setFilter({ album: null, query: '' });
  }

  setSize(size: TileSize): void {
    this.set({ size });
    try {
      localStorage.setItem(SIZE_KEY, size);
    } catch {
      // a blocked store: the size lasts until the window closes
    }
  }

  private order(order?: readonly string[]): readonly string[] {
    return order ?? this.s.items.map((i) => i.id);
  }

  /** The item's tick, or a Ctrl or Shift click on it. */
  choose(id: string, run: boolean, order?: readonly string[]): void {
    this.set({ selection: choose(this.s.selection, this.order(order), id, run) });
  }

  step(to: string, shift: boolean, order?: readonly string[]): void {
    this.set({ selection: stepSelect(this.s.selection, this.order(order), to, shift) });
  }

  selectAll(order?: readonly string[]): void {
    this.set({ selection: selectAll(this.order(order)) });
  }

  clear(): void {
    this.set({ selection: NO_SELECTION });
  }

  showDetails(id: string | null): void {
    this.set({ details: id });
  }

  item(id: string | null): LibraryItem | undefined {
    return id ? (this.s.items.find((i) => i.id === id) ?? this.s.recent.find((i) => i.id === id)) : undefined;
  }

  /** Put the answered items in place at once, before the host's change event reads again. */
  private replace(items: LibraryItem[]): void {
    const by = new Map(items.map((i) => [i.id, i]));
    const put = (list: LibraryItem[]) => list.map((i) => by.get(i.id) ?? i);
    this.set({ items: put(this.s.items), recent: put(this.s.recent) });
  }

  private fail(what: string, e: unknown): void {
    toast.show({ kind: 'error', text: `Could not ${what}: ${words(e)}` });
  }

  /** Show the original selected in File Explorer (fetched to this computer first if needed). */
  async reveal(id: string): Promise<void> {
    await this.ops.reveal(id).catch((e: unknown) => this.fail('show it in its folder', e));
  }

  /** Open the original in its default app (fetched first if needed; the host refuses programs). */
  async openFile(id: string): Promise<void> {
    await this.ops.open(id).catch((e: unknown) => this.fail('open it', e));
  }

  async update(args: LibraryUpdateArgs, text: string): Promise<boolean> {
    try {
      const r = await this.ops.update(args);
      this.replace(r.items ?? []);
      offerUndo(this.ops, text, r.undoToken);
      return true;
    } catch (e) {
      this.fail('change the items', e);
      return false;
    }
  }

  async remove(ids: readonly string[]): Promise<void> {
    if (ids.length === 0) return;
    try {
      const r = await this.ops.remove([...ids]);
      const gone = new Set(ids);
      const items = this.s.items.filter((i) => !gone.has(i.id));
      this.set({
        items,
        recent: this.s.recent.filter((i) => !gone.has(i.id)),
        details: this.s.details && gone.has(this.s.details) ? null : this.s.details,
        selection: pruneSelection(this.s.selection, items.map((i) => i.id)),
      });
      offerUndo(this.ops, ids.length === 1 ? 'Removed from the Library' : `Removed ${ids.length} items from the Library`, r.undoToken);
    } catch (e) {
      this.fail('remove them', e);
    }
  }

  /**
   * Add files of this computer, one at a time so the count moves, to the open album when it can hold
   * them. One that cannot be added does not stop the rest.
   */
  async add(paths: readonly string[]): Promise<void> {
    if (paths.length === 0 || this.s.adding) return;
    const album = this.s.albums.find((a) => a.id === this.s.filter.album && a.builtin === null);
    const ids: string[] = [];
    let failed: unknown;
    let lost = 0;
    for (const [done, path] of paths.entries()) {
      this.set({ adding: { done, of: paths.length } });
      try {
        const r = await this.ops.add([path], album?.id);
        ids.push(...(r.items ?? []).flatMap((i) => (i.id ? [i.id] : [])));
      } catch (e) {
        failed = e;
        lost++;
      }
    }
    this.set({ adding: null });
    if (lost > 0) this.fail(lost === paths.length && lost === 1 ? 'add it' : `add ${lost} of ${paths.length}`, failed);
    if (lost < paths.length) {
      toast.show({
        kind: 'info',
        text: `Added ${countWords(paths.length - lost)} to ${album ? album.name : 'the Library'}`,
        ...(ids.length > 0 ? { action: { label: 'Undo', run: () => void this.remove(ids) } } : {}),
      });
      // On the overview nothing would show them: they are in the list of everything.
      if (!showsGrid(this.s.filter)) this.openList(ALL_ALBUMS);
      else void this.load(true);
      void this.refreshAlbums();
    }
  }

  async pickAndAdd(): Promise<void> {
    try {
      await this.add((await this.ops.pickFiles()).paths);
    } catch (e) {
      this.fail('open the file picker', e);
    }
  }

  async createAlbum(name: string, scope?: LibraryScope): Promise<LibraryAlbum | null> {
    try {
      const r = await this.ops.albumCreate(name.trim(), scope);
      this.set({ albums: [...this.s.albums.filter((a) => a.id !== r.album.id), r.album] });
      offerUndo(this.ops, `Made the album ${r.album.name}`, r.undoToken);
      return r.album;
    } catch (e) {
      this.fail('make the album', e);
      return null;
    }
  }

  async updateAlbum(albumId: string, patch: { name?: string; scope?: LibraryScope; delete?: boolean }, text: string): Promise<void> {
    try {
      const r = await this.ops.albumUpdate({ albumId, ...patch });
      if (patch.delete) {
        this.set({ albums: this.s.albums.filter((a) => a.id !== albumId) });
        if (this.s.filter.album === albumId) this.openOverview();
      } else {
        this.set({ albums: this.s.albums.map((a) => (a.id === albumId ? { ...a, ...r.album } : a)) });
      }
      offerUndo(this.ops, text, r.undoToken);
    } catch (e) {
      this.fail('change the album', e);
    }
  }
}

const stores = new WeakMap<Api, LibraryStore>();

/** The one store per app (keyed by its api). */
export function libraryStoreFor(api: Api): LibraryStore {
  let s = stores.get(api);
  if (!s) {
    s = new LibraryStore(api);
    stores.set(api, s);
  }
  return s;
}

export function openLibrary(store?: LibraryStore): void {
  panelStore.openPlace('library');
  store?.markSeen();
}
