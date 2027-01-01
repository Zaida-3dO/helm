// Dev fake host: the Spanish layer's ops over a made-up reader, so `npx vite` shows the layer. It is
// on when the page URL has `?seed=N` (the seeded chat) or `?spanish=on`; otherwise the layer is off
// and the app looks as it always did. Replies get a short invented Spanish with a few marked words;
// every seventh message is "made" for a moment first (pending, then the `spanish` event), and a
// selection is translated after a short wait. Nothing here contacts anything.
//
// Dev builds only. fakeHost.ts imports this file, so this file only imports types from it.

import type {
  EsActive,
  EsChatMode,
  EsLessonAnswer,
  EsLessonBlock,
  EsLessonPart,
  EsLessonSection,
  EsRendering,
  EsSettings,
  EsSpanAnswer,
  EsStats,
  EsWord,
} from '../api/generated/spanish/index.ts';
import type { MessageRow, TranscriptPage } from '../api/types.ts';
import type { FakeOpHandler } from './fakeHost.ts';

const SETTINGS: EsSettings = {
  enabled: false,
  everyChat: true,
  window: null,
  offUntil: null,
  dialect: 'es-ES',
  level: 'auto',
  strictness: 'normal',
  longReplies: 'summary',
  phone: true,
  model: null,
  lessonModel: null,
  offline: true,
};

// ---- The fake lesson ----
//
// A lesson is staged: pending at first (the loading state), the chips after a moment, then one
// section at a time, so `npx vite` shows the whole flow without a model. A selection with "hola"
// in it fails, to show the failure. The sections carry every block type, so the drawing can be
// looked at without a model.

const LESSON_ID = 4_242;

function fakeParts(selection: string): EsLessonPart[] {
  const words = selection.trim().split(/\s+/);
  if (words.length < 3) return [{ text: selection.trim(), kind: 'phrase' }];
  const half = Math.ceil(words.length / 2);
  return [
    { text: words.slice(0, half).join(' '), kind: 'unit' },
    { text: words.slice(half).join(' '), kind: 'phrase' },
  ];
}

function fakeSections(selection: string): EsLessonSection[] {
  const parts = fakeParts(selection);
  const first = parts[0]?.text ?? selection;
  const curated = selection.trim().toLowerCase() === 'se me ha olvidado';
  const one: EsLessonBlock[] = curated
    ? [
        { kind: 'meaning', text: 'I forgot the key: it slipped my mind. In Spanish the thing forgotten is the subject, and “me” is “from me”.' },
        { kind: 'pieces', parts: [ { es: 'se', en: 'part of the verb' }, { es: 'me', en: 'from me' }, { es: 'ha olvidado', en: 'has forgotten' } ] },
        { kind: 'compare', spanish: ['Se', 'me', 'ha olvidado', 'la llave'], english: [ { en: 'I', of: 1 }, { en: 'forgot', of: 2 }, { en: 'the key', of: 3 } ] },
        { kind: 'watchOut', text: 'The verb follows what is forgotten, not who forgets: one key takes “ha”, several keys take “han”.' },
        { kind: 'examples', items: [ { es: 'Se me ha olvidado el ordenador.', en: 'I forgot the computer.' }, { es: 'Se me han olvidado las llaves.', en: 'I forgot the keys.' } ] },
      ]
    : [
        { kind: 'meaning', text: `“${first}” is how this is said here. Read the whole sentence first: the part takes its meaning from what sits around it.` },
        { kind: 'pieces', parts: [ { es: first, en: `(the part, “${selection.trim()}”)` }, { es: '…', en: 'the rest of the sentence carries it' } ] },
        { kind: 'examples', items: [ { es: `${selection.trim()}.`, en: `(the sentence it sits in)` }, { es: `¿${selection.trim()}?`, en: `(the same part, asked)` } ] },
      ];
  const two: EsLessonBlock[] = curated
    ? [
        { kind: 'meaning', text: 'The key is what slipped away: it is the subject of the sentence, and “la llave” agrees with the verb.' },
        { kind: 'table', lemma: 'olvidar', forms: [ { form: 'olvido', marked: false }, { form: 'olvidas', marked: false }, { form: 'olvidó', marked: false }, { form: 'olvidado', marked: true } ] },
        { kind: 'roles', nodes: [ { es: 'la llave', en: 'the key' }, { es: 'se olvidó', en: 'slipped away' }, { es: 'de mí', en: 'from me' } ] },
        { kind: 'scene', icons: ['🔑', '🧠', '💬'] },
        { kind: 'examples', items: [ { es: 'Se me olvidó la llave de casa.', en: 'I forgot the house key.' }, { es: 'Se te olvidó el paraguas.', en: 'You forgot the umbrella.' } ] },
      ]
    : [
        { kind: 'meaning', text: `“${parts[1]?.text ?? selection.trim()}” completes the part above: together they are the whole thought.` },
        { kind: 'table', lemma: 'casa', forms: [ { form: 'casa', marked: false }, { form: 'casas', marked: true } ] },
        { kind: 'roles', nodes: [ { es: selection.trim(), en: '(the selection)' }, { es: first, en: `(the part above)` } ] },
        { kind: 'scene', icons: ['🏠', '🚗'] },
      ];
  const out: EsLessonSection[] = [{ heading: first, en: curated ? 'I forgot' : null, blocks: one }];
  if (parts.length > 1) out.push({ heading: parts[1]?.text ?? '', en: null, blocks: two });
  return out;
}

/** The lesson `elapsed` ms after it was asked for: the chips at 1.2 s, one section every 2 s
 * after that, ready when all of them are in. A selection with "hola" in it fails at once. */
function fakeLesson(selection: string, sentence: string | null, elapsed: number, votes: Array<{ section: number; up: boolean }>): EsLessonAnswer {
  const failed = selection.toLowerCase().includes('hola');
  const all = fakeParts(selection);
  const parts = !failed && elapsed >= 1_200 ? all : [];
  const wanted = !failed && elapsed >= 2_400 ? Math.min(Math.floor((elapsed - 2_400) / 2_000) + 1, all.length) : 0;
  const sections = fakeSections(selection).slice(0, wanted);
  return {
    id: LESSON_ID,
    state: failed ? 'failed' : parts.length > 0 && sections.length >= parts.length ? 'ready' : 'pending',
    reason: failed ? 'The local model is busy; the lesson could not be made.' : null,
    selection,
    sentence,
    parts,
    partsTotal: parts.length,
    sections,
    votes,
    model: null,
    guideVersion: '1',
    createdAt: Date.now(),
  };
}

const WORDS: Record<string, Omit<EsWord, 'surface' | 'key'>> = {
  ordenador: { lemma: 'ordenador', gloss: 'computer', strength: 34, weak: true, isNew: false, variant: 'computadora' },
  coche: { lemma: 'coche', gloss: 'car', strength: 22, weak: true, isNew: false, variant: 'carro' },
  grande: { lemma: 'grande', gloss: 'big', strength: 48, weak: true, isNew: false, variant: null },
  respuesta: { lemma: 'respuesta', gloss: null, strength: 10, weak: true, isNew: true, variant: null },
};

const word = (surface: string): EsWord => ({ surface, key: surface.toLowerCase(), ...WORDS[surface.toLowerCase()]! });

// What the word card finds for a few words: the bundled table's entries, the units and meanings a
// hover would get, so `npx vite` shows the card without a model. "viento" stays pending, to show
// the waiting state.
type Reading = { lemma: string; rank: number; pos: string; gender: string; senses: string[]; formDesc: string };
const reading = (lemma: string, rank: number, pos: string, senses: string[], formDesc = '', gender = ''): Reading => ({ lemma, rank, pos, gender, senses, formDesc });
const INFO: Record<string, Reading[]> = {
  ordenador: [reading('ordenador', 2041, 'noun', ['computer', 'ordinator, one who performs an'], '', 'masculine')],
  coche: [reading('coche', 319, 'noun', ['car, automobile', 'carriage, coach', 'car'], '', 'masculine')],
  casas: [reading('casa', 84, 'noun', ['house'], 'plural', 'feminine'), reading('casar', 322, 'verb', ['to marry'], 'you, present')],
  grandes: [reading('grande', 120, 'noun', ['big, large', 'great, grand', 'aged, old'], 'plural', 'feminine')],
  hemos: [reading('haber', 12, 'verb', ['to have', 'to hold, to possess', 'to exist'], 'we, present')],
  viento: [reading('viento', 1367, 'noun', ['wind (movement of air)', 'woodwind section', 'guy rope'], '', 'masculine')],
  del: [reading('del', 39, 'contraction', ['of the, from the'])],
  olvidado: [reading('olvidar', 277, 'verb', ['to forget', 'to leave behind, to forget', '[with le] to elude, to escape, to slip'], 'past participle')],
};
const UNITS: Record<string, string> = { olvidado: 'se me ha olvidado' };
const OWNS: Record<string, string> = { olvidado: 'forgotten' };
const MEANINGS: Record<string, string> = {
  olvidado: 'I forgot',
  ordenador: 'computer',
  coche: 'car',
  casas: 'houses',
  grandes: 'big',
  hemos: 'we have',
  del: 'of the',
  viento: 'it is windy',
};
const OTHERS: Record<string, string[]> = { olvidado: ['it slipped my mind', "it's gone out of my head"] };
const ENS: Record<string, string | null> = {
  olvidado: '⟦I forgot⟧ the car computer.',
  ordenador: 'I forgot the car ⟦computer⟧.',
  del: 'I forgot the computer ⟦of the⟧ car.',
  hemos: 'It is windy and ⟦we have⟧ seen big houses.',
};

export function spanishFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  const search = typeof location !== 'undefined' ? location.search : '';
  const on = /[?&](seed|spanish)=/.test(search);
  let settings: EsSettings = { ...SETTINGS, enabled: on };
  const chatModes = new Map<string, EsChatMode>();
  const made = new Set<number>();
  let spanSeq = 0;
  const spans = new Map<number, EsSpanAnswer>();
  // The fake lessons: when each was asked for, and the votes cast on each.
  const lessonAt = new Map<string, number>();
  const lessonVotes = new Map<string, Array<{ section: number; up: boolean }>>();
  let lastLesson: { key: string } | null = null;

  const stateFor = (chatId?: string): EsActive => {
    const mode = (chatId && chatModes.get(chatId)) || 'follow';
    if (mode === 'off') return { active: false, reason: 'chatOff', until: null, phone: settings.phone };
    if (mode === 'on') return { active: true, reason: 'chatOn', until: null, phone: settings.phone };
    if (!settings.enabled) return { active: false, reason: 'disabled', until: null, phone: settings.phone };
    if (settings.offUntil !== null && settings.offUntil > Date.now()) return { active: false, reason: 'offToday', until: settings.offUntil, phone: settings.phone };
    return { active: true, reason: 'allDay', until: null, phone: settings.phone };
  };

  const stats = (): EsStats => ({
    band: 'A1',
    reason: 'A1 · 452 common words known · tenses you write: present',
    knownWords: 452,
    tenses: ['present'],
    active: stateFor(),
    buckets: [
      { from: 0, to: 19, count: 38 },
      { from: 20, to: 39, count: 41 },
      { from: 40, to: 59, count: 57 },
      { from: 60, to: 79, count: 190 },
      { from: 80, to: 100, count: 262 },
    ],
    week: { learned: [], lookups: 0, wordsWritten: 0, messages: 0 },
    mostLookedUp: [],
    starterWords: 0,
  });

  const ready = (row: MessageRow): EsRendering => {
    const own = row.role === 'user';
    // "Hola" is there so the fake lesson can be made to fail: a selection with it in it fails.
    const spanish = own
      ? `Yo quiero pregunta de ejemplo ${row.id}.`
      : `Hola: Respuesta de ejemplo ${row.id}: se me ha olvidado el ordenador del coche. Hace viento y hemos visto casas grandes.`;
    return {
      messageId: row.id,
      state: 'ready',
      reason: null,
      askable: false,
      mode: own ? 'own' : 'full',
      spanish,
      words: own ? [] : [word('olvidado'), word('ordenador'), word('coche'), word('viento'), word('hemos'), word('casas'), word('grandes')],
      fixes: own ? [{ written: 'quiro', fixed: 'quiero' }] : [],
      version: 1,
      band: 'A1',
      check: { known: 0.93, new: 1, attempts: 1, passed: true },
      // Every fifth one is the offline translator's.
      rough: row.id % 5 === 0,
    };
  };
  const without = (id: number, state: EsRendering['state'], reason: string | null): EsRendering => ({
    messageId: id,
    state,
    reason,
    askable: false,
    mode: null,
    spanish: null,
    words: [],
    fixes: [],
    version: 0,
    band: null,
    check: null,
    rough: false,
  });

  const handler: FakeOpHandler = (op, a, ctx) => {
    switch (op) {
      case 'es_state':
        return stateFor(typeof a.chatId === 'string' ? a.chatId : undefined);
      case 'es_settings_get':
        return settings;
      case 'es_settings_save':
        settings = { ...(a.settings as EsSettings) };
        ctx.emit({ kind: 'spanish', what: 'state' });
        return settings;
      case 'es_chat_set': {
        const chatId = String(a.chatId);
        chatModes.set(chatId, a.mode as EsChatMode);
        ctx.emit({ kind: 'spanish', what: 'state', chatId });
        return stateFor(chatId);
      }
      case 'es_stats':
        return stats();
      case 'es_words':
        return { rows: [], total: 0 };
      case 'es_word_mark':
        ctx.emit({ kind: 'spanish', what: 'words' });
        return { lemma: String(a.lemma) };
      case 'es_import_candidates':
        return { candidates: [] };
      case 'es_import':
        return { added: 0, already: 0, unknown: [] };
      case 'es_render': {
        const chatId = String(a.chatId);
        const ids = (a.ids as number[]) ?? [];
        const off = !stateFor(chatId).active && a.force !== true;
        const page = ctx.call('transcript_page', { chatId }) as TranscriptPage | undefined;
        const renderings = ids.map((id): EsRendering => {
          if (off) return without(id, 'off', 'The Spanish view is off.');
          const row = page?.messages.find((m) => m.id === id);
          if (!row || (row.role !== 'assistant' && row.role !== 'user')) return without(id, 'off', 'This message is not shown in Spanish.');
          if (id % 7 === 0 && !made.has(id) && a.again !== true) {
            made.add(id);
            setTimeout(() => ctx.emit({ kind: 'spanish', what: 'rendering', chatId, ids: [id] }), 1500);
            return without(id, 'pending', null);
          }
          return ready(row);
        });
        return { renderings };
      }
      case 'es_events':
        return {};
      case 'es_english': {
        const text = String(a.text);
        return { english: /[¿¡áéíóúñ]/i.test(text) ? `(in English) ${text}` : null, rough: false, failed: false };
      }
      case 'es_span': {
        const id = ++spanSeq;
        const text = String(a.text);
        const answer = (): EsSpanAnswer => ({ id, state: 'ready', text: a.to === 'en' ? `(in English) ${text}` : `(en español) ${text}`, reason: null, rough: true, improving: true });
        spans.set(id, { id, state: 'pending', text: null, reason: null, rough: false, improving: false });
        setTimeout(() => {
          spans.set(id, answer());
          ctx.emit({ kind: 'spanish', what: 'span', id });
        }, 900);
        return spans.get(id);
      }
      case 'es_span_get':
        return spans.get(Number(a.id)) ?? { id: Number(a.id), state: 'failed', text: null, reason: 'That translation is gone.', rough: false, improving: false };
      case 'es_offline':
        return { ready: true, downloading: false, doneMb: 54, totalMb: 54, reason: null };
      case 'es_word_info': {
        const rows = (a.words as string[]).flatMap((w) => (INFO[w.toLowerCase()] ?? []).map((r) => ({ word: w, ...r })));
        return { rows };
      }
      case 'es_word': {
        const words = (a.words as string[]) ?? [];
        // "viento" stays pending, to show the card's waiting state.
        if (words.some((w) => w.toLowerCase() === 'viento')) return { sha: 'viento', state: 'pending', reason: null, units: [], improving: true };
        return {
          sha: String(a.sentence),
          state: 'ready',
          reason: null,
          improving: words.some((w) => w.toLowerCase() === 'coche'),
          units: words.map((w) => ({
            key: w,
            unit: UNITS[w.toLowerCase()] ?? w,
            meaning: MEANINGS[w.toLowerCase()] ?? `meaning of ${w}`,
            own: OWNS[w.toLowerCase()] ?? null,
            other: OTHERS[w.toLowerCase()] ?? [],
            en: ENS[w.toLowerCase()] ?? null,
            rough: w.toLowerCase() === 'coche',
          })),
        };
      }
      case 'es_speech_state':
        return { available: true, voice: 'es_ES-davefx-medium' };
      case 'es_lesson': {
        const selection = String(a.selection);
        const sentence = typeof a.sentence === 'string' ? a.sentence : null;
        const key = `${selection}\n${sentence ?? ''}`;
        if (a.again === true || !lessonAt.has(key)) lessonAt.set(key, Date.now());
        lastLesson = { key };
        const votes = lessonVotes.get(key) ?? [];
        return fakeLesson(selection, sentence, Date.now() - (lessonAt.get(key) ?? Date.now()), votes);
      }
      case 'es_lesson_vote': {
        // The vote is on the section of the lesson the dialog shows: the one asked for last.
        const key = lastLesson?.key;
        if (key) {
          const section = Number(a.section);
          const up = a.up === true;
          const votes = (lessonVotes.get(key) ?? []).filter((v) => v.section !== section);
          votes.push({ section, up });
          lessonVotes.set(key, votes);
        }
        return {};
      }
      default:
        return undefined;
    }
  };
  return { prefixes: ['es_'], handler };
}
