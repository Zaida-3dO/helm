// The queue row model: one table per string family. No host here — the words and the
// button gate are what the panel shows, so they are tested at their source. The build
// queue's families are tested the same way.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { activeLine, activeWait, aheadOf, actionsFor, buildActionsFor, buildLine, buildStateLabel, claudeLine, queueCount, reasonLabel, sameLine, serverLine, showsProfile, moreWeekLabel, waitLine } from './model.ts';
import type { BuildQueueEntry, QueueEntry, QueueSummary } from '../api/generated/index.ts';
import { dropBefore } from '../ui/useDragReorder.ts';

const e = (over: Partial<QueueEntry>): QueueEntry => ({
  chatId: 'c',
  title: 'T',
  reason: 'local_cap',
  class: 'normal',
  serverId: null,
  since: 0,
  top: false,
  ...over,
});

const s = (over: Partial<QueueSummary>): QueueSummary => ({
  entries: [],
  active: [],
  servers: [],
  claudeQueued: 0,
  claudeFull: false,
  ...over,
});

test('reasons read in plain words, unknown ones show as stored', () => {
  assert.equal(reasonLabel('local_cap'), 'Waiting for the local model');
  assert.equal(reasonLabel('at_limit'), 'Too many chats running');
  assert.equal(reasonLabel('manual'), 'Parked by you');
  assert.equal(reasonLabel('something_new'), 'something_new');
});

test('the wait line names the reason, the place it waits on, when it ends, or the count ahead', () => {
  const now = new Date(2026, 0, 5, 10, 0).getTime();
  const MIN = 60_000;
  for (const [entry, ahead, server, want] of [
    [e({ reason: 'local_cap', serverId: 'strata' }), 0, 'Strata', 'Waiting for the local model on Strata'],
    [e({ reason: 'local_cap', serverId: 'strata' }), 2, 'Strata', 'Waiting for the local model on Strata · 2 waiting ahead'],
    [e({ reason: 'local_cap', serverId: null }), 0, null, 'Waiting for the local model'],
    [e({ reason: 'claude_capacity', why: 'full', until: now + 40 * MIN }), 1, null, "Claude's limit is reached · goes on in 40 min"],
    [e({ reason: 'claude_capacity', why: 'pace', until: now + 120 * MIN }), 1, null, "Automatic work, waiting to save Claude for you · goes on at 12:00"],
    [e({ reason: 'claude_capacity', why: 'weekShare', share: 90, until: now + 26 * 60 * MIN }), 1, null, "This work has used its 90% of Claude's week · goes on Tue at 12:00"],
    [e({ reason: 'claude_capacity' }), 1, null, "Claude's limit is reached"],
    [e({ reason: 'manual' }), 3, null, 'Parked by you'],
    [e({ reason: 'at_limit' }), 0, 'Strata', 'Too many chats running'],
  ] as const) {
    assert.equal(waitLine(entry, ahead, now, server), want);
  }
  assert.deepEqual([95, 100].map(moreWeekLabel), ['Let it use 95%', 'Let it use all of it']);
});

test('the working line says where the turn is running, and a profile tag stands for other people', () => {
  assert.equal(activeLine('Strata'), 'on Strata');
  assert.equal(activeLine(null), 'on Claude');
  // The chat's own current model wins over the place its turn opened on, so a chat switched from
  // the local model to Opus no longer reads "on Strata".
  assert.equal(activeLine('Strata', { local: false, name: 'Opus 5.5' }), 'on Opus 5.5');
  assert.equal(activeLine('Strata', { local: false, name: null }), 'on Claude');
  assert.equal(activeLine(null, { local: true, name: 'Qwen 3.5' }), 'on Qwen 3.5');
  // A chat queued behind other work at its model server says so in the chat list's own words.
  assert.equal(activeLine('Strata', { local: true, name: 'Qwen 3.5', state: { kind: 'queued', ahead: 2 } }), 'Waiting for Qwen 3.5 (2 ahead)');
  assert.equal(activeLine(null, { local: true, name: null, state: { kind: 'queued' } }), 'Waiting for the local model');
  assert.equal(activeLine(null, { local: false, name: 'Opus 5.5', state: { kind: 'queued', ahead: 1 } }), 'on Opus 5.5 · Queued 1');
  assert.deepEqual([activeWait(undefined), activeWait({ local: true, name: 'Qwen 3.5', state: { kind: 'generating', since: 1 } }), activeWait({ local: true, name: 'Qwen 3.5' })], [null, null, null]);
  // The tag only shows for a chat that is not the profile on screen; while all of them are on
  // screen the panel passes the home profile as the current one.
  assert.equal(showsProfile('b', 'a'), true);
  assert.equal(showsProfile('a', 'a'), false);
  assert.equal(showsProfile(null, 'a'), false, 'a chat with no profile of its own carries no tag');
  assert.equal(showsProfile('home', 'home'), false);
  assert.equal(showsProfile('other', 'home'), true);
  assert.equal(showsProfile('other', null), true, 'unknown whose: tag it');
});

test('ahead counts only starts on the same line, and manual holds have no line', () => {
  const entries = [
    e({ chatId: 'a', serverId: 'strata' }),
    e({ chatId: 'b', serverId: 'strata' }),
    e({ chatId: 'c', reason: 'claude_capacity', serverId: null }),
    e({ chatId: 'd', serverId: 'ollama' }),
    e({ chatId: 'e', reason: 'manual', serverId: 'strata' }),
  ];
  assert.equal(aheadOf(entries, 'b'), 1);
  assert.equal(aheadOf(entries, 'c'), 0, 'the Claude line is its own');
  assert.equal(aheadOf(entries, 'd'), 0, 'another server is another line');
  assert.equal(aheadOf(entries, 'e'), 0, 'a parked chat has no line');
  assert.equal(aheadOf(entries, 'missing'), 0);
  assert.equal(sameLine(e({ serverId: 'strata' }), e({ serverId: 'strata' })), true);
  assert.equal(sameLine(e({ serverId: null }), e({ serverId: null })), true);
  assert.equal(sameLine(e({ serverId: 'strata' }), e({ serverId: 'ollama' })), false);
  assert.equal(sameLine(e({ reason: 'manual' }), e({ serverId: 'strata' })), false);
});

test('a row offers only the moves the host would take', () => {
  for (const [entry, want] of [
    [e({ reason: 'local_cap' }), { top: true, upDown: true, drag: true, release: false, cancel: true }],
    [e({ reason: 'claude_capacity' }), { top: true, upDown: true, drag: true, release: false, cancel: true }],
    [e({ reason: 'manual' }), { top: false, upDown: false, drag: false, release: true, cancel: true }],
  ] as const) {
    assert.deepEqual(actionsFor(entry), want, entry.reason);
  }
});

test('the summary lines read in plain words', () => {
  assert.equal(serverLine(3, 1), '3 working, 1 waiting');
  assert.equal(serverLine(0, 4), '0 working, 4 waiting');
  const now = 1_000_000_000_000;
  assert.match(claudeLine(s({ claudeFull: true, claudeUntil: now + 30 * 60_000 }), now), /limit is reached\. Everything goes on by itself in 30 min/);
  assert.match(claudeLine(s({ claudeFull: true, claudeUntil: now + 120 * 60_000 }), now), /goes on by itself at (\w+ )?\d\d:\d\d/);
  assert.equal(claudeLine(s({ claudeFull: true }), now), "Claude's limit is reached. Everything goes on by itself after the reset.");
  assert.match(claudeLine(s({ claudeQueued: 2 }), now), /2 waiting on Claude's limits/);
  assert.equal(claudeLine(s({}), now), 'Nothing is waiting on Claude.');
  assert.equal(queueCount(null), 0);
  assert.equal(queueCount(s({ entries: [e({}), e({ chatId: 'x' })] })), 2);
});

const b = (over: Partial<BuildQueueEntry>): BuildQueueEntry => ({
  id: 'b1',
  profileId: 'p',
  title: 'T',
  position: 0,
  state: 'waiting',
  ...over,
});

test('build states read in plain words, unknown ones show as stored', () => {
  assert.equal(buildStateLabel('waiting'), 'Waiting');
  assert.equal(buildStateLabel('running'), 'Running');
  assert.equal(buildStateLabel('paused'), 'Paused');
  assert.equal(buildStateLabel('done'), 'Done');
  assert.equal(buildStateLabel('something_new'), 'something_new');
});

test('the build line names the work and the model, clipping a long brief', () => {
  for (const [entry, want] of [
    [b({ brief: 'Read the folder and import each file.' }), 'Read the folder and import each file. · default model'],
    [b({ itemId: 'item-42' }), 'Board item item-42 · default model'],
    [b({ brief: 'Trim first', itemId: 'item-42', model: 'claude-sonnet-5' }), 'Trim first · on claude-sonnet-5'],
    [b({}), 'Board item · default model'],
  ] as const) {
    assert.equal(buildLine(entry), want, entry.state);
  }
  assert.equal(buildLine(b({ brief: 'x'.repeat(200) })), `${'x'.repeat(119)}… · default model`, 'a long brief is shortened to fit the row');
});

test('a build row offers only what the host would take for its state', () => {
  for (const [entry, want] of [
    [b({ state: 'waiting' }), { open: false, pause: true, resume: false, reorder: true, remove: true }],
    [b({ state: 'running', chatId: 'c1' }), { open: true, pause: true, resume: false, reorder: false, remove: true }],
    [b({ state: 'paused' }), { open: false, pause: false, resume: true, reorder: true, remove: true }],
    [b({ state: 'paused', chatId: 'c1' }), { open: true, pause: false, resume: true, reorder: true, remove: true }],
    [b({ state: 'done', chatId: 'c1' }), { open: true, pause: false, resume: false, reorder: false, remove: true }],
  ] as const) {
    assert.deepEqual(buildActionsFor(entry), want, entry.state);
  }
});

test('a drop one place down is a move; dropping where it was is not', () => {
  const line = ['a', 'b', 'c', 'd'];
  for (const [from, to, want] of [
    [0, 0, undefined], // let go where it started
    [0, 1, 'c'], // one place down: in front of c
    [0, 3, null], // to the very end
    [2, 1, 'b'], // one place up: in front of the row it passed
    [3, 0, 'a'], // to the front
  ] as const) {
    assert.equal(dropBefore(line, from, to), want, `${from} -> ${to}`);
  }
});
