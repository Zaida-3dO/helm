import { test } from 'node:test';
import assert from 'node:assert/strict';
import { EventBus } from '../api/events.ts';
import type { TranscriptPage } from '../api/types.ts';
import { ChatStore, MAX_THREADS } from './store.ts';
import { chat, row, submission, thread } from '../dev/fixtures.ts';

test('host events reach the store, and stale ones are dropped', () => {
  const bus = new EventBus();
  const store = new ChatStore();
  store.connect(bus);
  let notified = 0;
  store.subscribe(() => notified++);

  bus.dispatch({ kind: 'message', chatId: 'c1', revision: 2, rows: [row({ id: 1, role: 'assistant', text: 'hi', revision: 2 })] });
  bus.dispatch({ kind: 'message', chatId: 'c1', revision: 1, rows: [row({ id: 1, role: 'assistant', text: 'h', revision: 1 })] });
  assert.equal(store.view('c1').rows[0]!.text, 'hi');

  bus.dispatch({ kind: 'thread', chatId: 'c1', thread: thread({ revision: 5, status: 'running' }) });
  bus.dispatch({ kind: 'thread', chatId: 'c1', thread: thread({ revision: 4, status: 'idle' }) });
  assert.equal(store.view('c1').thread?.status, 'running');

  bus.dispatch({ kind: 'pending', chatId: 'c1', revision: 7, pending: [submission({ id: 's' })] });
  bus.dispatch({ kind: 'pending', chatId: 'c1', revision: 6, pending: [] });
  assert.equal(store.view('c1').pending.length, 1, 'a stale pending event is dropped');
  bus.dispatch({ kind: 'pending', chatId: 'c1', revision: 8, pending: [] });
  assert.deepEqual(store.view('c1').pending, []);

  bus.dispatch({ kind: 'chat', chat: chat({ revision: 2, title: 'T' }) });
  assert.equal(store.chatList()[0]!.title, 'T');
  bus.dispatch({ kind: 'refresh', chatId: 'c1' });
  assert.equal(store.view('c1').refreshes, 1);
  assert.ok(notified >= 5);
});

test('a row that arrives during a fresh read survives the older page', async () => {
  const user = row({ id: 1, role: 'user' });
  const page = (over: Partial<TranscriptPage> = {}): TranscriptPage => ({
    chatId: 'c1',
    messages: [user],
    hasOlder: false,
    hasNewer: false,
    olderCursor: null,
    newerCursor: null,
    runs: [],
    pending: [],
    sessionMarks: [],
    revision: 1,
    ...over,
  });
  const reply = row({ id: 2, role: 'assistant', text: 'the reply', revision: 9 });
  const cases = [
    { name: 'the page missed the reply', page: page(), want: [1, 2] },
    { name: 'the page holds an older copy', page: page({ messages: [user, row({ id: 2, role: 'assistant', text: 'the', revision: 4 })] }), want: [1, 2] },
    { name: 'the page stops short of the newest row', page: page({ hasNewer: true, newerCursor: '1' }), want: [1] },
  ];
  for (const c of cases) {
    const store = new ChatStore();
    store.rows('c1', [row({ id: 7, role: 'assistant', text: 'removed since' })]);
    await store.reread('c1', async () => {
      store.rows('c1', [reply]);
      return c.page;
    });
    const { rows } = store.view('c1');
    assert.deepEqual(rows.map((r) => r.id), c.want, c.name);
    if (c.want.includes(2)) assert.equal(rows[1]!.text, 'the reply', c.name);
    // The next read owns the list again: a row from before it is not put back.
    await store.reread('c1', async () => page());
    assert.deepEqual(store.view('c1').rows.map((r) => r.id), [1], c.name);
  }

  // A view that stops short of the newest row takes no row past the gap until it pages down to it.
  const store = new ChatStore();
  const held = () => store.view('c1').rows.map((r) => [r.id, r.text]);
  await store.reread('c1', async () => page({ hasNewer: true, newerCursor: '1' }));
  store.rows('c1', [row({ id: 1, role: 'user', text: 'edited', revision: 2 }), reply]);
  assert.deepEqual(held(), [[1, 'edited']]);
  const below = page({ messages: [reply] });
  await store.reread('c1', async () => below, 'gone');
  assert.deepEqual(held(), [[1, 'edited']], 'a page for a window that has since moved is let go');
  await store.reread(
    'c1',
    async () => {
      store.rows('c1', [row({ id: 3, role: 'assistant', text: 'arrived meanwhile' })]);
      return below;
    },
    '1',
  );
  assert.deepEqual(held(), [[1, 'edited'], [2, 'the reply'], [3, 'arrived meanwhile']]);
  assert.equal(store.view('c1').hasNewer, false);
});

test('unwatched threads are evicted past MAX_THREADS; watched ones stay', () => {
  const store = new ChatStore();
  const unwatch = store.watch('keep');
  store.rows('keep', [row({ id: 1, role: 'user', chatId: 'keep' })]);
  for (let i = 0; i < MAX_THREADS + 3; i++) store.rows(`c${i}`, [row({ id: 100 + i, role: 'user', chatId: `c${i}` })]);
  assert.equal(store.view('keep').rows.length, 1);
  assert.equal(store.view('c0').rows.length, 0, 'the oldest unwatched thread went');
  assert.equal(store.view(`c${MAX_THREADS + 2}`).rows.length, 1);
  unwatch();
});

test('archived chats leave the list and a deleted chat is forgotten', () => {
  const s = new ChatStore();
  const bus = new EventBus();
  s.connect(bus);
  bus.dispatch({ kind: 'chat', chat: chat({ id: 'a', revision: 1 }) });
  bus.dispatch({ kind: 'chat', chat: chat({ id: 'b', revision: 1 }) });
  assert.deepEqual(s.chatList().map((c) => c.id), ['b', 'a']);
  bus.dispatch({ kind: 'chat', chat: chat({ id: 'a', revision: 2, archived: true }) });
  assert.deepEqual(s.chatList().map((c) => c.id), ['b']);
  bus.dispatch({ kind: 'chat_removed', chatId: 'b' });
  assert.deepEqual(s.chatList(), []);
  assert.equal(s.view('b').chat, null);
});

test('a new user row and the first reply text feed the send timeline', async () => {
  const { perf } = await import('../perf/perf.ts');
  const store = new ChatStore();
  const before = perf.sends.length;
  store.rows('t1', [row({ id: 900, role: 'user', chatId: 't1' })]);
  // A later revision of the same user row is not a new send.
  store.rows('t1', [row({ id: 900, role: 'user', chatId: 't1', revision: 9 })]);
  store.rows('t1', [row({ id: 901, role: 'assistant', chatId: 't1', text: '' })]);
  const tl = perf.sends.at(-1)!;
  assert.equal(perf.sends.length, before + 1);
  assert.equal(tl.chatId, 't1');
  assert.equal(tl.tokenArrived, null, 'an empty assistant row is not the first token');
  store.rows('t1', [row({ id: 901, role: 'assistant', chatId: 't1', text: 'Hi', revision: 2 })]);
  assert.notEqual(tl.tokenArrived, null);
});
