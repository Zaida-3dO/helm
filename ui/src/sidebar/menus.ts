// The chat and project menus as pure item lists,
// so the row "…", right-click, the top bar's "…" and tests all build the same menu. Items for ops
// the host has not shipped yet still appear; a refusal shows in the sidebar's error line.

import type { DeviceInfo } from '../devices/api.ts';
import type { MenuItem } from '../ui/index.ts';
import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import { CHAT_MAX_DEPTH, PROJECT_MAX_DEPTH } from './model.ts';
import { primaryFolderMenuItem } from '../newchat/menu.ts';
import { pickerProjects } from '../newchat/places.ts';

export const PROJECT_COLOURS = ['red', 'orange', 'yellow', 'green', 'teal', 'blue', 'purple', 'pink'] as const;

export interface ChatMenuActions {
  fork(): void;
  rename(): void;
  /** Compact the chat's context (the `chat_compact` op). */
  compact(): void;
  /** Hand the chat's work to a fresh chat (the `chat_roll_over` op), after a confirmation. */
  rollOver(): void;
  /** Show what the chat has used: tokens, estimated cost, weekly share. */
  cost(): void;
  /** Write the chat to a Markdown file under Documents (the `chat_export_markdown` op). */
  exportMarkdown(): void;
  moveTo(projectId: string): void;
  /** Label the chat with a profile (the `profiles_assign_chats` op). */
  moveToProfile?(profileId: string): void;
  /** Move the chat to another PC; absent while this PC is the only one. */
  moveToPc?(): void;
  /** Share the chat with a profile, or stop (the `profiles_share_chats` op). */
  shareWith?(profileId: string): void;
  nestUnder(chatId: string): void;
  topLevel(): void;
  toggleChildren(): void;
  markUnread(): void;
  pin(pinned: boolean): void;
  mute(muted: boolean): void;
  /** Left out for a chat another PC runs: its tags are set there. */
  setTags?: (tags: string[]) => void;
  editTags?: () => void;
  archive(): void;
  restore(): void;
  remove(): void;
}

export interface ChatMenuInput {
  row: SidebarRow;
  /** Every project, flat (for "Move to project", which lists boards only). */
  projects: ProjectNode[];
  /** Boards "Move to project" leaves out (the catch-all inbox). */
  hidden?: readonly string[];
  /** Rows held for the same group, for "Nest under…". */
  siblings: SidebarRow[];
  /** Depth of each held row's subtree below it (0 = no children). */
  heightOf: (chatId: string) => number;
  depthOf: (chatId: string) => number;
  expanded: boolean;
  view: 'projects' | 'activity' | 'archived';
  /** The profiles to move the chat between, current one marked; empty or absent: no entry. */
  profiles?: { id: string; name: string; current: boolean }[];
  /** The other profiles the chat can be shared with, ticked where it is; empty or absent: no entry. */
  shares?: { id: string; name: string; shared: boolean }[];
}

/** Valid "Nest under…" targets: same group and archived state, not itself or its descendants, and
 *  the moved subtree must stay within five levels. */
export function nestTargets(i: ChatMenuInput): SidebarRow[] {
  const descendants = new Set<string>();
  const kids = new Map<string, string[]>();
  for (const r of i.siblings) {
    if (!r.parentChatId) continue;
    kids.set(r.parentChatId, [...(kids.get(r.parentChatId) ?? []), r.chatId]);
  }
  const walk = (id: string) => {
    for (const k of kids.get(id) ?? []) {
      if (!descendants.has(k)) {
        descendants.add(k);
        walk(k);
      }
    }
  };
  walk(i.row.chatId);
  const height = i.heightOf(i.row.chatId);
  return i.siblings.filter(
    (r) =>
      r.chatId !== i.row.chatId &&
      r.chatId !== i.row.parentChatId &&
      !descendants.has(r.chatId) &&
      r.archived === i.row.archived &&
      r.groupProjectId === i.row.groupProjectId &&
      i.depthOf(r.chatId) + 1 + height <= CHAT_MAX_DEPTH,
  );
}

/** The tag that keeps a chat: tidying up neither lists nor archives it. */
export const LONG_LIVED = 'long-lived';

/** "Long lived" typed or listed by a person reads with a space; stored it is `long-lived`. */
export const tagLabel = (tag: string): string => tag.replace(/-/g, ' ');

function tagItems(tags: string[], a: ChatMenuActions): MenuItem[] {
  const set = a.setTags;
  if (!set || !a.editTags) return [];
  const kept = tags.includes(LONG_LIVED);
  return [
    { id: 'keep', label: kept ? 'Stop keeping as long lived' : 'Keep as long lived', onSelect: () => set(kept ? tags.filter((t) => t !== LONG_LIVED) : [...tags, LONG_LIVED]) },
    { id: 'tags', label: 'Tags…', onSelect: a.editTags },
  ];
}

/** The Tags prompt: the tags as one line, commas between. */
export function tagsPrompt(tags: string[], save: (tags: string[]) => Promise<unknown>) {
  return {
    title: 'Tags',
    label: 'Tags, separated by commas',
    value: tags.map(tagLabel).join(', '),
    onSave: async (v: string) => {
      await save(v.split(',').map((t) => t.trim()).filter(Boolean));
    },
  };
}

export function chatMenuItems(i: ChatMenuInput, a: ChatMenuActions): MenuItem[] {
  const r = i.row;
  const busy = r.status === 'starting' || r.status === 'running' || r.status === 'stopping';
  const archivedGroup = i.projects.find((p) => p.id === r.groupProjectId)?.archived ?? false;
  // Four groups, in the order a person reaches for them: carry the work on, shape the chat, hand
  // it to someone, put it away. A heading names the group; the items keep their order within it.
  const open: MenuItem[] = [
    { id: 'fork', label: 'Fork chat', shortcut: 'Ctrl+Shift+F', disabled: archivedGroup, onSelect: a.fork },
    // Rolling over needs the chat idle: the agent writes the hand-off in a turn of its own.
    { id: 'rollover', label: 'Roll over…', disabled: r.archived || busy || archivedGroup, onSelect: a.rollOver },
    // Compacting summarises the conversation so far to free context; not while a turn runs.
    { id: 'compact', label: 'Compact context', disabled: r.archived || busy, onSelect: a.compact },
  ];
  const organise: MenuItem[] = [
    { id: 'pin', label: r.pinned ? 'Unpin chat' : 'Pin chat', shortcut: 'Ctrl+Alt+P', onSelect: () => a.pin(!r.pinned) },
    { id: 'rename', label: 'Rename chat…', shortcut: 'Ctrl+Alt+R', onSelect: a.rename },
    { id: 'mute', label: r.muted ? 'Unmute chat' : 'Mute chat', onSelect: () => a.mute(!r.muted) },
    ...tagItems(r.tags ?? [], a),
    { id: 'unread', label: 'Mark as unread', shortcut: 'Ctrl+Shift+U', disabled: r.unread, onSelect: a.markUnread },
    {
      id: 'move',
      label: 'Move to project',
      disabled: r.archived || archivedGroup,
      submenu: pickerProjects(i.projects, false, r.groupProjectId, i.hidden)
        .map((p) => ({
          id: `move:${p.id}`,
          label: p.name,
          checked: p.id === r.groupProjectId,
          disabled: p.id === r.groupProjectId,
          onSelect: () => a.moveTo(p.id),
        })),
    },
    ...(a.moveToPc && !r.archived ? [{ id: 'pc', label: 'Move to another PC…', onSelect: a.moveToPc }] : []),
    { id: 'cost', label: 'Cost…', onSelect: a.cost },
  ];
  if (a.moveToProfile && i.profiles && i.profiles.length > 1) {
    const moveToProfile = a.moveToProfile;
    organise.push({
      id: 'profile',
      label: 'Move to profile',
      submenu: i.profiles.map((p) => ({ id: `profile:${p.id}`, label: p.name, checked: p.current, disabled: p.current, onSelect: () => moveToProfile(p.id) })),
    });
  }
  if (i.view !== 'activity') {
    const targets = nestTargets(i);
    organise.push({
      id: 'nest',
      label: 'Nest under…',
      disabled: targets.length === 0,
      submenu: targets.map((t) => ({ id: `nest:${t.chatId}`, label: t.title, onSelect: () => a.nestUnder(t.chatId) })),
    });
    if (r.parentChatId) organise.push({ id: 'top', label: 'Move to top level', onSelect: a.topLevel });
    if (r.hasChildren || i.siblings.some((s) => s.parentChatId === r.chatId)) {
      organise.push({ id: 'children', label: i.expanded ? 'Collapse started chats' : 'Expand started chats', onSelect: a.toggleChildren });
    }
  }
  const share: MenuItem[] = [{ id: 'export', label: 'Export as Markdown', onSelect: a.exportMarkdown }];
  if (a.shareWith && i.shares && i.shares.length > 0) {
    const shareWith = a.shareWith;
    share.unshift({
      id: 'share',
      label: 'Share with',
      submenu: i.shares.map((p) => ({ id: `share:${p.id}`, label: p.name, checked: p.shared, onSelect: () => shareWith(p.id) })),
    });
  }
  const archive: MenuItem[] = r.archived
    ? [
        { id: 'restore', label: 'Restore chat', onSelect: a.restore },
        { id: 'delete', label: 'Delete permanently…', danger: true, disabled: busy, onSelect: a.remove },
      ]
    : [{ id: 'archive', label: 'Archive chat', shortcut: 'Ctrl+Shift+Backspace', onSelect: a.archive }];
  return [
    { id: 'g-open', heading: 'Open' },
    ...open,
    { id: 'g-organise', heading: 'Organise' },
    ...organise,
    { id: 'g-share', heading: 'Share' },
    ...share,
    { id: 'g-archive', heading: 'Archive' },
    ...archive,
  ];
}

export interface ProjectMenuActions {
  newChat(): void;
  pin(pinned: boolean): void;
  rename(): void;
  changeIcon(): void;
  /** One line (at most 200 characters) that tells agents what the project is for. */
  editDescription(): void;
  /** What every new chat on the project does first (several lines, at most 4,000 characters). */
  editStartup(): void;
  /** The PC the project's new chats start on; null leaves it to each person's own setting. */
  setDevice(uid: string | null): void;
  /** Show what every chat inside has used. */
  cost(): void;
  nestUnder(projectId: string): void;
  topLevel(): void;
  archive(): void;
  restore(): void;
  /** Hide the project and refuse new work in it; reopened from Settings → Projects. */
  close(): void;
  colour(c: string | null): void;
  customColour(): void;
}

/** Valid "Nest under…" targets for a project: not itself or its subtree, three levels at most with
 *  its own subtree counted. */
export function projectNestTargets(p: ProjectNode, all: ProjectNode[]): ProjectNode[] {
  const byId = new Map(all.map((x) => [x.id, x]));
  const depth = (x: ProjectNode): number => {
    let d = 0;
    let cur = x.parentId ? byId.get(x.parentId) : undefined;
    const seen = new Set([x.id]);
    while (cur && !seen.has(cur.id)) {
      seen.add(cur.id);
      d++;
      cur = cur.parentId ? byId.get(cur.parentId) : undefined;
    }
    return d;
  };
  const sub = new Set<string>([p.id]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const x of all) if (x.parentId && sub.has(x.parentId) && !sub.has(x.id)) (sub.add(x.id), (grew = true));
  }
  const height = (id: string): number => {
    const kids = all.filter((x) => x.parentId === id && x.id !== id);
    return kids.length === 0 ? 0 : 1 + Math.max(...kids.map((k) => height(k.id)));
  };
  const h = height(p.id);
  return all.filter((x) => !sub.has(x.id) && !x.archived && x.id !== p.parentId && depth(x) + 1 + h <= PROJECT_MAX_DEPTH);
}

/** "Default device": offered once there is another PC, or while one is set. */
function deviceMenuItems(p: ProjectNode, pcs: readonly DeviceInfo[], a: ProjectMenuActions): MenuItem[] {
  if (pcs.length < 2 && !p.defaultDevice) return [];
  const choice = (uid: string | null, label: string) => ({ id: `device:${uid ?? 'none'}`, label, checked: (p.defaultDevice ?? null) === uid, onSelect: () => a.setDevice(uid) });
  return [{ id: 'device', label: 'Default device', submenu: [choice(null, 'None'), ...pcs.map((d) => choice(d.uid, d.isSelf ? `${d.name} (this PC)` : d.name))] }];
}

export function projectMenuItems(p: ProjectNode, all: ProjectNode[], a: ProjectMenuActions, pcs: readonly DeviceInfo[] = []): MenuItem[] {
  const targets = projectNestTargets(p, all);
  const items: MenuItem[] = [
    { id: 'new', label: 'New chat', disabled: p.archived, onSelect: a.newChat },
    { id: 'pin', label: p.pinned ? 'Unpin project' : 'Pin project', disabled: p.archived, onSelect: () => a.pin(!p.pinned) },
    { id: 'rename', label: 'Rename project…', onSelect: a.rename },
    primaryFolderMenuItem(p),
    ...deviceMenuItems(p, pcs, a),
    { id: 'icon', label: 'Change icon…', onSelect: a.changeIcon },
    { id: 'description', label: 'Edit description…', onSelect: a.editDescription },
    {
      id: 'startup',
      label: p.startupInstructions ? 'Edit startup instructions… (set)' : 'Edit startup instructions…',
      onSelect: a.editStartup,
    },
    { id: 'cost', label: 'Cost…', onSelect: a.cost },
    {
      id: 'nest',
      label: 'Nest under…',
      disabled: targets.length === 0,
      submenu: targets.map((t) => ({ id: `nest:${t.id}`, label: t.name, onSelect: () => a.nestUnder(t.id) })),
    },
  ];
  if (p.parentId) items.push({ id: 'top', label: 'Move to top level', onSelect: a.topLevel });
  items.push(
    p.archived
      ? { id: 'restore', label: 'Restore project', onSelect: a.restore }
      : { id: 'archive', label: 'Archive project…', onSelect: a.archive },
    { id: 'close', label: 'Close project…', onSelect: a.close },
    {
      id: 'colour',
      label: 'Colour',
      separator: true,
      submenu: [
        { id: 'colour:none', label: 'No colour', checked: p.colour === null, onSelect: () => a.colour(null) },
        ...PROJECT_COLOURS.map((c) => ({
          id: `colour:${c}`,
          label: c[0]!.toUpperCase() + c.slice(1),
          checked: p.colour === c,
          onSelect: () => a.colour(c),
        })),
        { id: 'colour:custom', label: 'Custom…', separator: true, checked: p.colour?.startsWith('#') === true, onSelect: a.customColour },
      ],
    },
  );
  return items;
}
