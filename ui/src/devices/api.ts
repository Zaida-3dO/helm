// The device ops (host crate `devices`): which computers share this household's hub, the chats of
// another computer, and this computer's own name. Typed by hand: these ops have no generated
// bindings yet. A computer's chats are read through its mirror on this PC, never from the computer
// itself.

import type { Api } from '../api/client.ts';
import type { DeviceState } from '../api/devices.ts';
import type { McpServer } from '../api/mcp.ts';
import type { ChatRecord } from '../api/types.ts';

/** One computer on the hub, as `devices_list` reports it. */
export interface DeviceInfo {
  uid: string;
  name: string;
  /** The person who uses it (the hub's name for them); null when unknown. */
  person: string | null;
  /** Every hub person this PC acts for — one per linked profile, the PC's own first. */
  people?: { personId: string; person: string }[];
  /** The profiles on that PC, from its hello, for "Move to profile" on its chats. */
  profiles?: { profileId: string; name: string; personId?: string | null }[];
  online: boolean;
  /** An ISO time from the hub, or null when it never connected. */
  lastSeenAt: string | null;
  /** Whether it lets other devices run its chats. */
  run: boolean;
  isSelf: boolean;
  /** How it reads right now: live, read-only, offline, or reconnecting (this PC's line is down). */
  state?: DeviceState;
}

export interface DevicesList {
  /** This computer's uid. */
  self: string;
  devices: DeviceInfo[];
}

/** A project of another computer, as its chat list names it. */
export interface RemoteProject {
  id: string;
  name: string;
  colour: string | null;
  kind: 'folder' | 'board';
  /** A folder project's folder on that computer (a board has none of its own). */
  path?: string;
  /** A board's folder project: where its new chats start. Absent when none is set. */
  folderId?: string;
  pinned?: boolean;
  /** The computer whose id this is, in the list of every computer's chats. */
  deviceUid?: string;
  /** The id the list of every computer's chats shows it under: this PC's own when it has it too. */
  shownId?: string;
}

/** A chat of another computer: the local record plus who it belongs to and where it runs. */
export type RemoteChatRecord = ChatRecord & {
  hostDeviceId?: string;
  /** The hub person it belongs to; null when that person has no profile here. */
  personId?: string | null;
  /** The people it is shared with. */
  sharedWith?: string[];
  /** Those shares as hub person ids (what `sharedWith` is mapped from). */
  sharedWithPeople?: string[];
  /** Manual sidebar order on its home PC, when one is set. */
  position?: number | null;
  projectName?: string;
  projectColour?: string | null;
  /** The board this chat shows under on its home PC; absent when it sits on no board. */
  boardId?: string | null;
  boardName?: string | null;
  boardColour?: string | null;
  needsAttention?: boolean;
  /** Allow cards and questions waiting on the PC that runs the chat (kept fresh in the copy). */
  waitingCards?: number;
};

export interface DeviceChats {
  chats: RemoteChatRecord[];
  projects: RemoteProject[];
  more: boolean;
}

export interface ThisDevice {
  uid: string;
  name: string;
}

/**
 * One port forward between two PCs, seen from one of them: the household hub link carries
 * it. At a person's seat `127.0.0.1:<localPort>` reaches `localhost:<port>` on the chat's home PC;
 * on that home PC `localPort` is the port itself and `deviceUid` names the seat PC. It lives only
 * while both PCs run.
 */
export interface Forward {
  forwardId: string;
  chatId: string;
  /** The PC on the far end of the forward: the chat's home PC in the viewed list, a person's seat in the hosted one. */
  deviceUid: string;
  deviceName: string;
  port: number;
  /** The port on this PC: the same one when it was free. */
  localPort: number;
  url: string;
  title: string;
  /** Connections open through it now. */
  streams: number;
  openedAt: number;
  lastUsedAt: number;
}

/** The event the host sends when a forward opens, closes or changes. */
export const FORWARDS_CHANGED = 'devices_forwards_changed';

/**
 * The address a forward opens in the browser: always plain http to this PC's loopback, built here
 * from the local port, never taken from the host's answer as written.
 */
export function forwardAddress(f: Pick<Forward, 'localPort'>): string | null {
  const p = f.localPort;
  return Number.isInteger(p) && p >= 1 && p <= 65535 ? `http://127.0.0.1:${p}/` : null;
}

/** Where a moved chat opens on the PC that takes it: `was` is the name of the folder it works in now. */
export interface MoveLanding {
  folder: string;
  name: string;
  was: string;
  /** Whether that PC has a folder of the same name. */
  same: boolean;
  /** What does not go along, a sentence each: schedules, and people without a profile there. */
  leftBehind?: string[];
}

/** A chat on its way from one PC to another. */
export interface ChatMove {
  moveId: string;
  chatId: string;
  title: string;
  from: string;
  fromName: string;
  to: string;
  toName: string;
  land: MoveLanding;
  /** `waiting`: the copy is whole and the PC that has the chat cannot be reached to let go of it. */
  phase: 'copying' | 'waiting' | 'opening' | 'done' | 'failed';
  /** Bytes copied, of how many (0 until that is known). */
  done: number;
  total: number;
  problem: string | null;
  /** The chat whose agent asked for it. */
  byChat: string | null;
}

/** The event the host sends as a move goes on: `{move: ChatMove}`. */
export const MOVES_CHANGED = 'devices_moves_changed';

/** The preference holding the computer each profile's new chats start on, by profile id. */
export const NEW_CHAT_PC_KEY = 'newChatPc';

/** Every other computer at once, as a `deviceUid` of `devices_chats`. */
export const ALL_DEVICES = 'all';

export function deviceOps(api: Api) {
  return {
    list: () => api<DevicesList>('devices_list', {}),
    /** One page of a computer's chats for a profile (own and shared). `deviceUid: "all"` is
     *  every computer this PC keeps a copy of; `who: "any"` widens past the profile to every
     *  person, a hub person id to that one. Both are a view, never a limit. */
    chats: (a: { deviceUid: string; profileId: string | null; who?: 'any' | string; archived?: boolean; offset?: number; limit?: number }) => api<DeviceChats>('devices_chats', a),
    /** Stage an image, a file or pasted text for the next message to a chat that runs on
     *  another PC; the id rides the send like a local attachment id. */
    attach: (a: { chatId: string; kind: 'image' | 'file' | 'text' | 'chat'; name: string; mime?: string; data?: string; path?: string; text?: string }) =>
      api<{ attachmentId: string; name?: string }>('devices_attach', a),
    /** Take back one staged attachment of a chat that runs on another PC. */
    discard: (chatId: string, attachmentId: string) => api<unknown>('devices_discard', { chatId, attachmentId }),
    /** The projects a computer last said it has (every one, not only those holding chats shown to this profile). */
    projects: (deviceUid: string) => api<DeviceChats>('devices_chats', { deviceUid, limit: 1 }).then((r) => r.projects),
    /** Ask a computer for its projects again (it only says them when this PC connects to it); what
     *  the sidebar and the new-chat page list follows. */
    refreshProjects: (deviceUid: string) => api<DeviceChats>('devices_projects_refresh', { deviceUid }).then((r) => r.projects),
    createChat: (a: { deviceUid: string; projectId: string; model?: string; effort?: string }) => api<{ chatId: string }>('devices_create_chat', a),
    /** Make a project on that computer: a board when it has a task board, else a folder. */
    createProject: (a: { deviceUid: string; title: string; description?: string; folderProjectId?: string }) =>
      api<{ projectId: string; kind: 'folder' | 'board' }>('devices_project_create', a),
    /** Pin a project there, or give a board the folder of one of that computer's folder projects. */
    setProject: (a: { deviceUid: string; projectId: string; pinned?: boolean; folderProjectId?: string }) => api<unknown>('devices_project_set', a),
    /** Show a mirrored chat to one more person on the PC that runs it, or stop. */
    shareChat: (a: { chatId: string; personId: string; shared: boolean }) => api<unknown>('devices_share_chat', a),
    /** Hand a mirrored chat to one of the profiles on the PC that runs it. */
    moveProfile: (a: { chatId: string; profileId: string }) => api<unknown>('devices_move_profile', a),
    /** Whether a chat can move to that PC now, and where it would open; refused in words. */
    moveCheck: (a: { chatId: string; deviceUid: string }) => api<MoveLanding>('devices_move_check', a),
    /** Move a chat to another PC, or here. Answers once it has begun; `MOVES_CHANGED` says the rest. */
    moveChat: (a: { chatId: string; deviceUid: string }) => api<ChatMove>('devices_move_chat', a),
    /** The moves this PC has a part in since Helm started. */
    moves: () => api<{ moves: ChatMove[] }>('devices_moves', {}),
    /** Ask the chat's home PC to offer one of its ports to this PC, the seat (loopback only, on both ends). */
    forwardOpen: (a: { chatId: string; port: number; title?: string }) => api<Forward>('devices_forward_open', a),
    /** Every port of a chat's home PC opened here at the seat now. */
    forwards: () => api<{ forwards: Forward[] }>('devices_forwards', {}).then((r) => (Array.isArray(r?.forwards) ? r.forwards : [])),
    forwardClose: (forwardId: string) => api<unknown>('devices_forward_close', { forwardId }),
    /** Every port of this PC that seats on other PCs have open now (the other PC's list of the same op). */
    forwardsHosted: () => api<{ forwards: Forward[] }>('devices_forwards_hosted', {}).then((r) => (Array.isArray(r?.forwards) ? r.forwards : [])),
    /** Stop sharing one of this PC's ports; the seat PC is told. */
    forwardHostedStop: (forwardId: string) => api<unknown>('devices_forward_hosted_stop', { forwardId }),
    /** Copy a file of a chat that runs on another PC to this PC; null when the person cancelled the dialog. */
    fileSave: (chatId: string, path: string) => api<{ path: string | null }>('devices_file_save', { chatId, path }).then((r) => r?.path ?? null),
    /** Opens a copy of another PC's file in this PC's default app. */
    fileOpen: (chatId: string, path: string) => api<null>('devices_file_open', { chatId, path }),
    /** The MCP tool servers set up on another PC, for Settings → MCP's "Copy from another PC":
     *  every secret value, saved secret id and credential-file path is already blanked there.
     *  An offline PC answers in words. */
    mcpList: (deviceUid: string) => api<{ servers: McpServer[] }>('devices_mcp_list', { deviceUid }),
    self: () => api<ThisDevice>('device_get', {}),
    rename: (name: string) => api<ThisDevice>('device_rename', { name }),
    /** The computer each profile's new chats start on; a profile with no entry starts them here. */
    newChatPcs: () =>
      api<unknown>('preference_get', { key: NEW_CHAT_PC_KEY }).then((v) =>
        Object.fromEntries(Object.entries(v && typeof v === 'object' ? v : {}).filter((e): e is [string, string] => typeof e[1] === 'string')),
      ),
    setNewChatPcs: (value: Record<string, string>) => api<unknown>('preference', { key: NEW_CHAT_PC_KEY, value }),
  };
}

export type DeviceOps = ReturnType<typeof deviceOps>;
