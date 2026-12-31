// Dev fake host: the Spanish layer's ops over a made-up reader, so `npx vite` shows the layer. It is
// on when the page URL has `?seed=N` (the seeded chat) or `?spanish=on`; otherwise the layer is off
// and the app looks as it always did. Replies get a short invented Spanish with a few marked words;
// every seventh message is "made" for a moment first (pending, then the `spanish` event), and a
// selection is translated after a short wait. Nothing here contacts anything.
//
// Dev builds only. fakeHost.ts imports this file, so this file only imports types from it.

import type { EsActive, EsChatMode, EsRendering, EsSettings, EsSpanAnswer, EsStats, EsWord } from '../api/generated/spanish/index.ts';
import type { MessageRow, TranscriptPage } from '../api/types.ts';
import type { FakeOpHandler } from './fakeHost.ts';

const SETTINGS: EsSettings = {
  enabled: false,
  window: null,
  offUntil: null,
  dialect: 'es-ES',
  level: 'auto',
  strictness: 'normal',
  longReplies: 'summary',
  phone: true,
  model: null,
};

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
    const spanish = own
      ? `Yo quiero pregunta de ejemplo ${row.id}.`
      : `Respuesta de ejemplo ${row.id}: se me ha olvidado el ordenador del coche. Hace viento y hemos visto casas grandes.`;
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
      case 'es_span': {
        const id = ++spanSeq;
        const text = String(a.text);
        const answer = (): EsSpanAnswer => ({ id, state: 'ready', text: a.to === 'en' ? `(in English) ${text}` : `(en español) ${text}`, reason: null });
        spans.set(id, { id, state: 'pending', text: null, reason: null });
        setTimeout(() => {
          spans.set(id, answer());
          ctx.emit({ kind: 'spanish', what: 'span', id });
        }, 900);
        return spans.get(id);
      }
      case 'es_span_get':
        return spans.get(Number(a.id)) ?? { id: Number(a.id), state: 'failed', text: null, reason: 'That translation is gone.' };
      case 'es_word_info': {
        const rows = (a.words as string[]).flatMap((w) => (INFO[w.toLowerCase()] ?? []).map((r) => ({ word: w, ...r })));
        return { rows };
      }
      case 'es_word': {
        const words = (a.words as string[]) ?? [];
        // "viento" stays pending, to show the card's waiting state.
        if (words.some((w) => w.toLowerCase() === 'viento')) return { sha: 'viento', state: 'pending', reason: null, units: [] };
        return {
          sha: String(a.sentence),
          state: 'ready',
          reason: null,
          units: words.map((w) => ({
            key: w,
            unit: UNITS[w.toLowerCase()] ?? w,
            meaning: MEANINGS[w.toLowerCase()] ?? `meaning of ${w}`,
            other: OTHERS[w.toLowerCase()] ?? [],
            en: ENS[w.toLowerCase()] ?? null,
          })),
        };
      }
      case 'es_speech_state':
        return { available: true, voice: 'es_ES-davefx-medium' };
      default:
        return undefined;
    }
  };
  return { prefixes: ['es_'], handler };
}
