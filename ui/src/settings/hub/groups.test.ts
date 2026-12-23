import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { TelegramGroup } from '../../api/hub.ts';
import { blankGroup, groupFromSeen, groupProblem, mayUseMemoryAndBoard, modeText, noteLogFields, noteLogFromFields, tidyGroup, unsetSeen, withGroup, withoutGroup } from './groups.ts';

const group = (p: Partial<TelegramGroup> = {}): TelegramGroup => ({ groupId: '-100123', name: 'Team', mode: 'mention', instructions: '', enabled: true, memoryAndBoard: false, ...p });

test('a group entry: what is refused before the host is asked', () => {
  assert.equal(groupProblem(group(), []), null);
  assert.equal(groupProblem(group({ groupId: ' -1001234567890 ', instructions: 'x'.repeat(8000) }), []), null, 'ids are trimmed; 8,000 characters is the limit');
  const cases: [Partial<TelegramGroup>, RegExp][] = [
    [{ groupId: '' }, /negative whole number/],
    [{ groupId: '1234' }, /negative whole number/],
    [{ groupId: '-12x' }, /negative whole number/],
    [{ groupId: '-' + '1'.repeat(20) }, /negative whole number/],
    [{ name: '  ' }, /name/],
    [{ name: 'x'.repeat(41) }, /at most 40/],
    [{ name: 'a\nb' }, /control/],
    [{ mode: 'shout' as never }, /mode/],
    [{ instructions: 'x'.repeat(8001) }, /at most 8,000/],
    [{ mode: 'listen', noteLog: { path: 'C:/notes/team.md', people: ['Ana'], scores: [1] } }, /only works in capture mode/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes\n/team.md', people: ['Ana'], scores: [1] } }, /control/],
    [{ mode: 'capture', noteLog: { path: 'notes/team.md', people: ['Ana'], scores: [1] } }, /absolute path ending in \.md/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.txt', people: ['Ana'], scores: [1] } }, /absolute path ending in \.md/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: [], scores: [1] } }, /1 to 4 people/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana', 'Ben', 'Cleo', 'Dan', 'Eve'], scores: [1] } }, /1 to 4 people/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['x'.repeat(21)], scores: [1] } }, /1 to 20 characters, with no space at its ends/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: [' Ana'], scores: [1] } }, /1 to 20 characters, with no space at its ends/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana!'], scores: [1] } }, /letters, spaces/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana', 'Ana'], scores: [1] } }, /Ana is listed twice/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana'], scores: [] } }, /1 to 5 allowed values/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana'], scores: [0, 0.5, 1, 1.5, 2, 2.5] } }, /1 to 5 allowed values/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana'], scores: [0, 11] } }, /between 0 and 10/],
    [{ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana'], scores: [Number.NaN] } }, /between 0 and 10/],
  ];
  for (const [patch, want] of cases) assert.match(groupProblem(group(patch), []) ?? '', want, JSON.stringify(patch).slice(0, 60));
  assert.equal(groupProblem(group({ name: '😀'.repeat(40) }), []), null, 'an emoji counts as one character');
  assert.match(groupProblem(group(), [group({ name: 'Other' })]) ?? '', /already/, 'the same id twice');
  assert.equal(groupProblem(group(), [group({ groupId: '-100124' })]), null);
  assert.equal(groupProblem(group({ mode: 'archive' }), []), null, 'archive is a mode');
  assert.equal(groupProblem(group({ mode: 'capture', noteLog: { path: 'C:/notes/team.md', people: ['Ana', 'Ben'], scores: [0, 0.5, 1] } }), []), null);
  assert.equal(groupProblem(group({ mode: 'capture', noteLog: { path: '\\\\files/notes/team.md', people: ['Ana'], scores: [1] } }), []), null, 'a UNC path is absolute');
  assert.equal(groupProblem(group({ mode: 'capture', noteLog: { path: '/home/ana/team.md', people: ['Ana'], scores: [1] } }), []), null, 'a POSIX path is absolute');
});

test('the log note: its fields and the saved note round trip', () => {
  const noteLog = { path: 'C:/notes/team.md', people: ['Ana', 'Ben'], scores: [0, 0.5, 1] };
  const saved = group({ mode: 'capture', noteLog });
  assert.deepEqual(noteLogFields(saved.noteLog!), { path: 'C:/notes/team.md', people: 'Ana, Ben', scores: '0, 0.5, 1' });
  assert.deepEqual(noteLogFromFields(noteLogFields(saved.noteLog!)), saved.noteLog, 'the fields read back as the saved note');
  assert.equal(noteLogFromFields({ path: '', people: '', scores: '' }), null, 'blank fields are no log note');
  assert.deepEqual(noteLogFromFields({ path: ' C:/n.md ', people: 'Ana', scores: '' }), { path: 'C:/n.md', people: ['Ana'], scores: [0, 0.5, 1] }, 'the fields are trimmed; blank scores take the default');
  assert.equal(groupProblem(tidyGroup(saved), []), null, 'a saved note passes the check');
  assert.equal(blankGroup().noteLog, undefined, 'a new group has no log note');
});

test('the list edits: add, replace by id, remove, and the offers for groups not yet set up', () => {
  const a = group();
  const b = group({ groupId: '-200', name: 'Other', mode: 'listen' });
  const added = withGroup([a], null, { ...b, name: ' Other ', groupId: ' -200 ' });
  assert.deepEqual(added, [a, b], 'a new entry goes last, trimmed');
  assert.deepEqual(withGroup(added, '-200', { ...b, groupId: '-300', mode: 'capture' }).map((g) => [g.groupId, g.mode]), [['-100123', 'mention'], ['-300', 'capture']], 'editing may change the id');
  assert.deepEqual(withoutGroup(added, '-100123'), [b]);
  assert.deepEqual(tidyGroup(group({ name: ' Team ', groupId: ' -1 ' })), group({ name: 'Team', groupId: '-1' }));
  const seen = [
    { groupId: '-100123', title: 'Team', lastAt: 5 },
    { groupId: '-7', title: 'Older', lastAt: 1 },
    { groupId: '-8', title: 'Newer\tone', lastAt: 9 },
  ];
  assert.deepEqual(unsetSeen(seen, [a]).map((s) => s.groupId), ['-8', '-7'], 'set-up groups drop out, newest first');
  assert.deepEqual(groupFromSeen({ groupId: '-9', title: 'T'.repeat(60), lastAt: 0 }), { ...blankGroup(), groupId: '-9', name: 'T'.repeat(40) });
  assert.equal(groupFromSeen(seen[2]!).name, 'Newerone', 'control characters are dropped from an offered title');
});

test('each mode has its own one-line text, and only listen and capture may use memory and the board', () => {
  const texts = (['mention', 'listen', 'capture', 'archive'] as const).map(modeText);
  assert.equal(new Set(texts).size, 4);
  assert.match(texts[0]!, /mentions the bot or replies/);
  assert.match(texts[3]!, /search; the bot never answers/);
  assert.equal(blankGroup().memoryAndBoard, false, 'off by default');
  const rows: [Partial<TelegramGroup>, boolean][] = [
    [{ mode: 'mention', memoryAndBoard: true }, false],
    [{ mode: 'listen', memoryAndBoard: false }, false],
    [{ mode: 'listen', memoryAndBoard: true }, true],
    [{ mode: 'capture', memoryAndBoard: true }, true],
    [{ mode: 'archive', memoryAndBoard: true }, false],
  ];
  for (const [patch, want] of rows) assert.equal(mayUseMemoryAndBoard(group(patch)), want, JSON.stringify(patch));
});
