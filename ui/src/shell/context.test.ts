import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ApiError, createApi } from '../api/client.ts';
import { EventBus } from '../api/events.ts';
import { chatOps } from '../api/ops.ts';
import { ChatStore } from '../state/store.ts';
import { panelStore } from '../panel/registry.ts';
import { parseSelection, ShellController } from './context.ts';
import { keys } from '../ui/keys.ts';
import { resolveTheme, parseAppearance } from './theme.ts';
import { registerSettingsPane, settingsPanes } from '../settings/registry.ts';

/** `moved` names chats that are gone (null) or go on in a newer session. */
function harness(stored: Record<string, unknown> = {}, moved: Record<string, string | null> = {}) {
  const calls: { op: string; args: unknown }[] = [];
  const api = createApi(async (_cmd, payload) => {
    const op = String(payload.op);
    calls.push({ op, args: payload.args });
    if (op === 'preference_get') return stored[(payload.args as { key: string }).key] ?? null;
    const chatId = (payload.args as { chatId?: string } | undefined)?.chatId;
    if (op === 'chat_get') {
      if (moved[chatId!] === null) throw new ApiError('not_found', 'gone');
      if (chatId === 'unread') throw new ApiError('internal', 'busy');
      return { chat: { stackId: moved[chatId!] ? 's' : null } };
    }
    if (op === 'chat_stack') return { latestId: moved[chatId!] };
    return null;
  });
  const shell = new ShellController(api, new EventBus(), new ChatStore(), chatOps(api));
  return { shell, calls };
}

test('a stored selection is restored at launch; junk reads as nothing selected', async () => {
  const { shell } = harness({ selection: { chatId: 'c1', projectId: 'p1' } });
  await shell.restore();
  assert.deepEqual(shell.selection, { chatId: 'c1', projectId: 'p1' });
  assert.deepEqual(parseSelection({ chatId: 5 }), { chatId: null, projectId: null });
  assert.deepEqual(parseSelection('x'), { chatId: null, projectId: null });
});

test('a selection made before the restore answers is not overwritten', async () => {
  const { shell } = harness({ selection: { chatId: 'old', projectId: null } });
  shell.select('new');
  await shell.restore();
  assert.equal(shell.selection.chatId, 'new');
});

test('select persists the selection through the generic preference op', async () => {
  const { shell, calls } = harness();
  shell.select('c2', { projectId: 'p9' });
  await shell.flush();
  const w = calls.find((c) => c.op === 'preference');
  assert.deepEqual(w?.args, { key: 'selection', value: { chatId: 'c2', projectId: 'p9' } });
});

test('select notifies subscribers and carries a one-shot message focus', () => {
  const { shell } = harness();
  let n = 0;
  shell.subscribe(() => n++);
  shell.select('c3', { messageId: 'm1' });
  assert.equal(n, 1);
  assert.deepEqual(shell.takeFocus('c3'), { chatId: 'c3', messageId: 'm1' });
  assert.equal(shell.takeFocus('c3'), null, 'taken once');
  shell.select('c3');
  assert.equal(n, 1, 're-selecting the same chat with no focus is not a change');
});

test('back and forward walk the chats and messages opened, returning to where the reader was', async () => {
  const { shell } = harness({ selection: { chatId: 'a', projectId: null } }, { gone: null, old: 'new' });
  await shell.restore();
  assert.deepEqual([shell.canStep(-1), shell.canStep(1)], [false, false], 'the chat restored at launch is the first step');
  const at = (): [string | null, string | null | undefined] => {
    const { chatId } = shell.selection;
    return [chatId, chatId ? shell.takeFocus(chatId)?.messageId : undefined];
  };
  shell.readingAt = () => '7';
  shell.select('b');
  shell.readingAt = () => null;
  shell.chooseChat('b', { messageId: '3' }); // a jump within the open chat is a step of its own
  shell.takeFocus('b');
  shell.select('gone');
  shell.select('old');
  shell.select(null); // the new-chat page
  await shell.step(-1);
  assert.deepEqual(at(), ['new', undefined], 'back from the new-chat page is the chat before it, in its newest session');
  // Two quick presses: one passes over the chat that is gone, the next goes on from there.
  void shell.step(-1);
  await shell.step(-1);
  assert.deepEqual(at(), ['a', '7'], 'the message the reader had left it at');
  assert.equal(shell.canStep(-1), false);
  await shell.step(1);
  assert.deepEqual(at(), ['b', undefined]);
  // A roll over the window follows adds no step; opening something forgets what lay ahead.
  shell.select('c');
  shell.continued('c', 'c2');
  shell.select('c2');
  assert.equal(shell.canStep(1), false);
  await shell.step(-1);
  assert.deepEqual(at(), ['b', undefined]);
  await shell.step(1);
  assert.deepEqual(at(), ['c2', undefined]);
  // A chat that cannot be read just now is no chat that is gone: its step stays, and opens.
  shell.select('unread', { messageId: '5' });
  // Left again before it was on screen, it keeps the message it was opened at.
  shell.select('d');
  await shell.step(-1);
  assert.deepEqual(at(), ['unread', '5']);
});

test('a chat picked by hand brings back a panel that fills the window; other selections do not', () => {
  const { shell } = harness();
  panelStore.model.setMaximized(true);
  shell.select('c4');
  assert.equal(panelStore.model.maximized, true, 'a selection the app makes leaves the panel alone');
  shell.chooseChat('c4');
  assert.equal(panelStore.model.maximized, false, 'the chat already selected counts too');
  panelStore.model.setMaximized(true);
  shell.chooseChat('c5', { messageId: 'm1' });
  assert.equal(shell.selection.chatId, 'c5');
  assert.deepEqual(shell.takeFocus('c5'), { chatId: 'c5', messageId: 'm1' });
  assert.equal(panelStore.model.maximized, false);
});

test('registerCommand lands in the key registry and unregisters', () => {
  const { shell } = harness();
  let ran = 0;
  const off = shell.registerCommand('t.cmd', { title: 'T', keys: 'mod+shift+y', run: () => ran++ });
  assert.equal(keys.chordFor('t.cmd'), 'Ctrl+Shift+Y');
  assert.equal(keys.dispatch({ key: 'Y', code: 'KeyY', ctrlKey: true, metaKey: false, altKey: false, shiftKey: true }), true);
  assert.equal(ran, 1);
  off();
  assert.equal(keys.dispatch({ key: 'Y', code: 'KeyY', ctrlKey: true, metaKey: false, altKey: false, shiftKey: true }), false);
});

test('flush before restore does not overwrite the stored selection', async () => {
  const { shell, calls } = harness({ selection: { chatId: 'kept', projectId: null } });
  await shell.flush();
  assert.equal(calls.some((c) => c.op === 'preference'), false);
  await shell.restore();
  await shell.flush();
  assert.deepEqual(calls.find((c) => c.op === 'preference')?.args, { key: 'selection', value: { chatId: 'kept', projectId: null } });
});

test('dialogs: one open at a time; closing a different id does nothing', () => {
  const { shell } = harness();
  shell.openDialog('settings');
  shell.closeDialog('search');
  assert.equal(shell.openDialogId, 'settings');
  shell.openDialog('search');
  assert.equal(shell.openDialogId, 'search');
  shell.closeDialog();
  assert.equal(shell.openDialogId, null);
});

test('theme: system follows the OS, explicit modes win, junk is system', () => {
  assert.equal(resolveTheme('system', true), 'dark');
  assert.equal(resolveTheme('system', false), 'light');
  assert.equal(resolveTheme('light', true), 'light');
  assert.equal(resolveTheme(parseAppearance('purple'), true), 'dark');
});

test('settings panes sort by order then title, replace by id', () => {
  const offB = registerSettingsPane({ id: 'b', title: 'Beta', order: 2, render: () => null });
  const offA = registerSettingsPane({ id: 'a', title: 'Alpha', order: 2, render: () => null });
  const offS = registerSettingsPane({ id: 's', title: 'Shell', order: 1, render: () => null });
  assert.deepEqual(settingsPanes().map((p) => p.id), ['s', 'a', 'b']);
  registerSettingsPane({ id: 'b', title: 'Beta', order: 0, render: () => null });
  assert.deepEqual(settingsPanes().map((p) => p.id), ['b', 's', 'a']);
  offB(); // a stale unregister does not remove the replacement
  assert.equal(settingsPanes().length, 3);
  offA();
  offS();
});

test('the global hotkey is checked against the one key map', async () => {
  const { hotkeyProblem } = await import('../settings/shell/hotkey.ts');
  const list = [
    { id: 'settings.toggle', title: 'Settings', chord: 'Ctrl+,' },
    { id: 'app.globalHotkey', title: 'Show Helm', chord: 'Ctrl+Alt+H' },
  ];
  assert.equal(hotkeyProblem('ctrl+alt+h', list), null, 'its own current chord is fine');
  assert.match(hotkeyProblem('Ctrl+,', list) ?? '', /already used by "Settings"/);
  assert.match(hotkeyProblem('Alt+F4', list) ?? '', /belongs to Windows/);
  assert.match(hotkeyProblem('Win+H', list) ?? '', /belongs to Windows/);
  assert.match(hotkeyProblem('H', list) ?? '', /needs Ctrl/);
  assert.equal(hotkeyProblem('F9', list), null);
  assert.match(hotkeyProblem('Hyper+H', list) ?? '', /not a shortcut/);
});
