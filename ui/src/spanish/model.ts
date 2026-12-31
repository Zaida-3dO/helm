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
  // One that merely arrived while the view was off is still worth asking for by hand.
  if (r?.state === 'off' && wantsRendering(state, flags)) return r.askable ? ['show-spanish'] : [];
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

/** The lines the hover card shows for a marked word: its meaning and nothing else. The strength
 * lives on the Progress page, and the other dialect's word is not shown. */
export function wordLines(w: Pick<EsWord, 'gloss'>): string[] {
  return w.gloss ? [w.gloss] : ['Select it to translate'];
}

/** The hover card for a word of the reader's own Spanish that was put right. */
export function fixLines(f: EsFix): string[] {
  return [`You wrote: ${f.written}`];
}

/** The word a marked span stands for, found among the rendering's words by its key. */
export function wordForKey(words: readonly EsWord[], key: string): EsWord | undefined {
  return words.find((w) => w.key === key);
}

// ---- The word card ----

/** A sentence of a text, with where it sits in it: the card needs the sentence a selection is in. */
export interface SentenceSpan {
  text: string;
  start: number;
  end: number;
}

const ABBREV = new Set(['etc', 'sr', 'sra', 'dr', 'dra', 'ej', 'ejem', 'aprox', 'art', 'núm']);

/** Cut a text into its sentences: a stop mark followed by a space or the end. Not inside code or a
 * placeholder, not after an abbreviation, and not a list marker ("1." at the start of a line). The
 * same rules as the host's splitter, so a prepared answer and a hover agree on the sentence. */
export function splitSentences(text: string): SentenceSpan[] {
  const out: SentenceSpan[] = [];
  let start = 0;
  let lineStart = 0;
  let inCode = false;
  let inPh = false;
  let word = '';
  const chars = [...text];
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i] ?? '';
    if (c === '\n') {
      lineStart = i + 1;
      word = '';
    }
    if (c === '`') inCode = !inCode;
    else if (c === '⟦') inPh = true;
    else if (c === '⟧') inPh = false;
    else if (/[\p{L}\p{M}]/u.test(c)) {
      word += c;
      continue;
    } else if (/[\s\-—("',]/u.test(c)) word = '';
    if (!'.!?…'.includes(c) || inCode || inPh) continue;
    const next = chars[i + 1];
    if (next !== undefined && !/\s/.test(next)) continue;
    const between = chars.slice(lineStart, i).join('').trim();
    if (between && /^[0-9]+$/.test(between)) continue;
    if (ABBREV.has(word.toLowerCase())) continue;
    const piece = chars.slice(start, i + 1).join('').trim();
    if (piece) out.push({ text: piece, start, end: i + 1 });
    start = i + 1;
    while (start < chars.length && /\s/.test(chars[start] ?? '')) start += 1;
    lineStart = start;
    word = '';
  }
  const tail = chars.slice(start).join('').trim();
  if (tail) out.push({ text: tail, start, end: chars.length });
  return out;
}

/** Extend a selection to whole words: a word even partly covered counts. */
export function snapOffsets(text: string, start: number, end: number): [number, number] {
  const is = (i: number) => i >= 0 && i < text.length && /[\p{L}\p{M}ñ]/u.test(text[i] ?? '');
  let s = start;
  while (s > 0 && is(s - 1)) s -= 1;
  let e = end;
  while (e < text.length && is(e)) e += 1;
  return [s, e];
}

/** The sentence a selection sits in. */
export function sentenceAt(spans: SentenceSpan[], start: number, end: number): SentenceSpan | undefined {
  return spans.find((s) => s.start <= start && end <= s.end);
}

/** The words of a unit ("hace … viento"), the ellipsis marking where a gap is. */
export function unitParts(unit: string): string[] {
  return unit
    .split(/[^\p{L}\p{M}ñ']+/u)
    .map((w) => w.trim())
    .filter(Boolean);
}

/** The English of a sentence with the part standing for the unit, when the answer pointed at it. */
export function enParts(en: string): { before: string; marked: string; after: string } | null {
  const open = en.indexOf('⟦');
  const close = en.indexOf('⟧', open + 1);
  if (open < 0 || close < 0) return null;
  return { before: en.slice(0, open), marked: en.slice(open + 1, close), after: en.slice(close + 1) };
}

/** The quiet line under the heading: what the form is and what part of speech it is. */
export function formLine(info: { lemma: string; pos: string; gender: string; formDesc: string } | undefined, surface: string): string {
  if (!info) return '';
  const parts: string[] = [];
  if (info.formDesc && info.lemma.toLowerCase() !== surface.toLowerCase()) parts.push(info.formDesc);
  if (info.pos) parts.push(info.pos);
  if (info.pos === 'noun' && info.gender) parts.push(info.gender);
  return parts.join(' · ');
}

/** The other possible translations: the model's own, then the dictionary's, never repeating the
 * meaning in this sentence, at most three. */
export function otherMeanings(meaning: string, modelOther: string[], senses: string[]): string[] {
  const out: string[] = [];
  const same = (s: string) => s.trim().toLowerCase() === meaning.trim().toLowerCase();
  for (const s of [...modelOther, ...senses]) {
    const t = s.trim();
    if (!t || same(t) || out.some((o) => o.toLowerCase() === t.toLowerCase())) continue;
    out.push(t);
    if (out.length >= 3) break;
  }
  return out;
}

// ---- The lesson ----

/** A table form split at its changing ending: the part it shares with the dictionary form, and
 * the part that changes (the interface highlights the second). Case and accents aside. */
export function endingSplit(lemma: string, form: string): [string, string] {
  const l = lemma.toLocaleLowerCase('es');
  const f = form.toLocaleLowerCase('es');
  let i = 0;
  while (i < l.length && i < f.length && l[i] === f[i]) i += 1;
  return [form.slice(0, i), form.slice(i)];
}

/** The vote reasons a thumbs down offers, all optional. */
export const VOTE_REASONS: Array<{ value: string; label: string }> = [
  { value: 'wrong', label: 'Wrong' },
  { value: 'confusing', label: 'Confusing' },
  { value: 'too_long', label: 'Too long' },
];
