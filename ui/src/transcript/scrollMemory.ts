// Where the reader was in the last few chats they left, for a few minutes: coming back lands there.
// A chat left at its newest message is not held, since it opens there anyway.

import type { Anchor } from './virtual.ts';

export const KEPT_CHATS = 5;
export const KEPT_MS = 5 * 60_000;

export class ScrollMemory {
  /** Oldest first. */
  private readonly spots = new Map<string, { anchors: readonly Anchor[]; at: number }>();

  /** `anchors` is null (or empty) for a reader following the newest message. */
  leave(chatId: string, anchors: readonly Anchor[] | null, now: number): void {
    this.spots.delete(chatId);
    if (!anchors?.length) return;
    this.spots.set(chatId, { anchors, at: now });
    if (this.spots.size > KEPT_CHATS) this.spots.delete(this.spots.keys().next().value!);
  }

  /** A chat goes on under another id: the place left in it goes with it. */
  carry(from: string, to: string): void {
    const spot = this.spots.get(from);
    if (!spot) return;
    this.spots.delete(from);
    this.spots.set(to, spot);
  }

  recall(chatId: string, now: number): readonly Anchor[] | null {
    const spot = this.spots.get(chatId);
    return spot && now - spot.at <= KEPT_MS ? spot.anchors : null;
  }
}

/** The first message row among the anchors, to read the page around it; null when none is one. */
export function anchorRow(anchors: readonly Anchor[] | null): number | null {
  for (const a of anchors ?? []) {
    const m = /^r:(\d+)$/.exec(a.key);
    if (m) return Number(m[1]);
  }
  return null;
}

export const scrollMemory = new ScrollMemory();
