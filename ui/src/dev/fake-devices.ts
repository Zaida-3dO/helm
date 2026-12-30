// The dev fake host's devices (the other PCs and their chats in a plain browser).
// Dev builds only.
//
// The page URL picks the state:
//   (nothing)          this PC, a laptop that is online and a studio PC that is off
//   ?devices=none      this PC alone
//   ?devices=offline | readonly | reconnecting
//                      the laptop starts in that state (the studio PC stays off)
//
// In the dev console,
// `__helmFakeDevices.set('dev-laptop', 'offline')` switches a device to any state while the page is
// open (`live`, `readonly`, `offline`, `reconnecting`).
//
// Chats of another device (`rc-*`, `rs-*`, and the ones made with `devices_create_chat`) are made
// by the fake host on first use from `remoteFakeChat`; changes to a device that cannot take them
// are refused with the words the real host uses (`remoteFakeRefusal`).
//
// Port forwards are kept in memory (no socket is opened): "Forward a port…" on a remote chat's
// bar, an agent's offer, and Settings → Devices all read and stop the same list; the ports this
// PC shares with another are seeded (one to the fake Laptop) and stopped from Settings. Port 3389
// and ports under 1024 are refused, as the real host does. "Save to this PC" answers a made-up
// path.

import { ApiError } from '../api/client.ts';
import type { DeviceState } from '../api/devices.ts';
import type { ModelCatalogue } from '../api/types.ts';
import { ALL_DEVICES } from '../devices/api.ts';
import type { ChatMove, DeviceChats, DeviceInfo, Forward, RemoteChatRecord, RemoteProject } from '../devices/api.ts';
import { remoteChatState } from '../devices/state.ts';
import { chat } from './fixtures.ts';
import type { FakeOpHandler } from './fakeHost.ts';

const MIN = 60_000;
const SELF = 'dev-desk';
const LAPTOP = 'dev-laptop';
const STUDIO = 'dev-studio';
/** A board of this PC (fake-projects.ts) that the laptop has too. */
const SHARED_BOARD = 'b-helm';

function param(name: string): string | null {
  return typeof location === 'undefined' ? null : new URLSearchParams(location.search).get(name);
}

/** A state set from the page URL or the dev console; a device not named here follows its own flags. */
const forced = new Map<string, DeviceState>();
/** Chats made on another device while the page is open. */
const created: RemoteChatRecord[] = [];
/** Ports forwarded to this PC while the page is open. */
const forwards: Forward[] = [];
let forwardSeq = 0;
let tell: (() => void) | null = null;
const started = Date.now();
/** Ports of this PC the fake Laptop is viewing, seeded so the Settings section has something. */
const hosted: Forward[] = [
  { forwardId: 'hf-1', chatId: 'rc-1', deviceUid: LAPTOP, deviceName: 'Laptop', port: 5173, localPort: 5173, url: 'http://127.0.0.1:5173/', title: 'Preview', streams: 1, openedAt: started - 10 * MIN, lastUsedAt: started - MIN },
];

function baseDevices(selfName: string, mode: string | null): DeviceInfo[] {
  const stateOf = (d: DeviceInfo): DeviceInfo => {
    const state = forced.get(d.uid);
    if (!state) return d;
    return { ...d, state, online: state !== 'offline', run: state !== 'readonly' };
  };
  return [
    { uid: SELF, name: selfName, person: 'Alex', online: true, lastSeenAt: new Date().toISOString(), run: true, isSelf: true },
    ...(mode === 'none'
      ? []
      : [
          stateOf({ uid: LAPTOP, name: 'Laptop', person: 'Sam', online: true, lastSeenAt: new Date().toISOString(), run: true, isSelf: false }),
          stateOf({ uid: STUDIO, name: 'Studio', person: 'Alex', online: false, lastSeenAt: new Date(started - 95 * MIN).toISOString(), run: false, isSelf: false }),
        ]),
  ];
}

const PROJECTS: Record<string, RemoteProject[]> = {
  [LAPTOP]: [
    { id: 'lp-garden', name: 'Helm', colour: 'green', kind: 'board', folderId: 'lp-shop', shownId: SHARED_BOARD },
    { id: 'lp-shop', name: 'Shop', colour: 'teal', kind: 'folder', path: 'C:/Users/me/shop' },
    { id: 'lp-notes', name: 'Notes', colour: null, kind: 'folder', path: 'C:/Users/me/notes' },
  ],
  [STUDIO]: [{ id: 'sp-render', name: 'Render farm', colour: 'purple', kind: 'folder' }],
};

function fixedChats(device: string): RemoteChatRecord[] {
  const remoteChat = (id: string, projectId: string, title: string, ago: number, over: Partial<RemoteChatRecord>): RemoteChatRecord => ({
    ...chat({ id, projectId, title, cwd: `C:/Users/me/${projectId}`, status: 'idle', createdAt: started - ago * MIN, updatedAt: started - ago * MIN, lastActivityAt: started - ago * MIN }),
    hostDeviceId: device,
    personId: 'p-other',
    sharedWith: [],
    ...over,
  });
  return device === LAPTOP
    ? [
        remoteChat('rc-1', 'lp-shop', 'Plan the shop banner', 12, { status: 'running', needsAttention: true }),
        remoteChat('rc-6', 'lp-shop', 'Water the seedlings', 20, { personId: 'p-self', boardId: SHARED_BOARD, boardName: 'Helm' }),
        remoteChat('rc-2', 'lp-shop', 'Order spreadsheet', 90, {}),
        remoteChat('rc-3', 'lp-notes', 'Birthday card ideas', 26 * 60, { sharedWith: ['p-self'] }),
        remoteChat('rc-4', 'lp-notes', 'Garden plan', 3 * 24 * 60, { archived: true }),
        remoteChat('rc-7', 'lp-shop', 'Old price list', 5 * 24 * 60, { archived: true, personId: 'p-self' }),
        remoteChat('rc-5', 'lp-shop', 'Your quote for the van', 40, { personId: 'p-self' }),
      ]
    : device === STUDIO
      ? [
          remoteChat('rs-1', 'sp-render', 'Queue overnight renders', 300, { personId: 'p-self' }),
          remoteChat('rs-2', 'sp-render', 'Colour profile notes', 2000, { personId: 'p-self' }),
        ]
      : [];
}

/** Why a change to a chat on `deviceUid` is refused right now, or null when the device takes it. */
export function remoteFakeRefusal(deviceUid: string): { code: string; message: string } | null {
  const info = baseDevices('Desk', param('devices')).find((d) => d.uid === deviceUid);
  if (!info || info.isSelf) return null;
  const st = remoteChatState(info, Date.now());
  if (st.live) return null;
  return { code: st.state === 'readonly' ? 'not_allowed' : st.state, message: st.text ?? '' };
}

/** The models a fake device offers (its own list, apart from this PC's). */
export function remoteFakeCatalogue(deviceUid: string): ModelCatalogue {
  const name = deviceUid === STUDIO ? 'Studio' : 'Laptop';
  return {
    harness: 'claude',
    models: [
      { id: 'claude-opus-5-5', name: `Opus 5.5 (${name})`, description: 'Most capable', bestFor: 'Best for complex, careful work', resolvesTo: '' },
      { id: 'claude-haiku-5', name: `Haiku 5 (${name})`, description: 'Fastest', bestFor: 'Best for quick, simple tasks', resolvesTo: '' },
    ],
    efforts: ['low', 'medium', 'high'],
    defaultEffort: 'high',
    source: 'fallback',
    local: [],
    offServers: [],
    images: [],
    defaultModel: null,
    lastEfforts: {},
  } as ModelCatalogue;
}

/** A chat of another device by id, for the fake host to keep; null when there is no such chat. */
export function remoteFakeChat(id: string): RemoteChatRecord | null {
  const made = created.find((c) => c.id === id);
  if (made) return made;
  for (const device of [LAPTOP, STUDIO]) {
    const found = fixedChats(device).find((c) => c.id === id);
    if (found) return found;
  }
  return null;
}

/** The hub person each fake profile stands for. */
const PERSON_OF: Record<string, string> = { 'prof-home': 'p-self', 'prof-sam': 'p-other' };

const moving = new Map<string, ChatMove>();
let moveSeq = 0;

export function devicesFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  const mode = param('devices');
  let selfName = 'Desk';
  if ((mode === 'offline' || mode === 'readonly' || mode === 'reconnecting') && !forced.has(LAPTOP)) forced.set(LAPTOP, mode);
  const devices = (): DeviceInfo[] => baseDevices(selfName, mode);
  const remoteChats = (device: string): RemoteChatRecord[] => [...fixedChats(device), ...created.filter((c) => c.hostDeviceId === device)];

  const handler: FakeOpHandler = (op, a, ctx) => {
    tell = () => ctx.emit({ kind: 'devices_changed' });
    switch (op) {
      case 'device_get':
        return { uid: SELF, name: selfName };
      case 'device_rename': {
        const n = String(a.name ?? '').trim();
        if (!n || n.length > 40) throw new ApiError('bad_args', "A device's name is 1 to 40 characters.");
        selfName = n;
        ctx.emit({ kind: 'device_changed' });
        ctx.emit({ kind: 'devices_changed' });
        return { uid: SELF, name: selfName };
      }
      case 'devices_list':
        return { self: SELF, devices: devices() };
      case 'devices_chats': {
        const device = String(a.deviceUid);
        const uids = device === ALL_DEVICES ? devices().flatMap((d) => (d.isSelf ? [] : [d.uid])) : [device];
        if (!uids.every((u) => devices().some((d) => d.uid === u))) throw new ApiError('not_found', 'That device is not on the hub.');
        // Without a profile every chat of the device is listed, with every project it has.
        const everything = a.profileId === undefined || a.profileId === null;
        const person = PERSON_OF[String(a.profileId)];
        const wantArchived = a.archived === true;
        const mine = uids.flatMap(remoteChats).filter(
          (c) => (everything || (!!person && (c.personId === person || c.sharedWith?.includes(person)))) && c.archived === wantArchived,
        );
        const offset = Number(a.offset ?? 0);
        const limit = Math.min(Number(a.limit ?? 200), 200);
        const page = mine.slice(offset, offset + limit);
        const used = new Set(page.map((c) => c.projectId));
        const listed = uids.flatMap((u) => (PROJECTS[u] ?? []).map((p) => ({ ...p, deviceUid: u }))).filter((p) => everything || used.has(p.id));
        // Every PC at once: a board this PC has too is this PC's own, and is not listed again.
        const projects = device === ALL_DEVICES ? listed.filter((p) => !p.shownId) : listed;
        const out: DeviceChats = { chats: page, projects, more: offset + limit < mine.length };
        return out;
      }
      case 'devices_open_chat':
        return {};
      case 'devices_forwards':
        return { forwards };
      case 'devices_forward_open': {
        const chatId = String(a.chatId ?? '');
        const device = remoteFakeChat(chatId)?.hostDeviceId;
        if (!device) throw new ApiError('not_found', 'That chat does not run on another PC.');
        const refusal = remoteFakeRefusal(device);
        if (refusal) throw new ApiError(refusal.code, refusal.message);
        const port = Number(a.port);
        if (!Number.isInteger(port) || port < 1024 || port > 65535) throw new ApiError('refused', 'Only ports 1024 to 65535 can be forwarded.');
        if (port === 3389) throw new ApiError('refused', 'Remote desktop ports are never forwarded.');
        const same = forwards.find((f) => f.chatId === chatId && f.port === port);
        if (same) return same;
        const at = Date.now();
        const taken = forwards.some((f) => f.localPort === port);
        const localPort = taken ? 50_000 + ++forwardSeq : port;
        const title = typeof a.title === 'string' ? a.title.slice(0, 200) : '';
        const name = devices().find((d) => d.uid === device)?.name ?? 'Another device';
        const made: Forward = { forwardId: `fw-${++forwardSeq}`, chatId, deviceUid: device, deviceName: name, port, localPort, url: `http://127.0.0.1:${localPort}/`, title, streams: 0, openedAt: at, lastUsedAt: at };
        forwards.push(made);
        ctx.emit({ kind: 'devices_forwards_changed' });
        return made;
      }
      case 'devices_forward_close': {
        const i = forwards.findIndex((f) => f.forwardId === a.forwardId);
        if (i >= 0) forwards.splice(i, 1);
        ctx.emit({ kind: 'devices_forwards_changed' });
        return {};
      }
      case 'devices_forwards_hosted':
        return { forwards: hosted };
      case 'devices_forward_hosted_stop': {
        const i = hosted.findIndex((f) => f.forwardId === a.forwardId);
        if (i >= 0) hosted.splice(i, 1);
        ctx.emit({ kind: 'devices_forwards_changed' });
        return {};
      }
      case 'devices_mcp_list': {
        const device = String(a.deviceUid);
        if (!devices().some((d) => d.uid === device)) throw new ApiError('not_found', 'That device is not on the hub.');
        const refusal = remoteFakeRefusal(device);
        if (refusal) throw new ApiError(refusal.code, refusal.message);
        // As the host's copy export answers: the shape of that PC's servers, every secret blanked.
        return {
          servers: [
            {
              id: 'agent_standup',
              name: 'Agent Standup',
              enabled: true,
              preset: 'agent_standup',
              allowPrivateHttp: false,
              transport: { type: 'http', url: 'https://board.example/mcp', headers: { Authorization: { kind: 'literal', prefix: 'Bearer ' } } },
            },
            {
              id: 'files',
              name: 'Local files (on the other PC)',
              enabled: true,
              allowPrivateHttp: false,
              transport: { type: 'stdio', command: 'node.exe', args: ['server.js'], env: { KEEP_ME: { kind: 'environment', value: 'KEEP_ME' }, SECRET_LIT: { kind: 'literal' } } },
            },
          ],
        };
      }
      // `?move=folder` lands in a folder of another name, `?move=busy` finds the chat working and
      // `?move=wait` loses the PC that has the chat before it lets go.
      case 'devices_move_check':
      case 'devices_move_chat': {
        const to = devices().find((d) => d.uid === String(a.deviceUid));
        if (!to) throw new ApiError('not_found', 'That PC is not paired with this one.');
        if (param('move') === 'busy') throw new ApiError('busy', 'This chat is working. Move it when its turn has ended.');
        const same = param('move') !== 'folder';
        const land = { folder: 'C:/Users/me/helm', name: same ? 'Helm' : 'Notes', was: 'Helm', same };
        if (op === 'devices_move_check') return land;
        const from = devices().find((d) => d.uid === (remoteFakeChat(String(a.chatId))?.hostDeviceId ?? SELF))!;
        const move: ChatMove = {
          moveId: `move-${++moveSeq}`, chatId: String(a.chatId), title: '', from: from.uid, fromName: from.name, to: to.uid, toName: to.name,
          land, phase: 'copying', done: 0, total: 24_000_000, problem: null, byChat: null,
        };
        moving.set(move.moveId, move);
        const step = () => {
          const next: ChatMove = { ...moving.get(move.moveId)! };
          if (next.done < next.total) next.done += 3_000_000;
          else next.phase = param('move') === 'wait' ? 'waiting' : next.phase === 'copying' ? 'opening' : 'done';
          moving.set(move.moveId, next);
          ctx.emit({ kind: 'devices_moves_changed', move: next });
          if (next.phase !== 'done' && next.phase !== 'waiting') setTimeout(step, 400);
        };
        setTimeout(step, 400);
        return move;
      }
      case 'devices_moves':
        return { moves: [...moving.values()] };
      case 'devices_file_save': {
        const name = String(a.path ?? '').split(/[\\/]/).pop() || 'file';
        return { path: `C:/Users/me/Downloads/${name}` };
      }
      case 'devices_create_chat': {
        const device = String(a.deviceUid);
        const refusal = remoteFakeRefusal(device);
        if (refusal) throw new ApiError(refusal.code, refusal.message);
        const project = (PROJECTS[device] ?? []).find((p) => p.id === a.projectId);
        if (!project) throw new ApiError('not_found', 'That project is not on that device.');
        const at = Date.now();
        const made: RemoteChatRecord = {
          ...chat({
            id: `rc-new-${created.length + 1}`,
            projectId: project.id,
            title: 'New chat',
            cwd: `C:/Users/me/${project.id}`,
            model: typeof a.model === 'string' ? a.model : null,
            effort: typeof a.effort === 'string' ? a.effort : null,
            createdAt: at,
            updatedAt: at,
            lastActivityAt: at,
          }),
          hostDeviceId: device,
          personId: 'p-self',
          sharedWith: [],
        };
        created.push(made);
        ctx.emit({ kind: 'devices_chats_changed', deviceUid: device });
        return { chatId: made.id };
      }
      default:
        throw new ApiError('unknown_op', op);
    }
  };
  return { prefixes: ['devices_', 'device_'], handler };
}

if (typeof window !== 'undefined') {
  (window as unknown as { __helmFakeDevices?: { set: (uid: string, state: DeviceState) => void } }).__helmFakeDevices = {
    set: (uid, state) => {
      forced.set(uid, state);
      tell?.();
    },
  };
}
