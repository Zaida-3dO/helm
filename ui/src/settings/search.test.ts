import { test } from 'node:test';
import assert from 'node:assert/strict';
import { matchesQuery, rowText, searchTerms } from './search.ts';
import { settingsParts } from './settingsText.ts';

test('search words must all appear, in any order, ignoring case', () => {
  const rows: [string, string, boolean][] = [
    ['Send message with Ctrl+Enter sends and Enter starts a new line', 'send', true],
    ['Interface text size The font size of menus', 'FONT', true],
    ['Interface text size The font size of menus', 'size font', true],
    ['Interface text size The font size of menus', 'font colour', false],
    ['Zoom Make everything larger', '', true],
    ['Zoom Make everything larger', '   ', true],
    ['Compact sidebar', 'send', false],
  ];
  for (const [text, q, want] of rows) assert.equal(matchesQuery(text, q), want, `${q} in ${text}`);
  assert.deepEqual(searchTerms('  Send  Key '), ['send', 'key']);
  // Help that only shows in a tooltip is searched with its row.
  const row = { textContent: 'Archive finished chats', querySelectorAll: () => [{ getAttribute: () => 'Pinned chats are left alone.' }] };
  assert.ok(matchesQuery(rowText(row as unknown as Element), 'archive pinned'));
});

test('every pane is searchable by its own words, whichever group it lives in', () => {
  // The pane title matches whole when it matches at all, and grouped panes are no different:
  // a pane moved under a new group header keeps the words a person would type for it.
  const rows: [string, string, boolean][] = [
    ['Gatekeeper', 'gate', true],
    ['Gatekeeper', 'keeper', true],
    ['Gatekeeper', 'gate keeper', true], // each word appears inside the word
    ['Gatekeeper', 'gatekeeper mode', false],
  ];
  for (const [text, q, want] of rows) assert.equal(matchesQuery(text, q), want, `${q} in ${text}`);
});

test('a notice that names a Settings page links it', () => {
  const panes = [
    { id: 'chat', title: 'Chat' },
    { id: 'mcp', title: 'MCP' },
    { id: 'localmodels', title: 'Local models' },
    { id: 'gatekeeper', title: 'Gatekeeper' },
  ];
  const links = (text: string) => settingsParts(text, panes).filter((p) => p.pane).map((p) => [p.pane, p.text]);
  for (const [text, want] of [
    ['Fix it in Settings → MCP.', [['mcp', 'Settings → MCP']]],
    ['Look in Settings > Local models > Graphics card, or Settings > MCP', [['localmodels', 'Settings > Local models'], ['mcp', 'Settings > MCP']]],
    ['See Settings > Chat & agents > Gatekeeper', [['gatekeeper', 'Settings > Chat & agents > Gatekeeper']]],
    ['Settings → Chatty is not a page', []],
    ['No page here', []],
  ] as const) {
    assert.deepEqual(links(text), want, text);
    assert.equal(settingsParts(text, panes).map((p) => p.text).join(''), text, 'no words are lost');
  }
});
