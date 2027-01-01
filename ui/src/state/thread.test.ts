import { test } from 'node:test';
import assert from 'node:assert/strict';
import { applyChat, applyPage, applyPending, applyRows, applyThread, carryView, emptyView, MAX_ROWS } from './thread.ts';
import { chat, row, submission, thread } from '../dev/fixtures.ts';

test('a row is only replaced by a newer revision', () => {
  let v = emptyView('c1');
  v = applyRows(v, [row({ id: 1, role: 'assistant', text: 'new', revision: 5 })]);
  const same = applyRows(v, [row({ id: 1, role: 'assistant', text: 'old', revision: 5 })]);
  assert.equal(same, v, 'an equal revision is dropped');
  const older = applyRows(v, [row({ id: 1, role: 'assistant', text: 'old', revision: 4 })]);
  assert.equal(older.rows[0]!.text, 'new');
  const newer = applyRows(v, [row({ id: 1, role: 'assistant', text: 'newer', revision: 6 })]);
  assert.equal(newer.rows[0]!.text, 'newer');
});

test('rows are ordered by timestamp, then sequence, then id', () => {
  const v = applyRows(emptyView('c1'), [
    row({ id: 3, role: 'assistant', timestamp: 10, sequence: 2 }),
    row({ id: 1, role: 'user', timestamp: 20, sequence: 1 }),
    row({ id: 2, role: 'assistant', timestamp: 10, sequence: 1 }),
  ]);
  assert.deepEqual(
    v.rows.map((r) => r.id),
    [2, 3, 1],
  );
});

test('rows of another chat are ignored', () => {
  const v = emptyView('c1');
  assert.equal(applyRows(v, [row({ id: 1, role: 'user', chatId: 'c2' })]), v);
});

test('the thread is capped at MAX_ROWS, trimming the end the reader is not on', () => {
  const many = Array.from({ length: MAX_ROWS + 10 }, (_, i) => row({ id: 10_000 + i, role: 'assistant' }));
  const newest = applyRows(emptyView('c1'), many, 'newest');
  assert.equal(newest.rows.length, MAX_ROWS);
  assert.equal(newest.rows.at(-1)?.id, 10_000 + MAX_ROWS + 9);
  assert.equal(newest.hasOlder, true);
  const oldest = applyRows(emptyView('c1'), many, 'oldest');
  assert.equal(oldest.rows.length, MAX_ROWS);
  assert.equal(oldest.rows[0]!.id, 10_000);
  assert.equal(oldest.hasNewer, true);
});

test('stale chat and thread revisions are dropped', () => {
  let v = applyChat(emptyView('c1'), chat({ revision: 3, title: 'a' }));
  assert.equal(applyChat(v, chat({ revision: 3, title: 'b' })).chat?.title, 'a');
  assert.equal(applyChat(v, chat({ revision: 4, title: 'b' })).chat?.title, 'b');
  // A chat on another PC: a draft saved here arrives under the revision already held.
  assert.equal(applyChat(v, chat({ revision: 3, draft: 'typed', draftRevision: 9 })).chat?.draft, 'typed');
  v = applyThread(v, thread({ revision: 2, permissionMode: 'plan' }));
  assert.equal(applyThread(v, thread({ revision: 1 })).thread?.permissionMode, 'plan');
  assert.equal(applyThread(v, thread({ revision: 3 })).thread?.permissionMode, null);
});

test('pages: replace resets, older prepends', () => {
  let v = applyRows(emptyView('c1'), [row({ id: 50, role: 'user' })]);
  const page = {
    chatId: 'c1',
    hasOlder: true,
    hasNewer: false,
    olderCursor: 'o',
    newerCursor: null,
    runs: [],
    pending: [],
    sessionMarks: [],
    revision: 1,
  };
  v = applyPage(v, { ...page, messages: [row({ id: 60, role: 'user' })] }, 'replace');
  assert.deepEqual(
    v.rows.map((r) => r.id),
    [60],
  );
  v = applyPage(v, { ...page, hasOlder: false, olderCursor: null, messages: [row({ id: 55, role: 'user' })] }, 'older');
  assert.deepEqual(
    v.rows.map((r) => r.id),
    [55, 60],
  );
  assert.equal(v.hasOlder, false);
});

test('a stack page brings its sessions along and keeps one boundary mark each', () => {
  let v = emptyView('c2');
  const page = {
    chatId: 'c2',
    hasOlder: true,
    hasNewer: false,
    olderCursor: '11',
    newerCursor: null,
    runs: [],
    pending: [],
    sessionMarks: [{ sessionId: 'c1', title: 'First turn', rolledOverAt: 900, aboveMessageId: 12, belowMessageId: 20 }],
    revision: 1,
  };
  v = applyPage(
    v,
    {
      ...page,
      messages: [
        row({ id: 11, role: 'user', chatId: 'c1' }),
        row({ id: 12, role: 'assistant', chatId: 'c1' }),
        row({ id: 20, role: 'user', chatId: 'c2' }),
      ],
    },
    'replace',
  );
  assert.deepEqual(
    v.rows.map((r) => r.id),
    [11, 12, 20],
  );
  assert.deepEqual(v.sessions, ['c2', 'c1'], 'the older session joins the accepted set');
  assert.equal(v.sessionMarks.length, 1);
  // The page below reports the same boundary with one anchor missing: the fuller copy stays.
  v = applyPage(
    v,
    {
      ...page,
      hasOlder: false,
      olderCursor: null,
      messages: [row({ id: 5, role: 'user', chatId: 'c1' })],
      sessionMarks: [{ sessionId: 'c1', title: 'First turn', rolledOverAt: 900, aboveMessageId: 12, belowMessageId: undefined }],
    },
    'older',
  );
  assert.deepEqual(
    v.rows.map((r) => r.id),
    [5, 11, 12, 20],
  );
  assert.equal(v.sessionMarks.length, 1);
  assert.equal(v.sessionMarks[0]!.belowMessageId, 20, 'the fuller mark wins');
  // One more page down crosses another boundary: rows of a session the view has not seen are
  // accepted the moment that page names its session.
  v = applyPage(
    v,
    {
      ...page,
      hasOlder: false,
      olderCursor: null,
      messages: [row({ id: 3, role: 'user', chatId: 'c0' }), row({ id: 4, role: 'assistant', chatId: 'c0' })],
      sessionMarks: [{ sessionId: 'c0', title: 'Origin', rolledOverAt: 400, aboveMessageId: 4, belowMessageId: undefined }],
    },
    'older',
  );
  assert.deepEqual(
    v.rows.map((r) => r.id),
    [3, 4, 5, 11, 12, 20],
  );
  assert.ok(v.sessions.includes('c0'));
  assert.equal(v.sessionMarks.length, 2);
});

test('a late page never puts a settled message bubble back under the saved row', () => {
  const text = 'hello from the composer';
  const sending = submission({ id: 's1', text, state: 'dispatching' });
  const saved = row({ id: 60, role: 'user', text });
  const page = (over: Partial<Parameters<typeof applyPage>[1]>): Parameters<typeof applyPage>[1] => ({
    chatId: 'c1',
    messages: [saved],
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
  let v = applyPage(emptyView('c1'), page({}), 'replace');
  // The host reports the send as on its way (rev 10), then settles it (rev 13).
  v = applyPending(v, [sending], 10);
  v = applyPending(v, [], 13);
  // The transcript opened for the chat's first message resolves late: its snapshot (rev 12)
  // still carries the send as in flight. The newer, settled list must stand.
  v = applyPage(v, page({ pending: [sending], revision: 12 }), 'replace');
  assert.deepEqual(v.pending, [], 'the page does not revive the settled bubble');
  assert.equal(v.pendingRevision, 13);
  // A page fresher than every event so far still owns the list.
  v = applyPage(v, page({ pending: [sending], revision: 14 }), 'replace');
  assert.deepEqual(v.pending, [sending]);
  assert.equal(v.pendingRevision, 14);
});

test('a row outside the accepted sessions stays out', () => {
  let v = emptyView('c2');
  const page = {
    chatId: 'c2',
    hasOlder: false,
    hasNewer: false,
    olderCursor: null,
    newerCursor: null,
    runs: [],
    pending: [],
    sessionMarks: [],
    revision: 1,
    messages: [row({ id: 20, role: 'user', chatId: 'c2' })],
  };
  v = applyPage(v, page, 'replace');
  assert.equal(applyRows(v, [row({ id: 9, role: 'assistant', chatId: 'c9' })]), v);
});

// A roll over's successor starts from what was on screen, and reading it takes nothing away.
test('a carried view keeps the earlier rows a fresh read joins on to', () => {
  const at = (id: number, chatId: string) => row({ id, chatId, role: 'user', timestamp: id, sequence: id });
  const held = { ...emptyView('a'), rows: [at(1, 'a'), at(2, 'a'), at(3, 'a')], hasOlder: true, olderCursor: '1' };
  const view = carryView(held, emptyView('b'), chat({ id: 'b', createdAt: 7 }), thread({ chatId: 'b' }));
  assert.deepEqual([view.chatId, view.rows.length, view.sessions], ['b', 3, ['a', 'b']]);
  // The divider under the old session is dated, and a read that crosses no boundary keeps it so.
  const dated = (v: typeof view) => v.sessionMarks.map((m) => [m.sessionId, m.rolledOverAt]);
  assert.deepEqual(dated(view), [['a', 7]]);
  const page = (messages: ReturnType<typeof at>[], hasOlder: boolean) => ({ chatId: 'b', messages, hasOlder, hasNewer: false, olderCursor: hasOlder && messages[0] ? String(messages[0].id) : null, newerCursor: null, runs: [], pending: [], sessionMarks: [], revision: 1 });
  // [what the read answers, the ids then shown, the older end then]
  const cases: [string, ReturnType<typeof at>[], boolean, number[], string | null][] = [
    ['overlapping the held rows', [at(3, 'a'), at(4, 'b')], true, [1, 2, 3, 4], '1'],
    ['only the new session, whole (a copy from another PC)', [at(4, 'b')], false, [1, 2, 3, 4], '1'],
    ['nothing yet', [], false, [1, 2, 3], '1'],
    ['far past what is held', [at(9, 'b')], true, [9], '9'],
  ];
  for (const [name, messages, hasOlder, ids, cursor] of cases) {
    const read = applyPage(view, page(messages, hasOlder), 'replace');
    assert.deepEqual([read.rows.map((r) => r.id), read.olderCursor], [ids, cursor], name);
    if (ids[0] === 1) assert.deepEqual(dated(read), [['a', 7]], name);
  }
  // Once the new session is longer than a page, what is held from above the page stays too.
  const grown = applyPage(view, page([at(3, 'a'), at(4, 'b'), at(5, 'b')], true), 'replace');
  assert.deepEqual(applyPage(grown, page([at(5, 'b'), at(6, 'b')], true), 'replace').rows.map((r) => r.id), [1, 2, 3, 4, 5, 6]);
  // Past the cap the end the reader is away from goes: not the newest rows while they follow them.
  const long = { ...view, rows: Array.from({ length: MAX_ROWS }, (_, i) => at(i + 1, 'a')) };
  const fresh = page([at(MAX_ROWS, 'a'), at(MAX_ROWS + 1, 'b')], true);
  const followed = applyPage(long, fresh, 'replace');
  assert.deepEqual([followed.rows.at(-1)!.id, followed.hasNewer, followed.olderCursor], [MAX_ROWS + 1, false, '2']);
  const readingBack = applyPage(long, fresh, 'replace', 'oldest');
  assert.deepEqual([readingBack.rows[0]!.id, readingBack.hasNewer], [1, true]);
});
