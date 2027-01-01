// Settings → Spanish and its Progress tab: the pure rules (window text and checks, the off-today
// line, bar heights, the import sentence). No React and no host calls, so node:test covers it.

import type { Band, Dialect, EsActive, EsBucket, EsImportResult, EsOffline, EsSettings, EsWindow, Level, LongReplies, Strictness } from '../../spanish/api.ts';
import { clockText } from '../../spanish/model.ts';

export const DIALECTS: Array<{ value: Dialect; label: string }> = [
  { value: 'es-ES', label: 'Spain' },
  { value: 'es-419', label: 'Latin America' },
];

export const LEVELS: Array<{ value: Level; label: string }> = [
  { value: 'auto', label: 'Automatic' },
  { value: 'A1', label: 'A1 · beginner' },
  { value: 'A2', label: 'A2 · elementary' },
  { value: 'B1', label: 'B1 · intermediate' },
  { value: 'B2', label: 'B2 · upper intermediate' },
  { value: 'C1', label: 'C1 · advanced' },
];

export const STRICTNESS: Array<{ value: Strictness; label: string; note: string }> = [
  { value: 'gentle', label: 'Gentle', note: 'The plainest words and very short sentences.' },
  { value: 'normal', label: 'Normal', note: 'Words you know wherever they say the same thing, common ones for the rest.' },
  { value: 'stretch', label: 'Stretch', note: 'More natural Spanish, with more words that are new to you.' },
];

export const LONG_REPLIES: Array<{ value: LongReplies; label: string }> = [
  { value: 'summary', label: 'Spanish summary + English details' },
  { value: 'full', label: 'Translate everything' },
];

export const DEFAULT_WINDOW: EsWindow = { from: '19:00', to: '23:00' };

/** An `HH:MM` time as minutes since midnight; null when it is not a time. */
export function minutesOf(time: string): number | null {
  const m = /^(\d{2}):(\d{2})$/.exec(time.trim());
  if (!m) return null;
  const h = Number(m[1]);
  const mi = Number(m[2]);
  return h <= 23 && mi <= 59 ? h * 60 + mi : null;
}

/** Why a window cannot be saved, in a sentence; null when it can. */
export function windowProblem(from: string, to: string): string | null {
  const a = minutesOf(from);
  const b = minutesOf(to);
  if (a === null || b === null) return 'Use times like 19:00.';
  if (a === b) return 'The start and the end cannot be the same time. Tick “All day” to have no window.';
  return null;
}

/** Whether a window runs past midnight into the next day. */
export function crossesMidnight(from: string, to: string): boolean {
  const a = minutesOf(from);
  const b = minutesOf(to);
  return a !== null && b !== null && b < a;
}

/** The sentence under the window fields. */
export function windowLabel(w: EsWindow | null): string {
  if (w === null) return 'On all day.';
  const base = `Every day from ${w.from} to ${w.to}`;
  return crossesMidnight(w.from, w.to) ? `${base}, running past midnight into the next day.` : `${base}.`;
}

/** What "Off for today" says: when the view comes back. Empty when it does not hold now. */
export function offTodayLabel(offUntil: number | null, now: number): string {
  if (offUntil === null || offUntil <= now) return '';
  const back = new Date(offUntil);
  const today = new Date(now);
  const sameDay = back.getFullYear() === today.getFullYear() && back.getMonth() === today.getMonth() && back.getDate() === today.getDate();
  return `Off for today. It comes back at ${clockText(offUntil)}${sameDay ? '' : ' tomorrow'}.`;
}

/** One line on whether the view is on now, for the Progress page's level card. */
export function activeLine(a: EsActive, now: number): string {
  const until = a.until !== null && a.until > now ? clockText(a.until) : null;
  switch (a.reason) {
    case 'window':
      return until ? `On now, until ${until}.` : 'On now.';
    case 'allDay':
      return 'On all day.';
    case 'chatOn':
      return 'On in this chat.';
    case 'offToday':
      return until ? `Off for today; it comes back at ${until}.` : 'Off for today.';
    case 'outsideWindow':
      return until ? `Off until ${until}, when its hours start.` : 'Off outside its hours.';
    case 'chatOff':
      return 'Off in this chat.';
    case 'remote':
      return 'Off in a chat on another computer.';
    case 'disabled':
      return 'Off. Turn it on in Settings.';
    case 'notChosen':
      return 'On only in the chats you choose.';
  }
}

/** The line under the level choice. */
export function levelNote(level: Level, band: Band | null, reason: string | null): string {
  if (level === 'auto') {
    if (band === null) return 'Worked out from the words you know and the Spanish you write.';
    return `Now ${band}: ${reason ?? 'worked out from the words you know and the Spanish you write'}.`;
  }
  return `Fixed at ${level}. Choose Automatic to follow what you know.`;
}

export interface BarModel {
  label: string;
  count: number;
  /** Height as a share of the tallest bar, 0 to 100; a bar with words never shows as nothing. */
  pct: number;
}

/** Bar heights for the strength buckets: the tallest fills the space. */
export function barModels(buckets: readonly EsBucket[]): BarModel[] {
  const max = buckets.reduce((m, b) => Math.max(m, b.count), 0);
  return buckets.map((b) => ({
    label: `${b.from}–${b.to}`,
    count: b.count,
    pct: max === 0 || b.count === 0 ? 0 : Math.max(4, Math.round((b.count / max) * 100)),
  }));
}

/** A strength as a whole number from 0 to 100, for a bar and its figure. */
export function strengthPct(strength: number): number {
  return Math.min(100, Math.max(0, Math.round(strength)));
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** A count with its noun, e.g. "3 lookups". */
export function countText(n: number, one: string, many: string): string {
  return plural(n, one, many);
}

/** The sentence after an import. */
export function importResultText(r: EsImportResult): string {
  if (r.added === 0 && r.already === 0) return 'No words found in that list.';
  const parts = [r.added === 0 ? 'No new words.' : `Added ${plural(r.added, 'word', 'words')}.`];
  if (r.already > 0) parts.push(`${plural(r.already, 'was', 'were')} already there.`);
  if (r.unknown.length > 0) parts.push(`Not in Helm’s own word list (added all the same): ${r.unknown.join(', ')}.`);
  return parts.join(' ');
}

export type WordFilter = 'all' | 'starter' | 'learned';

export const WORD_FILTERS: Array<{ id: WordFilter; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'starter', label: 'Starter list' },
  { id: 'learned', label: 'Learned here' },
];

/** Where a word came from, as the words list says it. */
export function sourceLabel(source: string): string {
  switch (source) {
    case 'seed':
    case 'basics':
      return 'Starter list';
    case 'marked':
      return 'You marked it';
    default:
      return 'Learned here';
  }
}

/** Whether two settings records are the same (the pane saves a change only when it differs). */
export function sameSettings(a: EsSettings, b: EsSettings): boolean {
  return (
    a.enabled === b.enabled &&
    a.everyChat === b.everyChat &&
    a.offUntil === b.offUntil &&
    a.dialect === b.dialect &&
    a.level === b.level &&
    a.strictness === b.strictness &&
    a.longReplies === b.longReplies &&
    a.phone === b.phone &&
    a.model === b.model &&
    a.lessonModel === b.lessonModel &&
    a.offline === b.offline &&
    (a.window === null ? b.window === null : b.window !== null && a.window.from === b.window.from && a.window.to === b.window.to)
  );
}

/** Where the offline translator stands, in a line; null when there is nothing to say. */
export function offlineLine(s: EsSettings, o: EsOffline | null): string | null {
  if (!s.offline || !o) return null;
  if (o.ready) return 'Ready.';
  if (o.downloading) return `Downloading: ${o.doneMb} of ${o.totalMb} MB.`;
  return o.reason ?? (s.enabled ? null : `It is downloaded (${o.totalMb} MB, once) when Spanish is turned on.`);
}

/** The model choices: the name the user gave it, else the server's own, and the server it is on. */
export function modelOptions(
  names: ReadonlyArray<{ id: string; model: string; server: string; defaultName: string; alias?: string; hidden: boolean }>,
  current: string | null,
): Array<{ value: string; label: string }> {
  const out = names.filter((m) => !m.hidden).map((m) => ({ value: m.id, label: `${m.alias || m.defaultName || m.model} · ${m.server}` }));
  if (current !== null && !out.some((o) => o.value === current)) out.push({ value: current, label: `${current} (not listed now)` });
  return out;
}

/** Which tab the pane shows. The settings dialog opens a pane by id only, so the pane keeps the
 *  tab last used and anything that wants one in particular says so before the dialog opens. */
export type SpanishTab = 'settings' | 'progress';

let wantedTab: SpanishTab = 'settings';

/** Ask for the tab the pane shows next (it also remembers the one the person picked). */
export function requestSpanishTab(tab: SpanishTab): void {
  wantedTab = tab;
}

export function wantedSpanishTab(): SpanishTab {
  return wantedTab;
}
