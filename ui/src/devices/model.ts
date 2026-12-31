// Devices as plain data: the household's computers in order, how one reads in a picker, and
// how another computer's chat records become the rows and projects the sidebar draws. No React,
// so the rules are tested under node:test.

import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import { isLocalModelId } from '../state/localModel.ts';
import { rowAttention } from '../sidebar/status.ts';
import { lastSeenMs } from '../profiles/model.ts';
import type { DeviceInfo, DevicesList, RemoteChatRecord, RemoteProject } from './api.ts';

/** The other computers of the household, A to Z. */
export function otherDevices(list: DevicesList | null): DeviceInfo[] {
  return (list?.devices ?? []).filter((d) => d.uid !== list!.self).sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
}

/** The other computer a profile's new chats start on; null for this one, and when the one that was
 *  picked has left the household. */
export function newChatDevice(list: DevicesList | null, pcs: Readonly<Record<string, string>>, profileId: string | null): DeviceInfo | null {
  const uid = profileId === null ? undefined : pcs[profileId];
  return otherDevices(list).find((d) => d.uid === uid) ?? null;
}

/** The PC a project's new chats start on, when it names one that is still in the household. */
export function projectPc(list: DevicesList | null, project: Pick<ProjectNode, 'defaultDevice'> | undefined): DeviceInfo | null {
  return list?.devices.find((d) => d.uid === project?.defaultDevice) ?? null;
}

/**
 * The PC a chat's row should name; null for no mark. `host` is the other PC that runs it, or null
 * for this one. Under a project with a default device only a chat that runs somewhere else is
 * marked; without one, a chat that runs on another PC is.
 */
export function chatPcMark(list: DevicesList | null, project: Pick<ProjectNode, 'defaultDevice'> | undefined, host: string | null): string | null {
  const usual = projectPc(list, project)?.uid;
  if (usual === undefined) return host;
  const runs = host ?? list!.self;
  return runs === usual ? null : runs;
}

/** This PC first, then the others A to Z. */
export function menuOrder(list: DevicesList): DeviceInfo[] {
  return [...list.devices.filter((d) => d.uid === list.self), ...otherDevices(list)];
}

/** The line under a computer in a picker: "This PC", "Off since 14:02", or why it takes no chats. */
export function stateText(d: Pick<DeviceInfo, 'online' | 'lastSeenAt' | 'isSelf' | 'run'>, now: number): string | null {
  if (d.isSelf) return 'This PC';
  if (d.online) return d.run ? null : "Doesn't run chats for other PCs";
  const seen = lastSeenMs(d.lastSeenAt);
  if (seen === null) return 'Off';
  const sameDay = new Date(seen).toDateString() === new Date(now).toDateString();
  const when = new Date(seen);
  return `Off since ${sameDay ? when.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' }) : when.toLocaleDateString()}`;
}

/** A project node for the sidebar from another computer's project list. */
export function remoteProject(p: RemoteProject, chatCount: number, createdAt = 0): ProjectNode {
  return {
    id: p.id,
    kind: p.kind === 'board' ? 'board' : 'folder',
    name: p.name,
    path: p.path || null,
    parentId: null,
    parentSource: null,
    description: null,
    defaultDevice: null,
    startupInstructions: null, startupFiles: [], startupServers: [],
    icon: null,
    colour: p.colour,
    pinned: p.pinned === true,
    collapsed: false,
    position: null,
    archived: false,
    closed: false,
    board: null,
    primaryFolderProjectId: p.folderId || null,
    chatCount,
    createdAt,
    revision: 0,
  };
}

/** One of another computer's chats as a sidebar row. It sits under the board it shows under
 *  there when it has one, and under its folder when it has none. */
export function remoteRow(c: RemoteChatRecord, hasChildren: boolean): SidebarRow {
  const unread = c.unread.markToken !== null || c.unread.completionId !== null;
  return {
    chatId: c.id,
    title: c.title,
    groupProjectId: c.boardId ?? c.projectId,
    folderProjectId: c.projectId,
    folderPath: c.cwd,
    depth: 0,
    parentChatId: c.parentChatId,
    hasChildren,
    // The chat's own open item, kept in its record there: expanded over there is expanded here.
    expanded: c.sidebarState?.expanded === true,
    status: c.status,
    attention: rowAttention({ status: c.status, unread, lingering: false, pinned: c.pinned }),
    pinned: c.pinned,
    unread,
    muted: c.muted,
    ...(c.tags?.length ? { tags: c.tags } : {}),
    stalled: c.stalled,
    local: isLocalModelId(c.model),
    model: c.model,
    localAhead: c.localAhead,
    hasDraft: c.draft.trim() !== '',
    lastActivityAt: c.lastActivityAt,
    archived: c.archived,
    // The manual order set on its home PC (drags there included), so the copy sorts the same.
    position: c.position ?? null,
    createdAt: c.createdAt,
    updatedAt: c.updatedAt,
    revision: c.revision,
    // The hover summary made on the PC that runs the chat rides its record.
    ...(c.summary
      ? { summary: c.summary, ...(c.summaryAt != null ? { summaryAt: c.summaryAt } : {}) }
      : {}),
  };
}

/** The profiles on that computer, for "Move to profile" on one of its chats: the profile
 *  linked to the chat's person is the current one. No entry when its hello listed none. */
export function remoteProfileChoices(device: DeviceInfo, chat: RemoteChatRecord): { id: string; name: string; current: boolean }[] {
  return (device.profiles ?? []).map((p) => ({
    id: p.profileId,
    name: p.name,
    current: !!p.personId && !!chat.personId && p.personId === chat.personId,
  }));
}

/** The people on that computer the chat can be shared with, ticked where it already is. The
 *  person who owns it is left out; it is their chat. */
export function remoteShareChoices(device: DeviceInfo, chat: RemoteChatRecord): { id: string; name: string; shared: boolean }[] {
  const shared = new Set(chat.sharedWithPeople ?? []);
  return (device.people ?? [])
    .filter((p) => p.personId !== chat.personId)
    .map((p) => ({ id: p.personId, name: p.person, shared: shared.has(p.personId) }));
}

/** The groups only other computers have, as far as they are drawn: those that hold a chat in the current view, hold the open
 *  chat, or are pinned boards — the same rule as for this PC's own groups: a board pinned over
 *  there keeps its place here while empty (a pinned folder does not; a folder is only ever where
 *  chats run). What finally shows is still the sidebar's own decision, so an empty pinned board
 *  hides itself in the archived view just as a local one does. */
export function shownRemoteGroups(projects: readonly ProjectNode[], rows: readonly SidebarRow[], selectedChatId: string | null): ProjectNode[] {
  const groups = new Set(rows.map((r) => r.groupProjectId));
  const selectedGroup = selectedChatId ? rows.find((r) => r.chatId === selectedChatId)?.groupProjectId : undefined;
  const shown = projects.filter((p) => p.chatCount > 0 || groups.has(p.id) || p.id === selectedGroup || (p.pinned && p.kind === 'board'));
  // A shown board keeps the folder it starts its chats in, even when that folder holds no chat here:
  // without it the board reads as having no folder, and its header offers "Set folder". An empty
  // folder group is not drawn, by the sidebar's own rule.
  const kept = new Set(shown.map((p) => p.id));
  const folders = new Set(shown.map((p) => (p.kind === 'board' ? p.primaryFolderProjectId : null)).filter((id): id is string => !!id));
  return projects.filter((p) => kept.has(p.id) || folders.has(p.id));
}

/**
 * The rows and projects for the other computers' chats. A chat whose project no computer listed
 * gets one made from the name the chat carries, so no chat is left without a group — the same for
 * the board it shows under. Such a group has no entry in `owners`: a computer leaves out a board
 * that is closed, archived or off its task board, so nothing is known of its folder, and it takes
 * no new chat.
 */
export function remoteList(chats: readonly RemoteChatRecord[], projects: readonly RemoteProject[]): { rows: SidebarRow[]; projects: ProjectNode[]; owners: ReadonlyMap<string, string> } {
  const parents = new Set(chats.map((c) => c.parentChatId).filter((p): p is string => !!p));
  const rows = chats.map((c) => remoteRow(c, parents.has(c.id)));
  const known = new Map(projects.map((p) => [p.id, p]));
  for (const c of chats) {
    if (!known.has(c.projectId)) {
      known.set(c.projectId, { id: c.projectId, name: c.projectName ?? 'Chats', colour: c.projectColour ?? null, kind: 'folder' });
    }
    if (c.boardId && !known.has(c.boardId)) {
      known.set(c.boardId, { id: c.boardId, name: c.boardName ?? 'Boards', colour: c.boardColour ?? null, kind: 'board' });
    }
  }
  const counts = new Map<string, number>();
  for (const r of rows) if (!r.archived) counts.set(r.groupProjectId, (counts.get(r.groupProjectId) ?? 0) + 1);
  const nodes = [...known.values()].map((p) => remoteProject(p, counts.get(p.id) ?? 0));
  return { rows, projects: nodes, owners: new Map(projects.flatMap((p) => (p.deviceUid ? [[p.id, p.deviceUid] as const] : []))) };
}
