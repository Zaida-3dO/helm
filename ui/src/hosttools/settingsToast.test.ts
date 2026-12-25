import { test } from 'node:test';
import assert from 'node:assert/strict';
import { noticeFrom } from './settingsToast.ts';

test('an external_settings event becomes one notice; many keys are summarised; malformed events show nothing', () => {
  const one = noticeFrom({ kind: 'external_settings', chatId: 'c1', changes: [{ changeId: 4, key: 'theme', before: null, after: 'dark' }] });
  assert.deepEqual(one, { chatId: 'c1', changeIds: [4], text: 'A chat changed a setting: theme' });
  const n = noticeFrom({ chatId: 'c', changes: ['a', 'b', 'c', 'd', 'e'].map((key, i) => ({ changeId: i, key })) });
  assert.equal(n?.text, 'A chat changed 5 settings: a, b, c and 2 more');
  assert.equal(noticeFrom({ chatId: 'c', changes: [{ changeId: 1, key: 'mcpUnencryptedServers' }] })?.text, 'A chat changed a setting: plain http for an MCP server');
  assert.equal(noticeFrom({ chatId: 'c', changes: [{ changeId: 1, key: 'weekShare' }] })?.text, "A chat let some work use more of Claude's week");
  for (const bad of [{ chatId: 'c', changes: [] }, { changes: [{ changeId: 1, key: 'x' }] }, null]) assert.equal(noticeFrom(bad), null);
});
