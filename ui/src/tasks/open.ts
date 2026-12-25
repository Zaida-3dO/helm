// Opening Tasks, and the one store behind it. The store outlives the view: closing Tasks keeps what
// was read, and the next show reads again.

import type { Api } from '../api/client.ts';
import { panelStore } from '../panel/registry.ts';
import { BoardReader, remoteBoardOps } from './reader.ts';
import { TasksStore } from './store.ts';

/** One store per board: this PC's, plus one per mirrored chat whose board lives on the PC that
 * runs it. The stores outlive the view. */
const stores = new Map<string, TasksStore>();

/** The store behind Tasks. With a mirrored chat's id its reads go to the board set up on the
 * PC that runs that chat, and never carry that board's address or token. */
export function tasksStoreFor(api: Api, remoteChatId?: string | null): TasksStore {
  const key = remoteChatId ?? '';
  let store = stores.get(key);
  if (!store) {
    store = remoteChatId
      ? new TasksStore(
          api,
          Date.now,
          new BoardReader(remoteBoardOps(api, remoteChatId)),
          () => api<{ url: string; hasToken: boolean }>('devices_board_connection', { chatId: remoteChatId }),
        )
      : new TasksStore(api);
    stores.set(key, store);
  }
  return store;
}

/** The mirrored chat whose board Tasks shows; none for this PC's own. */
let shownFor: string | undefined;
const watchers = new Set<() => void>();

export const tasksShownFor = {
  get: (): string | undefined => shownFor,
  subscribe: (l: () => void): (() => void) => {
    watchers.add(l);
    return () => void watchers.delete(l);
  },
};

/**
 * Open Tasks, on one item or on the whole board. With a mirrored chat's id it reads that chat's
 * PC's board.
 */
export function openTasks(api: Api, itemId?: string, remoteChatId?: string | null): void {
  shownFor = remoteChatId ?? undefined;
  const store = tasksStoreFor(api, shownFor);
  if (itemId) store.openDrawer(itemId);
  else store.closeDrawer();
  for (const l of [...watchers]) l();
  panelStore.openPlace('tasks');
}
