import assert from 'node:assert/strict';
import { test } from 'node:test';
import { anchorRow, KEPT_CHATS, KEPT_MS, ScrollMemory } from './scrollMemory.ts';

test('the place in a chat is kept for the last few chats, for a few minutes', () => {
  const m = new ScrollMemory();
  const spot = (n: number) => [{ key: `r:${n}`, delta: 4 }];
  m.leave('a', spot(1), 0);
  assert.deepEqual(m.recall('a', KEPT_MS), spot(1));
  assert.equal(m.recall('a', KEPT_MS + 1), null, 'too long ago');
  m.leave('a', null, 1);
  assert.equal(m.recall('a', 1), null, 'left at the newest message');
  for (let i = 0; i <= KEPT_CHATS; i++) m.leave(`c${i}`, spot(i), 0);
  assert.equal(m.recall('c0', 0), null, 'the oldest is dropped');
  assert.deepEqual(m.recall(`c${KEPT_CHATS}`, 0), spot(KEPT_CHATS));
  assert.equal(anchorRow([{ key: 'fold:x', delta: 0 }, { key: 'r:42', delta: 9 }]), 42);
});
