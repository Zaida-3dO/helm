import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Api } from '../api/client.ts';
import { chatsSource, claudeChatsSource, filesSource } from './defaultSources.ts';
import { absolutePath, baseName, dirName, groupOrder, looksLikePath, rowId, shortFolder } from './sources.ts';

test('a query looks like a path when it has a separator, a ~ or drive start, or is one name.ext word', () => {
  for (const q of ['src/main.ts', 'a\\b', '~/notes', 'C:', 'c:/x', 'README.md', 'main.rs', './x']) assert.equal(looksLikePath(q), true, q);
  for (const q of ['fix login', 'login', 'v1.2 notes', 'a.b.c d', '', '   ', 'what is this.']) assert.equal(looksLikePath(q), false, q);
});

test('groups are ordered Chats, Claude Code chats, Files, Pull requests, Board; Files leads for a path', () => {
  const all = ['chats', 'claudechats', 'files', 'prs', 'board'] as const;
  assert.deepEqual(groupOrder('login', all), ['chats', 'claudechats', 'files', 'prs', 'board']);
  assert.deepEqual(groupOrder('src/a.ts', all), ['files', 'chats', 'claudechats', 'prs', 'board']);
  assert.deepEqual(groupOrder('login', ['files', 'chats']), ['chats', 'files']);
  assert.equal(claudeChatsSource({ api: (() => undefined) as never, open: () => undefined }).minChars, 2);
});

test('row ids have no whitespace and carry their source', () => {
  assert.equal(rowId('files', 'C:/my docs/a b.txt'), 'files:C:/my_docs/a_b.txt');
  assert.ok(!/\s/.test(rowId('chats', 'x y\tz')));
});

test('paths are made absolute against the chat folder, keeping absolute ones', () => {
  assert.equal(absolutePath('C:/work/app', 'src/a.ts'), 'C:/work/app/src/a.ts');
  assert.equal(absolutePath('C:\\work\\app\\', 'src\\a.ts'), 'C:/work/app/src/a.ts');
  assert.equal(absolutePath('C:/work/app', 'D:/other/a.ts'), 'D:/other/a.ts');
  assert.equal(absolutePath('C:/work/app', '~/a.ts'), '~/a.ts');
  assert.equal(baseName('src/deep/a.ts'), 'a.ts');
  assert.equal(dirName('src/deep/a.ts'), 'src/deep');
  assert.equal(dirName('a.ts'), '');
  assert.equal(shortFolder('C:/work/app/src/deep', 'C:\\work\\app'), 'src/deep');
  assert.equal(shortFolder('C:/work/app', 'C:/work/app'), '');
  assert.equal(shortFolder('C:/other/very/long/folder/name', 'C:/work/app'), '…/long/folder/name');
  assert.equal(shortFolder('home/me', null), 'home/me');
});

function fakeApi(handlers: Record<string, (args: Record<string, unknown>) => unknown>): { api: Api; calls: { op: string; args: Record<string, unknown> }[] } {
  const calls: { op: string; args: Record<string, unknown> }[] = [];
  const api = (async (op: string, args: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    calls.push({ op, args: a });
    return handlers[op]!(a);
  }) as Api;
  return { api, calls };
}

test('the chats source passes the filters and the current project, and labels title-only rows', async () => {
  const opened: string[] = [];
  const { api, calls } = fakeApi({
    chat_search: () => ({
      hits: [
        { chatId: 'c1', title: 'Plans', project: 'app', messageId: '7', snippet: 'a plan', titleOnly: false, device: null },
        { chatId: 'c2', title: '', project: 'app', messageId: null, snippet: '', titleOnly: true, device: null },
        { chatId: 'r1', title: 'Plan the shop', project: 'shop', messageId: null, snippet: '', titleOnly: true, device: 'Desk PC' },
      ],
    }),
  });
  const src = chatsSource({
    api,
    filters: () => ({ projectId: 'p9', archived: true }),
    currentProjectId: () => 'p1',
    open: (h) => opened.push(`${h.chatId}:${h.messageId}`),
  });
  const rows = await src.run('plan', new AbortController().signal);
  assert.deepEqual(calls[0]!.args, { query: 'plan', projectId: 'p9', archived: true, currentProjectId: 'p1' });
  assert.deepEqual(rows.map((r) => [r.id, r.title, r.subtitle, r.tag]), [
    ['chats:c1:7', 'Plans', 'app', undefined],
    ['chats:c2:title', 'Untitled chat', 'app', 'title'],
    // A chat on another PC names the PC beside its project.
    ['chats:r1:title', 'Plan the shop', 'shop · on Desk PC', 'title'],
  ]);
  rows[0]!.open();
  assert.deepEqual(opened, ['c1:7']);
});

test('the files source searches the chat folder through quick_open and opens an absolute path', async () => {
  const opened: string[] = [];
  const { api, calls } = fakeApi({
    quick_open: () => ({
      mode: 'files',
      partial: false,
      items: [
        { path: 'C:/work/app/src/main.ts', label: 'src/main.ts', kind: 'file', score: 3 },
        { path: 'C:/work/app/README.md', label: 'README.md', kind: 'file', score: 1 },
        { path: 'C:/work/app/src/ui', label: 'src/ui', kind: 'dir', score: 1 },
      ],
    }),
  });
  const src = filesSource({ api, chatId: () => 'c1', cwd: () => 'C:/work/app', openFile: (p) => opened.push(p) });
  const rows = await src.run('ma', new AbortController().signal);
  assert.deepEqual(calls[0], { op: 'quick_open', args: { chatId: 'c1', query: 'ma' } });
  // Only the path that holds the typed letters as written shows.
  assert.deepEqual(rows.map((r) => [r.title, r.subtitle, r.tag]), [['main.ts', 'src', undefined]]);
  rows[0]!.open();
  assert.deepEqual(opened, ['C:/work/app/src/main.ts']);
  // Nothing holds them: every answer shows, a folder tagged as one.
  const loose = await src.run('mts', new AbortController().signal);
  assert.deepEqual(loose.map((r) => [r.title, r.subtitle, r.tag]), [['main.ts', 'src', undefined], ['README.md', undefined, undefined], ['ui', 'src', 'folder']]);
});

test('file matches are no looser than chat matches: scattered letters show only when nothing holds the words', async () => {
  const item = (label: string) => ({ path: `C:/work/app/${label}`, label, kind: 'file', score: 1 });
  let items = [item('src/naming.ts'), item('src/MemindexSettingsChanges.ts'), item('lib/Timing.rs')];
  const { api } = fakeApi({ quick_open: () => ({ mode: 'files', partial: false, items }) });
  const src = filesSource({ api, chatId: () => 'c1', cwd: () => 'C:/work/app', openFile: () => undefined });
  for (const [query, labels, want] of [
    ['ming', ['src/naming.ts', 'src/MemindexSettingsChanges.ts', 'lib/Timing.rs'], ['naming.ts', 'Timing.rs']],
    ['MING', ['src/naming.ts', 'lib/Timing.rs'], ['naming.ts', 'Timing.rs']],
    ['mnx', ['src/MemindexSettingsChanges.ts'], ['MemindexSettingsChanges.ts']],
    ['src set', ['src/naming.ts', 'src/MemindexSettingsChanges.ts'], ['MemindexSettingsChanges.ts']],
  ] as const) {
    items = labels.map(item);
    const rows = await src.run(query, new AbortController().signal);
    assert.deepEqual(rows.map((r) => r.title), want, query);
  }
});

test('the Claude Code source searches the records and opens the viewer on the hit', async () => {
  const opened: string[] = [];
  const { api, calls } = fakeApi({
    claude_chat_search: () => ({
      hits: [
        { sessionId: 's-1', title: 'Login work', folder: 'C:/app', updatedAt: 1, messageCount: 4, snippet: 'fix the login', titleOnly: false },
        { sessionId: 's-2', title: '', folder: '', updatedAt: 2, messageCount: 1, snippet: '', titleOnly: true },
      ],
    }),
  });
  const src = claudeChatsSource({ api, open: (h) => opened.push(h.sessionId) });
  const rows = await src.run('login', new AbortController().signal);
  assert.deepEqual(calls[0], { op: 'claude_chat_search', args: { query: 'login' } });
  assert.deepEqual(rows.map((r) => [r.id, r.title, r.subtitle, r.tag]), [
    ['claudechats:s-1', 'Login work', 'C:/app', undefined],
    ['claudechats:s-2', 'Untitled chat', undefined, 'title'],
  ]);
  rows[0]!.open();
  assert.deepEqual(opened, ['s-1']);
});

test('the files source gives no rows, and asks nothing, when no chat is open', async () => {
  const { api, calls } = fakeApi({});
  const src = filesSource({ api, chatId: () => null, cwd: () => null, openFile: () => undefined });
  assert.deepEqual(await src.run('x', new AbortController().signal), []);
  assert.equal(calls.length, 0);
});
