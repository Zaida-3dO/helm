// Settings → Hub → Groups, the parts that are plain logic: the check a group entry must pass
// before it is sent to the host (which checks the same again), the one-line text of each mode,
// and the list edits the form makes.

import type { GroupMode, NoteLog, SeenGroup, TelegramGroup } from '../../api/hub.ts';

export const GROUP_NAME_MAX = 40;
export const GROUP_INSTRUCTIONS_MAX = 8000;
export const GROUPS_MAX = 20;

export const MODES: GroupMode[] = ['mention', 'listen', 'capture', 'archive'];

const MODE_LABEL: Record<GroupMode, string> = { mention: 'Mention', listen: 'Listen', capture: 'Capture', archive: 'Archive' };

const MODE_TEXT: Record<GroupMode, string> = {
  mention: 'Answers only when someone mentions the bot or replies to it',
  listen: 'Reads everything, speaks when addressed or useful',
  capture: 'Reads everything, records what it should, acknowledges with a reaction',
  archive: 'Keeps every message for search; the bot never answers',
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
  return g.memoryAndBoard && g.mode !== 'mention' && g.mode !== 'archive';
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
  if (!MODES.includes(g.mode)) return 'Pick a mode: mention, listen, capture or archive.';
  if (chars(g.instructions) > GROUP_INSTRUCTIONS_MAX) return `The instructions are at most ${GROUP_INSTRUCTIONS_MAX.toLocaleString('en-US')} characters.`;
  if (g.noteLog) {
    if (g.mode !== 'capture') return 'noteLog only works in capture mode, which is the mode that records.';
    const why = noteLogProblem(g.noteLog);
    if (why) return why;
  }
  return null;
}

/** The fault in a log note's own settings, in the sentence the host's check uses for it, or null
 * when it is fine. The host checks the same again when the list is saved. */
function noteLogProblem(log: NoteLog): string | null {
  if (hasControl(log.path)) return 'noteLog path cannot hold a line break or a control character';
  const base = log.path.slice(Math.max(log.path.lastIndexOf('/'), log.path.lastIndexOf('\\')) + 1);
  // The extension as the host's path check sees it: a dot file is all stem, and nothing after the
  // last dot counts as the extension.
  const dot = base.startsWith('.') ? -1 : base.lastIndexOf('.');
  const absolute = /^[a-zA-Z]:[\\/]/.test(log.path) || log.path.startsWith('\\\\') || log.path.startsWith('/');
  if (!absolute || dot < 0 || base.slice(dot + 1).toLowerCase() !== 'md') return 'noteLog path must be an absolute path ending in .md';
  if (log.people.length < 1 || log.people.length > 4) return 'noteLog people must name 1 to 4 people';
  const seen: string[] = [];
  for (const p of log.people) {
    if (chars(p) > 20 || p.trim() === '' || p.trim() !== p) return 'noteLog each name must be 1 to 20 characters, with no space at its ends';
    if (/[^\p{Alphabetic} \-'']/u.test(p)) return "noteLog names may only hold letters, spaces, - or '";
    if (seen.includes(p)) return `noteLog ${p} is listed twice.`;
    seen.push(p);
  }
  if (log.scores.length < 1 || log.scores.length > 5 || !log.scores.every((s) => s >= 0 && s <= 10)) return 'noteLog scores must be 1 to 5 allowed values, each between 0 and 10';
  return null;
}

/** The log note as the form holds it before it is checked: the path, and the names and the scores
 * as one comma-separated line each. */
export interface NoteLogFields {
  path: string;
  people: string;
  scores: string;
}

/** A saved log note as the form shows it: the names and the scores, one comma-separated line
 * each. */
export function noteLogFields(log: NoteLog): NoteLogFields {
  return { path: log.path, people: log.people.join(', '), scores: log.scores.join(', ') };
}

/** The log note the form's fields hold: the names split on the commas, the scores read as
 * numbers. Blank fields are kept as they are so the check refuses them; scores left blank take
 * the default (0, 0.5 and 1). An entry that is not a number becomes NaN, which the check refuses,
 * so it is never saved. All three blank: no log note at all (`null`). */
export function noteLogFromFields(f: NoteLogFields): NoteLog | null {
  if (f.path.trim() === '' && f.people.trim() === '' && f.scores.trim() === '') return null;
  const scores = f.scores.trim() === '' ? [0, 0.5, 1] : f.scores.split(',').map((s) => (s.trim() === '' ? NaN : Number(s.trim())));
  return { path: f.path.trim(), people: f.people.split(',').map((s) => s.trim()), scores };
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
