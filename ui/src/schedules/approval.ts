// Where the Approve card for a schedule's program is. A chat stages the program, and it need not be
// the chat that made the schedule, so every chat holding a card is looked at: the card names the
// schedule by its id.

import type { Api } from '../api/client.ts';
import { consentOps } from '../api/consent.ts';
import { chatOps } from '../api/ops.ts';
import type { Schedule } from './api.ts';

/** The chat to open for the card waiting on this schedule, or null when none waits. */
export async function approvalChat(api: Api, s: Pick<Schedule, 'id' | 'definition'>): Promise<string | null> {
  const asks = (await chatOps(api).attention()).asks ?? [];
  // Each chat that asks, and where its card shows; the schedule's maker first.
  const shown = new Map<string, string>();
  const maker = s.definition.createdByChat;
  if (maker) shown.set(maker, maker);
  for (const a of asks) shown.set(a.chatId, a.shownIn);
  for (const [chatId, shownIn] of shown) {
    const pending = await consentOps(api).list(chatId).then((l) => l.pending ?? [], () => []);
    if (pending.some((c) => c.expiresAt > Date.now() && c.summary.includes(s.id))) return shownIn;
  }
  return null;
}
