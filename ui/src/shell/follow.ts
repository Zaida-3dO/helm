// What a `shell_open_chat` event does. The host always sends it when a chat starts another
// (a roll over, an agent's app_open_chat); when it carries `ifViewing`, the window is only to
// be moved while the user is still looking at that chat — otherwise the user gets a notice with
// an Open button, so a chat the app starts never pulls the window away mid-read. Events without
// `ifViewing` (the tray, the pet, a toast) always follow.

import type { ChatOps } from '../api/ops.ts';

export interface OpenEvent {
  chatId?: unknown;
  ifViewing?: unknown;
  title?: unknown;
  messageId?: unknown;
}

export type OpenDecision =
  /** `byPerson`: the person asked for this chat, so it may take the side panel's room. */
  | { kind: 'select'; chatId: string; messageId?: string; byPerson: boolean }
  | { kind: 'notice'; chatId: string; title: string | null };

/** Decide what to do with the event, given the chat currently on screen. */
export function decideOpen(event: OpenEvent, currentChatId: string | null): OpenDecision | null {
  const chatId = typeof event.chatId === 'string' && event.chatId !== '' ? event.chatId : null;
  if (!chatId) return null;
  const ifViewing = typeof event.ifViewing === 'string' && event.ifViewing !== '' ? event.ifViewing : null;
  if (ifViewing === null || ifViewing === currentChatId) {
    const messageId =
      typeof event.messageId === 'number' && Number.isFinite(event.messageId)
        ? String(event.messageId)
        : typeof event.messageId === 'string' && event.messageId !== ''
          ? event.messageId
          : undefined;
    return { kind: 'select', chatId, messageId, byPerson: ifViewing === null };
  }
  const title = typeof event.title === 'string' && event.title.trim() !== '' ? event.title : null;
  return { kind: 'notice', chatId, title };
}

/**
 * The window to open for a chat id. A session that rolled over is no longer where the chat lives:
 * when the stack names a newer session, that one opens — one window spans the whole stack, and a
 * message to land on is resolved across it. `latestId` is null when the chat never rolled over.
 */
export function openTarget(chatId: string, latestId: string | null | undefined): string {
  return typeof latestId === 'string' && latestId !== '' && latestId !== chatId ? latestId : chatId;
}

/** The session a chat id opens now ({@link openTarget}). Rejects when the chat is gone. */
export async function resolveChat(ops: Pick<ChatOps, 'get' | 'stack'>, chatId: string): Promise<string> {
  if ((await ops.get(chatId)).chat.stackId === null) return chatId;
  return openTarget(chatId, (await ops.stack(chatId)).latestId);
}

/** The draft of a chat, as far as carrying it between two sessions needs. */
export interface DraftHolder {
  draft: string;
  draftRevision: number;
}

/** What the successor's draft becomes when the old session still holds text of its own. */
export function mergedDraft(old: string, successor: string): string {
  if (successor.trim() === '' || old.includes(successor.trim())) return old;
  if (successor.includes(old.trim())) return successor;
  return `${successor}\n\n${old}`;
}

/**
 * Text typed into the old session's composer after the host moved its draft on (or in the last
 * moments before) is saved to the old session only, which is archived. When the window follows,
 * it goes on to the successor: into an empty draft as it is, over a draft that is the earlier
 * part of the same text, and after a draft that holds something else, never over it. The old
 * session's draft is emptied so a restored old chat does not offer it a second time. Resolves
 * true when something was carried.
 */
export async function carryDraft(
  from: string,
  to: string,
  load: (chatId: string) => Promise<DraftHolder>,
  save: (chatId: string, text: string, revision: number) => Promise<unknown>,
  now: () => number = Date.now,
): Promise<boolean> {
  try {
    const [old, next] = [await load(from), await load(to)];
    if (old.draft.trim() === '') return false;
    const text = mergedDraft(old.draft, next.draft);
    if (text !== next.draft) await save(to, text, Math.max(now(), next.draftRevision + 1));
    await save(from, '', Math.max(now(), old.draftRevision + 1));
    return true;
  } catch {
    return false;
  }
}

/** What the window needs to follow a roll over from the old session to its successor. */
export interface RollOverDeps<S extends Successor = Successor> {
  load: (chatId: string) => Promise<S>;
  /** Save every composer's unsaved text, so the old session holds what was typed. */
  flush: () => Promise<unknown>;
  saveDraft: (chatId: string, text: string, revision: number) => Promise<unknown>;
  /**
   * Move what is on screen (the transcript, the side panel, the selection) to the successor. It is
   * one synchronous step, so nothing closes or reloads in between.
   */
  move: (from: string, to: S) => void;
  wait?: (ms: number) => Promise<unknown>;
}

/** A chat as `chat_get` answers it, as far as following a roll over needs. */
export interface Successor {
  chat: DraftHolder & { prevSessionId: string | null; nextSessionId: string | null };
}

/** How often, and for how long, a successor another PC has not told this one about is asked for. */
const RETRY_MS = 250;
const RETRIES = 20;

const under = new Map<string, Promise<boolean>>();

/**
 * The window follows a roll over: any text typed in the old composer is saved and carried to the
 * successor, then everything on screen moves in one step. An agent starting a chat names its own
 * chat as the one being looked at too, so one of the two chats must say it is a roll over before
 * anything moves. Asked twice for the same pair while under way (the host's event and the old
 * chat's own record both say so), it runs once. Resolves true when the window's state was carried.
 */
export function followRollOver<S extends Successor>(event: OpenEvent, deps: RollOverDeps<S>): Promise<boolean> {
  const to = typeof event.chatId === 'string' && event.chatId !== '' ? event.chatId : null;
  const from = typeof event.ifViewing === 'string' && event.ifViewing !== '' ? event.ifViewing : null;
  if (!to || !from || to === from) return Promise.resolve(false);
  const pair = `${from}>${to}`;
  let going = under.get(pair);
  if (!going) under.set(pair, (going = follow(from, to, deps).finally(() => under.delete(pair))));
  return going;
}

async function follow<S extends Successor>(from: string, to: string, deps: RollOverDeps<S>): Promise<boolean> {
  const wait = deps.wait ?? ((ms: number) => new Promise((r) => setTimeout(r, ms)));
  let next: S | null = null;
  for (let tries = 0; !next; tries++) {
    try {
      next = await deps.load(to);
    } catch {
      if (tries >= RETRIES) return false;
      await wait(RETRY_MS);
    }
  }
  if (next.chat.prevSessionId !== from) {
    const old = await deps.load(from).catch(() => null);
    if (old?.chat.nextSessionId !== to) return false;
  }
  await deps.flush().catch(() => undefined);
  const draftOf = async (id: string) => (await deps.load(id)).chat;
  if (await carryDraft(from, to, draftOf, deps.saveDraft)) next = await deps.load(to).catch(() => next);
  deps.move(from, next!);
  return true;
}
