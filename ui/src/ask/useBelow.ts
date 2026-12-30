// The cards of the chats that work under the open chat: the host says which chats those are (the
// attention summary's `asks`, each with the chat that shows it), and their cards are read and
// answered under the id of the chat that asked. Nothing is kept here: a card that is answered,
// or whose chat moves elsewhere, leaves with the host's next word.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { consentOps, type ConsentRequest } from '../api/consent.ts';
import { DEVICE_EVENTS, remoteChatOps } from '../api/devices.ts';
import { chatOps } from '../api/ops.ts';
import type { AskRow, AttentionSummary, Interaction, ThreadState } from '../api/types.ts';
import { useShell } from '../shell/context.ts';
import { asksBelow, newerCards, type Cards, type From } from './model.ts';

/** One chat below, and what it asks. */
export interface Below extends From {
  interactions: Interaction[];
  pending: ConsentRequest[];
}

export interface BelowView {
  below: Below[];
  /** Everything that can hold a card has been read. */
  read: boolean;
  refetch: () => void;
}

/** How long a burst of another computer's news waits before its cards are read again. */
const REMOTE_WAIT_MS = 400;

export function useBelow(chatId: string, remote: boolean): BelowView {
  const { api, bus } = useShell();
  const [rows, setRows] = useState<{ of: string; revision: number; list: AskRow[] } | null>(null);
  const [cards, setCards] = useState<ReadonlyMap<string, Cards>>(() => new Map());

  // Which chats below hold a card. For a chat of another computer, that computer is asked.
  useEffect(() => {
    let live = true;
    const apply = (list: AskRow[] | undefined, revision: number) =>
      live && setRows((was) => (was && was.of === chatId && was.revision > revision ? was : { of: chatId, revision, list: list ?? [] }));
    if (!remote) {
      const off = bus.on('attention', (e) => {
        const s = e.summary as AttentionSummary;
        apply(s.asks, s.revision);
      });
      chatOps(api)
        .attention()
        .then((s) => apply(s.asks, s.revision))
        .catch(() => apply([], 0));
      return () => {
        live = false;
        off();
      };
    }
    const read = () =>
      void remoteChatOps(api)
        .attention([chatId])
        .then((r) => apply(r.asks, 0))
        // An unreachable computer says nothing new: what shows stays, and it cannot be answered.
        .catch(() => live && setRows((was) => (was?.of === chatId ? was : { of: chatId, revision: 0, list: [] })));
    let timer: ReturnType<typeof setTimeout> | undefined;
    // One read per wait, however many events come: a busy computer sends them without a pause.
    const later = () => {
      timer ??= setTimeout(() => {
        timer = undefined;
        read();
      }, REMOTE_WAIT_MS);
    };
    read();
    const offs = [DEVICE_EVENTS.chats, DEVICE_EVENTS.devices].map((k) => bus.on(k, later));
    return () => {
      live = false;
      clearTimeout(timer);
      offs.forEach((off) => off());
    };
  }, [api, bus, chatId, remote]);

  const from = useMemo(() => asksBelow(rows?.of === chatId ? rows.list : [], chatId), [rows, chatId]);
  const key = from.map((f) => f.chatId).join(',');

  const read = useCallback(
    (id: string) => {
      const put = (next: Partial<Cards>) => setCards((was) => new Map(was).set(id, newerCards(was.get(id), next)));
      chatOps(api)
        .get(id)
        .then((g) => put({ thread: g.thread }))
        .catch(() => put({ thread: null }));
      consentOps(api, remote ? id : undefined)
        .list(id)
        .then((l) => put({ pending: Array.isArray(l.pending) ? l.pending : [] }))
        .catch(() => put({ pending: [] }));
    },
    [api, remote],
  );

  // Read each chat's cards when it joins, and keep them current while it stays.
  useEffect(() => {
    const ids = key ? key.split(',') : [];
    setCards((was) => new Map([...was].filter(([id]) => ids.includes(id))));
    if (ids.length === 0) return;
    const offs = [
      bus.on('thread', (e) => {
        const thread = e.thread as ThreadState;
        if (ids.includes(thread.chatId)) setCards((was) => new Map(was).set(thread.chatId, newerCards(was.get(thread.chatId), { thread })));
      }),
      bus.on('consent', (e) => {
        const id = (e as { chatId?: unknown }).chatId;
        if (typeof id === 'string' && ids.includes(id)) read(id);
      }),
    ];
    ids.forEach(read);
    return () => offs.forEach((off) => off());
  }, [bus, key, read]);

  const refetch = useCallback(() => (key ? key.split(',') : []).forEach(read), [key, read]);
  return useMemo(
    () => ({
      below: from.map((f) => ({ ...f, interactions: cards.get(f.chatId)?.thread?.interactions ?? [], pending: cards.get(f.chatId)?.pending ?? [] })),
      read: rows?.of === chatId && from.every((f) => cards.get(f.chatId)?.thread !== undefined && cards.get(f.chatId)?.pending !== undefined),
      refetch,
    }),
    [from, cards, rows, chatId, refetch],
  );
}
