// The Library's one store per app: the hub's status for the tile's count, the albums, the list the
// grid shows for the chosen filter, the selection and the drawer. It outlives the tab, so closing
// and reopening the Library keeps the filter and what was read. Changes go through the host,
// which answers with an undo token; the Undo notice is shown once per token, whether the answer or
// the host's own notice event arrives first.

import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { profilesOps, type HubPerson } from '../api/profiles.ts';
import { openInPanel, panelStore } from '../panel/registry.ts';
import { toast } from '../ui/toasts.ts';
import { LIBRARY_EVENTS, libraryOps, libraryUnavailable, type LibraryAlbum, type LibraryArrivedEvent, type LibraryItem, type LibraryNoticeEvent, type LibraryOps, type LibraryScope, type LibraryStatus, type LibraryUpdateArgs } from './api.ts';
import { DEFAULT_FILTER, NO_SELECTION, PAGE_SIZE, clickSelect, listArgs, pruneSelection, selectAll, stepSelect, type LibraryFilter, type Selection } from './model.ts';

export const LIBRARY_KIND = 'library';

/** How long an Undo notice stays: long enough to read what changed and change one's mind. */
export const UNDO_MS = 8_000;

/** At most this many pages are read again after a change, so the grid keeps what was scrolled to. */
const MAX_REREAD_PAGES = 10;

export type TileSize = 'small' | 'large';

export interface LibraryState {
  status: LibraryStatus | null;
  /** False when the host has no Library at all. */
  available: boolean;
  albums: LibraryAlbum[];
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
  /** The details drawer is wanted (it shows while exactly one item is selected). */
  drawer: boolean;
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
    filter: DEFAULT_FILTER,
    items: [],
    cursor: null,
    loading: false,
    loaded: false,
    error: null,
    fresh: new Set(),
    selection: NO_SELECTION,
    drawer: true,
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

  async refreshAlbums(): Promise<void> {
    try {
      const r = await this.ops.albums();
      this.set({ albums: r.albums ?? [] });
    } catch {
      // the rail keeps what it had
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

  /** The Library tab came into view: read everything and clear the tile's count. */
  show(): void {
    this.shown = true;
    void this.refreshStatus();
    void this.refreshAlbums();
    void this.load(this.s.loaded);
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
    await Promise.all([this.refreshStatus(), this.refreshAlbums(), this.load(true)]);
  }

  setFilter(patch: Partial<LibraryFilter>): void {
    this.set({ filter: { ...this.s.filter, ...patch }, selection: NO_SELECTION, fresh: new Set() });
    void this.load();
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

  click(id: string, mods: { ctrl?: boolean; shift?: boolean }, order?: readonly string[]): void {
    this.set({ selection: clickSelect(this.s.selection, this.order(order), id, mods), ...(mods.ctrl || mods.shift ? {} : { drawer: true }) });
  }

  step(to: string, shift: boolean, order?: readonly string[]): void {
    this.set({ selection: stepSelect(this.s.selection, this.order(order), to, shift) });
  }

  /** Select one item and show its details (a right-click on an unselected tile, a search hit). */
  selectOne(id: string): void {
    this.set({ selection: { ids: [id], anchor: id, focus: id } });
  }

  selectAll(order?: readonly string[]): void {
    this.set({ selection: selectAll(this.order(order)) });
  }

  clear(): void {
    this.set({ selection: NO_SELECTION });
  }

  closeDrawer(): void {
    this.set({ drawer: false });
  }

  openDrawer(): void {
    this.set({ drawer: true });
  }

  selectedItems(): LibraryItem[] {
    const ids = new Set(this.s.selection.ids);
    return this.s.items.filter((i) => ids.has(i.id));
  }

  /** Put the answered items in place at once, before the host's change event reads again. */
  private replace(items: LibraryItem[]): void {
    const by = new Map(items.map((i) => [i.id, i]));
    this.set({ items: this.s.items.map((i) => by.get(i.id) ?? i) });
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
      this.set({ items, selection: pruneSelection(this.s.selection, items.map((i) => i.id)) });
      offerUndo(this.ops, ids.length === 1 ? 'Removed from the Library' : `Removed ${ids.length} items from the Library`, r.undoToken);
    } catch (e) {
      this.fail('remove them', e);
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
        if (this.s.filter.album === albumId) this.setFilter({ album: DEFAULT_FILTER.album });
      } else {
        this.set({ albums: this.s.albums.map((a) => (a.id === albumId ? r.album : a)) });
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

/** Open the Library tab, maximised. `false` means the panel had no room, and the caller says so. */
export function openLibrary(store?: LibraryStore): boolean {
  const ok = openInPanel(LIBRARY_KIND, LIBRARY_KIND, {}, { intent: 'user', chatId: null });
  if (!ok) toast.show({ kind: 'error', text: 'The side panel has no room for another tab.' });
  else store?.markSeen();
  return ok;
}

/** Leave maximised mode, so the chat the user is sent to is not hidden behind the Library. */
export function restorePanel(): void {
  if (panelStore.model.maximized) panelStore.update((m) => m.setMaximized(false));
}
