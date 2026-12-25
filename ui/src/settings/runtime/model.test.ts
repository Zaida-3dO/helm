import assert from 'node:assert/strict';
import { test } from 'node:test';
import { claudeUpdateRow, DEFAULT_MODEL, looksLikeToken, modelOptions, newChatMode, outsideLine, repoSummary, replyLength, sourceLabel, statusLine, tokenRow, turnOptions, type ClaudeUpdateStatus } from './model.ts';

test('a found component shows its version and where it came from; a missing one shows why', () => {
  assert.deepEqual(statusLine({ path: 'C:/node/node.exe', source: 'PATH', version: 'v24.14.0', problem: null }), {
    ready: true,
    text: 'v24.14.0, found on PATH',
  });
  assert.deepEqual(statusLine({ path: null, source: null, version: null, problem: 'Node.js was not found.' }), {
    ready: false,
    text: 'Node.js was not found.',
  });
  const quiet = statusLine({ path: 'C:/c/claude.exe', source: 'local-bin', version: null, problem: 'did not answer --version.' });
  assert.equal(quiet.ready, false);
  assert.equal(quiet.text, 'version unknown, in ~/.local/bin: did not answer --version.');
  assert.equal(sourceLabel('something-new'), 'something-new');
  const repo = (paths: string[]) => ({ repoId: 'r', worktreesAllowed: true, locations: paths.map((path, i) => ({ id: String(i), path })) });
  assert.equal(repoSummary(repo([])), 'No checkout listed');
  assert.equal(repoSummary(repo(['C:/a'])), 'C:/a');
  assert.equal(repoSummary(repo(['C:/a', 'C:/b', 'C:/c'])), 'C:/a and 2 more');
  const outside = (...paths: string[]) => outsideLine({ ...repo(['C:/a']), worktreesOutside: { root: 'C:\\w', paths } });
  assert.deepEqual([outsideLine(repo(['C:/a'])), outside('C:\\x'), outside('C:\\x', 'C:\\y')], ['', '1 worktree outside C:\\w', '2 worktrees outside C:\\w']);
});

test("the model picker starts with Claude Code's default and keeps a stored model it no longer lists", () => {
  const opts = modelOptions(
    [
      { id: 'default', name: 'Default' },
      { id: 'opus', name: 'Opus 5.5', description: 'Most capable', bestFor: 'Best for hard problems and long, careful work' },
      { id: 'opus', name: 'Opus again' },
      { id: 'haiku', name: 'Haiku 4.5', description: 'Fastest' },
    ],
    'retired-model',
  );
  assert.deepEqual(
    opts.map((o) => o.value),
    [DEFAULT_MODEL, 'opus', 'haiku', 'retired-model'],
  );
  assert.equal(opts[1]?.subtitle, 'Best for hard problems and long, careful work', 'the best-for line wins over the description');
  assert.equal(opts[2]?.subtitle, 'Fastest');
});

test('the reply length row shows a saved level, else Short', () => {
  for (const [saved, want] of [['low', 'low'], ['medium', 'medium'], ['high', 'high'], ['loud', 'low'], [null, 'low'], [undefined, 'low']] as const) {
    assert.equal(replyLength(saved), want, String(saved));
  }
});

test('the sub-agent tool-call picker lists the choices in order and keeps an unlisted stored value', () => {
  assert.deepEqual(turnOptions(null).map((o) => o.value), ['40', '60', '100', '150', '250', '500']);
  assert.deepEqual(turnOptions(120).map((o) => o.value), ['40', '60', '100', '120', '150', '250', '500']);
});

test('the new-chat permission mode shows the stored pick, else the launch mode', () => {
  for (const [skipPermissions, permissionMode, want] of [
    [true, undefined, 'bypassPermissions'],
    [true, null, 'bypassPermissions'],
    [false, null, 'default'],
    [true, 'default', 'default'],
    [true, 'acceptEdits', 'acceptEdits'],
    [true, 'bypassPermissions', 'bypassPermissions'],
    [false, 'bypassPermissions', 'default'],
    [true, 'plan', 'bypassPermissions'],
  ] as const) assert.equal(newChatMode({ skipPermissions, permissionMode }), want, `${skipPermissions} ${permissionMode}`);
});

test('the sign-in row shows no token, a saved token, one near its year, and one past it; pasted text is checked', () => {
  const day = 86_400_000;
  const saved = Date.UTC(2026, 10, 21, 12);
  assert.equal(tokenRow(null, saved).state, 'checking');
  const none = tokenRow({ saved: false }, saved);
  assert.equal(none.state, 'none');
  assert.equal(none.title, "Chats use this PC's Claude sign-in");

  const ok = tokenRow({ saved: true, savedAt: saved }, saved + 30 * day);
  assert.equal(ok.state, 'saved');
  assert.equal(ok.title, 'Chats sign in with a saved Claude token (saved 21 Nov 2026)');
  // 14 days before the year is up it starts to warn; at the year it says it has run out.
  assert.equal(tokenRow({ saved: true, savedAt: saved }, saved + 350 * day).state, 'saved');
  const soon = tokenRow({ saved: true, savedAt: saved }, saved + 351 * day);
  assert.equal(soon.state, 'expiring');
  assert.match(soon.note, /runs out in 14 days/);
  assert.match(tokenRow({ saved: true, savedAt: saved }, saved + 364 * day).note, /in 1 day\./);
  assert.equal(tokenRow({ saved: true, savedAt: saved }, saved + 365 * day).state, 'expired');

  const good = 'sk-ant-oat01-AbC123_def-GHI456jklMNO789';
  assert.equal(looksLikeToken(`  ${good}\n`), true);
  for (const bad of ['', 'sk-ant-short', 'sk-ant-api03-AbC123_def-GHI456jklMNO789', `${good} extra`, 'hello world']) {
    assert.equal(looksLikeToken(bad), false, bad);
  }
});

test('the update row says what is happening, how the last check went, and when Claude Code may be old', () => {
  const day = 86_400_000;
  const now = Date.UTC(2026, 11, 24, 12);
  const base: ClaudeUpdateStatus = { enabled: true, unavailable: null, doing: 'idle', waitingFor: 0, checkedAt: now - day, okAt: now - day, outcome: 'current', from: '2.1.9', to: '2.1.9', message: null };
  for (const [change, state, line, extra, button] of [
    [{}, 'ok', /^2\.1\.9 is the newest version\. Checked 23 Dec/, /^$/, 'Update now'],
    [{ outcome: 'updated', to: '2.1.10' }, 'ok', /^Updated from 2\.1\.9 to 2\.1\.10 on 23 Dec/, /^$/, 'Update now'],
    [{ outcome: 'updated', from: null }, 'ok', /^Updated to 2\.1\.9 on/, /^$/, 'Update now'],
    [{ outcome: 'failed', message: 'No network.' }, 'failed', /failed: No network\.$/, /^$/, 'Update now'],
    [{ outcome: null, checkedAt: null, okAt: null }, 'never', /^Not checked yet/, /^$/, 'Update now'],
    [{ doing: 'waiting', waitingFor: 1 }, 'waiting', /^Waits for 1 working chat, /, /^$/, 'Cancel'],
    [{ doing: 'waiting', waitingFor: 3 }, 'waiting', /^Waits for 3 working chats, /, /^$/, 'Cancel'],
    [{ doing: 'waiting' }, 'waiting', /^Waits for a start of Claude Code/, /^$/, 'Cancel'],
    [{ doing: 'updating' }, 'updating', /^Updating now/, /^$/, 'Updating…'],
    [{ okAt: now - 7 * day + 1 }, 'ok', /./, /^$/, 'Update now'],
    [{ okAt: now - 7 * day }, 'ok', /^2\.1\.9 was the newest version on 23 Dec\.$/, /7 days ago/, 'Update now'],
    [{ enabled: false, okAt: now - 9 * day }, 'ok', /was the newest version on/, /^Off: /, 'Update now'],
    [{ unavailable: 'It is elsewhere.', enabled: false }, 'unavailable', /^It is elsewhere\.$/, /^$/, 'Update now'],
  ] as [Partial<ClaudeUpdateStatus>, string, RegExp, RegExp, string][]) {
    const row = claudeUpdateRow({ ...base, ...change }, now);
    const what = JSON.stringify(change);
    assert.equal(row.state, state, what);
    assert.match(row.line, line, what);
    assert.match(row.extra, extra, what);
    assert.equal(row.button, button, what);
  }
  assert.equal(claudeUpdateRow(null, now).state, 'checking');
});
