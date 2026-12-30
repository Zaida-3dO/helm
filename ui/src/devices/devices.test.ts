import assert from 'node:assert/strict';
import { test } from 'node:test';
import { ApiError, type Api } from '../api/client.ts';
import { EventBus } from '../api/events.ts';
import { chat } from '../dev/fixtures.ts';
import type { ChatMove, DeviceChats, DeviceInfo, DevicesList, RemoteChatRecord, RemoteProject } from './api.ts';
import { buildList } from '../sidebar/model.ts';
import { chatPcMark, menuOrder, newChatDevice, projectPc, otherDevices, remoteList, remoteProfileChoices, remoteProject, remoteRow, remoteShareChoices, shownRemoteGroups, stateText } from './model.ts';
import type { SidebarRow } from '../api/projects.ts';
import { chatMenuItems } from '../sidebar/menus.ts';
import { landingText, MovesStore, moveText } from './moves.ts';
import { DevicesStore, FOCUS_READ_MS, RemoteList } from './store.ts';
import { composerFor, remoteChatState, remoteHostOf, seenText, unconfirmedText, waitingForApproval } from './state.ts';

const NOW = Date.parse('2026-11-10T12:00:00');
const device = (uid: string, name: string, over: Partial<DeviceInfo> = {}): DeviceInfo => ({
  uid,
  name,
  person: null,
  online: true,
  lastSeenAt: null,
  run: true,
  isSelf: false,
  ...over,
});
const list = (...others: DeviceInfo[]): DevicesList => ({ self: 'me', devices: [device('me', 'Desk', { isSelf: true }), ...others] });

const record = (id: string, over: Partial<RemoteChatRecord> = {}): RemoteChatRecord => ({
  ...chat({ id, projectId: 'p1', cwd: 'C:/w/p1', title: id, createdAt: 1, updatedAt: 2, revision: 3, lastActivityAt: 2 }),
  hostDeviceId: 'lap',
  sharedWith: [],
  ...over,
});

test('the PCs in order, how each reads in a picker, and where new chats start', () => {
  const l = list(device('lap', 'Laptop'), device('abc', 'attic', { online: false, lastSeenAt: '2026-11-10T11:02:00' }));
  assert.deepEqual(menuOrder(l).map((d) => d.uid), ['me', 'abc', 'lap']);
  assert.deepEqual([otherDevices(l).length, otherDevices(list()).length, otherDevices(null).length], [2, 0, 0]);
  assert.equal(stateText(l.devices[0]!, NOW), 'This PC');
  assert.equal(stateText(l.devices[1]!, NOW), null, 'a PC that is up needs no words');
  assert.match(stateText(l.devices[2]!, NOW)!, /^Off since \d/);
  assert.equal(stateText(device('x', 'X', { online: false }), NOW), 'Off');
  assert.match(stateText(device('x', 'X', { run: false }), NOW)!, /^Doesn't run chats/);
  // The PC a profile picked, on this PC only; none, this one, and one that has left all mean here.
  const pcs = { p1: 'lap', p2: 'gone', p3: 'me' };
  assert.deepEqual(['p1', 'p2', 'p3', 'p4', null].map((p) => newChatDevice(l, pcs, p)?.uid ?? null), ['lap', null, null, null, null]);
  assert.equal(newChatDevice(null, pcs, 'p1'), null);
});

test('the PC a chat row names: without a project device any other PC, with one only a chat that runs elsewhere', () => {
  const pc = (uid: string) => ({ uid, name: uid, person: null, online: true, lastSeenAt: null, run: true, isSelf: uid === 'desk' });
  const list: DevicesList = { self: 'desk', devices: [pc('desk'), pc('lap'), pc('studio')] };
  // [the project's device, the PC the chat runs on (null: this one), the PC named on the row]
  const rows: [string | null, string | null, string | null][] = [
    [null, null, null],
    [null, 'lap', 'lap'],
    ['lap', 'lap', null],
    ['lap', null, 'desk'],
    ['lap', 'studio', 'studio'],
    ['desk', null, null],
    ['desk', 'lap', 'lap'],
    ['gone', 'lap', 'lap'],
    ['gone', null, null],
  ];
  for (const [set, host, named] of rows) assert.equal(chatPcMark(list, { defaultDevice: set }, host), named, `${set} ${host}`);
  assert.equal(projectPc(list, { defaultDevice: 'lap' })?.uid, 'lap');
  assert.equal(projectPc(null, { defaultDevice: 'lap' }), null);
});

test("another device's chats become rows and projects: groups made for projects it did not list, counts leave archived chats out", () => {
  const chats = [
    record('c1', { projectId: 'p1' }),
    record('c2', { projectId: 'p1', parentChatId: 'c1', unread: { markToken: 'm', completionId: null }, pinned: true }),
    record('c3', { projectId: 'px', projectName: 'Side', projectColour: 'blue', status: 'running', model: 'local/qwen', position: 5 }),
    record('c4', { projectId: 'p1', archived: true, draft: 'half a thought' }),
    record('c5', { projectId: 'p1', boardId: 'b1', boardName: 'All boards', boardColour: 'green' }),
    record('c6', { projectId: 'p1', boardId: 'p1' }),
  ];
  const { rows, projects } = remoteList(chats, [{ id: 'p1', name: 'Shop', colour: null, kind: 'board', folderId: 'f1', pinned: true }, { id: 'f1', name: 'Shop folder', colour: null, kind: 'folder', path: 'C:/w/p1' }]);
  assert.deepEqual(rows.map((r) => [r.chatId, r.groupProjectId, r.hasChildren, r.attention]), [
    ['c1', 'p1', true, null],
    ['c2', 'p1', false, 'unread'],
    ['c3', 'px', false, 'running'],
    ['c4', 'p1', false, null],
    ['c5', 'b1', false, null],
    ['c6', 'p1', false, null],
  ]);
  assert.deepEqual([rows[2]!.local, rows[3]!.hasDraft, rows[3]!.archived], [true, true, true]);
  assert.deepEqual([rows[2]!.position, rows[0]!.position], [5, null], 'the manual order set on its home PC travels');
  assert.deepEqual([rows[4]!.folderProjectId, rows[4]!.folderPath], ['p1', 'C:/w/p1'], 'the board groups the row, the folder still says where it runs');
  // A board says whether it has a folder yet (the sidebar offers "Set folder" when not) and whether it is pinned.
  assert.deepEqual([projects[0]!.primaryFolderProjectId, projects[0]!.pinned, projects[1]!.path], ['f1', true, 'C:/w/p1']);
  assert.deepEqual(projects.map((p) => [p.id, p.name, p.kind, p.colour, p.chatCount]), [
    ['p1', 'Shop', 'board', null, 3],
    ['f1', 'Shop folder', 'folder', null, 0],
    ['px', 'Side', 'folder', 'blue', 1],
    // A board the computer did not list gets a group made from what the chat carries; one it did list is not doubled.
    ['b1', 'All boards', 'board', 'green', 1],
  ]);
});

test("a chat menu on another device's chat: that device's profiles, with the owner's ticked, and its people for sharing, without the owner", () => {
  const d = device('lap', 'Laptop', {
    people: [{ personId: 'per-a', person: 'Alex' }, { personId: 'per-b', person: 'Betty' }],
    profiles: [
      { profileId: 'pr-a', name: 'Alex', personId: 'per-a' },
      { profileId: 'pr-b', name: 'Betty', personId: null },
      { profileId: 'pr-c', name: 'Spare' },
    ],
  });
  const c = record('c1', { personId: 'per-a', sharedWithPeople: ['per-b'] });
  assert.deepEqual(remoteProfileChoices(d, c), [
    { id: 'pr-a', name: 'Alex', current: true },
    { id: 'pr-b', name: 'Betty', current: false },
    { id: 'pr-c', name: 'Spare', current: false },
  ]);
  assert.deepEqual(remoteShareChoices(d, c), [{ id: 'per-b', name: 'Betty', shared: true }], 'the owner is left out; the tick follows sharedWithPeople');
  // A hello that named none: empty lists, so the menu shows no entry for them.
  assert.deepEqual([remoteProfileChoices(device('x', 'X'), c), remoteShareChoices(device('x', 'X'), c)], [[], []]);
});

/** A scripted host for the store: the devices on the hub, the stored choice, and the choices saved. */
function host(initial: { stored: Record<string, string> | null; devices: DevicesList | null; saveFails?: boolean; listFails?: boolean }) {
  const state = { ...initial };
  const saved: unknown[] = [];
  const api = (async (op: string, args: unknown) => {
    switch (op) {
      case 'devices_list':
        if (!state.devices) throw new ApiError('unknown_op', op);
        if (state.listFails) throw new ApiError('internal', 'The hub line dropped.');
        return state.devices;
      case 'device_get':
        if (!state.devices) throw new ApiError('unknown_op', op);
        return { uid: state.devices.self, name: 'Desk' };
      case 'preference_get':
        return state.stored;
      case 'preference': {
        if (state.saveFails) throw new ApiError('refused', 'Not saved.');
        const a = args as { value: Record<string, string> | null };
        saved.push(a.value);
        state.stored = a.value;
        return null;
      }
      case 'relay_reconnect':
        return null;
      default:
        throw new ApiError('unknown_op', op);
    }
  }) as Api;
  return { api, state, saved };
}
const settle = () => new Promise((r) => setTimeout(r, 0));

test("another PC's groups: those holding a chat in the view plus pinned boards, as for this PC's own groups", () => {
  const rp = (id: string, over: Partial<RemoteProject> = {}, chatCount = 0) => remoteProject({ id, name: id, colour: null, kind: 'board', ...over }, chatCount);
  const projects = [rp('p1', { pinned: true }, 2), rp('empty-board', { pinned: true }), rp('empty-folder', { pinned: true, kind: 'folder' }), rp('beyond-pages', {}, 3), rp('p2')];
  const rows = [remoteRow(record('c1', { projectId: 'p1' }), false), remoteRow(record('c9', { projectId: 'p2' }), false)];
  const kept = shownRemoteGroups(projects, rows, null);
  assert.deepEqual(kept.map((p) => p.id), ['p1', 'empty-board', 'beyond-pages', 'p2'], 'held chats, a count from over there, a pinned board that holds nothing here (it stays while empty, as a local pinned board does); a pinned folder does not');
  // A pin on a group that does show is kept as it was, so it still orders groups.
  assert.equal(kept.find((p) => p.id === 'p1')?.pinned, true);
  // An archived-only group shows in the archived view because its archived rows are in the view;
  // the other PC's pinned empty board joins too — the sidebar's own rules then hide it there.
  const arc = [remoteRow(record('c4', { projectId: 'pa', archived: true }), false)];
  assert.deepEqual(shownRemoteGroups([rp('pa', { pinned: true }), rp('pb', { pinned: true })], arc, 'c4').map((p) => p.id), ['pa', 'pb']);
  // A shown board brings the folder it starts its chats in, even an empty one, so it does not read as
  // having no folder (its header would offer "Set folder"); a folder nothing shown points at stays out.
  const withFolder = [rp('b1', { folderId: 'f1' }, 1), rp('f1', { kind: 'folder', path: 'C:/w/f1' }), rp('f2', { kind: 'folder', path: 'C:/w/f2' }), rp('b2', { folderId: 'f2' })];
  assert.deepEqual(shownRemoteGroups(withFolder, [], null).map((p) => p.id), ['b1', 'f1']);
});

test("another PC's boards read as having a folder when it listed one, and a board it did not list is known only from its chats", () => {
  const board = (id: string, over: Partial<RemoteProject> = {}): RemoteProject => ({ id, name: id, colour: null, kind: 'board', ...over });
  const chats = [record('c1', { projectId: 'f1', boardId: 'b1' }), record('c2', { projectId: 'f1', boardId: 'b2' }), record('c3', { projectId: 'f1', boardId: 'b-closed', boardName: 'Closed one' })];
  const listed = [board('b1', { folderId: 'f1' }), board('b2'), { id: 'f1', name: 'Shop', colour: null, kind: 'folder' as const, path: 'C:/w/f1' }];
  const { rows, projects, owners } = remoteList(chats, listed.map((p) => ({ ...p, deviceUid: 'lap' })));
  // The whole path the sidebar takes: the groups drawn, then each header's "Set folder" flag.
  const headers = buildList(shownRemoteGroups(projects, rows, null), rows, { view: 'projects', compact: false, expandedChats: new Set(), selectedChatId: null }).flatMap((i) => (i.kind === 'header' ? [[i.project.id, i.needsFolder]] : []));
  assert.deepEqual(headers, [['b1', false], ['b2', true], ['b-closed', true]], 'a board with its folder listed does not ask for one; one listed with none does');
  assert.deepEqual([owners.get('b1'), owners.has('b-closed')], ['lap', false], 'a board the computer left out (closed, archived, off its task board) is told apart, so the sidebar leaves its header without the action');
});

test('the devices store keeps the list and where new chats start, and puts a pick back if it is not saved', async () => {
  const h = host({ stored: { p1: 'lap' }, devices: list(device('lap', 'Laptop'), device('tab', 'Tablet')) });
  const bus = new EventBus();
  const store = new DevicesStore({ api: h.api, bus });
  store.start();
  await settle();
  assert.deepEqual(store.snapshot.newChatPcs, { p1: 'lap' });

  // A pick shows at once and is saved beside the other profiles'; this PC is no entry at all.
  await store.setNewChatPc('p2', 'tab');
  assert.deepEqual([store.snapshot.newChatPcs, h.saved], [{ p1: 'lap', p2: 'tab' }, [{ p1: 'lap', p2: 'tab' }]]);
  await store.setNewChatPc('p1', null);
  bus.dispatch({ kind: 'preferences', key: 'newChatPc' });
  await settle();
  assert.deepEqual(store.snapshot.newChatPcs, { p2: 'tab' });

  // A refusal puts the old pick back and tells the caller.
  h.state.saveFails = true;
  await assert.rejects(store.setNewChatPc('p2', null), /Not saved/);
  assert.deepEqual(store.snapshot.newChatPcs, { p2: 'tab' });

  // A failed read keeps the list it had, and this PC's uid was read once at the start.
  h.state.listFails = true;
  bus.dispatch({ kind: 'devices_changed' });
  await settle();
  assert.deepEqual([store.snapshot.list?.devices.length, store.snapshot.selfUid], [3, 'me']);

  // A host with no device list: nothing is known of other PCs.
  const old = new DevicesStore({ api: host({ stored: null, devices: null }).api, bus: new EventBus() });
  await old.reload();
  assert.deepEqual([old.snapshot.loaded, old.snapshot.list, old.snapshot.newChatPcs], [true, null, {}]);
  store.stop();

  // A window that comes back re-reads the list and pokes the hub line (so a PC that woke up
  // shows, and a line waiting between retries connects, at once), but at most once per FOCUS_READ_MS.
  let reads = 0;
  let pokes = 0;
  const counted = (async (op: string, args: unknown) => {
    if (op === 'devices_list') reads++;
    if (op === 'relay_reconnect') pokes++;
    return h.api(op, args);
  }) as Api;
  const focus = new DevicesStore({ api: counted, bus: new EventBus() });
  focus.start();
  // Taken after the start, which stamps its own read: a clock tick between them cannot put the
  // first focus inside the read interval.
  const t0 = Date.now();
  await settle();
  assert.equal(reads, 1, 'starting reads once');
  assert.equal(pokes, 0, 'starting does not poke the line: the host is already trying it');
  assert.equal(focus.readOnFocus(t0 + FOCUS_READ_MS), true, 'the first focus after the start re-reads');
  assert.equal(focus.readOnFocus(t0 + 2 * FOCUS_READ_MS - 1), false, 'a second focus inside 10 s of that one does not');
  assert.equal(focus.readOnFocus(t0 + 2 * FOCUS_READ_MS), true, 'once 10 s have passed it does');
  await settle();
  assert.equal(reads, 3);
  assert.equal(pokes, 2, 'a woken window wakes a waiting line too, once per interval');
  focus.stop();
});

test("another device's chat list pages, refreshes what it held, and ignores an answer that a newer read overtook", async () => {
  const all = Array.from({ length: 5 }, (_, i) => record(`c${i}`));
  const asked: { offset?: number; limit?: number; archived?: boolean }[] = [];
  let gate: (() => void) | null = null;
  const ops = {
    chats: async (a: { deviceUid: string; profileId: string | null; archived?: boolean; offset?: number; limit?: number }): Promise<DeviceChats> => {
      asked.push({ offset: a.offset, limit: a.limit, archived: a.archived });
      if (a.profileId === 'slow') {
        await new Promise<void>((r) => (gate = r));
        return { chats: [record('late')], projects: [], more: false };
      }
      if (a.profileId === 'bad') throw new ApiError('offline', 'Laptop is offline.');
      const from = a.offset ?? 0;
      const page = all.slice(from, from + 2);
      return { chats: page, projects: [{ id: 'p1', name: 'Shop', colour: null, kind: 'folder' }], more: from + 2 < all.length };
    },
  };
  const rl = new RemoteList(ops);
  await rl.load({ profileId: 'prof', archived: false });
  assert.deepEqual([rl.snapshot.rows.map((r) => r.chatId), rl.snapshot.more, rl.snapshot.loading], [['c0', 'c1'], true, false]);
  // Each row knows the computer it runs on, so a merged view can tell its own chats from those.
  assert.deepEqual([...rl.snapshot.hosts], [['c0', 'lap'], ['c1', 'lap']]);
  await rl.loadMore();
  assert.deepEqual(rl.snapshot.rows.map((r) => r.chatId), ['c0', 'c1', 'c2', 'c3'], 'the next page starts after the rows held');
  assert.deepEqual(asked.map((a) => a.offset), [0, 2]);
  // A refresh of the same query keeps the list until it answers, then holds as many chats as before.
  const refreshing = rl.load({ profileId: 'prof', archived: false });
  assert.equal(rl.snapshot.rows.length, 4);
  await refreshing;
  assert.deepEqual(rl.snapshot.rows.map((r) => r.chatId), ['c0', 'c1', 'c2', 'c3']);
  // Another profile starts empty, and a late answer for the first one is dropped.
  const slow = rl.load({ profileId: 'slow', archived: false });
  assert.equal(rl.snapshot.rows.length, 0);
  await rl.load({ profileId: 'prof', archived: true });
  assert.equal(asked.at(-1)?.archived, true);
  (gate as (() => void) | null)?.();
  await slow;
  assert.deepEqual(rl.snapshot.rows.map((r) => r.chatId), ['c0', 'c1'], 'the newer query stands');
  // A failure keeps the plain words, and clearing empties the list.
  await rl.load({ profileId: 'bad', archived: false });
  assert.deepEqual([rl.snapshot.error, rl.snapshot.rows.length], ['Laptop is offline.', 0]);
  rl.clear();
  assert.deepEqual([rl.snapshot.error, rl.snapshot.more], [null, false]);

  // A computer says its projects only when this PC connects to it, so a board it gave a folder since
  // then is read again in the background after the first page, and the list follows.
  const read: string[] = [];
  const board = { id: 'b1', name: 'Shop', colour: null, kind: 'board' as const };
  const folder = { id: 'f1', name: 'Folder', colour: null, kind: 'folder' as const, path: 'C:/w/f1' };
  const reading = new RemoteList({
    // This PC's copy of the projects is the one the read updates.
    chats: async () => ({ chats: [record('c0', { boardId: 'b1' })], projects: read.length ? [{ ...board, folderId: 'f1' }, folder] : [board], more: false }),
    refreshProjects: async (uid: string) => {
      read.push(uid);
      return [{ ...board, folderId: 'f1' }, folder];
    },
  });
  await reading.load({ profileId: null, archived: false });
  assert.equal(reading.snapshot.projects.find((p) => p.id === 'b1')?.primaryFolderProjectId, null, 'the first page does not wait for the read');
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual([read, reading.snapshot.projects.find((p) => p.id === 'b1')?.primaryFolderProjectId, reading.snapshot.projects.find((p) => p.id === 'f1')?.path], [['lap'], 'f1', 'C:/w/f1']);
  // A refresh of the same list with every board complete does not ask again.
  await reading.load({ profileId: null, archived: false });
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(read.length, 1, 'asked once per list, and again only while a board lacks a folder and a minute has passed');
});

test('a chat on another device reads by the device state: the words, the tone, whether it can be changed', () => {
  const lap = (over: Partial<DeviceInfo> = {}) => device('lap', 'Laptop', over);
  const seen = '2026-11-10T11:02:00';
  const rows: [string, DeviceInfo | null, string, string | null, string, boolean][] = [
    ['live', lap(), 'live', null, 'neutral', true],
    ['read-only: its switch is off', lap({ run: false }), 'readonly', "Laptop doesn't let other devices run its chats. You can read this one.", 'neutral', false],
    ['offline: the hub says it is not up', lap({ online: false, lastSeenAt: null }), 'offline', "Laptop is offline (last seen never). You can read this chat; sending is off until it's back.", 'grey', false],
    ['reconnecting: the host says so, whatever the flags', lap({ state: 'reconnecting' }), 'reconnecting', 'Reconnecting to the hub… showing the copy on this PC.', 'amber', false],
    ['the host word wins over the flags', lap({ state: 'live', online: false }), 'live', null, 'neutral', true],
    ['a device that left the hub reads as offline', null, 'offline', "Another device is offline (last seen never). You can read this chat; sending is off until it's back.", 'grey', false],
  ];
  for (const [what, d, state, text, tone, live] of rows) {
    const s = remoteChatState(d, NOW);
    assert.deepEqual([s.state, s.text, s.tone, s.live], [state, text, tone, live], what);
  }
  // The last seen time reads as a time today and a date and time another day.
  const today = remoteChatState(lap({ online: false, lastSeenAt: seen }), NOW).text!;
  assert.match(today, /^Laptop is offline \(last seen \d{1,2}[:.]\d\d/);
  assert.doesNotMatch(seenText(seen, NOW), /Nov/);
  assert.ok(seenText(seen, NOW + 3 * 24 * 3600_000).length > seenText(seen, NOW).length, 'another day adds the date');
  // The composer is told the same words, and only for a chat that runs elsewhere. The editor is
  // never locked by device state: an away device holds the send, a read-only one keeps Send off.
  const off = remoteChatState(lap({ run: false }), NOW);
  assert.deepEqual(composerFor('lap', off), { deviceUid: 'lap', deviceName: 'Laptop', blocked: off.text, holds: false }, 'read-only: the refusal does not fix itself, so nothing is held');
  assert.equal(composerFor('lap', remoteChatState(lap(), NOW)).blocked, null);
  const gone = remoteChatState(lap({ online: false, lastSeenAt: null }), NOW);
  assert.deepEqual(composerFor('lap', gone), { deviceUid: 'lap', deviceName: 'Laptop', blocked: gone.text, holds: true }, 'away: Send holds and sends once the PC is back');
  assert.equal(composerFor('lap', remoteChatState(lap({ state: 'reconnecting' }), NOW)).holds, true);
  const l = list(lap());
  assert.deepEqual([remoteHostOf({ hostDeviceId: 'lap' }, l), remoteHostOf({ hostDeviceId: 'me' }, l), remoteHostOf({ hostDeviceId: '' }, l), remoteHostOf({ hostDeviceId: 'lap' }, null), remoteHostOf(null, l)], ['lap', null, null, null, null]);
  // With no list, this PC's own uid still tells a chat that runs elsewhere, and that chat reads as reconnecting.
  assert.deepEqual([remoteHostOf({ hostDeviceId: 'lap' }, null, 'me'), remoteHostOf({ hostDeviceId: 'me' }, null, 'me'), remoteHostOf({ hostDeviceId: '' }, null, 'me')], ['lap', null, null]);
  const missing = remoteChatState(null, NOW, true);
  assert.deepEqual([missing.state, missing.live, missing.tone], ['reconnecting', false, 'amber']);
  assert.equal(unconfirmedText('Laptop'), "Laptop didn't confirm this message. It may or may not have arrived.");
  assert.equal(waitingForApproval('Laptop'), 'Waiting for approval on Laptop');
});

test('moving a chat to another PC: the menu entry, the words at each step, and which moves raise a notice', async () => {
  const entry = (over: Partial<SidebarRow>, others: boolean) => {
    const row = { ...remoteRow(record('c1'), false), ...over };
    const input = { row, projects: [], siblings: [], heightOf: () => 0, depthOf: () => 0, expanded: false, view: 'projects' as const };
    const actions = new Proxy({}, { get: (_t, k) => (k === 'moveToPc' && !others ? undefined : () => undefined) });
    return chatMenuItems(input, actions as Parameters<typeof chatMenuItems>[1]).some((i) => i.id === 'pc');
  };
  assert.deepEqual([entry({}, true), entry({}, false), entry({ archived: true }, true)], [true, false, false], 'only with another PC, and not for an archived chat');

  const land = { folder: 'C:/work', name: 'Shop', was: 'Shop', same: true };
  const move = (over: Partial<ChatMove>): ChatMove => ({
    moveId: 'm1', chatId: 'c1', title: 'Plan', from: 'desk', fromName: 'Desk', to: 'lap', toName: 'Laptop', land, phase: 'copying', done: 0, total: 0, problem: null, byChat: null, ...over,
  });
  assert.equal(landingText({ ...land, name: 'Notes', same: false }, 'Laptop'), 'Laptop has no folder called Shop, so it opens in Notes.');
  const words: [Partial<ChatMove>, string][] = [
    [{}, 'Copying to Laptop'],
    [{ done: 3_200_000, total: 24_000_000 }, 'Copying 3.2 of 24 MB to Laptop'],
    [{ phase: 'waiting' }, 'Desk cannot be reached. The chat opens on Laptop when Desk is back.'],
    [{ phase: 'done' }, 'This chat runs on Laptop now, in the folder Shop.'],
    [{ phase: 'failed', problem: 'Laptop is off.' }, 'Laptop is off.'],
  ];
  for (const [over, want] of words) assert.equal(moveText(move(over)), want);

  const asked: unknown[] = [];
  const store = new MovesStore({
    moveCheck: async () => land,
    moveChat: async (a) => (asked.push(a), move({ moveId: a.deviceUid === 'lap' ? 'm1' : 'm-back' })),
    moves: async () => ({ moves: [move({ moveId: 'm0', chatId: 'c9' })] }),
  });
  const shown = () => store.snapshot.move;
  const heard = (m: ChatMove) => store.heard(m, () => undefined, () => undefined);
  // The dialog shows the move it began, and one already on its way; no notice beside it.
  await store.ask({ chatId: 'c9', title: 'Other', from: 'desk' });
  assert.equal(shown()?.moveId, 'm0');
  await store.ask({ chatId: 'c1', title: 'Plan', from: 'desk' });
  assert.equal(shown(), null);
  await store.start('c1', 'lap');
  assert.equal(heard(move({ done: 5, total: 9 })), null);
  assert.equal(shown()?.done, 5);
  // Hidden, its end is said once.
  store.close();
  assert.equal(heard(move({ phase: 'done' }))?.text, '“Plan” moved to Laptop');
  assert.equal(heard(move({ phase: 'done' })), null);
  // Nobody here asked for this one; an agent did for the next, and its notice takes it back.
  assert.equal(heard(move({ moveId: 'm2', phase: 'done' })), null);
  const byAgent = heard(move({ moveId: 'm3', phase: 'done', byChat: 'c7' }));
  assert.equal(byAgent?.action?.label, 'Move back');
  byAgent!.action!.run();
  assert.deepEqual(asked, [{ chatId: 'c1', deviceUid: 'lap' }, { chatId: 'c1', deviceUid: 'desk' }]);
  // A chat that left the other PC and could not be opened here is always said.
  heard(move({ moveId: 'm4', phase: 'opening' }));
  assert.equal(heard(move({ moveId: 'm4', phase: 'failed', problem: 'Restart Helm.' }))?.kind, 'error');
});
