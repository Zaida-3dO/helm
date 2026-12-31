import { test } from 'node:test';
import assert from 'node:assert/strict';
import { carryDraft, decideOpen, followRollOver, mergedDraft, openTarget } from './follow.ts';

// (event, chat on screen, expected decision): the window follows when the host names no guard
// or the user is still looking at the guarded chat; otherwise the user only gets a notice.
test('an open-chat event follows, notices or is ignored by what it carries', () => {
  const cases: [Record<string, unknown>, string | null, ReturnType<typeof decideOpen>][] = [
    // The tray or the pet: no guard, always select; a messageId rides along.
    [{ chatId: 'c2', messageId: 42 }, 'c1', { kind: 'select', chatId: 'c2', messageId: '42', byPerson: true }],
    // The chat that started it is still on screen: follow.
    [{ chatId: 'c2', ifViewing: 'c1', title: 'Next' }, 'c1', { kind: 'select', chatId: 'c2', messageId: undefined, byPerson: false }],
    // The user moved on: a notice naming the new chat instead of pulling the window.
    [{ chatId: 'c2', ifViewing: 'c1', title: 'Next' }, 'c9', { kind: 'notice', chatId: 'c2', title: 'Next' }],
    // A notice without a usable title falls back in the UI, not here.
    [{ chatId: 'c2', ifViewing: 'c1', title: '  ' }, null, { kind: 'notice', chatId: 'c2', title: null }],
  ];
  for (const [event, current, want] of cases) {
    assert.deepEqual(decideOpen(event, current), want, JSON.stringify(event));
  }
  assert.equal(decideOpen({ ifViewing: 'c1' }, 'c1'), null, 'an event with no chat id does nothing');
});

// A rolled-over session is not where the chat lives: the window to open is the stack's newest
// session (one window spans the whole stack); a chat that never rolled over opens as itself.
test('a rolled-over session id opens the newest session of its stack', () => {
  const cases: [string, string | null | undefined, string][] = [
    ['c1', 'c3', 'c3'], // oldest of three: straight to the newest
    ['c2', 'c3', 'c3'], // the middle session: on to the newest
    ['c3', 'c3', 'c3'], // already the newest
    ['c1', null, 'c1'], // no stack
    ['c1', undefined, 'c1'],
    ['c1', '', 'c1'],
  ];
  for (const [chatId, latest, want] of cases) assert.equal(openTarget(chatId, latest), want, `${chatId} -> ${String(latest)}`);
});

// Following a roll over: only for a real one, after the composers have saved what was typed,
// and everything on screen moves in one step, once, however many ways it is heard of.
test('following a roll over saves the composers, carries typed text, then moves once', async () => {
  type Chat = { prevSessionId: string | null; nextSessionId: string | null; draft: string; draftRevision: number };
  const chats: Record<string, Chat> = {
    c1: { prevSessionId: null, nextSessionId: null, draft: 'typed after the move', draftRevision: 50 },
    c2: { prevSessionId: 'c1', nextSessionId: null, draft: '', draftRevision: 40 },
  };
  const log: string[] = [];
  let unknown = 2; // another PC has not told this one about the successor yet
  const deps = {
    load: async (id: string) => {
      if (id === 'c2' && unknown-- > 0) throw new Error('not found');
      return { chat: chats[id]! };
    },
    flush: async () => void log.push('flush'),
    saveDraft: async (id: string, text: string, rev: number) => void log.push(`save ${id} "${text}" ${rev > 50 ? 'newer' : 'older'}`),
    move: (from: string, to: { chat: Chat }) => void log.push(`move ${from}>${to.chat === chats.c2 ? 'c2' : '?'}`),
    wait: async () => undefined,
  };
  const event = { chatId: 'c2', ifViewing: 'c1' };
  assert.deepEqual(await Promise.all([followRollOver(event, deps), followRollOver(event, deps)]), [true, true]);
  assert.deepEqual(log, ['flush', 'save c2 "typed after the move" newer', 'save c1 "" newer', 'move c1>c2']);
  // A chat an agent started names its own chat too, but neither came out of a roll over.
  log.length = 0;
  for (const not of [{ chatId: 'c1', ifViewing: 'c2' }, { chatId: 'c2' }, { ifViewing: 'c1' }]) {
    assert.equal(await followRollOver(not, deps), false, JSON.stringify(not));
  }
  assert.deepEqual(log, []);
});

test('typed text carries to the successor without overwriting what it holds', async () => {
  // [old draft, successor draft, what is saved to the successor (null: nothing is)]
  const cases: [string, string, string | null][] = [
    ['typed', '', 'typed'], // an empty successor takes it
    ['carried and more', 'carried', 'carried and more'], // the later part of the same text
    ['carried', 'carried and more', null], // the successor already holds more
    ['typed', 'something else', 'something else\n\ntyped'], // different text: both kept, nothing overwritten
    ['  ', 'kept', null], // nothing typed in the old one
  ];
  for (const [oldDraft, successor, want] of cases) {
    const saved: [string, string, number][] = [];
    const draft = (d: string, draftRevision: number) => async () => ({ draft: d, draftRevision });
    const holders: Record<string, () => Promise<{ draft: string; draftRevision: number }>> = { old: draft(oldDraft, 10), new: draft(successor, 20) };
    const done = await carryDraft('old', 'new', (id) => holders[id]!(), async (id, text, rev) => void saved.push([id, text, rev]), () => 5);
    const toNew = saved.find((s) => s[0] === 'new');
    assert.equal(toNew?.[1] ?? null, want, JSON.stringify([oldDraft, successor]));
    if (toNew) assert.equal(toNew[2], 21, 'newer than what the successor holds');
    assert.equal(done, oldDraft.trim() !== '');
    assert.deepEqual(saved.filter((s) => s[0] === 'old'), oldDraft.trim() !== '' ? [['old', '', 11]] : []);
  }
  assert.equal(mergedDraft('a b', ''), 'a b');
  // A failing read or save carries nothing and says so.
  assert.equal(await carryDraft('old', 'new', async () => Promise.reject(new Error('gone')), async () => undefined), false);
});
