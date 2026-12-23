// The graphics-card hold as the composer sees it: a chat's note (set through the app_gpu tool) that
// the card is in use, so sending to a chat on a local model would reload the model server, and
// sending to a picture chat would put ComfyUI on the card, and spoil the work. It warns and never
// blocks. Pure, so it is tested without a window.

import type { LockView } from '../gpu/api.ts';

export interface GpuHold {
  reason: string;
  /** When it ends by itself, in ms since the epoch. */
  until: number;
}

/** The hold in force at `now`, or null: none set, or one that has run out. */
export function activeHold(view: Pick<LockView, 'holdReason' | 'holdUntil'> | null, now: number): GpuHold | null {
  if (!view || !view.holdReason || view.holdUntil === undefined || view.holdUntil <= now) return null;
  return { reason: view.holdReason, until: view.holdUntil };
}

/** What a send in this chat puts on the graphics card: its local model (by name where it is
 * known), or for a picture chat the picture it makes. */
export interface HoldTarget {
  name?: string | null;
  picture?: boolean;
}

/** The banner's line, and the question's sentence. */
export function holdSentence(hold: GpuHold, target: HoldTarget = {}): string {
  if (target.picture) return `${hold.reason}: sending makes a picture${target.name ? ` with ${target.name}` : ''} on the graphics card`;
  return `${hold.reason}: sending will reload ${target.name || 'the local model'}`;
}

/** The question asked before the first send while the hold is in force. */
export function holdQuestion(target: HoldTarget = {}): string {
  if (target.picture) return 'Send and make a picture?';
  return `Send and reload ${target.name || 'the local model'}?`;
}
