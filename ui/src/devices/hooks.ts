// React access to the devices store and to another computer's chat list.

import { useEffect, useMemo, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import { DEVICE_EVENTS } from '../api/devices.ts';
import type { EventBus } from '../api/events.ts';
import type { ChatRecord } from '../api/types.ts';
import { deviceOps, type DeviceInfo } from './api.ts';
import { composerFor, remoteChatState, remoteHostOf, type RemoteChatState, type RemoteComposer } from './state.ts';
import { devicesStoreFor, RemoteList, type DevicesSnapshot, type DevicesStore, type RemoteListSnapshot } from './store.ts';

/** The one store for this app, started, and its latest snapshot. */
export function useDevices(api: Api, bus: EventBus): { store: DevicesStore; snap: DevicesSnapshot } {
  const store = devicesStoreFor(api, bus);
  useEffect(() => {
    store.start();
  }, [store]);
  const snap = useSyncExternalStore(store.subscribe, () => store.snapshot);
  return { store, snap };
}

/** A chat that runs on another device, as the chat view needs it. */
export interface RemoteView {
  uid: string;
  device: DeviceInfo | null;
  state: RemoteChatState;
  composer: RemoteComposer;
}

/** The device a chat runs on and how it reads right now; null for a chat that runs here. */
export function useRemoteChat(api: Api, bus: EventBus, chat: Pick<ChatRecord, 'hostDeviceId'> | null): RemoteView | null {
  const { snap } = useDevices(api, bus);
  const uid = remoteHostOf(chat, snap.list, snap.selfUid);
  return useMemo(() => {
    if (!uid) return null;
    const device = snap.list?.devices.find((d) => d.uid === uid) ?? null;
    const state = remoteChatState(device, Date.now(), !snap.list);
    return { uid, device, state, composer: composerFor(uid, state) };
  }, [uid, snap.list]);
}

/** How long a burst of events waits before the other computer's list is read again. */
export const REMOTE_REFRESH_MS = 400;

/** The chats every other computer runs for a profile (all people's with no profile), kept fresh
 *  while there is another computer: `self` is this one's uid, null when it is alone. */
export function useRemoteList(api: Api, bus: EventBus, self: string | null, profileId: string | null, archived: boolean): { snap: RemoteListSnapshot; loadMore: () => void } {
  const list = useMemo(() => new RemoteList(deviceOps(api)), [api]);
  const snap = useSyncExternalStore(list.subscribe, () => list.snapshot);
  useEffect(() => {
    if (self === null) {
      list.clear();
      return;
    }
    const q = { profileId, archived };
    void list.load(q);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const later = () => {
      clearTimeout(timer);
      timer = setTimeout(() => void list.load(q), REMOTE_REFRESH_MS);
    };
    const offs = [
      // A chat of this PC changes nothing here; a record that does not say where it runs may.
      bus.on('chat', (e) => {
        const host = (e.chat as { hostDeviceId?: string } | undefined)?.hostDeviceId;
        if (host !== '' && host !== self) later();
      }),
      bus.on('chat_removed', later),
      // Chats nobody has open here change without a `chat` event.
      bus.on(DEVICE_EVENTS.chats, later),
      bus.on(DEVICE_EVENTS.devices, later),
      bus.on(DEVICE_EVENTS.profiles, later),
    ];
    return () => {
      clearTimeout(timer);
      offs.forEach((o) => o());
    };
  }, [list, bus, self, profileId, archived]);
  return { snap, loadMore: () => void list.loadMore() };
}
