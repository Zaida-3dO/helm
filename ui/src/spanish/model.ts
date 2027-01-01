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
  /** False when only chosen chats are shown in Spanish: there is then nothing to pause. */
  canPause: boolean;
}

/** `HH:MM` of a moment in local time. */
export function clockText(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/** The composer chip: only for a person who has the layer enabled or a chat set to on, never for a remote chat. */
export function chipModel(settings: EsSettings | null, state: EsActive | undefined, now: number): ChipModel {
  const hidden: ChipModel = { visible: false, on: false, tooltip: '', pausedToday: false, canPause: false };
  if (!state || !settings || state.reason === 'remote') return hidden;
  if (!settings.enabled && state.reason !== 'chatOn') return hidden;
  const until = state.until != null ? ` until ${clockText(state.until)}` : '';
  const pausedToday = settings.offUntil != null && settings.offUntil > now;
  const why: Record<EsActive['reason'], string> = {
    remote: '',
    chatOff: 'Spanish is off in this chat.',
    chatOn: 'Spanish is on in this chat.',
    disabled: 'Spanish is off.',
    notChosen: 'Spanish is off in this chat; it turns on only in the chats you choose.',
    offToday: `Spanish is off for today; it comes back${until ? until.replace(' until', ' at') : ''}.`,
    outsideWindow: `Spanish is off outside its hours${state.until != null ? `; it comes back at ${clockText(state.until)}` : ''}.`,
    window: `Spanish is on${until}.`,
    allDay: 'Spanish is on all day.',
  };
  return { visible: true, on: state.active, tooltip: why[state.reason], pausedToday, canPause: settings.everyChat };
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

/** Extend a selection to whole words: a word counts once one of its letters is selected, and not
 * when the selection only reaches the space beside it (a double click takes that along). */
export function snapOffsets(text: string, start: number, end: number): [number, number] {
  const is = (i: number) => i >= 0 && i < text.length && /[\p{L}\p{M}ñ]/u.test(text[i] ?? '');
  let s = start;
  while (s > 0 && is(s) && is(s - 1)) s -= 1;
  let e = end;
  while (e < text.length && is(e - 1) && is(e)) e += 1;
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

/** The sentences of a message as it is drawn: each line (a paragraph, a list item) is cut on its
 * own, and the offsets are into the whole text, so a selection's place can be looked up. */
export function sentencesOf(text: string): SentenceSpan[] {
  const out: SentenceSpan[] = [];
  let line = 0;
  for (const part of text.split('\n')) {
    const chars = [...part];
    for (const s of splitSentences(part)) {
      const at = (n: number) => line + chars.slice(0, n).join('').length;
      out.push({ text: s.text, start: at(s.start), end: at(s.end) });
    }
    line += part.length + 1;
  }
  return out;
}

/** The letters of a text, lower case: two writings of one sentence (Markdown and drawn) agree. */
export function lettersOf(text: string): string {
  return (text.toLowerCase().match(/[\p{L}\p{M}ñ]+/gu) ?? []).join(' ');
}

// ---- The English a message was made from ----

/** What a line of Markdown starts with: quote marks, a heading, a list mark or a task box. */
const LEAD = /^\s*((?:>\s?)*)(#{1,6}\s+|(?:[-*+•]|\d{1,4}[.)])\s+(?:\[[ xX]\]\s+)?)?/;

interface Line {
  /** What kind of line it is: two texts pair only when these agree, line by line. */
  kind: string;
  /** The line as it is drawn: no marks, a link as its text. */
  text: string;
  /** Its pieces of code, which a translation never changes. */
  code: string;
}

const drawnOf = (md: string): string =>
  md
    .split(/(`+[^`]+`+)/)
    .map((p, i) => (i % 2 ? p.replace(/^`+|`+$/g, '') : p.replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1').replace(/\*\*|__|~~/g, '').replace(/(?<![\p{L}\p{N}])([*_])(?=\S)(.+?)(?<=\S)\1(?![\p{L}\p{N}])/gu, '$2')))
    .join('')
    .trim();

/** The lines of a Markdown text that hold words: a paragraph is one, and code blocks and tables,
 * which are never translated, are none. */
function linesOf(md: string): Line[] {
  const out: Line[] = [];
  let fence = '';
  let open = false;
  for (const raw of md.split('\n')) {
    const mark = /^\s*(```+|~~~+)/.exec(raw)?.[1]?.slice(0, 3) ?? '';
    if (mark || fence || /^\s*\|/.test(raw) || !raw.trim()) {
      if (mark && !fence) fence = mark;
      else if (mark && mark === fence) fence = '';
      open = false;
      continue;
    }
    const lead = LEAD.exec(raw);
    const mine = `${lead?.[1]?.replace(/\s/g, '') ?? ''}${lead?.[2]?.replace(/\s+/g, ' ') ?? ''}`;
    const body = raw.slice(lead?.[0].length ?? 0);
    const last = out.at(-1);
    const code = (body.match(/`[^`]+`/g) ?? []).sort().join(' ');
    // Lines of one paragraph, or of one list item, are drawn as one.
    if (open && last && !mine) {
      last.text += ` ${drawnOf(body)}`;
      last.code = [last.code, code].filter(Boolean).join(' ');
    } else out.push({ kind: mine, text: drawnOf(body), code });
    open = !mine.includes('#');
  }
  return out.filter((l) => /\p{L}/u.test(l.text));
}

const lengthOf = (text: string): number => lettersOf(text).replace(/ /g, '').length;
const numbersIn = (text: string): string => (text.match(/\d+/g) ?? []).sort().join(' ');
/** How a sentence ends: a full stop, a question or a cry. */
const endOf = (text: string): string => /([.?!])[^\p{L}\p{N}.?!]*$/u.exec(text)?.[1] ?? '';

/** Whether two texts are about as long as each other, as a translation is. */
function asLong(spanish: string, english: string): boolean {
  const [a, b] = [lengthOf(spanish), lengthOf(english)];
  return b > 0 && a <= b * 2.5 + 15 && b <= a * 2.5 + 15;
}

/** Whether the sentences of a line pair one to one: each has the numbers, the end and about the
 * length of the other, and ends about as far into its line. As many sentences is not enough: one may
 * have been split and another joined. */
function inStep(spanish: readonly string[], english: readonly string[]): boolean {
  if (spanish.length !== english.length) return false;
  const total = (all: readonly string[]) => all.reduce((n, s) => n + lengthOf(s), 0);
  const [a, b] = [total(spanish), total(english)];
  let [x, y] = [0, 0];
  return spanish.every((s, i) => {
    const e = english[i] ?? '';
    x += lengthOf(s);
    y += lengthOf(e);
    return numbersIn(s) === numbersIn(e) && endOf(s) === endOf(e) && asLong(s, e) && Math.abs((x * b) / a - y) <= Math.max(6, b * 0.12);
  });
}

/** The English behind a part of a message shown in Spanish, from the message's own English: the
 * sentences the part touches, and whether it is the whole of them. The two texts are paired line by
 * line and then sentence by sentence; where they do not run alongside each other there is no
 * answer, for a wrong one is worse than a translation. `drawn` is the message as it is on screen
 * and `[from, to)` the part, so a sentence said twice is told apart. */
export function originalFor(spanish: string, english: string, drawn: string, from: number, to: number): { text: string; whole: boolean } | null {
  const [es, en] = [linesOf(spanish), linesOf(english)];
  if (es.length !== en.length || es.some((l, i) => l.kind !== en[i]?.kind || l.code !== en[i]?.code || !asLong(l.text, en[i]?.text ?? ''))) return null;
  const said = es.flatMap((l, line) => splitSentences(l.text).map((s, at) => ({ line, at, letters: lettersOf(s.text), text: s.text }))).filter((s) => s.letters);
  const shown = sentencesOf(drawn).map((s) => ({ ...s, letters: lettersOf(s.text) }));
  const picked = shown.map((s, i) => ({ ...s, i })).filter((s) => s.letters && s.start < to && s.end > from);
  const found = picked.map((p) => {
    const nth = shown.slice(0, p.i).filter((s) => s.letters === p.letters).length;
    return said.filter((s) => s.letters === p.letters)[nth];
  });
  if (!found.length) return null;
  const out: string[] = [];
  for (const line of new Set(found.map((f) => f?.line))) {
    if (line === undefined) return null;
    const mine = said.filter((s) => s.line === line);
    const theirs = splitSentences(en[line]?.text ?? '').filter((s) => lettersOf(s.text));
    const wanted = found.filter((f) => f?.line === line);
    let pairs = [{ es: es[line]?.text ?? '', en: en[line]?.text ?? '' }];
    if (inStep(mine.map((m) => m.text), theirs.map((t) => t.text))) {
      pairs = wanted.map((f) => ({ es: f?.text ?? '', en: theirs[mine.findIndex((m) => m === f)]?.text ?? '' }));
    } else if (wanted.length !== mine.length || numbersIn(pairs[0]?.es ?? '') !== numbersIn(pairs[0]?.en ?? '')) return null;
    // English that was left as it was says nothing new.
    if (pairs.some((p) => lettersOf(p.es) === lettersOf(p.en))) return null;
    out.push(pairs.map((p) => p.en).join(' '));
  }
  return { text: out.join('\n'), whole: lettersOf(drawn.slice(from, to)) === picked.map((p) => p.letters).join(' ') };
}

/** Which words of a sentence are the unit's, by their place among its words: the unit where it
 * stands together, else its words in order with gaps ("hace … viento"). */
export function unitAt(sentence: string, unit: string): Set<number> {
  const words = lettersOf(sentence).split(' ');
  const parts = lettersOf(unit).split(' ').filter(Boolean);
  const out = new Set<number>();
  if (parts.length === 0) return out;
  const together = words.findIndex((_, i) => parts.every((p, j) => words[i + j] === p));
  if (together >= 0) {
    parts.forEach((_, j) => out.add(together + j));
    return out;
  }
  let next = 0;
  words.forEach((w, i) => {
    if (w === parts[next]) {
      out.add(i);
      next += 1;
    }
  });
  return next === parts.length ? out : new Set();
}

/** One reading of a word in the bundled table: a form can be more than one word. */
export interface Reading {
  lemma: string;
  pos: string;
  gender: string;
  senses: string[];
  formDesc: string;
}

const POS_NAMES: Record<string, string> = {
  noun: 'noun',
  verb: 'verb',
  adj: 'adjective',
  adv: 'adverb',
  prep: 'preposition',
  pron: 'pronoun',
  conj: 'conjunction',
  det: 'determiner',
  article: 'article',
  num: 'number',
  contraction: 'contraction',
  particle: 'particle',
};

/** The quiet line under the heading of a single word: what the form is and what part of speech it
 * is. The table's "interjection" is left out: it is what it says of words like "listo" first. */
export function formLine(info: Pick<Reading, 'lemma' | 'pos' | 'gender' | 'formDesc'> | undefined, surface: string): string {
  if (!info) return '';
  const parts: string[] = [];
  if (info.formDesc && info.lemma.toLowerCase() !== surface.toLowerCase()) parts.push(info.formDesc);
  const pos = POS_NAMES[info.pos];
  if (pos) parts.push(pos);
  if (info.pos === 'noun' && info.gender) parts.push(info.gender);
  return parts.join(' · ');
}

const SMALL = new Set(['a', 'an', 'the', 'to', 'of', 'i', 'you', 'he', 'she', 'we', 'they', 'it']);
/** The common English verbs whose past is another word: "broke" says "to break" again. */
const IRREGULAR: Record<string, string> = Object.fromEntries(
  'break broke broken|forget forgot forgotten|fall fell fallen|give gave given|take took taken|see saw seen|go went gone|come came|get got gotten|make made|find found|leave left|keep kept|tell told|say said|run ran|write wrote written|know knew known|think thought|bring brought|buy bought|lose lost|send sent|feel felt|hold held|put put|be was were been is am are|have has had|do did done'
    .split('|')
    .flatMap((row) => {
      const [base = '', ...forms] = row.split(' ');
      return forms.map((f) => [f, base]);
    }),
);
const stems = (text: string): string[] =>
  (text.toLowerCase().replace(/[’']s\b/g, ' is').match(/[\p{L}\p{N}]+/gu) ?? []).map((w) => (Object.hasOwn(IRREGULAR, w) ? IRREGULAR[w]! : w).slice(0, 4));

/** Whether `part` says nothing `whole` does not: a run of its words, or the whole of it with
 * something added ("have only just finished" beside "have just finished"). */
function repeats(part: string, whole: string): boolean {
  const norm = (t: string) => stems(t.replace(/^\s*(to|a|an|the)\s+/i, ''));
  const [a, b] = [norm(part), norm(whole)];
  const run = (x: string[]) => ` ${x.join(' ')} `;
  if (a.length === 0 || run(a).includes(run(b)) || run(b).includes(run(a))) return true;
  let next = 0;
  for (const w of a) if (w === b[next]) next += 1;
  return b.length > 1 && next === b.length;
}

/** A dictionary sense as a card shows it: no notes in brackets, no notes on usage, and nothing
 * that only says the meaning again. Empty when nothing is left. */
function senseText(sense: string, meaning: string): string {
  const bare = sense.replace(/\s*[([][^()[\]]*[)\]]?/g, '').trim();
  if (!bare || /^in |\b(article|pronoun|used|indicat\w*|express\w*|form of|adverbial|translated|analy[sz]\w*|construed)\b/i.test(bare)) return '';
  return bare
    .split(/\s*,\s*/)
    .map((x) => x.replace(/^(or|and)\s+/i, ''))
    .filter((x) => x && (!meaning || !repeats(x, meaning)))
    .slice(0, 3)
    .join(', ');
}

/** Which reading of a word the sentence's meaning is about: the one whose senses share a word with
 * it. A meaning none of them share means the table has not got this sense of the word, and its
 * others would mislead ("informe": a report, listed only as "shapeless"). With no meaning yet, only
 * a word that can be read one way is sure. */
export function readingFor<R extends Reading>(readings: readonly R[], meaning: string | null): R | undefined {
  const said = new Set(stems(meaning ?? '').filter((w) => !SMALL.has(w)));
  let best: R | undefined;
  let score = 0;
  for (const r of readings) {
    const n = new Set(r.senses.flatMap(stems).filter((w) => said.has(w))).size;
    if (n > score) [best, score] = [r, n];
  }
  if (best || meaning) return best;
  const withSenses = readings.filter((r) => r.senses.length > 0);
  return new Set(withSenses.map((r) => r.lemma)).size === 1 ? withSenses[0] : undefined;
}

/** What the word itself means when it only opens a phrase: what the model says, else the dictionary's
 * first meaning when the word can be read one way. Null when the unit is no more than the word, or
 * nothing is known of it alone. */
export function ownMeaning(unit: { key: string; unit: string; own: string | null } | undefined, readings: readonly Reading[]): string | null {
  if (!unit || unitParts(unit.unit).length <= unitParts(unit.key).length) return null;
  const first = readingFor(readings, null)?.senses[0];
  return unit.own || (first ? senseText(first, '') : '') || null;
}

export interface Others {
  title: string;
  rows: string[];
}

/** The other translations under the answer. For a unit of several words: other ways to say it in
 * this sentence, from the model. For one word: the bundled dictionary's meanings, never the
 * model's, and none when it is not sure which word this is. */
export function otherTranslations(unit: string, meaning: string | null, modelOther: readonly string[], readings: readonly Reading[]): Others | null {
  const distinct = (rows: string[]) => rows.filter((r, i) => r && rows.findIndex((x) => x.toLowerCase() === r.toLowerCase()) === i);
  if (unitParts(unit).length > 1) {
    const rows = distinct(modelOther.map((o) => o.trim()).filter((o) => !meaning || !repeats(o, meaning))).slice(0, 2);
    return rows.length ? { title: 'Also', rows } : null;
  }
  const reading = readingFor(readings, meaning);
  if (!reading) return null;
  // A word said in one row is not said again in the next.
  const said = new Set<string>();
  const fresh = (row: string) =>
    row
      .split(', ')
      .filter((x) => x && !said.has(x.toLowerCase()) && said.add(x.toLowerCase()))
      .join(', ');
  const rows = reading.senses
    .map((s) => fresh(senseText(s, meaning ?? '')))
    .filter(Boolean)
    .slice(0, 3);
  if (rows.length === 0) return null;
  const base = reading.lemma.toLowerCase() !== unit.trim().toLowerCase();
  return { title: base ? `${reading.lemma} can also mean` : 'Can also mean', rows };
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
