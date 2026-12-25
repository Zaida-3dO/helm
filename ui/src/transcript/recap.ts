// The recap under a settled turn's final reply, worked out from the rows alone (no model call): how
// much of its checklist got done, how many files it edited and which pictures it showed. A turn gets
// one when it kept a checklist, or edited or showed something in three or more tool steps. How long
// it took and in how many steps is the work group's line to say.

import type { MessageRow } from '../api/types.ts';
import type { SlotContext } from './slots.ts';
import { galleryRef } from './cards.ts';
import { turnChecklist } from './checklist.ts';
import type { Todo } from './todos.ts';
import { toolKind, toolStatus, toolTarget } from './toolKinds.ts';

/** Tool steps a turn needs for a recap when it kept no checklist. */
export const RECAP_MIN_STEPS = 3;

export interface Recap {
  /** The checklist as the turn left it, with its unfinished steps. */
  checklist: Todo[] | null;
  /** Different files the turn edited. */
  files: number;
  /** The picture galleries the turn showed, in order. */
  galleries: { galleryId: string; count: number }[];
}

/** The recap for one turn's rows (everything after its opening message), or null when it is too small to need one or has nothing to say. */
export function buildRecap(work: readonly MessageRow[]): Recap | null {
  const tools = work.filter((r) => r.role === 'toolResult');
  const checklist = turnChecklist(work);
  if (!checklist && tools.length < RECAP_MIN_STEPS) return null;
  const edited = new Set<string>();
  for (const r of tools) {
    if (toolKind(r.toolName) === 'edit' && toolStatus(r) !== 'failed') edited.add(toolTarget(r) ?? `row:${r.id}`);
  }
  const galleries: Recap['galleries'] = [];
  for (const r of tools) {
    const g = galleryRef(r);
    if (g) galleries.push(g);
  }
  if (!checklist && edited.size === 0 && galleries.length === 0) return null;
  return {
    checklist,
    files: edited.size,
    galleries,
  };
}

/** How many pictures the turn showed. */
export function pictureCount(recap: Pick<Recap, 'galleries'>): number {
  return recap.galleries.reduce((n, g) => n + g.count, 0);
}

/** The chat that holds a recap's pictures: the session that wrote the reply, not the window's chat. */
export function recapPictureChat(ctx: Pick<SlotContext, 'sessionId'>): string {
  return ctx.sessionId;
}
