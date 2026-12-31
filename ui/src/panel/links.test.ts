import assert from 'node:assert/strict';
import { test } from 'node:test';
import { linkFromClick } from '../markdown/links.ts';
import { configureLinks, gateTarget, handleLink, onQuickOpenRequest, REFUSED, registerLinkRoute, registerWebRoute } from './links.ts';

const r = String.raw;
const url = (href: string) => ({ kind: 'url' as const, href });

test('the "C:javascript:" family is refused at the gate, whatever the classifier said', () => {
  for (const href of ['C:javascript:alert(1)', 'c:JavaScript:x', 'C:x', 'D:vbscript:msgbox']) {
    assert.deepEqual(gateTarget(url(href)), { action: 'refuse', reason: REFUSED.driveRelative }, href);
  }
});

test('UNC and device paths are refused from the string, in every spelling and both kinds', () => {
  const spellings = [
    r`\\host\share\x.txt`,
    '//host/share/x.txt',
    r`/\host\share`,
    r`\\?\C:\x.txt`,
    r`\\.\pipe\p`,
    r`\??\C:\x`,
    'file://host/share/x.txt',
    'file:////host/share/x.txt',
    'file:///%5C%5Chost/share/x.txt',
    '%5c%5chost%5cshare',
  ];
  for (const s of spellings) {
    assert.deepEqual(gateTarget(url(s)), { action: 'refuse', reason: REFUSED.share }, `url ${s}`);
    assert.deepEqual(gateTarget({ kind: 'vault', note: s }), { action: 'refuse', reason: REFUSED.share }, `vault ${s}`);
  }
});

test('only http, https and mailto go external; other schemes are refused', () => {
  assert.deepEqual(gateTarget(url('https://example.com/a?b=1')), { action: 'external', url: 'https://example.com/a?b=1' });
  assert.deepEqual(gateTarget(url('http://example.com')), { action: 'external', url: 'http://example.com/' });
  assert.deepEqual(gateTarget(url('mailto:a@b.co')), { action: 'external', url: 'mailto:a@b.co' });
  for (const s of ['javascript:alert(1)', 'data:text/html,x', 'vbscript:x', 'ftp://x', 'tauri://localhost', 'obsidian://open?file=x', 'ms-settings:']) {
    assert.deepEqual(gateTarget(url(s)), { action: 'refuse', reason: REFUSED.scheme }, s);
  }
  assert.equal(gateTarget(url('https://user:pw@example.com')).action, 'refuse');
});

test('absolute drive paths and local file URLs go to the file viewer, with an optional line', () => {
  assert.deepEqual(gateTarget(url('C:/src/a.ts')), { action: 'file', path: 'C:/src/a.ts' });
  assert.deepEqual(gateTarget(url(r`C:\src\a.ts:12`)), { action: 'file', path: r`C:\src\a.ts`, line: 12 });
  assert.deepEqual(gateTarget(url('C:/src/a.ts:12:4')), { action: 'file', path: 'C:/src/a.ts', line: 12, column: 4 });
  assert.deepEqual(gateTarget(url('file:///C:/a%20b/c.ts:3')), { action: 'file', path: 'C:/a b/c.ts', line: 3 });
  assert.deepEqual(gateTarget(url('file://localhost/C:/x.txt')), { action: 'file', path: 'C:/x.txt' });
  assert.deepEqual(gateTarget(url('file://C:/x.txt:4')), { action: 'file', path: 'C:/x.txt', line: 4 });
  // An encoded colon stays part of the name.
  assert.deepEqual(gateTarget(url('file:///C:/a%3A5')), { action: 'file', path: 'C:/a:5' });
});

test('malformed or relative file links are refused', () => {
  assert.equal(gateTarget(url('file:///C:/x?y')).action, 'refuse');
  assert.equal(gateTarget(url('file:///C:/x#y')).action, 'refuse');
  assert.equal(gateTarget(url('file:///C:/%E0%A4%A')).action, 'refuse');
  assert.equal(gateTarget(url('file:///C:/a%00b')).action, 'refuse');
  assert.deepEqual(gateTarget(url('src/My%20notes.txt#L3')), { action: 'path', path: 'src/My notes.txt', line: 3 });
  assert.deepEqual(gateTarget(url('/rooted/a.ts')), { action: 'refuse', reason: REFUSED.relative });
  assert.deepEqual(gateTarget(url('file:///relative.txt')), { action: 'refuse', reason: REFUSED.relative });
  assert.equal(gateTarget(url('C:/a\u0007b')).action, 'refuse');
  assert.equal(gateTarget(url('C:/' + 'x'.repeat(9000))).action, 'refuse');
});

test('vault targets keep note, heading, block and vault; an empty note is an in-page anchor', () => {
  assert.deepEqual(gateTarget({ kind: 'vault', note: 'A/B', heading: 'H', vault: 'V' }), {
    action: 'vault', note: 'A/B', heading: 'H', vault: 'V',
  });
  assert.deepEqual(gateTarget({ kind: 'vault', note: '', heading: 'H' }), { action: 'anchor', heading: 'H', block: undefined });
  assert.equal(gateTarget({ kind: 'vault', note: '' }).action, 'refuse');
  assert.equal(gateTarget({ kind: 'vault', note: 'x', vault: '../evil' }).action, 'refuse');
  assert.deepEqual(gateTarget({ kind: 'vault', note: 'C:x' }), { action: 'refuse', reason: REFUSED.driveRelative });
});

test('a chat link opens its chat through the chat route and nothing else', async () => {
  const id = '0b8f6a52-1c3d-4e5f-8a9b-0c1d2e3f4a5b';
  const chat = (href: string) => ({ kind: 'chat' as const, href });
  assert.deepEqual(gateTarget(chat(`helm://chats/${id}`)), { action: 'chat', chatId: id });
  assert.deepEqual(gateTarget(chat(`helm://chats/${id}/messages/3`)), { action: 'chat', chatId: id, messageId: 3 });
  // The gate reads the same tolerances: uppercase id, one trailing slash; anything more is refused.
  assert.deepEqual(gateTarget(chat(`helm://chats/${id.toUpperCase()}`)), { action: 'chat', chatId: id });
  assert.deepEqual(gateTarget(chat(`helm://chats/${id}/`)), { action: 'chat', chatId: id });
  assert.deepEqual(gateTarget(chat(`helm://chats/${id}//`)), { action: 'refuse', reason: REFUSED.malformed });
  assert.deepEqual(gateTarget(chat(`helm://chats/${id}/x`)), { action: 'refuse', reason: REFUSED.malformed });
  assert.equal(gateTarget({ kind: 'chat' }).action, 'refuse');
  // A url target in the chat scheme is not a chat link: it is an address Helm does not open.
  assert.deepEqual(gateTarget(url(`helm://chats/${id}`)), { action: 'refuse', reason: REFUSED.scheme });
  const notices: string[] = [];
  configureLinks({ notify: (m) => void notices.push(m) });
  assert.equal((await handleLink(chat(`helm://chats/${id}`), { chatId: null })).ok, false, 'no route yet');
  const opened: string[] = [];
  const off = registerLinkRoute('chat', (req) => (req.chatId === id ? (opened.push(req.chatId), true) : 'That chat no longer exists.'));
  try {
    assert.deepEqual(await handleLink(chat(`helm://chats/${id}`), { chatId: 'c1' }), { ok: true, action: 'chat' });
    // A written-up version of the same link opens the same chat, at the message it names.
    assert.deepEqual(await handleLink(chat(`helm://chats/${id.toUpperCase()}/messages/7/`), { chatId: 'c1' }), { ok: true, action: 'chat' });
    const gone = '1b8f6a52-1c3d-4e5f-8a9b-0c1d2e3f4a5b';
    assert.deepEqual(await handleLink(chat(`helm://chats/${gone}`), { chatId: 'c1' }), { ok: false, reason: 'That chat no longer exists.' });
  } finally {
    off();
  }
  assert.deepEqual(opened, [id, id]);
  assert.equal(notices.at(-1), 'That chat no longer exists.');
});

test('file, page and panel links pass the gate only in their strict forms, and open through their own routes', async () => {
  const helm = (href: string) => ({ kind: 'helm' as const, href });
  // A file link always goes to the host's resolve, which reads the chat's own PC.
  assert.deepEqual(gateTarget(helm('helm://files/C%3A%2Fsrc%2Fa.ts:12')), { action: 'path', path: 'C:/src/a.ts', line: 12 });
  assert.deepEqual(gateTarget(helm('helm://files/src%2Fa.ts:3:4')), { action: 'path', path: 'src/a.ts', line: 3, column: 4 });
  assert.deepEqual(gateTarget(helm('helm://pages/abc-123')), { action: 'page', pageId: 'abc-123' });
  assert.deepEqual(gateTarget(helm('helm://panel/tasks')), { action: 'panel', view: 'tasks' });
  assert.deepEqual(gateTarget(helm('helm://settings/hub')), { action: 'settings', pane: 'hub' });
  const id = '0b8f6a52-1c3d-4e5f-8a9b-0c1d2e3f4a5b';
  assert.deepEqual(gateTarget(helm(`helm://chats/${id}`)), { action: 'chat', chatId: id });
  // Decoded before it is checked: encoded control characters, shares and device paths never reach a route.
  for (const bad of [
    'helm://files/C%3A%2Fa%0Db.ts',
    'helm://files/%5C%5Chost%5Cshare%5Cx',
    'helm://files/%255C%255Chost%255Cshare',
    'helm://files/%2F%2F%3F%2FC%3A%2Fx',
    'helm://files/C%3Ax',
    'helm://files/mailto%3Aa%40b.co',
    'helm://panel/other',
    'helm://panel/changes/',
    'helm://pages/a.b',
    'helm://pages/' + 'x'.repeat(65),
    'helm://pages/abc' + String.fromCharCode(7),
    'helm://elsewhere/x',
    'https://example.com',
    '',
  ]) {
    assert.equal(gateTarget(helm(bad)).action, 'refuse', bad);
  }
  // A Helm link written as a web address is not one: it never reaches open_external.
  assert.deepEqual(gateTarget(url('helm://pages/abc')), { action: 'refuse', reason: REFUSED.scheme });
  assert.deepEqual(gateTarget(url('helm://files/a.ts')), { action: 'refuse', reason: REFUSED.scheme });

  const outside: string[] = [];
  const notices: string[] = [];
  configureLinks({ openExternal: async (u) => void outside.push(u), notify: (m) => void notices.push(m) });
  assert.equal((await handleLink(helm('helm://pages/abc'), { chatId: 'c1' })).ok, false, 'no page route yet');
  const seen: string[] = [];
  const offs = [
    registerLinkRoute('page', (req, ctx) => (seen.push(`page ${req.pageId} ${ctx.chatId}`), req.pageId === 'abc' ? true : 'That page is no longer pinned.')),
    registerLinkRoute('panel', (req) => (seen.push(`panel ${req.view}`), true)),
    registerLinkRoute('settings', (req) => (seen.push(`settings ${req.pane}`), true)),
    registerLinkRoute('path', (req, ctx) => (seen.push(`path ${req.path}:${req.line} ${ctx.chatId}/${ctx.resolveIn ?? ''}`), true)),
  ];
  try {
    assert.deepEqual(await handleLink(helm('helm://pages/abc'), { chatId: 'c1' }), { ok: true, action: 'page' });
    assert.deepEqual(await handleLink(helm('helm://pages/gone'), { chatId: 'c1' }), { ok: false, reason: 'That page is no longer pinned.' });
    assert.deepEqual(await handleLink(helm('helm://panel/changes'), { chatId: 'c1' }), { ok: true, action: 'panel' });
    assert.deepEqual(await handleLink(helm('helm://settings/hub'), { chatId: 'c1' }), { ok: true, action: 'settings' });
    assert.deepEqual(await handleLink(helm('helm://files/src%2Fa.ts:7'), { chatId: 'c2' }), { ok: true, action: 'path' });
    // A link written by an earlier session of a roll-over resolves there but belongs to the shown chat.
    assert.deepEqual(await handleLink(helm('helm://files/src%2Fa.ts:9'), { chatId: 'c2', resolveIn: 's9' }), { ok: true, action: 'path' });
    assert.equal((await handleLink(helm('helm://files/%5C%5Chost%5Cx'), { chatId: 'c2' })).ok, false);
  } finally {
    offs.forEach((off) => off());
  }
  assert.deepEqual(seen, ['page abc c1', 'page gone c1', 'panel changes', 'settings hub', 'path src/a.ts:7 c2/', 'path src/a.ts:9 c2/s9']);
  assert.deepEqual(outside, [], 'no Helm link ever leaves the app');
});

test('anything that is not a known target is refused', () => {
  for (const t of [null, undefined, 1, 'x', {}, { kind: 'script', href: 'x' }, { kind: 'url' }]) {
    assert.equal(gateTarget(t).action, 'refuse', JSON.stringify(t));
  }
});

test('handleLink acts only after the gate, and a refusal opens nothing and shows a notice', async () => {
  const opened: string[] = [];
  const notices: string[] = [];
  const files: string[] = [];
  configureLinks({
    openExternal: async (u) => void opened.push(u),
    notify: (m) => void notices.push(m),
  });
  const off = registerLinkRoute('file', (req) => {
    files.push(req.path);
    return true;
  });
  try {
    assert.deepEqual(await handleLink(url('C:javascript:alert(1)'), { chatId: 'c1' }), {
      ok: false, reason: REFUSED.driveRelative,
    });
    assert.deepEqual(await handleLink(url(r`\\host\share\x.txt`), { chatId: 'c1' }), { ok: false, reason: REFUSED.share });
    assert.deepEqual(opened, []);
    assert.deepEqual(files, []);
    assert.deepEqual(notices, [REFUSED.driveRelative, REFUSED.share]);

    assert.deepEqual(await handleLink(url('https://example.com'), { chatId: 'c1' }), { ok: true, action: 'external' });
    assert.deepEqual(opened, ['https://example.com/']);
    assert.deepEqual(await handleLink(url('C:/a.ts:3'), { chatId: 'c1' }), { ok: true, action: 'file' });
    assert.deepEqual(files, ['C:/a.ts']);
  } finally {
    off();
  }
  // Without a registered route the link is refused with a notice, not dropped silently.
  const out = await handleLink(url('C:/a.ts'), { chatId: 'c1' });
  assert.equal(out.ok, false);
});

test('a failing host call becomes a refusal notice rather than an unhandled rejection', async () => {
  const notices: string[] = [];
  configureLinks({
    openExternal: async () => {
      throw new Error('refused by host');
    },
    notify: (m) => void notices.push(m),
  });
  assert.deepEqual(await handleLink(url('https://example.com'), { chatId: null }), { ok: false, reason: 'refused by host' });
  assert.deepEqual(notices, ['refused by host']);
});

test('written paths: drives open directly, everything else is resolved by the host', () => {
  const p = (href: string) => gateTarget({ kind: 'path', href });
  assert.deepEqual(p('C:/src/a.ts:10-20'), { action: 'file', path: 'C:/src/a.ts', line: 10, endLine: 20 });
  assert.deepEqual(p(r`C:\src\a.ts`), { action: 'file', path: r`C:\src\a.ts` });
  assert.deepEqual(p('~/notes/a.md'), { action: 'path', path: '~/notes/a.md' });
  assert.deepEqual(p('src/a.ts#L3-L9'), { action: 'path', path: 'src/a.ts', line: 3, endLine: 9 });
  assert.deepEqual(p('C:x'), { action: 'refuse', reason: REFUSED.driveRelative });
  for (const bad of [r`\\host\share\a.ts`, '//host/share/a.ts:3', r`\\?\C:\a`, '%5C%5Chost%5Cx']) {
    assert.deepEqual(p(bad), { action: 'refuse', reason: REFUSED.share }, bad);
  }
  // The folders named in the same message ride a written path; shares, device paths,
  // drive-relative forms and control characters among them are dropped. An absolute path opens
  // directly and never carries folders.
  const withFolders = (href: string, folders: unknown) => gateTarget({ kind: 'path', href, folders });
  assert.deepEqual(withFolders('income.ts', [r`C:\reports\2026`, r`\\host\share`, 'C:x', 'D:/x', 'C:\\a\u0007b']), {
    action: 'path',
    path: 'income.ts',
    folders: [r`C:\reports\2026`, 'D:/x'],
  });
  assert.deepEqual(withFolders('income.ts', []), { action: 'path', path: 'income.ts' });
  assert.deepEqual(withFolders('income.ts', 'D:/x'), { action: 'path', path: 'income.ts' });
  assert.deepEqual(gateTarget({ kind: 'path', href: 'C:/src/a.ts', folders: ['D:/x'] }), { action: 'file', path: 'C:/src/a.ts' });
  assert.equal(p('').action, 'refuse');
});

test('a written path the host cannot find opens Go to file on its name, with no notice; other failures are notices', async () => {
  const notices: string[] = [];
  configureLinks({ notify: (m) => void notices.push(m) });
  const asked: string[] = [];
  let answer: boolean | string | { notFound: true; message: string } | { choose: string[] } = { notFound: true, message: 'Not found: src/income' };
  const off = registerLinkRoute('path', () => answer);
  const click = () => handleLink({ kind: 'path', href: 'src/old/income.ts:12' }, { chatId: null });
  // Nothing listening yet: the host's words are shown instead.
  assert.deepEqual(await click(), { ok: false, reason: 'Not found: src/income' });
  assert.deepEqual(notices, ['Not found: src/income']);
  notices.length = 0;
  const requests: unknown[] = [];
  const unlisten = onQuickOpenRequest((q, r) => void (asked.push(q), requests.push(r)));
  assert.deepEqual(await click(), { ok: false, reason: 'Not found: src/income' });
  assert.deepEqual([asked, notices], [['income.ts'], []]);
  answer = 'That folder is not readable.';
  assert.deepEqual(await click(), { ok: false, reason: 'That folder is not readable.' });
  assert.deepEqual([asked.length, notices], [1, ['That folder is not readable.']]);
  answer = { choose: ['C:/a/income.ts', 'C:/b/income.ts'] };
  assert.deepEqual(await click(), { ok: true, action: 'path' });
  assert.deepEqual(requests, [
    { note: 'Not found: src/income' },
    { matches: ['C:/a/income.ts', 'C:/b/income.ts'], line: 12, endLine: undefined, column: undefined },
  ]);
  unlisten();
  off();
});

test('a web route may open an address in the app; a route that declines, an unmatched address and skipWebRoutes go to the browser', async () => {
  const outside: string[] = [];
  configureLinks({ openExternal: (u) => void outside.push(u) as unknown as Promise<unknown>, notify: () => undefined });
  const seen: string[] = [];
  let accept = true;
  const off = registerWebRoute(
    (u) => (u.startsWith('https://example.com/app/') ? u.slice('https://example.com/app/'.length) : null),
    (rest) => (seen.push(rest), accept),
  );
  const click = (href: string, skip = false) => handleLink(url(href), { chatId: null }, skip ? { skipWebRoutes: true } : {});
  assert.deepEqual(await click('https://example.com/app/one'), { ok: true, action: 'external' });
  assert.deepEqual([seen, outside], [['one'], []], 'opened in the app, not outside');
  accept = false;
  await click('https://example.com/app/two');
  await click('https://example.com/other');
  await click('https://example.com/app/three', true);
  assert.deepEqual(seen, ['one', 'two'], 'a declined route, an unmatched address and a skipped route never reach the route again');
  assert.deepEqual(outside, ['https://example.com/app/two', 'https://example.com/other', 'https://example.com/app/three']);
  off();
  await click('https://example.com/app/four');
  assert.equal(seen.length, 2);
});

test('a click on a link inside the panel is cancelled and read back, and anything else is left alone', () => {
  const anchorFor = (attrs: Record<string, string>) => ({ getAttribute: (n: string) => attrs[n] ?? null });
  const click = (anchor: ReturnType<typeof anchorFor> | null, inside = true) => {
    let prevented = false;
    const event = {
      target: { closest: (sel: string) => (sel === 'a[data-md-kind]' ? anchor : null) },
      currentTarget: { contains: () => inside },
      preventDefault: () => void (prevented = true),
    };
    return { target: linkFromClick(event), prevented };
  };
  const hit = click(anchorFor({ 'data-md-kind': 'url', 'data-md-href': 'https://example.com/a' }));
  assert.deepEqual(hit, { target: { kind: 'url', href: 'https://example.com/a' }, prevented: true });
  assert.deepEqual(gateTarget(hit.target!), { action: 'external', url: 'https://example.com/a' });
  assert.deepEqual(click(null), { target: null, prevented: false }, 'not on a link');
  assert.deepEqual(click(anchorFor({ 'data-md-kind': 'url' }), false), { target: null, prevented: false }, 'a link outside this panel');
});
