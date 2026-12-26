// The Library view's pure parts: grouping by month, the expiry mark, selection with Ctrl and Shift,
// moving through the grid with the arrow keys, the filters turned into list arguments, and the
// small words the tiles and the drawer show. The components are LibraryView.tsx and its parts.

import type { LibraryAlbum, LibraryItem, LibraryListArgs, LibrarySource, LibraryStatus } from './api.ts';

const DAY_MS = 86_400_000;

/** How many items one list call asks for. */
export const PAGE_SIZE = 100;

/** The expiry mark shows on items this many days or fewer from removal. */
export const EXPIRY_SOON_DAYS = 5;

/** The lists that are not albums; any other list is an album's id. */
export const ALL_ALBUMS = 'all';
export const FROM_CHATS = 'chats';
/** The built-in album of what the phone sent. */
export const INBOX = 'inbox';

/** The person filter: everything visible by default, my own, or one named person's. */
export type PersonFilter = 'everyone' | 'me' | `person:${string}`;

export interface LibraryFilter {
  /** The open list, or null on the overview. */
  album: string | null;
  query: string;
  person: PersonFilter;
}

export const DEFAULT_FILTER: LibraryFilter = { album: null, query: '', person: 'everyone' };

/** Whether the pictures themselves show: a list is open, or something is searched for. */
export function showsGrid(f: LibraryFilter): boolean {
  return f.album !== null || f.query.trim() !== '';
}

/** A time the host sends (ISO text or Unix ms) as Unix ms; NaN when it cannot be read. */
export function toMs(v: string | number | null | undefined): number {
  if (typeof v === 'number') return v;
  if (typeof v !== 'string' || v === '') return Number.NaN;
  return Date.parse(v);
}

function startOfDay(ms: number): number {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** Whole local calendar days from `from` to `to` (negative when `to` is earlier). */
function calendarDays(from: number, to: number): number {
  return Math.round((startOfDay(to) - startOfDay(from)) / DAY_MS);
}

/** The heading over one month: its name, with the year when it is another one. */
export function monthLabel(ms: number, now: number, locale?: string): string {
  const d = new Date(ms);
  const sameYear = d.getFullYear() === new Date(now).getFullYear();
  return d.toLocaleDateString(locale, sameYear ? { month: 'long' } : { month: 'long', year: 'numeric' });
}

export interface MonthGroup {
  /** The local month, `yyyy-mm`; `unknown` for items without a readable time. */
  key: string;
  label: string;
  items: LibraryItem[];
}

/** The items newest first, in one group per local month. Items without a time go last. */
export function groupByMonth(items: readonly LibraryItem[], now: number, locale?: string): MonthGroup[] {
  const timed = items.map((item, i) => ({ item, ms: toMs(item.createdAt), i }));
  timed.sort((a, b) => {
    const am = Number.isNaN(a.ms) ? -Infinity : a.ms;
    const bm = Number.isNaN(b.ms) ? -Infinity : b.ms;
    return bm - am || a.i - b.i;
  });
  const groups: MonthGroup[] = [];
  for (const { item, ms } of timed) {
    let key = 'unknown';
    if (!Number.isNaN(ms)) {
      const d = new Date(ms);
      key = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
    }
    const last = groups.at(-1);
    if (last?.key === key) last.items.push(item);
    else groups.push({ key, label: Number.isNaN(ms) ? 'Earlier' : monthLabel(ms, now, locale), items: [item] });
  }
  return groups;
}

/** The order the grid draws its tiles in, which selection ranges and the arrow keys follow. */
export function drawnOrder(groups: readonly MonthGroup[]): string[] {
  return groups.flatMap((g) => g.items.map((i) => i.id));
}

/** The expiry mark: `short` on the tile, `long` as its tooltip and in the drawer. */
export interface Expiry {
  short: string;
  long: string;
  /** Calendar days left (0 today). */
  days: number;
}

/**
 * The mark for an item that is due to be removed: only within `EXPIRY_SOON_DAYS` days, counted in
 * calendar days so "tomorrow" means tomorrow. An item past its time (the sweep has not run yet)
 * reads as today.
 */
export function expiryMark(expiresAt: string | number | null | undefined, now: number, soonDays = EXPIRY_SOON_DAYS): Expiry | null {
  const at = toMs(expiresAt);
  if (Number.isNaN(at)) return null;
  const days = Math.max(0, calendarDays(now, at));
  if (days > soonDays) return null;
  if (days === 0) return { short: 'Today', long: 'Removed today', days };
  if (days === 1) return { short: 'Tomorrow', long: 'Removed tomorrow', days };
  return { short: `${days} days`, long: `Removed in ${days} days`, days };
}

/** The drawer's line for any item with a removal time, however far off. */
export function expiryLine(expiresAt: string | number | null | undefined, now: number, locale?: string): string | null {
  const soon = expiryMark(expiresAt, now);
  if (soon) return soon.long;
  const at = toMs(expiresAt);
  if (Number.isNaN(at)) return null;
  return `Removed on ${new Date(at).toLocaleDateString(locale, { day: 'numeric', month: 'long' })}`;
}

// --- Selection ---------------------------------------------------------------------------------

/** The selected items (in drawn order), the item a Shift range starts from, and the focused item. */
export interface Selection {
  ids: readonly string[];
  anchor: string | null;
  focus: string | null;
}

export const NO_SELECTION: Selection = { ids: [], anchor: null, focus: null };

function inOrder(order: readonly string[], ids: Iterable<string>): string[] {
  const want = new Set(ids);
  return order.filter((id) => want.has(id));
}

function range(order: readonly string[], a: string, b: string): string[] {
  const i = order.indexOf(a);
  const j = order.indexOf(b);
  if (i < 0 || j < 0) return j < 0 ? [] : [b];
  return order.slice(Math.min(i, j), Math.max(i, j) + 1);
}

/**
 * Choosing a tile: its tick or a Ctrl click adds or removes it and moves the anchor; a Shift click
 * adds the run from the anchor to it and keeps the anchor, so the next one measures from the same place.
 */
export function choose(sel: Selection, order: readonly string[], id: string, run: boolean): Selection {
  if (run) {
    const from = sel.anchor && order.includes(sel.anchor) ? sel.anchor : id;
    return { ids: inOrder(order, [...sel.ids, ...range(order, from, id)]), anchor: from, focus: id };
  }
  const on = sel.ids.includes(id);
  return { ids: inOrder(order, on ? sel.ids.filter((x) => x !== id) : [...sel.ids, id]), anchor: id, focus: id };
}

/** The arrow keys moved focus to `to`: what is chosen stays, or with Shift becomes the run from the anchor. */
export function stepSelect(sel: Selection, order: readonly string[], to: string, shift: boolean): Selection {
  if (!shift) return { ids: sel.ids, anchor: to, focus: to };
  const from = sel.anchor && order.includes(sel.anchor) ? sel.anchor : (sel.focus ?? to);
  return { ids: range(order, from, to), anchor: from, focus: to };
}

export function selectAll(order: readonly string[]): Selection {
  return { ids: [...order], anchor: order[0] ?? null, focus: order[0] ?? null };
}

/** After the list is read again: items that are gone leave the selection. */
export function pruneSelection(sel: Selection, order: readonly string[]): Selection {
  const ids = inOrder(order, sel.ids);
  const keep = (x: string | null) => (x && order.includes(x) ? x : null);
  if (ids.length === sel.ids.length && keep(sel.anchor) === sel.anchor && keep(sel.focus) === sel.focus) return sel;
  return { ids, anchor: keep(sel.anchor), focus: keep(sel.focus) };
}

// --- Moving through the grid -------------------------------------------------------------------

export interface TileRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type GridKey = 'ArrowLeft' | 'ArrowRight' | 'ArrowUp' | 'ArrowDown' | 'Home' | 'End';

/**
 * The tile an arrow key moves to, from the tiles' boxes on screen in drawn order. Left and Right
 * step through the order (across rows and months); Up and Down go to the nearest row above or below
 * and, in it, the tile nearest the current one's centre. Month headings break rows unevenly, which
 * is why this reads positions rather than counting columns. At an edge it stays put.
 */
export function gridStep(rects: readonly TileRect[], from: number, key: GridKey): number {
  const n = rects.length;
  if (n === 0) return -1;
  if (key === 'Home') return 0;
  if (key === 'End') return n - 1;
  if (from < 0 || from >= n) return 0;
  if (key === 'ArrowLeft') return Math.max(0, from - 1);
  if (key === 'ArrowRight') return Math.min(n - 1, from + 1);
  const cur = rects[from]!;
  const cx = cur.x + cur.width / 2;
  const cy = cur.y + cur.height / 2;
  const down = key === 'ArrowDown';
  let rowY: number | null = null;
  let best = from;
  let bestDx = Infinity;
  // First the nearest row in that direction, then the nearest tile in it.
  for (const r of rects) {
    const y = r.y + r.height / 2;
    const ahead = down ? y - cy > cur.height / 2 : cy - y > cur.height / 2;
    if (ahead && (rowY === null || Math.abs(y - cy) < Math.abs(rowY - cy))) rowY = y;
  }
  if (rowY === null) return from;
  rects.forEach((r, i) => {
    if (Math.abs(r.y + r.height / 2 - rowY!) > r.height / 2) return;
    const dx = Math.abs(r.x + r.width / 2 - cx);
    if (dx < bestDx) {
      bestDx = dx;
      best = i;
    }
  });
  return best;
}

// --- Filters -----------------------------------------------------------------------------------

/** The list call for a filter: everything and "Everyone" leave their argument out. */
export function listArgs(f: LibraryFilter, cursor?: string | null, limit = PAGE_SIZE): LibraryListArgs {
  const args: LibraryListArgs = { limit };
  if (f.album === FROM_CHATS) args.source = 'chat';
  else if (f.album && f.album !== ALL_ALBUMS) args.album = f.album;
  const q = f.query.trim();
  if (q) args.query = q;
  if (f.person === 'me') args.person = 'me';
  else if (f.person.startsWith('person:')) args.person = f.person.slice('person:'.length);
  if (cursor) args.cursor = cursor;
  return args;
}

export interface PersonChoice {
  value: PersonFilter;
  label: string;
}

/**
 * The person filter's choices: Everyone, Me, then each other person by name, from the hub's list
 * of people and from the owners of items already seen (so it works while the hub is away).
 */
export function personChoices(people: readonly { name: string; you?: boolean }[], items: readonly Pick<LibraryItem, 'owner' | 'mine'>[]): PersonChoice[] {
  const names = new Map<string, string>();
  for (const p of people) if (!p.you && p.name.trim()) names.set(p.name.trim().toLowerCase(), p.name.trim());
  for (const it of items) if (!it.mine && it.owner.name.trim()) names.set(it.owner.name.trim().toLowerCase(), it.owner.name.trim());
  const others = [...names.values()].sort((a, b) => a.localeCompare(b));
  return [{ value: 'everyone', label: 'Everyone' }, { value: 'me', label: 'Me' }, ...others.map((n) => ({ value: `person:${n}` as PersonFilter, label: n }))];
}

/** What an empty list says, for the filter it shows. */
export function emptyWords(f: LibraryFilter): { title: string; text?: string; adds?: boolean } {
  if (f.query.trim()) return { title: 'Nothing matches', text: 'Try another word from a caption, a file name or an album.' };
  if (f.person !== 'everyone') return { title: f.person === 'me' ? 'Nothing of yours here yet' : 'Nothing of theirs here yet' };
  if (f.album === FROM_CHATS) return { title: 'Nothing from chats yet', text: 'Ask a chat to keep a picture or a file and it shows here.' };
  if (f.album === INBOX) return { title: 'Nothing from your phone', text: 'Share a picture or a file on your phone and pick Send to Helm.' };
  return { title: 'No pictures here yet', text: 'Send one from your phone, or drop files anywhere on this page.', adds: true };
}

/** Why the Library cannot be shown, in plain words, or null when it can. */
export function blockedText(status: LibraryStatus | null, available: boolean): string | null {
  if (!available || (status && !status.configured)) return 'Your pictures and files are kept on a hub, and this computer has none yet.';
  if (status && !status.peerAccess) return "This computer's hub access doesn't include the household library. Pair it with the hub again.";
  return null;
}

// --- Words -------------------------------------------------------------------------------------

/** The built-in album's own name; any other album is called what its owner named it. */
export function albumTitle(a: { name: string; builtin: string | null }): string {
  return a.builtin === INBOX ? 'From your phone' : a.name;
}

/** Albums by name, with what the phone sent first. */
export function sortAlbums<T extends { name: string; builtin: string | null }>(albums: readonly T[]): T[] {
  return [...albums].sort((a, b) => Number(b.builtin === 'inbox') - Number(a.builtin === 'inbox') || albumTitle(a).localeCompare(albumTitle(b)));
}

/** How long items stay unless filed in an album. */
export function inboxRule(inboxDays: number | undefined): string | null {
  if (inboxDays === undefined) return null;
  if (inboxDays <= 0) return 'Kept until removed';
  return `Kept ${inboxDays} day${inboxDays === 1 ? '' : 's'} unless filed in an album`;
}

export function sourceText(s: LibrarySource): string {
  if (s.kind === 'phone') return 'Phone';
  if (s.kind === 'chat') return s.label ? `Chat: ${s.label}` : 'A chat';
  return s.label || 'A computer';
}

/** The pictures the grid and viewer show as pictures. */
export function isPicture(mime: string): boolean {
  return /^image\//i.test(mime);
}

/** Whether to ask for a preview: the host says so, or else pictures, videos and PDFs usually have one. */
export function wantsPreview(item: Pick<LibraryItem, 'mime' | 'preview'>): boolean {
  if (item.preview !== undefined) return item.preview;
  return /^(image|video)\//i.test(item.mime) || item.mime === 'application/pdf';
}

/** The big word on a file tile: its extension, else the type's last part, else FILE. */
export function fileBadge(name: string, mime: string): string {
  const ext = /\.([A-Za-z0-9]{1,5})$/.exec(name)?.[1];
  if (ext) return ext.toUpperCase();
  const sub = /^[a-z]+\/([a-z0-9]{1,5})$/i.exec(mime)?.[1];
  return sub ? sub.toUpperCase() : 'FILE';
}

export function ownerInitial(name: string): string {
  return (name.trim()[0] ?? '?').toLocaleUpperCase();
}

/** A tile's one line: the caption, else the file name. */
export function tileLine(item: Pick<LibraryItem, 'caption' | 'name'>): string {
  return item.caption.trim() || item.name;
}

/** A byte count, 1024-based like Windows Explorer: "812 bytes", "48 KB", "2.4 MB", "1.2 GB". */
export function formatBytes(n: number): string {
  if (!(n >= 0)) return '';
  if (n < 1024) return `${n} bytes`;
  if (n < 1024 ** 2) return `${Math.round(n / 1024)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(1)} MB`;
  return `${(n / 1024 ** 3).toFixed(1)} GB`;
}

/** The hub's space, for the settings pane: "2.4 GB of 20.0 GB used". */
export function quotaLine(s: Pick<LibraryStatus, 'usedBytes' | 'quotaBytes'> | null): string | null {
  if (!s || s.usedBytes === undefined || s.quotaBytes === undefined) return null;
  return `${formatBytes(s.usedBytes)} of ${formatBytes(s.quotaBytes)} used`;
}

/** The tile's badge: the count of arrivals since the Library was last opened. */
export function badgeText(unseen: number): string | null {
  if (!(unseen > 0)) return null;
  return unseen > 99 ? '99+' : String(unseen);
}

/** "3 items" / "1 item". */
export function countWords(n: number): string {
  return `${n} item${n === 1 ? '' : 's'}`;
}
