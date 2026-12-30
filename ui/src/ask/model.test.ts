import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ConsentRequest } from '../api/consent.ts';
import type { AskRow, ThreadState } from '../api/types.ts';
import { asksBelow, askId, defaultIndex, expiredRequest, expiresIn, moveIndex, newerCards, openAsk, joinPicked, optionAnswer, pickedFrom, pickIndex, recommendedIndex, sameChoice, splitRecommended, type Ask } from './model.ts';

test('a chat shows the cards of the chats that work under it, each chat once, and a late read undoes nothing', () => {
  const ask = (chatId: string, shownIn: string): AskRow => ({ chatId, shownIn, title: chatId.toUpperCase(), project: 'p', profileId: '', kind: 'approval', raised: true });
  const all = [ask('top', 'top'), ask('kid', 'top'), ask('kid', 'top'), ask('other', 'else')];
  assert.deepEqual(asksBelow(all, 'top'), [{ chatId: 'kid', title: 'KID' }], 'not its own, which it holds already');
  assert.deepEqual(asksBelow(all, 'kid'), []);
  assert.deepEqual(asksBelow(undefined, 'top'), [], 'an older host sends none');
  const by = asksBelow(all, 'top')[0]!;
  assert.notEqual(askId('ui-1', by), askId('ui-1'), 'two chats may name their cards alike');

  const thread = (revision: number) => ({ chatId: 'kid', revision, interactions: [] }) as unknown as ThreadState;
  const held = newerCards(newerCards(undefined, { thread: thread(5) }), { pending: [] });
  assert.equal(newerCards(held, { thread: thread(4) }).thread?.revision, 5);
  assert.equal(newerCards(held, { thread: null }).thread?.revision, 5, 'a failed read keeps what shows');
  assert.equal(newerCards(held, { thread: thread(6) }).thread?.revision, 6);
  assert.deepEqual(newerCards(held, { thread: thread(6) }).pending, []);
  assert.equal(newerCards(undefined, { thread: null }).thread, null);
});

test('1-9 pick an option that exists; other keys pick nothing', () => {
  assert.equal(pickIndex('1', 3), 0);
  assert.equal(pickIndex('3', 3), 2);
  assert.equal(pickIndex('4', 3), null, 'past the options');
  assert.equal(pickIndex('0', 3), null);
  assert.equal(pickIndex('a', 3), null);
  assert.equal(pickIndex('Enter', 3), null);
});

test('a plan answer confirms only Approve plan; other kinds send the value', () => {
  assert.deepEqual(optionAnswer('plan', 'Approve plan'), { value: 'Approve plan', confirmed: true });
  assert.deepEqual(optionAnswer('plan', 'Keep planning'), { value: 'Keep planning', confirmed: false });
  assert.deepEqual(optionAnswer('approve', 'Allow once'), { value: 'Allow once' });
  assert.deepEqual(optionAnswer('question', 'Red'), { value: 'Red' });
});

test('several picks go as one answer and are read back as they were', () => {
  const options = ['Red', 'Blue, dark', 'Blue'];
  const rows: [string[], string, string][] = [
    [['Blue', 'Red'], '', 'Red, Blue'],
    [['Blue, dark'], 'and grey', 'Blue, dark, and grey'],
    [[], 'none of these', 'none of these'],
    [[], '', ''],
  ];
  for (const [picked, typed, sent] of rows) {
    assert.equal(joinPicked(picked, typed, options), sent);
    const back = pickedFrom(sent, options);
    assert.deepEqual([back.picked.sort(), back.other], [[...picked].sort(), typed]);
  }
});

test('a recommended tag is split off the label, and only a question focuses a default option', () => {
  assert.deepEqual(splitRecommended('Blue (Recommended)'), { label: 'Blue', recommended: true });
  assert.deepEqual(splitRecommended('Blue - default'), { label: 'Blue', recommended: true });
  assert.deepEqual(splitRecommended('Keep the default settings'), { label: 'Keep the default settings', recommended: false });
  assert.equal(defaultIndex('question', ['Red', 'Blue (Recommended)']), 1);
  assert.equal(defaultIndex('question', ['Red', 'Blue']), 0, "the question tool's first option is its default");
  // A permission or a plan never takes focus, so a stray Enter cannot allow or approve.
  assert.equal(defaultIndex('approve', ['Allow once (Recommended)', 'Deny']), null);
  assert.equal(defaultIndex('plan', ['Approve plan', 'Keep planning']), null);
  assert.equal(defaultIndex('question', []), null);
});

test('arrow keys, Home and End walk the options and wrap; other keys move nothing', () => {
  for (const [key, from, count, to] of [
    ['ArrowDown', -1, 3, 0], ['ArrowDown', 0, 3, 1], ['ArrowDown', 2, 3, 0], ['ArrowRight', 1, 3, 2],
    ['ArrowUp', -1, 3, 2], ['ArrowUp', 0, 3, 2], ['ArrowUp', 2, 3, 1], ['ArrowLeft', 1, 3, 0],
    ['Home', 2, 3, 0], ['End', 0, 3, 2], ['Enter', 0, 3, null], ['a', 0, 3, null], ['ArrowDown', 0, 0, null],
  ] as const) {
    assert.equal(moveIndex(key, from, count), to, `${key} from ${from} of ${count}`);
  }
});

test('one card is open: the one the user opened, the one already there, else the newest that was not put away', () => {
  const ask = (id: string, kind: Ask['kind'], at: number, more: Partial<Ask> = {}) => ({ id, kind, at, ...more }) as Ask;
  const asks = [ask('q1', 'question', 1), ask('ok1', 'approve', 2), ask('plan', 'plan', 3), ask('ok2', 'approve', 4), ask('reply', 'question', 5, { quiet: true })];
  const later = [...asks, ask('q2', 'question', 6)];
  const over = [ask('ok1', 'approve', 2, { quiet: true, expired: true }), ask('ok2', 'approve', 4)];
  const checked = [ask('q1', 'question', 1, { quiet: true, checking: true }), ask('ok1', 'approve', 2)];
  for (const [list, away, held, last, want] of [
    [asks, [], null, null, 'ok2'],
    [asks, ['ok2'], null, null, 'plan'],
    [asks, ['ok2', 'plan', 'ok1', 'q1'], null, null, null],
    [asks, [], 'q1', null, 'q1'],
    [asks, ['reply'], 'reply', null, 'reply'],
    [asks, [], 'gone', null, 'ok2'],
    // An open approval or plan stays, whatever arrives.
    [later, [], null, 'ok1', 'ok1'],
    [later, [], null, 'plan', 'plan'],
    [over, [], null, 'ok1', 'ok1'],
    // An open question gives way to a newer question only.
    [asks, [], null, 'q1', 'q1'],
    [later, [], null, 'q1', 'q2'],
    [asks, [], null, 'reply', 'reply'],
    // Put away, answered or being checked: the next one opens.
    [asks, ['ok1'], null, 'ok1', 'ok2'],
    [asks, [], null, 'gone', 'ok2'],
    [checked, [], null, 'q1', 'ok1'],
  ] as [Ask[], string[], string | null, string | null, string | null][]) {
    assert.equal(openAsk(list, new Set(away), held, last)?.id ?? null, want, JSON.stringify([list.length, away, held, last]));
  }
});

test('a request that ran out stays until it is cleared, asked again or a day old', () => {
  const now = 100 * 3_600_000;
  const req = (id: string, o: Partial<ConsentRequest>) => ({ id, kind: 'k', summary: 's', state: 'expired', decidedAt: null, createdAt: 10, expiresAt: now - 1000, ...o }) as ConsentRequest;
  const ran = req('a', {});
  assert.equal(expiredRequest([], [ran, req('b', { expiresAt: now - 5000 })], new Set(), now)?.id, 'a', 'the newest');
  assert.equal(expiredRequest([], [ran], new Set(['a']), now), null, 'cleared');
  assert.equal(expiredRequest([req('c', { state: 'pending', createdAt: 20 })], [ran], new Set(), now), null, 'asked again');
  assert.equal(expiredRequest([], [req('d', { decidedAt: 5 })], new Set(), now), null, 'approved, then not used in time');
  assert.equal(expiredRequest([], [ran], new Set(), now + 25 * 3_600_000), null, 'a day old');
  assert.deepEqual([24, 0.2, 121].map((min) => expiresIn(now + min * 60_000, now)), ['expires in 24 min', 'expires in 1 min', null]);
});

test("one option is recommended: Helm's pick where it sends one, else the agent's own mark", () => {
  for (const [options, pick, want] of [
    [['Red (Recommended)', 'Blue'], 'Blue', 1],
    [['Red (Recommended)', 'Blue'], '', 0],
    [['Red', 'Blue (Recommended)'], 'Blue', 1],
    [['Red', 'Blue'], 'Blue', 1],
    [['Red (Recommended)', 'Blue'], 'Green', 0],
    [['Red', 'Blue'], 'Green', null],
    [['Red', 'Blue'], undefined, null],
  ] as const) {
    assert.equal(recommendedIndex(options, pick), want, `${options.join()} ${pick}`);
  }
  assert.ok(sameChoice('Add it (Recommended)', 'Add it') && sameChoice(' JSON ', 'JSON (Recommended)'));
  assert.ok(!sameChoice('Merge and release (Recommended)', 'Merge'));
});
