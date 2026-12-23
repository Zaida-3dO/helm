// The sidebar's Library view, as the tile row and its More menu share it (the shape of
// `useTasksEntry`): how many items arrived since the Library was last opened, for the tile's
// badge, and opening the Library tab. Holding the entry also keeps the store listening for the
// host's Library events from start-up, so a chat's change offers Undo and an arrival notice offers
// to open the Library even while the tab has never been opened.

import { useEffect, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { libraryStoreFor, openLibrary } from './store.ts';

export interface LibraryEntry {
  /** Arrivals since the Library was last opened. */
  unseen: number;
  open: () => void;
}

export function useLibraryEntry(api: Api, bus: EventBus): LibraryEntry {
  const store = libraryStoreFor(api);
  const unseen = useSyncExternalStore(store.subscribe, () => store.snapshot().status?.unseen ?? 0);
  useEffect(() => {
    const detach = store.attach(bus);
    void store.refreshStatus();
    return detach;
  }, [store, bus]);
  return { unseen, open: () => void openLibrary(store) };
}
