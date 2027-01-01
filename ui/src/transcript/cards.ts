// The cards an agent puts in the chat by calling a host tool: a gallery of pictures
// (app_show_images, or app_library's show action for the household library's pictures), an option
// board (app_offer_options) and a paid run of clips and pictures (app_make_media). The tool's result is JSON text that
// carries the id of what the host stored; the card reads everything else from the host by that id.
// Nothing here guesses from a reply's prose: a card exists only because a tool was called.
//
// Two more tools ask the PC showing the chat to do something: show a file or a page in the side
// panel (app_open_panel) and forward a port of the PC the chat runs on (app_forward_port). Their
// rows are read here too, and `autoOpenPicks` decides which of them act by themselves.
//
// A finished app_send_message is drawn as the message it sent: `sentRef`. Like the gallery and board
// cards it stays in the flow rather than folding into the turn's work group.

import type { MessageRow } from '../api/types.ts';
import type { OptionBoard, ShownGallery } from '../api/ops.ts';
import type { PaidRun, PaidRunItem } from '../api/paid.ts';
import type { AskedQuestion, PictureRound } from '../api/generated/index.ts';
import { helmFileHref, parseHelmLink, type LinkTarget } from '../markdown/links.ts';
import { toolArgs, toolIdentity } from './toolKinds.ts';

export type CardKind = 'gallery' | 'board' | 'media';

function resultObject(row: MessageRow): Record<string, unknown> | null {
  const text = row.text.trim();
  if (!text.startsWith('{')) return null;
  try {
    const v: unknown = JSON.parse(text);
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

function hostTool(row: MessageRow): string | null {
  if (row.role !== 'toolResult') return null;
  const id = toolIdentity(row);
  return id.source === 'host' ? id.tool : null;
}

/** The host tools whose answer names a gallery they made: showing pictures, and the household
 * library's show action (the merged tool and its member, both answer a galleryId). */
const GALLERY_TOOLS: ReadonlySet<string> = new Set(['app_show_images', 'app_library', 'app_show_library_items']);

/**
 * What a finished call of one of `tools` answered. A long call moves to the background, and its
 * answer then arrives in a later app_background_result row as `{state: "done", tool, result}`: it is
 * read from that inner result, and only for one of the same tools.
 */
function answerOf(row: MessageRow, tools: ReadonlySet<string>): Record<string, unknown> | null {
  const tool = hostTool(row);
  if (!tool || row.status !== 'complete' || row.details?.isError) return null;
  const r = resultObject(row);
  if (tool !== 'app_background_result') return tools.has(tool) ? r : null;
  const inner = r?.result;
  const done = r?.state === 'done' && typeof r.tool === 'string' && tools.has(r.tool);
  return done && inner && typeof inner === 'object' && !Array.isArray(inner) ? (inner as Record<string, unknown>) : null;
}

/** The gallery a finished gallery tool call made: its id and how many pictures it holds. */
export function galleryRef(row: MessageRow): { galleryId: string; count: number } | null {
  const r = answerOf(row, GALLERY_TOOLS);
  if (!r || typeof r.galleryId !== 'string' || !r.galleryId) return null;
  return { galleryId: r.galleryId, count: typeof r.count === 'number' && r.count > 0 ? r.count : 0 };
}

/** One tile of a picture round's card: a picture that landed, one still being made, or one that never came. */
export interface RoundTile {
  index: number;
  state: 'ready' | 'waiting' | 'missing';
  /** The gallery's own entry for a ready tile. */
  image?: ShownGallery['images'][number];
  /** Hover text: the prompt, then the seed and size the picture was made with. */
  tip: string;
}

/**
 * The tiles of a picture round's card, one per planned picture. What the gallery stores decides
 * which are ready; a slot the round has not finished is a placeholder while the round is still
 * making. Once the round has ended, only the pictures made are drawn: a stopped round with one
 * picture of four is one picture, not one and three empty boxes. A row written before rounds were
 * tracked has no plan: its tiles are just the pictures stored.
 */
export function roundTiles(round: PictureRound, gallery: Pick<ShownGallery, 'images' | 'count'>): RoundTile[] {
  const stored = new Map(gallery.images.map((im) => [im.index, im]));
  const planned = Math.max(round.count, round.slots.length, gallery.count ?? 0, ...gallery.images.map((im) => im.index + 1));
  const making = round.state === 'making';
  const tiles: RoundTile[] = [];
  for (let index = 0; index < planned; index++) {
    const image = stored.get(index);
    const slot = round.slots.find((s) => s.index === index);
    const seed = slot?.seed ?? round.seeds[index];
    const facts = seed !== undefined ? `Seed ${seed}${round.size ? ` · ${round.size.width}×${round.size.height}` : ''}` : image?.caption?.trim() ?? '';
    const tip = [round.prompt.trim(), facts].filter(Boolean).join('\n');
    const state = image ? 'ready' : making && slot?.state !== 'missing' ? 'waiting' : 'missing';
    if (state === 'missing' && !making) continue;
    tiles.push({ index, state, image, tip });
  }
  return tiles;
}

/** What the card says about how a round went, as the words for a screen reader and the note under a round that ended short. */
export function roundProgress(round: PictureRound, tiles: readonly RoundTile[]): { planned: number; ready: number; live: string; short: string | null } {
  const ready = tiles.filter((t) => t.state === 'ready').length;
  const planned = Math.max(round.count, round.slots.length, tiles.length);
  const noun = (n: number) => (n === 1 ? 'picture' : 'pictures');
  const live = round.state === 'making' ? `${ready} of ${planned} ${noun(planned)} ready` : `${ready} ${noun(ready)} ready`;
  const short = round.state !== 'making' && ready > 0 && ready < planned ? `${ready} of ${planned} ${noun(planned)} made` : null;
  return { planned, ready, live, short };
}

/** A round has changed what the card shows when this reads differently: a picture landed or the round ended. */
export function roundKey(round: PictureRound | undefined): string {
  if (!round) return '';
  return `${round.state ?? ''}:${round.slots.filter((s) => s.state === 'ready').length}:${round.files.length}`;
}

/** The columns a round of `n` pictures is laid out in. */
export function roundColumns(n: number): number {
  return n <= 1 ? 1 : n === 3 || n > 4 ? 3 : 2;
}

/** The board a finished app_offer_options call made. */
export function boardRef(row: MessageRow): { boardId: string } | null {
  if (hostTool(row) !== 'app_offer_options' || row.status !== 'complete' || row.details?.isError) return null;
  const r = resultObject(row);
  return r && typeof r.boardId === 'string' && r.boardId ? { boardId: r.boardId } : null;
}

const MEDIA_TOOLS: ReadonlySet<string> = new Set(['app_make_media']);

/**
 * The run of clips and pictures a finished app_make_media call asked for. Only the call that asks
 * makes a card: one that looks at a run or stops it names the same run, which has its card already.
 */
export function mediaRef(row: MessageRow): { runId: string } | null {
  const r = answerOf(row, MEDIA_TOOLS);
  const action = toolArgs(row).action;
  if (!r || typeof r.runId !== 'string' || !r.runId || (action !== undefined && action !== 'make') || r.items !== undefined) return null;
  return { runId: r.runId };
}

/** What one item of a run is made with: "Kling 4 · 5 s · 1080p". */
export function mediaFacts(i: Pick<PaidRunItem, 'modelName' | 'seconds' | 'resolution'>): string {
  return [i.modelName, i.seconds ? `${i.seconds} s` : '', i.resolution].filter(Boolean).join(' · ');
}

/** What an item that is not ready is doing, in a word or two; `elapsed` is how long it has been at it. */
export function mediaStep(state: PaidRunItem['state'], elapsed: string | null): string {
  if (state === 'uploading') return 'Sending the start picture';
  if (state === 'submitting' || state === 'queued') return 'In the queue';
  if (state === 'making') return elapsed ? `Making · ${elapsed}` : 'Making';
  return state === 'stopped' ? 'Stopped' : 'Not started yet';
}

/**
 * The line under a run's title and what stands at its right. While the run waits or is being made
 * that is the price asked for; once it is over, what the finished items cost, since one that failed
 * costs nothing. A stopped run gives no sum: what had begun may still be charged.
 */
export function mediaSummary(run: Pick<PaidRun, 'state' | 'priceUsd' | 'items'>): { line: string; price: number | null } {
  const ready = run.items.filter((i) => i.state === 'ready');
  const n = run.items.length;
  const made = `${ready.length} of ${n} made`;
  switch (run.state) {
    case 'waiting':
      return { line: 'Waits for your yes', price: run.priceUsd };
    case 'declined':
      return { line: 'Not approved, so nothing was made or charged', price: null };
    case 'making':
      return { line: n === 1 ? '' : `${ready.length} of ${n} ready`, price: run.priceUsd };
    case 'stopped':
      return { line: n === 1 ? 'Stopped' : `Stopped · ${made}`, price: null };
    default:
      return { line: ready.length === n || n === 1 ? '' : made, price: ready.length > 0 ? ready.reduce((sum, i) => sum + i.priceUsd, 0) : null };
  }
}

/**
 * The work-in-progress line an agent declared by calling app_progress: one short line on what it
 * is doing right now, taken from the call's `text` argument (its answer is just "ok"). A failed
 * or stopped call is no line: it stays an ordinary tool row. The layout decides which line shows
 * and where; this only reads the row.
 */
export function progressText(row: MessageRow): string {
  if (hostTool(row) !== 'app_progress' || row.status === 'interrupted' || row.details?.isError) return '';
  const t = toolArgs(row).text;
  return typeof t === 'string' ? t.trim() : '';
}

/** Which card a tool row is drawn as, or null for an ordinary tool row (a running or failed call stays one). */
export function cardKind(row: MessageRow): CardKind | null {
  if (galleryRef(row)) return 'gallery';
  if (boardRef(row)) return 'board';
  if (mediaRef(row)) return 'media';
  return null;
}

/** A card is the agent talking to the user, so it never folds away behind "worked for". */
export function isCardRow(row: MessageRow): boolean {
  return cardKind(row) !== null;
}

/**
 * The message a finished `app_send_message` call carried out of this chat: the target chat's id and
 * title (from the call's own answer) and the text (from its arguments), drawn as a bubble in the
 * sender's flow. A running or failed call stays an ordinary tool row.
 */
export function sentRef(row: MessageRow): { chatId: string; title: string; text: string } | null {
  const r = finishedCall(row, 'app_send_message');
  const chatId = cleanText(r?.chatId, 64);
  if (!r || !chatId) return null;
  const message = toolArgs(row).message;
  return { chatId, title: cleanText(r.title, 120) || 'Another chat', text: typeof message === 'string' ? message : '' };
}

/** True when the tool row is drawn as the message it sent rather than a tool row. */
export function isSentCardRow(row: MessageRow): boolean {
  return sentRef(row) !== null;
}

/**
 * The message a tap on the board sends, in the form the tool promised the agent: "<question>:
 * <choice>". A picked option's detail follows in brackets, so the agent hears what the tile said.
 */
export function optionMessage(board: Pick<OptionBoard, 'question' | 'options'>, labels: readonly string[], other?: string): string {
  const q = board.question.trim();
  if (other !== undefined) return `${q}: ${other.trim()}`;
  const picked = labels.map((l) => {
    const detail = board.options.find((o) => o.label === l)?.detail?.trim();
    return detail ? `${l} (${detail})` : l;
  });
  return `${q}: ${picked.join(', ')}`;
}

/** The key a number on the keyboard picks: 1 to 9, as an option index; null for anything else. */
export function optionForKey(key: string, count: number): number | null {
  if (!/^[1-9]$/.test(key)) return null;
  const i = Number(key) - 1;
  return i < count ? i : null;
}

/** A file or page an app_open_panel call showed, as a link that goes through the link gate. */
export interface PanelRef {
  kind: 'file' | 'page';
  target: LinkTarget;
  /** What the card's button names: the file's name or the page's title. */
  label: string;
}

/** A port an app_forward_port call offered from the PC the chat runs on. */
export interface ForwardRef {
  port: number;
  title: string;
  /** The person typed the last message on the PC the chat runs on, so localhost already works there. */
  samePc: boolean;
  /** The PC the last message was typed on, when known. */
  typedOn: string | null;
}

// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/g;

function cleanText(v: unknown, max: number): string {
  return typeof v === 'string' ? v.replace(CONTROL, ' ').trim().slice(0, max) : '';
}

function finishedCall(row: MessageRow, tool: string): Record<string, unknown> | null {
  if (hostTool(row) !== tool || row.status !== 'complete' || row.details?.isError) return null;
  return resultObject(row);
}

/**
 * The file or page a finished app_open_panel call showed. Built into a `helm://` link and checked by
 * the same strict parser the link gate uses, so a result naming a share, a device path or a bad pin
 * id is no card at all.
 */
export function panelRef(row: MessageRow): PanelRef | null {
  const r = finishedCall(row, 'app_open_panel');
  const o = r?.opened;
  if (!o || typeof o !== 'object' || Array.isArray(o)) return null;
  const opened = o as Record<string, unknown>;
  if (opened.kind === 'file' && typeof opened.path === 'string') {
    const line = typeof opened.line === 'number' && Number.isInteger(opened.line) && opened.line >= 1 ? opened.line : undefined;
    const href = helmFileHref(opened.path, line);
    if (parseHelmLink(href)?.form !== 'file') return null;
    const name = opened.path.split(/[\\/]/).filter(Boolean).pop() ?? opened.path;
    return { kind: 'file', target: { kind: 'helm', href }, label: cleanText(name, 120) || 'file' };
  }
  if (opened.kind === 'page' && typeof opened.pageId === 'string') {
    const href = `helm://pages/${opened.pageId}`;
    if (parseHelmLink(href)?.form !== 'page') return null;
    return { kind: 'page', target: { kind: 'helm', href }, label: cleanText(opened.title, 120) || 'page' };
  }
  return null;
}

/** The port a finished app_forward_port call offered. */
export function forwardRef(row: MessageRow): ForwardRef | null {
  const r = finishedCall(row, 'app_forward_port');
  const f = r?.forward;
  if (!f || typeof f !== 'object' || Array.isArray(f)) return null;
  const port = (f as Record<string, unknown>).port;
  if (typeof port !== 'number' || !Number.isInteger(port) || port < 1 || port > 65535) return null;
  const typedOn = cleanText(r!.typedOn, 40);
  return { port, title: cleanText((f as Record<string, unknown>).title, 200), samePc: r!.samePc === true, typedOn: typedOn || null };
}

export interface AutoOpenPicks {
  panel: { rowId: number; ref: PanelRef } | null;
  forwards: { rowId: number; ref: ForwardRef }[];
}

/**
 * Which rows of one live batch act by themselves: at most one panel open (the batch's last) and
 * every port offered, each once (a chat offering two ports needs both). A row acts only when it is newer than every row the chat had when it was
 * last read in full (`after`: history and a reconnect's catch-up never act), and only once: every
 * row looked at here is added to `done`, acted on or not. A forward acts only for a chat that runs
 * on another PC, and not when the person is at that PC already.
 */
export function autoOpenPicks(rows: readonly MessageRow[], opts: { after: number; done: Set<number>; remote: boolean }): AutoOpenPicks {
  const out: AutoOpenPicks = { panel: null, forwards: [] };
  const ports = new Map<number, { rowId: number; ref: ForwardRef }>();
  for (const row of rows) {
    if (row.role !== 'toolResult' || row.id <= opts.after || opts.done.has(row.id)) continue;
    const panel = panelRef(row);
    const forward = panel ? null : forwardRef(row);
    if (!panel && !forward) continue;
    opts.done.add(row.id);
    if (panel) out.panel = { rowId: row.id, ref: panel };
    else if (forward && opts.remote && !forward.samePc) ports.set(forward.port, { rowId: row.id, ref: forward });
  }
  out.forwards = [...ports.values()];
  return out;
}

/**
 * A link to this computer's own loopback (`http://localhost:5173/x`), taken apart: the port, and
 * what `rebase` puts back on another local port. In a chat that runs on another PC such an address
 * means that PC, so its port is forwarded before the link opens. Null for any other link.
 */
export function loopbackLink(target: { kind: string; href?: unknown }): { port: number; rebase: (localPort: number) => string } | null {
  if (target.kind !== 'url' || typeof target.href !== 'string') return null;
  let url: URL;
  try {
    url = new URL(target.href.trim());
  } catch {
    return null;
  }
  if ((url.protocol !== 'http:' && url.protocol !== 'https:') || url.username || url.password) return null;
  if (!['localhost', '127.0.0.1', '0.0.0.0', '[::1]'].includes(url.hostname)) return null;
  const port = Number(url.port || (url.protocol === 'https:' ? 443 : 80));
  return { port, rebase: (localPort) => `${url.protocol}//127.0.0.1:${localPort}${url.pathname}${url.search}${url.hash}` };
}

/** What a popup question's answer picked: the options it names (several when more than one may be
 * chosen, joined by ", "), or else the words the user typed instead. */
export function askedChoice(q: AskedQuestion): { picked: string[]; typed?: string } {
  if (q.answer === undefined) return { picked: [] };
  const labels = q.options.map((o) => o.label);
  if (labels.includes(q.answer)) return { picked: [q.answer] };
  const parts = q.multiSelect ? q.answer.split(', ') : [];
  if (parts.length > 0 && parts.every((part) => labels.includes(part))) return { picked: parts };
  return { picked: [], typed: q.answer };
}
