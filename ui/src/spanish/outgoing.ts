// What the reader types in Spanish, on its way to the agent: the host has the chat's own model put it
// into English, and the message goes with both. The bubble keeps the Spanish.

import type { Api } from '../api/client.ts';
import type { TypedEnglish } from '../api/generated/index.ts';
import { toast } from '../ui/toasts.ts';
import { esOps } from './api.ts';

/** The English to send along with a message; undefined when it goes as it was typed. Never keeps a
 * message from being sent. */
export async function englishOf(api: Api, chatId: string, text: string): Promise<TypedEnglish | undefined> {
  if (!text.trim()) return undefined;
  const e = await esOps(api)
    .english(chatId, text)
    .catch(() => null);
  if (e?.failed) toast.show({ kind: 'info', text: 'Your message could not be put into English, so it went as you typed it.' });
  return e?.english ? { text: e.english, rough: e.rough } : undefined;
}
