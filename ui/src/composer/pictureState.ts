// The host's per-chat picture state (how many pictures each message makes, and the picture the next
// round starts from), kept here so a pick made on a picture in the transcript shows in the composer
// without a round trip through the chat.

import { useEffect, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import { pictureOps, type PictureState } from '../api/ops.ts';
import { useShell } from '../shell/context.ts';
import { toast } from '../ui/index.ts';

/** The key of the count of a new chat that has not started: the host answers the last count used. */
const DRAFT = '';

const states = new Map<string, PictureState>();
const listeners = new Set<() => void>();
const asked = new Set<string>();

export function putPictureState(chatId: string, next: PictureState) {
  states.set(chatId, next);
  listeners.forEach((l) => l());
}

function subscribe(l: () => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

export function words(e: unknown): string {
  return e instanceof Error ? e.message : typeof e === 'object' && e && 'message' in e ? String((e as { message: unknown }).message) : String(e);
}

/**
 * The chat's picture state: the count and the picked picture. Null until the host has answered.
 * A new chat that has not started (`chatId` null) has only the last count used, asked again each
 * time the composer opens since another chat may have changed it.
 */
export function usePictureState(chatId: string | null, enabled = true): PictureState | null {
  const { api } = useShell();
  const key = chatId ?? DRAFT;
  const state = useSyncExternalStore(subscribe, () => states.get(key) ?? null);
  useEffect(() => {
    if (!enabled) return;
    if (chatId !== null && (states.has(key) || asked.has(key))) return;
    asked.add(key);
    pictureOps(api)
      .state(chatId)
      .then((s) => putPictureState(key, s))
      .catch(() => asked.delete(key));
  }, [api, chatId, key, enabled]);
  return enabled ? state : null;
}

/** Make this picture the start of the chat's next round ("Edit this"), or clear the pick with `index: null`. */
export async function pickReference(api: Api, chatId: string, galleryId: string, index: number | null): Promise<boolean> {
  try {
    const r = await pictureOps(api).pickReference(chatId, galleryId, index);
    const was = states.get(chatId);
    if (was) putPictureState(chatId, { ...was, reference: r.galleryId !== null && r.index !== null ? { galleryId: r.galleryId, index: r.index } : null });
    else refreshPictureState(api, chatId);
    return true;
  } catch (e) {
    toast.show({ kind: 'error', text: words(e) });
    return false;
  }
}

/** Read the chat's state again: a round used the pick, so the host has cleared it. */
export function refreshPictureState(api: Api, chatId: string): void {
  pictureOps(api)
    .state(chatId)
    .then((s) => putPictureState(chatId, s))
    .catch(() => undefined);
}


/** A send used the pick (the host clears it when the round starts): drop it here without waiting. */
export function clearPictureReference(chatId: string): void {
  const was = states.get(chatId);
  if (was?.reference) putPictureState(chatId, { ...was, reference: null });
}
