// The Spanish layer's pure rules: what a row shows, what its right-click menu offers, what the
// composer chip says, what a hovered word tells. No React and no host calls, so node:test covers it.

import type { EsActive, EsFix, EsRendering, EsSettings, EsWord } from '../api/generated/spanish/index.ts';

/** What the reader has done to one row's view; it lives only as long as the chat stays open. */
export interface RowFlags {
  /** "Show original" was picked: the English is shown although a Spanish rendering exists. */
  showOriginal: boolean;
  /** "Show in Spanish" was picked while the view is off for the chat: a one-off for this row. */
  forced: boolean;
}

export const NO_FLAGS: RowFlags = { showOriginal: false, forced: false };

/** Whether the row's Spanish is on screen now: a finished rendering, the view on (or forced), not toggled away. */
export function showsSpanish(state: EsActive | undefined, r: EsRendering | undefined, flags: RowFlags): boolean {
  if (!r || r.state !== 'ready' || !r.spanish) return false;
  if (flags.showOriginal) return false;
  return flags.forced || state?.active === true;
}

/** Whether the row should be asked about at all: the view is on for the chat, or the row was forced. */
export function wantsRendering(state: EsActive | undefined, flags: RowFlags): boolean {
  return flags.forced || state?.active === true;
}

export type NoteKind = 'pending' | 'waiting' | 'failed';

/** The small mark under the English while Spanish is not (yet) there: a wheel, or an "ES" with its reason. */
export function noteFor(state: EsActive | undefined, r: EsRendering | undefined, flags: RowFlags): { kind: NoteKind; reason: string | null } | null {
  if (!r || !wantsRendering(state, flags) || flags.showOriginal) return null;
  if (r.state === 'pending') return { kind: 'pending', reason: null };
  if (r.state === 'waiting' || r.state === 'failed') return { kind: r.state, reason: r.reason };
  return null;
}

export type RowMenuId = 'show-original' | 'show-spanish' | 'translate-again' | 'copy-spanish' | 'translate-all';

/** The layer's right-click items for one row, in menu order. */
export function rowMenuIds(state: EsActive | undefined, r: EsRendering | undefined, flags: RowFlags): RowMenuId[] {
  if (!state || state.reason === 'remote') return [];
  // Asked for and refused: not a message the layer puts into Spanish (code only, a note, a page).
  if (r?.state === 'off' && wantsRendering(state, flags)) return [];
  if (showsSpanish(state, r, flags)) {
    return ['show-original', 'translate-again', 'copy-spanish', ...(r?.mode === 'summary' ? (['translate-all'] as const) : [])];
  }
  if (r?.state === 'ready' && r.spanish) return ['show-spanish', 'copy-spanish'];
  if (!wantsRendering(state, flags)) return ['show-spanish'];
  if (r?.state === 'waiting' || r?.state === 'failed') return ['translate-again'];
  return [];
}

export const ROW_MENU_LABEL: Record<RowMenuId, string> = {
  'show-original': 'Show original',
  'show-spanish': 'Show in Spanish',
  'translate-again': 'Translate again',
  'copy-spanish': 'Copy Spanish',
  'translate-all': 'Translate all',
};

/** The next local 04:00 after `now`: "Off for today" lasts until then, so a late evening still counts. */
export function nextFourAm(now: number): number {
  const d = new Date(now);
  d.setHours(4, 0, 0, 0);
  if (d.getTime() <= now) d.setDate(d.getDate() + 1);
  return d.getTime();
}

export interface ChipModel {
  visible: boolean;
  /** Filled when the view is on, outlined when it is off. */
  on: boolean;
  /** The tooltip: why it is on or off, and until when. */
  tooltip: string;
  /** True while "Off for today" holds: the menu then offers "Back on". */
  pausedToday: boolean;
}

/** `HH:MM` of a moment in local time. */
export function clockText(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/** The composer chip: only for a person who has the layer enabled or a chat set to on, never for a remote chat. */
export function chipModel(settings: EsSettings | null, state: EsActive | undefined, now: number): ChipModel {
  const hidden: ChipModel = { visible: false, on: false, tooltip: '', pausedToday: false };
  if (!state || !settings || state.reason === 'remote') return hidden;
  if (!settings.enabled && state.reason !== 'chatOn') return hidden;
  const until = state.until != null ? ` until ${clockText(state.until)}` : '';
  const pausedToday = settings.offUntil != null && settings.offUntil > now;
  const why: Record<EsActive['reason'], string> = {
    remote: '',
    chatOff: 'Spanish is off in this chat.',
    chatOn: 'Spanish is on in this chat.',
    disabled: 'Spanish is off.',
    offToday: `Spanish is off for today; it comes back${until ? until.replace(' until', ' at') : ''}.`,
    outsideWindow: `Spanish is off outside its hours${state.until != null ? `; it comes back at ${clockText(state.until)}` : ''}.`,
    window: `Spanish is on${until}.`,
    allDay: 'Spanish is on all day.',
  };
  return { visible: true, on: state.active, tooltip: why[state.reason], pausedToday };
}

/** The lines the hover card shows for a marked word. */
export function wordLines(w: Pick<EsWord, 'gloss' | 'strength' | 'variant'>, dialectLabel = 'Latin America'): string[] {
  const parts: string[] = [];
  if (w.gloss) {
    parts.push(w.gloss);
    parts.push(`strength ${Math.round(w.strength)}`);
    if (w.variant) parts.push(`${dialectLabel}: ${w.variant}`);
    return [parts.join(' · ')];
  }
  return ['Select it to translate'];
}

/** The hover card for a word of the reader's own Spanish that was put right. */
export function fixLines(f: EsFix): string[] {
  return [`You wrote: ${f.written}`];
}

/** The word a marked span stands for, found among the rendering's words by its folded key. */
export function wordForKey(words: readonly EsWord[], key: string): EsWord | undefined {
  return words.find((w) => w.key === key);
}
