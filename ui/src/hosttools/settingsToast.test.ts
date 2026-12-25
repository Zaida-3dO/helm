import { test } from 'node:test';
import assert from 'node:assert/strict';
import { noticeFrom } from './settingsToast.ts';

test('a settings notice names what changed and to what; many are listed; malformed events show nothing', () => {
  const change = (key: string, name: string, after?: unknown) => ({ changeId: 4, key, name, before: null, after });
  const said = (...changes: unknown[]) => noticeFrom({ kind: 'external_settings', chatId: 'c1', changes })?.text;
  for (const [c, text] of [
    [change('sounds', 'Sounds', false), 'A chat turned Sounds off'],
    [change('updateSource', 'Update folder', 'D:\\builds'), 'A chat set Update folder to D:\\builds'],
    [change('stallMinutes', 'Minutes before a chat may be stuck', 20), 'A chat set Minutes before a chat may be stuck to 20'],
    [change('knowledge', 'Knowledge', { judge: true }), 'A chat changed Knowledge'],
    [change('weekShare', 'Share of the week', 'more'), "A chat let some work use more of Claude's week"],
  ] as const) {
    assert.equal(said(c), text);
  }
  assert.equal(said(...['a', 'b', 'c', 'd', 'e'].map((k) => change(k, k.toUpperCase()))), 'A chat changed 5 settings: A, B, C and 2 more');
  assert.deepEqual(noticeFrom({ chatId: 'c1', changes: [change('x', 'X')] })?.changeIds, [4]);
  for (const bad of [{ chatId: 'c', changes: [] }, { changes: [change('x', 'X')] }, null]) assert.equal(noticeFrom(bad), null);
});
