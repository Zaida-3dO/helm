import assert from 'node:assert/strict';
import { test } from 'node:test';
import { EventBus } from '../api/events.ts';
import type { EsActive, EsRendering, EsSettings, EsWord } from './api.ts';
import { fold, marksKey, splitWords, wordKey } from './decorate.ts';
import { chipModel, clockText, endingSplit, enParts, formLine, lettersOf, nextFourAm, noteFor, NO_FLAGS, originalFor, otherTranslations, ownMeaning, readingFor, rowMenuIds, sentenceAt, sentencesOf, showsSpanish, snapOffsets, splitSentences, unitAt, unitParts, VOTE_REASONS, wordLines, type RowFlags } from './model.ts';
import { readsAsSpanish, spanRequest } from './selection.ts';
import { RequestBatcher, SpanishStore, type Timers } from './store.ts';
import { SEEN_MS, ViewTracker, VIEW_MAX_MS } from './views.ts';
import type { EsViewEvent } from './api.ts';

const word = (surface: string, over: Partial<EsWord> = {}): EsWord => ({
  surface,
  key: wordKey(surface),
  lemma: surface.toLowerCase(),
  gloss: 'meaning',
  strength: 30,
  weak: true,
  isNew: false,
  variant: null,
  ...over,
});

const rendering = (over: Partial<EsRendering> = {}): EsRendering => ({
  messageId: 1,
  state: 'ready',
  reason: null,
  askable: false,
  mode: 'full',
  spanish: 'Hola.',
  words: [],
  fixes: [],
  version: 1,
  band: 'A1',
  check: null,
  rough: false,
  ...over,
});

const active = (over: Partial<EsActive> = {}): EsActive => ({ active: true, reason: 'allDay', until: null, phone: true, ...over });
const settings = (over: Partial<EsSettings> = {}): EsSettings => ({
  enabled: true,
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
  ...over,
});

test('splitWords marks the weak words, whatever the case and punctuation, and each repeat; accents count', () => {
  const words = [word('canción'), word('ordenador')];
  const rows: { text: string; marked: string[]; plain: string }[] = [
    { text: 'La canción es buena.', marked: ['canción'], plain: 'La  es buena.' },
    { text: 'CANCIÓN, cancion y Canción', marked: ['CANCIÓN', 'Canción'], plain: ', cancion y ' },
    { text: '¿El ordenador? Sí, el ordenador.', marked: ['ordenador', 'ordenador'], plain: '¿El ? Sí, el .' },
    { text: 'Sin palabras raras.', marked: [], plain: 'Sin palabras raras.' },
    { text: '', marked: [], plain: '' },
    { text: 'ordenadores', marked: [], plain: 'ordenadores' },
  ];
  for (const r of rows) {
    const segs = splitWords(r.text, words);
    assert.equal(segs.map((s) => s.text).join(''), r.text, `the pieces put back give ${r.text}`);
    assert.deepEqual(segs.filter((s) => s.word).map((s) => s.text), r.marked, r.text);
    assert.equal(segs.filter((s) => !s.word).map((s) => s.text).join(''), r.plain, r.text);
  }
  // The ñ is a letter of its own: ano is not año.
  assert.equal(fold('Año'), 'año');
  assert.deepEqual(splitWords('ano año', [word('año')]).filter((s) => s.word).map((s) => s.text), ['año']);
  // A form without its accent is another word: a weak `está` (is) never marks `esta` (this).
  assert.deepEqual(splitWords('Esta casa está bien.', [word('está')]).filter((s) => s.word).map((s) => s.text), ['está']);
  // A corrected word of the reader's own Spanish is marked as a fix, and wins over a weak word.
  const fixed = splitWords('Yo quiero café', [word('quiero')], [{ written: 'quiro', fixed: 'quiero' }]);
  assert.deepEqual(fixed.filter((s) => s.fix).map((s) => [s.text, s.fix?.written]), [['quiero', 'quiro']]);
});

test('requests are batched: one call after 150 ms, 20 ids at most, each id once, options kept apart', () => {
  const sent: { chatId: string; ids: number[]; opts: object }[] = [];
  const timers: { fn: (() => void) | null; ms: number }[] = [];
  const fake: Timers = {
    set: (fn, ms) => {
      timers.push({ fn, ms });
      return timers.length - 1;
    },
    clear: (h) => {
      timers[h as number]!.fn = null;
    },
  };
  const b = new RequestBatcher((chatId, ids, opts) => sent.push({ chatId, ids, opts }), fake);
  for (let i = 1; i <= 25; i++) b.add('c1', i);
  b.add('c1', 3); // again: the same id is sent once
  b.add('c1', 99, { force: true });
  b.add('c2', 7);
  assert.equal(timers.length, 1, 'one timer for the whole burst');
  assert.equal(timers[0]!.ms, 150);
  assert.equal(sent.length, 0, 'nothing is sent before the pause');
  timers[0]!.fn!();
  assert.deepEqual(
    sent.map((s) => [s.chatId, s.ids.length, JSON.stringify(s.opts)]),
    [
      ['c1', 20, '{}'],
      ['c1', 5, '{}'],
      ['c1', 1, '{"force":true}'],
      ['c2', 1, '{}'],
    ],
  );
  assert.deepEqual(sent[1]!.ids, [21, 22, 23, 24, 25]);
  // The next burst starts a new timer.
  b.add('c1', 1);
  assert.equal(timers.length, 2);
});

test('a view reports once: seen after 4 s with the window in front, one hover per word, the spans, the minute', () => {
  let t = 1_000;
  const sent: EsViewEvent[] = [];
  const v = new ViewTracker((e) => sent.push(e), () => t);
  // Not long enough and nothing done: nothing is sent.
  v.enter('c', 1);
  t += SEEN_MS - 1;
  v.leave(1);
  assert.equal(sent.length, 0);
  // Seen, with one hover counted once and a selection.
  v.enter('c', 2);
  v.hover('c', 2, 'canción');
  v.hover('c', 2, 'canción');
  v.hover('c', 2, 'ordenador');
  v.span('c', 2, 'la canción');
  t += SEEN_MS;
  v.leave(2);
  assert.deepEqual(sent.pop(), { chatId: 'c', messageId: 2, seen: true, hovered: ['canción', 'ordenador'], spans: ['la canción'] });
  // A hover on a row that was not on screen long is still reported, as not seen.
  v.enter('c', 3);
  v.hover('c', 3, 'coche');
  v.leave(3);
  assert.deepEqual(sent.pop(), { chatId: 'c', messageId: 3, seen: false, hovered: ['coche'], spans: [] });
  // Time behind another window does not count.
  v.enter('c', 4);
  t += 3_000;
  v.setFocused(false);
  t += 30_000;
  v.setFocused(true);
  t += 500;
  v.leave(4);
  assert.equal(sent.length, 0, '3.5 s in front is not seen');
  v.enter('c', 5);
  t += 3_000;
  v.setFocused(false);
  v.setFocused(true);
  t += 1_000;
  v.leave(5);
  assert.equal(sent.pop()?.seen, true, '4 s in front over two stretches is seen');
  // A minute ends the view and starts the next one.
  v.enter('c', 6);
  t += VIEW_MAX_MS;
  v.sweep();
  assert.equal(sent.pop()?.seen, true);
  t += SEEN_MS;
  v.endChat('c');
  assert.equal(sent.pop()?.seen, true, 'the next view runs on');
  v.endAll();
  assert.equal(sent.length, 0);
});

test('what a row shows and what its menu offers, by state', () => {
  const ready = rendering();
  const rows: { name: string; state: EsActive | undefined; r: EsRendering | undefined; flags: RowFlags; spanish: boolean; menu: string[] }[] = [
    { name: 'on and ready', state: active(), r: ready, flags: NO_FLAGS, spanish: true, menu: ['show-original', 'translate-again', 'copy-spanish'] },
    { name: 'on and a summary', state: active(), r: rendering({ mode: 'summary' }), flags: NO_FLAGS, spanish: true, menu: ['show-original', 'translate-again', 'copy-spanish', 'translate-all'] },
    { name: 'on, original picked', state: active(), r: ready, flags: { showOriginal: true, forced: false }, spanish: false, menu: ['show-spanish', 'copy-spanish'] },
    { name: 'off for the chat', state: active({ active: false, reason: 'chatOff' }), r: undefined, flags: NO_FLAGS, spanish: false, menu: ['show-spanish'] },
    { name: 'off, one-off Show in Spanish', state: active({ active: false, reason: 'outsideWindow' }), r: ready, flags: { showOriginal: false, forced: true }, spanish: true, menu: ['show-original', 'translate-again', 'copy-spanish'] },
    { name: 'on and still pending', state: active(), r: rendering({ state: 'pending', spanish: null }), flags: NO_FLAGS, spanish: false, menu: [] },
    { name: 'on and no model', state: active(), r: rendering({ state: 'waiting', spanish: null, reason: 'No local model is reachable.' }), flags: NO_FLAGS, spanish: false, menu: ['translate-again'] },
    { name: 'on and failed', state: active(), r: rendering({ state: 'failed', spanish: null }), flags: NO_FLAGS, spanish: false, menu: ['translate-again'] },
    { name: 'on, not a message the layer renders', state: active(), r: rendering({ state: 'off', spanish: null }), flags: NO_FLAGS, spanish: false, menu: [] },
    { name: 'on, arrived while the view was off', state: active(), r: rendering({ state: 'off', spanish: null, askable: true }), flags: NO_FLAGS, spanish: false, menu: ['show-spanish'] },
    { name: 'a chat on another computer', state: active({ active: false, reason: 'remote' }), r: undefined, flags: NO_FLAGS, spanish: false, menu: [] },
    { name: 'state not read yet', state: undefined, r: undefined, flags: NO_FLAGS, spanish: false, menu: [] },
  ];
  for (const x of rows) {
    assert.equal(showsSpanish(x.state, x.r, x.flags), x.spanish, `${x.name}: shown`);
    assert.deepEqual(rowMenuIds(x.state, x.r, x.flags), x.menu, `${x.name}: menu`);
  }
  // The small mark under the English while there is no Spanish.
  assert.deepEqual(noteFor(active(), rendering({ state: 'pending', spanish: null }), NO_FLAGS), { kind: 'pending', reason: null });
  assert.deepEqual(noteFor(active(), rendering({ state: 'waiting', spanish: null, reason: 'busy' }), NO_FLAGS), { kind: 'waiting', reason: 'busy' });
  assert.equal(noteFor(active({ active: false, reason: 'disabled' }), rendering({ state: 'waiting', spanish: null }), NO_FLAGS), null, 'nothing is drawn while the view is off');
  assert.equal(noteFor(active(), rendering({ state: 'off', spanish: null }), NO_FLAGS), null);
});

test('the chip is drawn only for a person who has the layer in play, and says why it is on or off', () => {
  const at = new Date(2026, 11, 7, 20, 0).getTime();
  const until = new Date(2026, 11, 7, 23, 0).getTime();
  const four = new Date(2026, 11, 8, 4, 0).getTime();
  const rows: { name: string; s: EsSettings | null; st: EsActive | undefined; visible: boolean; on?: boolean; says?: RegExp; paused?: boolean }[] = [
    { name: 'not read yet', s: null, st: undefined, visible: false },
    { name: 'the layer off', s: settings({ enabled: false }), st: active({ active: false, reason: 'disabled' }), visible: false },
    { name: 'on in its window', s: settings(), st: active({ reason: 'window', until }), visible: true, on: true, says: /on until 23:00/ },
    { name: 'on all day', s: settings(), st: active(), visible: true, on: true, says: /on all day/ },
    { name: 'outside the window', s: settings(), st: active({ active: false, reason: 'outsideWindow', until: at + 3_600_000 }), visible: true, on: false, says: /outside its hours.*21:00/ },
    { name: 'off for today', s: settings({ offUntil: four }), st: active({ active: false, reason: 'offToday', until: four }), visible: true, on: false, says: /off for today.*04:00/, paused: true },
    { name: 'this chat never', s: settings(), st: active({ active: false, reason: 'chatOff' }), visible: true, on: false, says: /off in this chat/ },
    { name: 'this chat always, layer off', s: settings({ enabled: false }), st: active({ reason: 'chatOn' }), visible: true, on: true, says: /on in this chat/ },
    { name: 'a chat on another computer', s: settings(), st: active({ active: false, reason: 'remote' }), visible: false },
    { name: 'only chosen chats: the button stays, with no hour in its words', s: settings({ everyChat: false }), st: active({ active: false, reason: 'notChosen' }), visible: true, on: false, says: /^Spanish is off in this chat; it turns on only in the chats you choose\.$/ },
  ];
  for (const x of rows) {
    const m = chipModel(x.s, x.st, at);
    assert.equal(m.visible, x.visible, `${x.name}: visible`);
    if (!x.visible) continue;
    assert.equal(m.on, x.on, `${x.name}: on`);
    assert.match(m.tooltip, x.says!, x.name);
    assert.equal(m.pausedToday, x.paused ?? false, `${x.name}: paused`);
  }
});

test('small rules: the next 04:00, clock text, the hover card lines, the selection request', () => {
  const evening = new Date(2026, 11, 7, 22, 30).getTime();
  const small = new Date(2026, 11, 8, 1, 0).getTime();
  assert.equal(nextFourAm(evening), new Date(2026, 11, 8, 4, 0).getTime());
  assert.equal(nextFourAm(small), new Date(2026, 11, 8, 4, 0).getTime(), 'a late night still counts as the same evening');
  assert.equal(clockText(new Date(2026, 11, 8, 4, 5).getTime()), '04:05');
  assert.deepEqual(wordLines({ gloss: 'juice' }), ['juice'], 'the meaning and nothing else');
  assert.deepEqual(wordLines({ gloss: null }), ['Select it to translate']);
  const rows: [string, boolean, object][] = [
    ['the sky is blue', false, { ok: true, to: 'es', text: 'the sky is blue' }],
    ['el cielo\n  es azul', true, { ok: true, to: 'en', text: 'el cielo es azul' }],
    ['   ', false, { ok: false, error: 'Select some text to translate.' }],
    ['x'.repeat(2001), false, { ok: false, error: 'Select at most 2,000 characters at a time.' }],
  ];
  for (const [text, spanishBody, want] of rows) assert.deepEqual(spanRequest(text, spanishBody), want, text.slice(0, 20));
  // Where the selection sits decides the direction: the English fold inside a Spanish body is English.
  const at = (...marks: string[]) => ({ closest: (sel: string) => (marks.some((m) => sel === `[${m}]`) ? {} : null) }) as unknown as Element;
  assert.equal(readsAsSpanish(at('data-es-body')), true, 'the Spanish');
  assert.equal(readsAsSpanish(at('data-es-body', 'data-es-original')), false, 'the English fold');
  assert.equal(readsAsSpanish(at()), false, 'the rest of the page');
  assert.equal(readsAsSpanish(null), false);
});

test('the store asks only when the view is on, batches, keeps a ready rendering, and a toggle never touches the row', async () => {
  const calls: { op: string; args: Record<string, unknown> }[] = [];
  let state = active({ active: false, reason: 'disabled' });
  let madeTwo = false;
  const api = (async (op: string, args: Record<string, unknown> = {}) => {
    calls.push({ op, args });
    if (op === 'es_state') return state;
    if (op === 'es_settings_get') return settings();
    if (op === 'es_render') {
      const ids = args.ids as number[];
      // Message 2 is "being made" the first time it is asked about.
      const slow = (id: number) => id === 2 && !madeTwo;
      const out = ids.map((id) => rendering({ messageId: id, state: slow(id) ? 'pending' : 'ready', spanish: slow(id) ? null : `Hola ${id}.` }));
      if (ids.includes(2)) madeTwo = true;
      return { renderings: out };
    }
    return {};
  }) as never;
  const timers: (() => void)[] = [];
  const store = new SpanishStore({ api, bus: new EventBus(), timers: { set: (fn) => timers.push(fn), clear: () => undefined } });
  const settle = () => new Promise((r) => setTimeout(r, 0));
  store.watch('c1');
  await settle();
  // The view is off: a drawn row is not asked about.
  store.want(1, 'c1', 'c1');
  assert.equal(timers.length, 0);
  // It comes on (the window opened): the host says so, the drawn row is asked.
  const untrack = store.track(1, 'c1', 'c1');
  store.track(2, 'c1', 'c1');
  state = active();
  store.bus.dispatch({ kind: 'spanish', what: 'state' });
  await settle();
  assert.equal(timers.length, 1, 'the mounted rows are asked after one pause');
  store.want(2, 'c1', 'c1');
  timers.shift()!();
  await settle();
  const render = calls.filter((c) => c.op === 'es_render');
  assert.equal(render.length, 1);
  assert.deepEqual(render[0]!.args, { chatId: 'c1', ids: [1, 2] });
  assert.equal(store.rendering(1)?.spanish, 'Hola 1.');
  assert.equal(store.rendering(2)?.state, 'pending');
  const before = store.rowKey(1, 'c1');
  // "Show original" is view state: nothing is sent, the row's key changes, the rendering stays.
  store.showOriginal(1);
  assert.notEqual(store.rowKey(1, 'c1'), before);
  assert.equal(store.flags(1).showOriginal, true);
  assert.equal(calls.filter((c) => c.op === 'es_render').length, 1);
  assert.equal(store.rendering(1)?.spanish, 'Hola 1.');
  // The host says row 2 has its answer: it is asked again, and the old answer is replaced.
  store.bus.dispatch({ kind: 'spanish', what: 'rendering', chatId: 'c1', ids: [2] });
  assert.equal(timers.length, 2, 'the batch, and the poll that guards a missed event while it is pending');
  timers.shift()!(); // the poll asks row 2 again; the ask joins the batch below
  timers.shift()!();
  await settle();
  assert.equal(store.rendering(2)?.state, 'ready');
  // "Translate again" asks with again and keeps the old Spanish on screen until the new one is there.
  store.again(1, 'c1', 'c1');
  assert.equal(store.flags(1).showOriginal, false);
  assert.equal(store.rendering(1)?.state, 'ready');
  timers.shift()!();
  await settle();
  assert.deepEqual(calls.filter((c) => c.op === 'es_render').at(-1)!.args, { chatId: 'c1', ids: [1], again: true });
  // A word crossed the known line, many views at once: the drawn rows are asked again once, later.
  const asked = calls.filter((c) => c.op === 'es_render').length;
  store.bus.dispatch({ kind: 'spanish', what: 'words' });
  store.bus.dispatch({ kind: 'spanish', what: 'words' });
  assert.equal(timers.length, 1, 'one pause for a burst of word events');
  timers.shift()!();
  assert.equal(timers.length, 1, 'then one batch for the drawn rows');
  timers.shift()!();
  await settle();
  assert.equal(calls.filter((c) => c.op === 'es_render').length, asked + 1);
  // Closing the chat takes the toggles of its rows, and lets go of a row no longer drawn.
  store.showOriginal(2);
  untrack();
  store.chatClosed('c1');
  assert.equal(store.flags(2).showOriginal, false);
  assert.equal(store.rendering(1), undefined);
  assert.equal(store.rendering(2)?.state, 'ready');
});

test('the other translations: a phrase takes the model\'s wordings, one word only the dictionary\'s', () => {
  const reading = (lemma: string, ...senses: string[]) => ({ lemma, pos: 'verb', gender: '', senses, formDesc: '' });
  const tener = reading('tener', 'to have', 'to hold', 'to contain');
  const listo = reading('listo', 'clever, smart', 'ready, set, all set, prepared', 'alert');
  const lista = reading('lista', 'list, roll', 'stripe', 'roster');
  const forms = reading('listar', 'to list');
  assert.deepEqual(otherTranslations('tengas', 'you have', ['you had'], [tener]), { title: 'tener can also mean', rows: ['to hold', 'to contain'] });
  // Which "lista" this is shows in the meaning; with no sign, a word that reads two ways shows none.
  assert.equal(readingFor([listo, lista, forms], 'ready'), listo);
  assert.equal(readingFor([listo, lista, forms], 'list'), lista);
  assert.equal(otherTranslations('lista', 'nimble', ['a shopping list'], [listo, lista]), null);
  assert.deepEqual(otherTranslations('lista', 'ready', [], [listo, lista])?.rows, ['clever, smart', 'set, all set, prepared', 'alert']);
  assert.deepEqual(otherTranslations('viento', 'wind', [], [reading('viento', 'wind (movement of air)', 'woodwind section', 'in various expressions about the weather')])?.rows, ['woodwind section']);
  assert.deepEqual(otherTranslations('gustan', 'like', [], [reading('gustar', 'translated as "to like", analyzable in', 'to want, to please', 'to like, to enjoy')])?.rows, ['to want, to please', 'to enjoy']);
  assert.deepEqual(otherTranslations('rompió', 'broke', [], [reading('romper', 'to break', 'to break up, terminate')])?.rows, ['terminate']);
  assert.deepEqual(otherTranslations('prueba', 'test', [], [reading('prueba', 'proof', 'an examination, test, or quiz')])?.rows, ['proof', 'an examination, quiz']);
  assert.deepEqual(otherTranslations('para', 'for', [], [reading('para', 'for, to', 'to, in order to', 'by, due')])?.rows, ['to', 'in order to', 'by, due']);
  // A meaning the table's senses do not hold: its others are not shown. Before one, they are.
  const informe = reading('informe', 'shapeless, formless', 'misshapen');
  assert.equal(otherTranslations('informe', 'report', [], [informe]), null);
  assert.deepEqual(otherTranslations('informe', null, [], [informe])?.rows, ['shapeless, formless', 'misshapen']);
  // A phrase: at most two, none that says the answer again, and never the dictionary's.
  assert.deepEqual(otherTranslations('hace viento', 'it is windy', ['it is windy', 'windy', 'there is wind', 'it blows', 'gusty'], [tener]), { title: 'Also', rows: ['there is wind', 'it blows'] });
  assert.equal(otherTranslations('me ha olvidado', 'I forgot', [], [tener]), null);
  // A word that opens a phrase says its own meaning too: the model's, else the dictionary's only one.
  const phrase = { key: 'ha', unit: 'se ha emparejado', own: null };
  const ha = reading('haber', 'to have', 'to exist');
  for (const [unit, readings, want] of [
    [{ ...phrase, own: 'has' }, [ha], 'has'],
    [phrase, [ha], 'to have'],
    [phrase, [ha, reading('otro', 'other')], null],
    [phrase, [], null],
    [{ key: 'ha', unit: 'ha', own: 'has' }, [ha], null],
    [undefined, [ha], null],
  ] as const) {
    assert.equal(ownMeaning(unit, readings), want);
  }
});

test('the card cuts sentences, snaps selections and reads the answer', () => {
  // The sentence cutting follows the host's rules: stops end a sentence, abbreviations, list
  // markers, code and placeholders do not.
  assert.deepEqual(splitSentences('El dr. García llegó. Luego comimos.').map((s) => s.text), ['El dr. García llegó.', 'Luego comimos.']);
  assert.deepEqual(splitSentences('Hay pan, agua, etc. Y más.').map((s) => s.text), ['Hay pan, agua, etc. Y más.']);
  assert.deepEqual(splitSentences('1. Uno. 2. Dos.').map((s) => s.text), ['1. Uno.', '2. Dos.']);
  assert.deepEqual(splitSentences('Ejecuta `cargo build. test` y listo.').map((s) => s.text), ['Ejecuta `cargo build. test` y listo.']);
  assert.deepEqual(splitSentences('Corre ⟦1⟧. Luego.').map((s) => s.text), ['Corre ⟦1⟧.', 'Luego.']);
  assert.deepEqual(splitSentences('La casa y la casa son casas.').map((s) => s.text), ['La casa y la casa son casas.']);
  // Snapping: a word with a letter covered counts, wholly.
  const text = 'Se me ha olvidado la llave.';
  assert.deepEqual(snapOffsets(text, 7, 12), [6, 17], 'a olv covers parts of "ha" and "olvidado"');
  // Only a word with a letter selected: the space a double click takes along brings in nothing.
  for (const [from, to, want] of [[9, 18, 'olvidado '], [8, 17, ' olvidado'], [12, 18, 'olvidado '], [8, 19, ' olvidado la'], [5, 6, ' ']] as const) {
    assert.equal(text.slice(...snapOffsets(text, from, to)), want, `${from} to ${to}`);
  }
  const at = sentenceAt(splitSentences(text), ...snapOffsets(text, 8, 12));
  assert.equal(at?.text, text);
  // The English with the marked part, and nothing when the answer pointed at no part.
  assert.deepEqual(enParts('⟦I forgot⟧ the key.'), { before: '', marked: 'I forgot', after: ' the key.' });
  assert.equal(enParts('I forgot the key.'), null);
  // The unit's words, the quiet line, and the other meanings.
  assert.deepEqual(unitParts('hace … viento'), ['hace', 'viento']);
  assert.deepEqual(unitParts('se me ha olvidado'), ['se', 'me', 'ha', 'olvidado']);
  assert.equal(formLine({ lemma: 'haber', pos: 'verb', gender: '', formDesc: 'we, present' }, 'hemos'), 'we, present · verb');
  assert.equal(formLine({ lemma: 'casa', pos: 'noun', gender: 'feminine', formDesc: '' }, 'casas'), 'noun · feminine');
  assert.equal(formLine(undefined, 'x'), '');
  assert.equal(formLine({ lemma: 'listo', pos: 'intj', gender: 'feminine', formDesc: '' }, 'lista'), '', 'no "interjection" for an adjective');
  // A message as drawn: each line cut on its own, the offsets into the whole.
  const whole = 'Primero. Segundo sin punto\nTercero 🙂 aquí.';
  assert.deepEqual(sentencesOf(whole).map((s) => whole.slice(s.start, s.end).trim()), ['Primero.', 'Segundo sin punto', 'Tercero 🙂 aquí.']);
  assert.equal(lettersOf('**Hola**, mundo.'), lettersOf('Hola, mundo.'));
  assert.deepEqual([...unitAt('Hoy se me ha olvidado, me temo.', 'se me ha olvidado')], [1, 2, 3, 4]);
  assert.deepEqual([...unitAt('Hace mucho viento.', 'hace … viento')], [0, 2]);
  // A unit word is its own piece, lightly marked, and a marked word still wins over it.
  const pieces = splitWords('La casa y la casa son casas.', [], [], new Set(['casa']));
  assert.deepEqual(pieces.filter((p) => p.unit).map((p) => p.text), ['casa', 'casa']);
});

test('the card store asks once and remembers the table and the sentence', async () => {
  const calls: string[] = [];
  const api = (async (op: string, args: Record<string, unknown> = {}) => {
    calls.push(op);
    if (op === 'es_word_info') {
      return {
        rows: [{ word: String((args.words as string[])[0] ?? ''), lemma: 'olvidar', rank: 1, pos: 'verb', gender: '', senses: ['house', 'home'], formDesc: 'we, present' }],
      };
    }
    if (op === 'es_word') {
      return {
        sha: 's',
        state: 'ready',
        reason: null,
        units: [{ key: String((args.words as string[])[0] ?? ''), unit: 'se me ha olvidado', meaning: 'I forgot', other: [], en: null, rough: false }],
      };
    }
    return {};
  }) as never;
  const store = new SpanishStore({ api, bus: new EventBus() });
  const settle = () => new Promise((r) => setTimeout(r, 0));
  store.wordInfoFor(['olvidado']);
  await settle();
  assert.equal(store.readingsFor('olvidado')[0]?.formDesc, 'we, present');
  store.wordInfoFor(['olvidado']);
  await settle();
  assert.equal(calls.filter((c) => c === 'es_word_info').length, 1, 'the table is asked once per word');
  const first = await store.askWord('Se me ha olvidado.', ['olvidado']);
  assert.equal(first?.units.length, 1);
  const again = await store.askWord('Se me ha olvidado.', ['olvidado']);
  assert.equal(again, first);
  assert.equal(calls.filter((c) => c === 'es_word').length, 1, 'the stored answer means the sentence is never asked twice');
  assert.equal(store.unitFor('Se me ha olvidado.', 'olvidado'), 'se me ha olvidado');
  assert.equal(store.unitFor('Se me ha olvidado.', 'llave'), null);
});

test('the English behind a selection is the message\'s own, and none when the two do not run alongside', () => {
  const es = '# Listo\n\nHola **amigo**. Usa `npm test` ahora.\n\n```\ncode here\n```\n\n- Tengo 3 gatos.\n- Hola amigo.\n- Mira [la página](https://x.invalid/a). Es buena.\n\nUn párrafo\nen dos líneas.';
  const en = '# Ready\n\nHello **friend**. Use `npm test` now.\n\n```\ncode here\n```\n\n- I have 3 cats.\n- Hi, my friend.\n- See [the page](https://x.invalid/a). It is good.\n\nA paragraph\non two lines.';
  const drawn = 'Listo\nHola amigo. Usa npm test ahora.\ncode here\nTengo 3 gatos.\nHola amigo.\nMira la página. Es buena.\nUn párrafo en dos líneas.';
  const find = (part: string, nth = 0, [a, b, d]: [string, string, string] = [es, en, drawn]) => {
    let at = d.indexOf(part);
    for (let i = 0; i < nth; i++) at = d.indexOf(part, at + 1);
    assert.ok(at >= 0, part);
    return originalFor(a, b, d, at, at + part.length);
  };
  const rows: Array<[string, number, string | null, boolean?]> = [
    ['Listo', 0, 'Ready', true],
    ['Hola amigo.', 0, 'Hello friend.', true],
    ['Hola amigo.', 1, 'Hi, my friend.', true],
    ['amigo', 0, 'Hello friend.', false],
    ['Usa npm test ahora', 0, 'Use npm test now.', true],
    ['Hola amigo. Usa npm test ahora.', 0, 'Hello friend. Use npm test now.', true],
    ['gatos.\nHola', 0, 'I have 3 cats.\nHi, my friend.', false],
    ['Mira la página.', 0, 'See the page.', true],
    ['Un párrafo en dos líneas.', 0, 'A paragraph on two lines.', true],
    ['code here', 0, null],
  ];
  for (const [part, nth, text, whole] of rows) assert.deepEqual(find(part, nth), text === null ? null : { text, whole }, part);

  const split = [
    'El archivo ya está listo y las pruebas pasan. Hay un problema con el servidor. Puedo arreglarlo mañana.',
    'The file is ready. The tests pass. There is a problem with the server, but I can fix it tomorrow.',
  ] as const;
  const off: Array<[string, string, string, string, string | null]> = [
    ['a line more in the English', 'Hola.\n\nAdiós.', 'Hello.\n\nWell.\n\nBye.', 'Hola.', null],
    ['other kinds of line', '- Hola.', '1. Hello.', 'Hola.', null],
    ['another number', 'Son 3 gatos.', 'There are 4 cats.', 'Son 3 gatos.', null],
    ['other code', 'Usa `a`.', 'Use `b`.', 'Usa a.', null],
    ['far too long', 'Sí.', 'That is a very long thing to say for one small word, is it not?', 'Sí.', null],
    ['English left as it was', 'OK then.', 'OK then.', 'OK then.', null],
    ['two sentences made one: all of it', 'Ven y come.', 'Come. Eat.', 'Ven y come.', 'Come. Eat.'],
    ['one split and another joined: a part of it', split[0], split[1], 'Hay un problema con el servidor.', null],
    ['one split and another joined: all of it', split[0], split[1], split[0], split[1]],
    ['a question where there was none', '¿Listo? Sí.', 'Ready. Yes.', 'Sí.', null],
    ['two made one: a part of it', 'Ven. Y come. Ya.', 'Come. Eat now.', 'Ven.', null],
  ];
  for (const [name, a, b, part, text] of off) {
    const d = a.replace(/^- |`/g, '').replace(/\n\n/g, '\n');
    assert.equal(find(part, 0, [a, b, d])?.text ?? null, text, name);
  }
});

test('a selection inside one sentence sends that sentence, one across two does not', () => {
  const text = 'Se me ha olvidado la llave. Hace viento en otoño.';
  const spans = splitSentences(text);
  assert.equal(spans.length, 2);
  // Inside one sentence: the sentence it sits in, even when the selection is part of a unit.
  const inside = sentenceAt(spans, ...snapOffsets(text, 8, 12));
  assert.equal(inside?.text, 'Se me ha olvidado la llave.');
  assert.equal(inside?.text.includes('olvidado'), true, 'the selection is part of the unit the card will name');
  // Across two sentences: no single sentence to send, and the translation stands on its own.
  const across = sentenceAt(spans, 5, 40);
  assert.equal(across, undefined);
  // The whole selection is the sentence: snapping it back keeps exactly the sentence.
  const last = spans[spans.length - 1];
  assert.ok(last);
  const [ws, we] = snapOffsets(text, last.start, last.end);
  assert.equal(text.slice(ws, we).trim(), last.text.trim());
});

test('a table form splits at its changing ending', () => {
  // The part the form shares with the dictionary form, and the part that changes.
  assert.deepEqual(endingSplit('olvidar', 'olvidé'), ['olvid', 'é']);
  assert.deepEqual(endingSplit('casa', 'casas'), ['casa', 's']);
  assert.deepEqual(endingSplit('casa', 'casa'), ['casa', '']);
  // Case and accents aside: the same letters, the form's own kept for drawing.
  assert.deepEqual(endingSplit('Olvidar', 'OLVIDÓ'), ['OLVID', 'Ó']);
  assert.deepEqual(endingSplit('hacer', 'haré'), ['ha', 'ré']);
  // The vote reasons a thumbs down offers.
  assert.deepEqual(VOTE_REASONS.map((r) => r.value), ['wrong', 'confusing', 'too_long']);
});

test('fresh words that look the same are not drawn again', () => {
  // Every word looked at sends the words anew with other strengths; drawing them drops a selection.
  const word = { surface: 'Casa', key: 'casa', lemma: 'casa', gloss: 'house', strength: 10, weak: true, isNew: true, variant: null };
  assert.equal(marksKey([{ ...word, strength: 24 }], []), marksKey([word], []));
  assert.notEqual(marksKey([{ ...word, isNew: false }], []), marksKey([word], []));
  assert.notEqual(marksKey([], []), marksKey([word], []));
});
