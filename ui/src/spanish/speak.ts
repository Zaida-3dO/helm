// The sound of a Spanish text, fetched once a session: the host asks the voice service on this
// computer, the page only plays what it is handed. Slower is the player's speed, not another sound.

import type { EsOps } from './api.ts';

const sounds = new Map<string, string>();

/** The text as a `data:` address an `Audio` can play. */
export async function fetchSound(ops: EsOps, voice: string | undefined, text: string): Promise<string> {
  const key = `${voice ?? ''} ${text}`;
  const known = sounds.get(key);
  if (known) return known;
  const data = `data:audio/wav;base64,${(await ops.speak(text)).bytes}`;
  sounds.set(key, data);
  return data;
}
