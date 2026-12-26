// The pinned pages as plain data: this PC's grouped by the project they belong to, and the ones on
// other PCs, where the PC is a detail on a row and never a group of its own. Pins are de-duplicated by
// (PC, path). A PC whose hello named its profiles marks the pins of a profile acting for someone else
// as another person's; they stay in the list and open like any other (pins made before profiles
// existed, with no profile, count as the acting person's).

import type { PinnedPage, RemotePages } from './api.ts';
import type { DevicesList } from '../devices/api.ts';
import type { ProjectNode } from '../api/projects.ts';

/** Its file has changed since it was last on screen. */
export function isFresh(p: PinnedPage): boolean {
  return typeof p.changedAt === 'number' && p.seenAt !== undefined && p.changedAt > p.seenAt;
}

export type CoverKind = 'calendar' | 'chart' | 'tiles' | 'lines';

/** What the cover hints at, from the words of the page's title. */
export function coverKind(title: string): CoverKind {
  if (/\b(calendar|rota|timetable|week|month(ly)? plan|planner)\b/i.test(title)) return 'calendar';
  if (/\b(chart|visitors|usage|budget|spend|sales|stats|numbers|report|benchmark|audit|dashboard)/i.test(title)) return 'chart';
  if (/\b(choices|choose|options|gallery|pictures|photos|designs?|mock-?ups?|compare)/i.test(title)) return 'tiles';
  return 'lines';
}

export interface PageCard {
  page: PinnedPage;
  /** The chat the page belongs to, when it is still there. */
  chat: { id: string; title: string } | null;
}

export interface PageGroup {
  id: string;
  name: string;
  colour: string | null;
  cards: PageCard[];
}

const folderKey = (path: string) => path.replace(/^\\\\\?\\/, '').replaceAll('/', '\\').replace(/\\+$/, '').toLowerCase();

/**
 * This PC's pages under their project: their chat's, else the one whose folder holds the file. Groups
 * and pages keep the list's order; what belongs to no project comes last.
 */
export function groupPages(
  pages: readonly PinnedPage[],
  chats: readonly { id: string; title?: string | null; projectId?: string | null }[],
  projects: readonly Pick<ProjectNode, 'id' | 'name' | 'colour' | 'path'>[],
): PageGroup[] {
  const chatOf = new Map(chats.map((c) => [c.id, c]));
  const projectOf = new Map(projects.map((p) => [p.id, p]));
  const holding = (path: string) => {
    const key = folderKey(path);
    return projects.filter((p) => p.path && key.startsWith(`${folderKey(p.path)}\\`)).sort((a, b) => b.path!.length - a.path!.length)[0];
  };
  const groups = new Map<string, PageGroup>();
  const none: PageGroup = { id: '', name: 'Other pages', colour: null, cards: [] };
  for (const page of pages) {
    const chat = page.chatId ? chatOf.get(page.chatId) : undefined;
    const project = (chat?.projectId && projectOf.get(chat.projectId)) || holding(page.path);
    let g = none;
    if (project) {
      g = groups.get(project.id) ?? { id: project.id, name: project.name, colour: project.colour, cards: [] };
      groups.set(project.id, g);
    }
    g.cards.push({ page, chat: chat ? { id: chat.id, title: chat.title || 'Untitled chat' } : null });
  }
  if (none.cards.length === 0) return [...groups.values()];
  return groups.size > 0 ? [...groups.values(), none] : [{ ...none, name: 'Pinned' }];
}

export interface PageRow {
  page: PinnedPage;
  /** The PC that holds the pin; null for this PC's own. */
  device: { uid: string; name: string } | null;
  /** The pin belongs to a profile of another person on that PC: shown, but not the viewer's own. */
  otherPerson: boolean;
}

/** A PC whose pins could not be read, in words. */
export interface PageProblem {
  uid: string;
  name: string;
  message: string;
}

/** The merged list, and one line per PC that could not be read. `personId` is the hub person of
 *  the acting profile; null (no active profile, or an unlinked one) marks no pin as another's. */
export function mergePages(
  local: readonly PinnedPage[],
  remote: readonly RemotePages[],
  list: DevicesList | null,
  personId: string | null,
): { rows: PageRow[]; problems: PageProblem[] } {
  const rows: PageRow[] = local.map((p) => ({ page: p, device: null, otherPerson: false }));
  const problems: PageProblem[] = [];
  const ordered = [...remote].sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
  for (const d of ordered) {
    if (d.problem) {
      problems.push({ uid: d.deviceUid, name: d.name, message: d.problem.message });
      continue;
    }
    if (d.pages.length === 0) continue;
    let allowed: Set<string> | null = null;
    if (personId !== null) {
      const device = list?.devices.find((x) => x.uid === d.deviceUid) ?? null;
      if (device?.profiles) allowed = new Set(device.profiles.filter((p) => p.personId === personId).map((p) => p.profileId));
    }
    const seen = new Set<string>();
    for (const p of d.pages) {
      const otherPerson = allowed !== null && p.profileId !== '' && !allowed.has(p.profileId);
      const key = `${d.deviceUid}\u0000${p.path}`;
      if (seen.has(key)) continue;
      seen.add(key);
      rows.push({ page: p, device: { uid: d.deviceUid, name: d.name }, otherPerson });
    }
  }
  return { rows, problems };
}
