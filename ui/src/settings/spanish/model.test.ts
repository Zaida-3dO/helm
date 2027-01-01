import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { EsActive, EsOffline, EsSettings } from '../../spanish/api.ts';
import {
  activeLine,
  barModels,
  crossesMidnight,
  importResultText,
  levelNote,
  minutesOf,
  modelOptions,
  offTodayLabel,
  offlineLine,
  sameSettings,
  sourceLabel,
  strengthPct,
  windowLabel,
  windowProblem,
} from './model.ts';

const at = (d: number, h: number, m = 0) => new Date(2026, 11, d, h, m).getTime();

const settings = (over: Partial<EsSettings> = {}): EsSettings => ({
  enabled: true,
  everyChat: true,
  window: { from: '19:00', to: '23:00' },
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

test('a time is read only as HH:MM', () => {
  const rows: Array<[string, number | null]> = [
    ['19:00', 1140],
    ['00:00', 0],
    ['23:59', 1439],
    ['24:00', null],
    ['19:60', null],
    ['7:30', null],
    ['', null],
    ['noon', null],
  ];
  for (const [text, want] of rows) assert.equal(minutesOf(text), want, text);
});

test('a window is checked and described', () => {
  const rows: Array<{ from: string; to: string; problem: boolean; crosses: boolean; label: string }> = [
    { from: '19:00', to: '23:00', problem: false, crosses: false, label: 'Every day from 19:00 to 23:00.' },
    { from: '22:00', to: '02:00', problem: false, crosses: true, label: 'Every day from 22:00 to 02:00, running past midnight into the next day.' },
    { from: '08:30', to: '08:30', problem: true, crosses: false, label: 'Every day from 08:30 to 08:30.' },
    { from: '25:00', to: '23:00', problem: true, crosses: false, label: 'Every day from 25:00 to 23:00.' },
    { from: '', to: '23:00', problem: true, crosses: false, label: 'Every day from  to 23:00.' },
  ];
  for (const r of rows) {
    assert.equal(windowProblem(r.from, r.to) !== null, r.problem, `${r.from}-${r.to} problem`);
    assert.equal(crossesMidnight(r.from, r.to), r.crosses, `${r.from}-${r.to} crosses`);
    assert.equal(windowLabel({ from: r.from, to: r.to }), r.label);
  }
  assert.equal(windowLabel(null), 'On all day.');
  assert.match(windowProblem('08:30', '08:30') ?? '', /All day/);
});

test('the off-today line says when the view comes back', () => {
  const rows: Array<{ now: number; until: number | null; want: string }> = [
    { now: at(21, 19, 30), until: at(22, 4), want: 'Off for today. It comes back at 04:00 tomorrow.' },
    { now: at(22, 1), until: at(22, 4), want: 'Off for today. It comes back at 04:00.' },
    { now: at(22, 5), until: at(22, 4), want: '' },
    { now: at(22, 4), until: at(22, 4), want: '' },
    { now: at(22, 1), until: null, want: '' },
  ];
  for (const r of rows) assert.equal(offTodayLabel(r.until, r.now), r.want);
});

test('the active line follows the reason', () => {
  const now = at(21, 20);
  const a = (reason: EsActive['reason'], until: number | null = null): EsActive => ({ active: reason === 'window' || reason === 'allDay' || reason === 'chatOn', reason, until, phone: true });
  const rows: Array<[EsActive, string]> = [
    [a('window', at(21, 23)), 'On now, until 23:00.'],
    [a('allDay'), 'On all day.'],
    [a('offToday', at(22, 4)), 'Off for today; it comes back at 04:00.'],
    [a('outsideWindow', at(21, 19) + 24 * 3600_000), 'Off until 19:00, when its hours start.'],
    [a('disabled'), 'Off. Turn it on in Settings.'],
    [a('notChosen'), 'On only in the chats you choose.'],
    [a('chatOff'), 'Off in this chat.'],
    [a('remote'), 'Off in a chat on another computer.'],
  ];
  for (const [state, want] of rows) assert.equal(activeLine(state, now), want, state.reason);
});

test('the level note shows the band and its reason only while automatic', () => {
  assert.equal(levelNote('auto', 'A1', 'A1 · 452 common words known'), 'Now A1: A1 · 452 common words known.');
  assert.equal(levelNote('auto', null, null), 'Worked out from the words you know and the Spanish you write.');
  assert.equal(levelNote('B1', 'A1', 'x'), 'Fixed at B1. Choose Automatic to follow what you know.');
});

test('bar heights are shares of the tallest bucket, and a small bucket stays visible', () => {
  const bars = barModels([
    { from: 0, to: 19, count: 0 },
    { from: 20, to: 39, count: 1 },
    { from: 40, to: 59, count: 50 },
    { from: 60, to: 79, count: 100 },
    { from: 80, to: 100, count: 25 },
  ]);
  assert.deepEqual(
    bars.map((b) => [b.label, b.count, b.pct]),
    [
      ['0–19', 0, 0],
      ['20–39', 1, 4],
      ['40–59', 50, 50],
      ['60–79', 100, 100],
      ['80–100', 25, 25],
    ],
  );
  assert.deepEqual(barModels([{ from: 0, to: 19, count: 0 }]).map((b) => b.pct), [0]);
  assert.deepEqual(barModels([]), []);
  const rows: Array<[number, number]> = [[-3, 0], [0, 0], [34.6, 35], [100, 100], [140, 100]];
  for (const [s, want] of rows) assert.equal(strengthPct(s), want);
});

test('the import result is one plain sentence', () => {
  const rows: Array<[{ added: number; already: number; unknown: string[] }, string]> = [
    [{ added: 12, already: 0, unknown: [] }, 'Added 12 words.'],
    [{ added: 1, already: 1, unknown: [] }, 'Added 1 word. 1 was already there.'],
    [{ added: 7, already: 3, unknown: ['gato', 'perro'] }, 'Added 7 words. 3 were already there. Not in Helm’s own word list (added all the same): gato, perro.'],
    [{ added: 0, already: 5, unknown: [] }, 'No new words. 5 were already there.'],
    [{ added: 0, already: 0, unknown: [] }, 'No words found in that list.'],
  ];
  for (const [r, want] of rows) assert.equal(importResultText(r), want);
});

test('the offline translator says where it stands', () => {
  const at = (o: Partial<EsOffline>): EsOffline => ({ ready: false, downloading: false, doneMb: 0, totalMb: 54, reason: null, ...o });
  const rows: Array<[Partial<EsSettings>, EsOffline | null, string | null]> = [
    [{}, null, null],
    [{}, at({ ready: true }), 'Ready.'],
    [{}, at({ downloading: true, doneMb: 12 }), 'Downloading: 12 of 54 MB.'],
    [{}, at({ reason: 'The download from Mozilla did not work.' }), 'The download from Mozilla did not work.'],
    [{ enabled: false }, at({}), 'It is downloaded (54 MB, once) when Spanish is turned on.'],
    [{ offline: false }, at({ ready: true }), null],
  ];
  for (const [s, o, want] of rows) assert.equal(offlineLine(settings({ enabled: true, ...s }), o), want);
});

test('word sources, settings equality and model choices', () => {
  const sources: Array<[string, string]> = [['seed', 'Starter list'], ['basics', 'Starter list'], ['marked', 'You marked it'], ['met', 'Learned here']];
  for (const [s, want] of sources) assert.equal(sourceLabel(s), want);

  assert.equal(sameSettings(settings(), settings()), true);
  const differs: Array<Partial<EsSettings>> = [
    { enabled: false },
    { everyChat: false },
    { window: null },
    { window: { from: '19:00', to: '23:30' } },
    { offUntil: 5 },
    { dialect: 'es-419' },
    { level: 'A2' },
    { strictness: 'stretch' },
    { longReplies: 'full' },
    { phone: false },
    { model: 'local/s/m' },
    { offline: false },
  ];
  for (const d of differs) assert.equal(sameSettings(settings(), settings(d)), false, JSON.stringify(d));
  assert.equal(sameSettings(settings({ window: null }), settings({ window: null })), true);

  const names = [
    { id: 'local/a/x', model: 'x', server: 'Strata', defaultName: 'X 4B', hidden: false },
    { id: 'local/a/y', model: 'y', server: 'Strata', defaultName: 'Y', alias: 'My Y', hidden: false },
    { id: 'local/a/z', model: 'z', server: 'Strata', defaultName: 'Z', hidden: true },
  ];
  assert.deepEqual(modelOptions(names, null), [
    { value: 'local/a/x', label: 'X 4B · Strata' },
    { value: 'local/a/y', label: 'My Y · Strata' },
  ]);
  assert.deepEqual(modelOptions(names, 'local/b/gone').at(-1), { value: 'local/b/gone', label: 'local/b/gone (not listed now)' });
});
