import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import { canSitUnder, dropAction, passedThreshold } from './drag.ts';
import { chatMenuItems, nestTargets, projectMenuItems, projectNestTargets, type ChatMenuActions, type ProjectMenuActions } from './menus.ts';
import { UNDO_LIMIT, UndoStack } from './undo.ts';

const noop = () => undefined;
const chatActs: ChatMenuActions = { fork: noop, rename: noop, compact: noop, rollOver: noop, cost: noop, exportMarkdown: noop, moveTo: noop, nestUnder: noop, topLevel: noop, toggleChildren: noop, markUnread: noop, pin: noop, mute: noop, archive: noop, restore: noop, remove: noop };
const projActs: ProjectMenuActions = { newChat: noop, pin: noop, rename: noop, changeIcon: noop, editDescription: noop, editStartup: noop, setDevice: noop, cost: noop, nestUnder: noop, topLevel: noop, archive: noop, restore: noop, close: noop, colour: noop, customColour: noop };

function row(chatId: string, over: Partial<SidebarRow> = {}): SidebarRow {
  return { chatId, title: chatId, groupProjectId: 'g', folderProjectId: 'g', folderPath: 'C:/w', depth: 0, parentChatId: null, hasChildren: false, status: 'idle', attention: null, pinned: false, unread: false, muted: false, stalled: false, local: false, localAhead: null, hasDraft: false, lastActivityAt: 1, archived: false, position: null, createdAt: 1, updatedAt: 1, revision: 1, ...over };
}

function project(id: string, over: Partial<ProjectNode> = {}): ProjectNode {
  return { id, kind: 'folder', name: id, path: null, parentId: null, parentSource: null, icon: null, description: null, defaultDevice: null, startupInstructions: null, startupFiles: [], startupServers: [], colour: null, pinned: false, collapsed: false, position: null, archived: false, closed: false, board: null, primaryFolderProjectId: null, chatCount: 0, createdAt: 1, revision: 0, ...over };
}

test('drag starts only after 4 px', () => {
  assert.equal(passedThreshold(3, 0), false);
  assert.equal(passedThreshold(2, 3), false);
  assert.equal(passedThreshold(4, 0), true);
});

test('drop decisions: onto a group, before a chat at its level, under a chat; levels a chat may not take are not offered', () => {
  const src = { kind: 'chat' as const, chatId: 'a', groupId: 'g', pinned: false };
  assert.deepEqual(dropAction(src, { kind: 'header', projectId: 'h', parentId: null, pinned: false, lowerHalf: false }), { kind: 'chat-to-group', chatId: 'a', groupId: 'h' });
  assert.equal(dropAction(src, { kind: 'header', projectId: 'g', parentId: null, pinned: false, lowerHalf: false }), null, 'its own group changes nothing');
  assert.deepEqual(dropAction(src, { kind: 'chat', chatId: 'b', groupId: 'g', pinned: false, lowerHalf: false }), { kind: 'chat-before', chatId: 'a', beforeChatId: 'b', groupId: 'g', moveGroup: false, parentChatId: null, pinned: false });
  assert.deepEqual(dropAction(src, { kind: 'chat', chatId: 'b', groupId: 'g', pinned: false, lowerHalf: true }), { kind: 'chat-nest', chatId: 'a', parentChatId: 'b', groupId: 'g', moveGroup: false });
  // Before a nested child or a pinned row: the chat takes that row's parent and pin state.
  assert.deepEqual(dropAction(src, { kind: 'chat', chatId: 'k', groupId: 'g', pinned: false, lowerHalf: false, parentChatId: 'b', levelOk: true }), { kind: 'chat-before', chatId: 'a', beforeChatId: 'k', groupId: 'g', moveGroup: false, parentChatId: 'b', pinned: false });
  assert.deepEqual(dropAction(src, { kind: 'chat', chatId: 'b', groupId: 'h', pinned: true, lowerHalf: false, parentChatId: null }), { kind: 'chat-before', chatId: 'a', beforeChatId: 'b', groupId: 'h', moveGroup: true, parentChatId: null, pinned: true });
  assert.equal(dropAction(src, { kind: 'chat', chatId: 'k', groupId: 'g', pinned: false, lowerHalf: false, parentChatId: 'b', levelOk: false }), null, 'a level it may not take');
  assert.equal(dropAction(src, { kind: 'chat', chatId: 'b', groupId: 'g', pinned: false, lowerHalf: true, nestOk: false }), null, 'no nesting where it does not fit');
  assert.equal(dropAction(src, { kind: 'chat', chatId: 'a', groupId: 'g', pinned: false, lowerHalf: true }), null, 'not onto itself');
  // A chat is never moved onto a folder project: not onto its header, nor beside or under a chat in it.
  assert.equal(dropAction(src, { kind: 'header', projectId: 'f', parentId: null, pinned: false, lowerHalf: false, board: false }), null, 'not onto a folder');
  assert.equal(dropAction(src, { kind: 'chat', chatId: 'b', groupId: 'f', pinned: false, lowerHalf: true, board: false }), null, 'not under a chat in a folder');
  assert.ok(dropAction(src, { kind: 'chat', chatId: 'b', groupId: 'g', pinned: false, lowerHalf: true, board: false }), 'within its own group it still moves');
  const p = { kind: 'project' as const, projectId: 'p', parentId: null, pinned: false };
  assert.deepEqual(dropAction(p, { kind: 'header', projectId: 'q', parentId: null, pinned: false, lowerHalf: false }), { kind: 'project-before', projectId: 'p', beforeProjectId: 'q' });
  assert.deepEqual(dropAction(p, { kind: 'header', projectId: 'q', parentId: 'x', pinned: false, lowerHalf: true }), { kind: 'project-nest', projectId: 'p', parentId: 'q' });
  assert.equal(dropAction(p, { kind: 'header', projectId: 'q', parentId: 'x', pinned: false, lowerHalf: false }), null, 'reorder only among siblings');
  assert.equal(dropAction(p, { kind: 'chat', chatId: 'c', groupId: 'g', pinned: false, lowerHalf: false }), null);
});

test('a chat may sit under a parent unless that is itself, its own started chat, or past five levels', () => {
  // a > b > c > f > g is five levels; d > e is two.
  const rows = [row('a'), row('b', { parentChatId: 'a' }), row('c', { parentChatId: 'b' }), row('d'), row('e', { parentChatId: 'd' }), row('f', { parentChatId: 'c' }), row('g', { parentChatId: 'f' })];
  const table: [string, string | null, boolean][] = [
    ['d', null, true],
    ['c', null, true],
    ['d', 'a', true],
    ['d', 'b', true], // d carries e: levels three and four
    ['d', 'c', true], // levels four and five
    ['d', 'f', false], // e would be a sixth
    ['e', 'f', true], // alone, e is the fifth
    ['e', 'g', false], // g is already the fifth
    ['a', 'c', false], // under its own started chat
    ['a', 'a', false],
    ['a', 'd', false], // a carries four levels: it can only stay at the top
    ['e', 'b', true],
    ['c', 'a', true],
  ];
  for (const [chat, parent, ok] of table) assert.equal(canSitUnder(rows, chat, parent), ok, `${chat} under ${parent}`);
});

test('the undo stack holds 50, undoes newest first, and a new action clears redo', async () => {
  const s = new UndoStack();
  const log: string[] = [];
  for (let i = 0; i < UNDO_LIMIT + 5; i++) {
    s.push({ label: String(i), undo: async () => void log.push(`u${i}`), redo: async () => void log.push(`r${i}`) });
  }
  assert.equal(s.size, UNDO_LIMIT);
  await s.undo();
  await s.undo();
  assert.deepEqual(log, ['u54', 'u53']);
  await s.redo();
  assert.deepEqual(log.at(-1), 'r53');
  s.push({ label: 'x', undo: async () => undefined, redo: async () => undefined });
  assert.equal(s.canRedo(), false);
  for (let i = 0; i < UNDO_LIMIT; i++) await s.undo();
  assert.equal(await s.undo(), null);
});

test('nest targets exclude itself, its descendants, its parent, other groups and over-depth', () => {
  const rows = [
    row('a'),
    row('b', { parentChatId: 'a' }),
    row('c', { parentChatId: 'b' }),
    row('d'),
    row('g', { parentChatId: 'c' }),
    row('h', { parentChatId: 'g' }),
    row('e', { groupProjectId: 'other' }),
    row('f', { archived: true }),
  ];
  const byId = new Map(rows.map((r) => [r.chatId, r]));
  const depthOf = (id: string) => {
    let d = 0;
    let cur = byId.get(id)?.parentChatId;
    while (cur) {
      d++;
      cur = byId.get(cur)?.parentChatId;
    }
    return d;
  };
  const heightOf = (id: string): number => {
    const kids = rows.filter((r) => r.parentChatId === id);
    return kids.length ? 1 + Math.max(...kids.map((k) => heightOf(k.chatId))) : 0;
  };
  const input = (r: SidebarRow) => ({ row: r, projects: [project('g')], siblings: rows, heightOf, depthOf, expanded: false, view: 'projects' as const });
  assert.deepEqual(nestTargets(input(byId.get('d')!)).map((r) => r.chatId), ['a', 'b', 'c', 'g'], 'h is at the fifth level: nothing may go under it');
  assert.deepEqual(nestTargets(input(byId.get('a')!)).map((r) => r.chatId), [], 'a has four levels below it: it can only stay top level');
  assert.deepEqual(nestTargets(input(byId.get('c')!)).map((r) => r.chatId), ['a', 'd'], 'not its own parent b');
});

test('the chat menu follows state: archive or restore and delete, stop first while busy', () => {
  const ids = (r: SidebarRow) => chatMenuItems({ row: r, projects: [project('g')], siblings: [r], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, chatActs).map((i) => i.id);
  assert.ok(ids(row('a')).includes('archive'));
  // Move to profile: only with two profiles to choose between and an action to run; the current one is ticked and cannot be picked.
  const withProfiles = (profiles: { id: string; name: string; current: boolean }[] | undefined, moved: string[] = []) =>
    chatMenuItems({ row: row('a'), projects: [project('g')], siblings: [row('a')], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects', profiles }, { ...chatActs, moveToProfile: (id) => void moved.push(id) }).find((i) => i.id === 'profile');
  assert.equal(withProfiles(undefined), undefined);
  assert.equal(withProfiles([{ id: 'p1', name: 'One', current: true }]), undefined);
  const moved: string[] = [];
  const pm = withProfiles([{ id: 'p1', name: 'One', current: true }, { id: 'p2', name: 'Two', current: false }], moved);
  assert.deepEqual(pm?.submenu?.map((i) => [i.id, i.checked, i.disabled]), [['profile:p1', true, true], ['profile:p2', false, false]]);
  pm?.submenu?.[1]?.onSelect?.();
  assert.deepEqual(moved, ['p2']);
  // Share with: ticked where the chat is shared, a pick toggles that profile, and the entry sits after Move to profile.
  const shared: string[] = [];
  const share = chatMenuItems(
    { row: row('a'), projects: [project('g')], siblings: [row('a')], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects', profiles: [{ id: 'p1', name: 'One', current: true }, { id: 'p2', name: 'Two', current: false }], shares: [{ id: 'p2', name: 'Two', shared: true }] },
    { ...chatActs, moveToProfile: noop, shareWith: (id) => void shared.push(id) },
  );
  assert.deepEqual(share.find((i) => i.id === 'share')?.submenu?.map((i) => [i.id, i.checked]), [['share:p2', true]]);
  share.find((i) => i.id === 'share')?.submenu?.[0]?.onSelect?.();
  assert.deepEqual(shared, ['p2']);
  // The menu reads as four groups, in order; the entries sit under the group they belong to.
  const order = share.map((i) => i.id);
  assert.deepEqual(
    order.filter((id) => id.startsWith('g-')),
    ['g-open', 'g-organise', 'g-share', 'g-archive'],
  );
  assert.ok(order.indexOf('profile') > order.indexOf('g-organise') && order.indexOf('profile') < order.indexOf('g-share'));
  assert.ok(order.indexOf('share') > order.indexOf('g-share') && order.indexOf('share') < order.indexOf('g-archive'));
  assert.equal(order[order.length - 1], 'archive', 'the archive group closes the menu');
  assert.equal(ids(row('a', { archived: true })).at(-1), 'delete', 'an archived chat ends on Delete permanently');
  // Cost is there for every chat, archived or busy too.
  assert.ok(ids(row('a', { archived: true })).includes('cost') && ids(row('a', { status: 'running' })).includes('cost'));
  // Compact context: offered on an idle chat, not while it runs or once archived.
  const compact = (r: SidebarRow) =>
    chatMenuItems({ row: r, projects: [project('g')], siblings: [r], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, chatActs).find((i) => i.id === 'compact');
  assert.equal(compact(row('a'))?.disabled, false);
  assert.equal(compact(row('a', { status: 'running' }))?.disabled, true);
  assert.equal(compact(row('a', { archived: true }))?.disabled, true);
  // Roll over: the same rule, and it runs the action the menu was given.
  let rolled = 0;
  const rollOver = (r: SidebarRow) =>
    chatMenuItems({ row: r, projects: [project('g')], siblings: [r], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, { ...chatActs, rollOver: () => void rolled++ }).find((i) => i.id === 'rollover');
  assert.equal(rollOver(row('a'))?.disabled, false);
  assert.equal(rollOver(row('a', { status: 'running' }))?.disabled, true);
  assert.equal(rollOver(row('a', { archived: true }))?.disabled, true);
  rollOver(row('a'))?.onSelect?.();
  assert.equal(rolled, 1);
  // Export as Markdown: offered for every chat (archived and busy too) and runs the action it was given.
  assert.ok(ids(row('a')).includes('export') && ids(row('a', { archived: true })).includes('export') && ids(row('a', { status: 'running' })).includes('export'));
  let exported = 0;
  chatMenuItems({ row: row('a'), projects: [project('g')], siblings: [row('a')], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, { ...chatActs, exportMarkdown: () => void exported++ }).find((i) => i.id === 'export')?.onSelect?.();
  assert.equal(exported, 1);
  assert.ok(!ids(row('a')).includes('delete'));
  const archived = ids(row('a', { archived: true }));
  assert.ok(archived.includes('restore') && archived.includes('delete'));
  const busy = chatMenuItems({ row: row('a', { status: 'running' }), projects: [project('g')], siblings: [], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, chatActs);
  assert.deepEqual(busy.find((i) => i.id === 'archive')?.label, 'Archive chat', 'a busy chat is archived at once, like any other');
  assert.ok(ids(row('a', { parentChatId: 'p' })).includes('top'));
  const act = chatMenuItems({ row: row('a'), projects: [project('g')], siblings: [], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'activity' }, chatActs).map((i) => i.id);
  assert.ok(!act.includes('nest'), 'no nesting in Activity');
  const pin = chatMenuItems({ row: row('a', { pinned: true }), projects: [project('g')], siblings: [], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, chatActs).find((i) => i.id === 'pin');
  assert.equal(pin?.label, 'Unpin chat');
});

test('Move to project lists boards only: not folders, archived, stale, finished or hidden ones, but always the chat’s own group', () => {
  const board = (id: string, over: { completed?: boolean; stale?: boolean } = {}, rest: Partial<ProjectNode> = {}) =>
    project(id, { kind: 'board', board: { boardProjectId: id, url: '', title: id, headline: null, area: null, repo: null, priority: null, lastActivity: null, stale: over.stale ?? false, completed: over.completed ?? false, editedLocally: false, titlePending: false }, ...rest });
  const projects = [project('g', { path: 'C:/w' }), project('other', { path: 'C:/o' }), board('live'), board('done', { completed: true }), board('gone', { stale: true }), board('shut', {}, { archived: true }), board('inbox')];
  const moves = (r: SidebarRow, hidden?: string[]) =>
    chatMenuItems({ row: r, projects, hidden, siblings: [r], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' }, chatActs)
      .find((i) => i.id === 'move')!
      .submenu!.map((i) => `${i.id.slice(5)}${i.checked ? '*' : ''}`);
  const cases: [SidebarRow, string[] | undefined, string[]][] = [
    [row('a'), undefined, ['g*', 'live', 'inbox']], // a chat still under its folder sees it, checked, and boards
    [row('a'), ['inbox'], ['g*', 'live']],
    [row('a', { groupProjectId: 'live' }), ['inbox'], ['live*']],
    [row('a', { groupProjectId: 'done' }), ['inbox'], ['live', 'done*']], // a finished board stays while the chat is on it
    [row('a', { groupProjectId: 'inbox' }), ['inbox'], ['live', 'inbox*']],
  ];
  for (const [r, hidden, want] of cases) assert.deepEqual(moves(r, hidden), want, `${r.groupProjectId} ${hidden}`);
});

test('project nest targets keep three levels and refuse cycles', () => {
  const all = [project('a'), project('b', { parentId: 'a' }), project('c', { parentId: 'b' }), project('d'), project('x', { archived: true })];
  const names = (p: ProjectNode) => projectNestTargets(p, all).map((x) => x.id);
  assert.deepEqual(names(all[3]!), ['a', 'b'], 'not under c (depth 2), not archived x');
  assert.deepEqual(names(all[0]!), [], 'a carries two levels');
  assert.deepEqual(names(all[2]!), ['a', 'd'], 'not its own parent b');
  const items = projectMenuItems(all[1]!, all, projActs).map((i) => i.id);
  assert.ok(items.includes('top') && items.includes('colour') && items.includes('archive') && items.includes('close') && items.includes('cost'));
  const colours = projectMenuItems(all[1]!, all, projActs).find((i) => i.id === 'colour')!.submenu!;
  assert.equal(colours.length, 10, 'no colour, the eight named colours and a custom one');
});

test('the project menu places Primary folder… right after Rename', () => {
  const ids = projectMenuItems(project('a'), [project('a')], projActs).map((i) => i.id);
  assert.equal(ids[ids.indexOf('rename') + 1], 'primary-folder');
  assert.ok(ids.includes('description'), 'a one-line description can be edited from the menu');
  // "Default device" is offered once there is another PC, or while one is set; the set one is ticked.
  const pc = (uid: string, isSelf: boolean) => ({ uid, name: uid, person: null, online: true, lastSeenAt: null, run: true, isSelf });
  const devices = (p: ProjectNode, pcs: ReturnType<typeof pc>[]) => projectMenuItems(p, [p], projActs, pcs).find((i) => i.id === 'device')?.submenu?.map((i) => [i.id, i.checked]);
  assert.equal(devices(project('a'), [pc('desk', true)]), undefined);
  assert.deepEqual(devices(project('a'), [pc('desk', true), pc('lap', false)]), [['device:none', true], ['device:desk', false], ['device:lap', false]]);
  assert.deepEqual(devices(project('a', { defaultDevice: 'gone' }), [pc('desk', true)]), [['device:none', false], ['device:desk', false]]);
  const label = (p: ProjectNode) => projectMenuItems(p, [p], projActs).find((i) => i.id === 'startup')!.label;
  assert.equal(label(project('a')), 'Edit startup instructions…');
  assert.equal(label(project('a', { startupInstructions: 'Make a worktree.' })), 'Edit startup instructions… (set)', 'the menu says when a project has startup instructions');
});
