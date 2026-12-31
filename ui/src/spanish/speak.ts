// The card's and the lesson's speaker: the sound of a text, fetched once per session. The voice
// service is this computer's; the host refuses the call when there is none.

import type { EsOps } from './api.ts';

/** The sound already fetched this session, by voice, speed and text. */
const sounds = new Map<string, string>();

/** The wav of `text` as a data url, fetched and cached: a word is fetched once. */
export async function fetchSound(ops: EsOps, voice: string | undefined, text: string, slow: boolean): Promise<string> {
  const key = `${voice ?? ''} ${slow ? 'slow' : ''} ${text}`;
  const known = sounds.get(key);
  if (known) return known;
  const r = await ops.speak(text);
  const data = `data:audio/wav;base64,${r.bytes}`;
  sounds.set(key, data);
  return data;
}