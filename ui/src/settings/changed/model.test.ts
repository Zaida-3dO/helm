// The change list's reading of what the host sends: the change in words when it has them, and
// the chat named — and linkable — even once it is archived.

import assert from 'node:assert/strict';
import test from 'node:test';
import { changeTitle, changedBy, cleanTitle, parseChanges, type SettingChange } from './model.ts';

const change = (p: Partial<SettingChange> = {}): SettingChange => ({
  changeId: 1,
  chatId: 'c1',
  key: 'knowledge',
  name: 'Knowledge',
  before: null,
  after: null,
  at: 1,
  undone: false,
  ...p,
});

test('the list keeps the summary and the kept title, and drops malformed rows', () => {
  const parsed = parseChanges({
    changes: [
      {
        changeId: 2,
        chatId: 'c1',
        key: 'knowledge',
        name: 'Knowledge',
        summary: "Added the rule 'Tea'.",
        chatTitle: 'Weekend plan',
        before: 1,
        after: 2,
        at: 3,
        undone: false,
      },
      { changeId: 3, key: 'no-change-id' },
    ],
  });
  assert.equal(parsed.length, 1);
  assert.equal(parsed[0]?.summary, "Added the rule 'Tea'.");
  assert.equal(parsed[0]?.chatTitle, 'Weekend plan');
  assert.equal(parseChanges({ changes: 'no' }).length, 0);
});

test('the row stands for the change in words when the host has them', () => {
  assert.equal(
    changeTitle(change({ summary: "Removed the skill 'pdf'." })),
    "Removed the skill 'pdf'.",
  );
  assert.equal(changeTitle(change()), 'Knowledge');
});

test('the chat is named by the title kept with the change once it is archived', () => {
  const live = [{ id: 'c1', title: 'Weekend plan' }];
  assert.equal(changedBy(change(), live).text, 'Weekend plan');
  // Archived: out of every list, but named by the title kept with the change, and linkable.
  const archived = changedBy(change({ chatTitle: 'Weekend plan' }), []);
  assert.equal(archived.text, 'Weekend plan');
  assert.equal(archived.known, true);
  // Gone altogether: the old words, and no link offered.
  const gone = changedBy(change(), []);
  assert.equal(gone.text, 'a chat that is gone');
  assert.equal(gone.known, false);
  // A live chat's own title wins over the kept one.
  assert.equal(changedBy(change({ chatTitle: 'Old title' }), live).text, 'Weekend plan');
  // Direction marks and control characters cannot pose as anything else.
  assert.equal(cleanTitle(`${String.fromCharCode(0x200e)}Tea${String.fromCharCode(0x202e)}`), 'Tea');
});