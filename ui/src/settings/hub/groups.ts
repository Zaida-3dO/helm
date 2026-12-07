// Settings → Hub → Groups, the parts that are plain logic: the check a group entry must pass
// before it is sent to the host (which checks the same again), the one-line text of each mode,
// and the list edits the form makes.

import type { GroupMode, SeenGroup, TelegramGroup } from '../../api/hub.ts';

export const GROUP_NAME_MAX = 40;
export const GROUP_INSTRUCTIONS_MAX = 8000;
export const GROUPS_MAX = 20;

export const MODES: GroupMode[] = ['mention', 'listen', 'capture'];

const MODE_LABEL: Record<GroupMode, string> = { mention: 'Mention', listen: 'Listen', capture: 'Capture' };

const MODE_TEXT: Record<GroupMode, string> = {
  mention: 'Answers only when someone mentions the bot or replies to it',
  listen: 'Reads everything, speaks when addressed or useful',
  capture: 'Reads everything, records what it should, acknowledges with a reaction',
};

export function modeLabel(mode: GroupMode): string {
  return MODE_LABEL[mode];
}

export function modeText(mode: GroupMode): string {
  return MODE_TEXT[mode];
}

/** Whether the group's chat reaches the shared memories and the board, as the host decides it:
 * only a listen or capture group with the switch on. */
export function mayUseMemoryAndBoard(g: TelegramGroup): boolean {
  return g.memoryAndBoard && g.mode !== 'mention';
}

/** Characters as the host counts them: a pair of UTF-16 units that make one character count once. */
function chars(s: string): number {
  return [...s].length;
}

function hasControl(s: string): boolean {
  for (const c of s) {
    const n = c.codePointAt(0) ?? 0;
    if (n < 0x20 || (n >= 0x7f && n < 0xa0)) return true;
  }
  return false;
}

/**
 * What is wrong with one group entry, in a plain sentence, or null when it is fine.
 * `others` is the rest of the list: the entries other than the one being checked.
 */
export function groupProblem(g: TelegramGroup, others: TelegramGroup[]): string | null {
  const id = g.groupId.trim();
  if (!/^-[0-9]{1,19}$/.test(id)) return 'The group id is a negative whole number, such as -1001234567890.';
  if (others.some((o) => o.groupId.trim() === id)) return 'That group id is already in the list.';
  const name = g.name.trim();
  if (name === '') return 'Give the group a name.';
  if (chars(name) > GROUP_NAME_MAX) return `The name is at most ${GROUP_NAME_MAX} characters.`;
  if (hasControl(name)) return 'The name cannot contain control characters.';
  if (!MODES.includes(g.mode)) return 'Pick a mode: mention, listen or capture.';
  if (chars(g.instructions) > GROUP_INSTRUCTIONS_MAX) return `The instructions are at most ${GROUP_INSTRUCTIONS_MAX.toLocaleString('en-US')} characters.`;
  return null;
}

/** An entry with its id and name trimmed, as it is saved. */
export function tidyGroup(g: TelegramGroup): TelegramGroup {
  return { ...g, groupId: g.groupId.trim(), name: g.name.trim() };
}

export function blankGroup(): TelegramGroup {
  return { groupId: '', name: '', mode: 'mention', instructions: '', enabled: true, memoryAndBoard: false };
}

/** A group the hub sent, as a form to fill in: its id and its title (cut to the name length). */
export function groupFromSeen(s: SeenGroup): TelegramGroup {
  return { ...blankGroup(), groupId: s.groupId, name: [...s.title].filter((c) => !hasControl(c)).slice(0, GROUP_NAME_MAX).join('').trim() };
}

/** Seen groups that are not in the list yet, newest first. */
export function unsetSeen(seen: SeenGroup[], groups: TelegramGroup[]): SeenGroup[] {
  return seen.filter((s) => !groups.some((g) => g.groupId === s.groupId)).sort((a, b) => b.lastAt - a.lastAt);
}

/** The list after saving `entry`: it replaces the entry that had id `was`, or is added at the end when `was` is null. */
export function withGroup(groups: TelegramGroup[], was: string | null, entry: TelegramGroup): TelegramGroup[] {
  const next = tidyGroup(entry);
  if (was === null) return [...groups, next];
  return groups.map((g) => (g.groupId === was ? next : g));
}

export function withoutGroup(groups: TelegramGroup[], groupId: string): TelegramGroup[] {
  return groups.filter((g) => g.groupId !== groupId);
}
