import { test } from 'node:test';
import assert from 'node:assert/strict';
import { noticeFrom } from './settingsToast.ts';

test('a settings notice names what changed and to what; many are listed; malformed events show nothing', () => {
  const change = (key: string, name: string, after?: unknown, before: unknown = null) => ({ changeId: 4, key, name, before, after });
  const said = (...changes: unknown[]) => noticeFrom({ kind: 'external_settings', chatId: 'c1', changes })?.text;
  for (const [c, text] of [
    [change('sounds', 'Sounds', false), 'Sounds: off, set by a chat'],
    [change('updateSource', 'Update folder', 'D:\\builds'), 'Update folder: D:\\builds, set by a chat'],
    [change('sendShortcut', 'Send shortcut', 'ctrlEnter'), 'Send shortcut: Ctrl+Enter, set by a chat'],
    [change('stallMinutes', 'Minutes before a chat may be stuck', 20), 'Minutes before a chat may be stuck: 20, set by a chat'],
    [change('sounds', 'Sounds', null, false), 'Sounds: default, set by a chat'],
    [change('vaults', 'Obsidian vaults', ['a']), 'Obsidian vaults changed by a chat'],
    [change('knowledge', 'Knowledge', { judge: true, autoSave: true }, { judge: false, autoSave: true }), 'Knowledge judge: on, set by a chat'],
    [change('voice', 'Voice', { quietHours: { start: '22:00' }, muted: true }), 'Voice changed by a chat: quiet hours start 22:00, muted on'],
    [
      change('mcpUnencryptedServers', 'Plain http for an MCP server', { nas: { url: 'http://10.0.0.2/mcp' } }),
      'Allowed plain http for nas (http://10.0.0.2/mcp), set by a chat',
    ],
    [change('weekShare', 'Share of the week', { c: { weekPct: 80 } }), "A chat let some work use more of Claude's week"],
    [change('savedLogins', 'Saved passwords', { label: 'shop.example', on: true, removed: true }), 'Removed the saved login for shop.example, by a chat'],
  ] as const) {
    assert.equal(said(c), text);
  }
  assert.equal(said(...['a', 'b', 'c', 'd', 'e'].map((k) => change(k, k.toUpperCase()))), 'A chat changed 5 settings: A, B, C and 2 more');
  assert.equal(noticeFrom({ chatId: 'c1', approved: true, changes: [change('x', 'X')] }), null);
  assert.deepEqual(noticeFrom({ chatId: 'c1', changes: [change('x', 'X')] })?.changeIds, [4]);
  for (const bad of [{ chatId: 'c', changes: [] }, { changes: [change('x', 'X')] }, null]) assert.equal(noticeFrom(bad), null);
});
