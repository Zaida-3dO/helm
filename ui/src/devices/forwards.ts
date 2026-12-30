// The ports forwarded between this PC and the others, as the top bar's ports popup and
// Settings → Devices read them.

import { useEffect, useMemo, useState } from 'react';
import { handleLink } from '../panel/links.ts';
import { useShell } from '../shell/context.ts';
import { deviceOps, forwardAddress, FORWARDS_CHANGED, type DeviceOps, type Forward } from './api.ts';

/** A port number someone typed, or null when it is not one. */
export function typedPort(text: string): number | null {
  const t = text.trim();
  if (!/^\d{1,5}$/.test(t)) return null;
  const n = Number(t);
  return n >= 1 && n <= 65535 ? n : null;
}

/** How often the forward lists are read again while shown, so open connections and idle time stay current. */
const FORWARDS_REFRESH_MS = 30_000;

/**
 * One of the two forward lists, kept fresh from the host's event. The event comes when a forward
 * starts or ends on either side, so the list is also read again every `FORWARDS_REFRESH_MS` while
 * shown (open connections and idle time change in between).
 */
function useForwardList(load: (ops: DeviceOps) => Promise<Forward[]>): Forward[] {
  const shell = useShell();
  const ops = useMemo(() => deviceOps(shell.api), [shell.api]);
  const [forwards, setForwards] = useState<Forward[]>([]);
  useEffect(() => {
    let live = true;
    const run = () =>
      load(ops).then(
        (f) => live && setForwards(f),
        () => live && setForwards([]),
      );
    void run();
    const off = shell.bus.on(FORWARDS_CHANGED, () => void run());
    const timer = setInterval(() => void run(), FORWARDS_REFRESH_MS);
    return () => {
      live = false;
      off();
      clearInterval(timer);
    };
  }, [ops, shell.bus, load]);
  return forwards;
}

const loadViewed = (ops: DeviceOps) => ops.forwards();
const loadHosted = (ops: DeviceOps) => ops.forwardsHosted();

/** The ports of other PCs (chats' home PCs) forwarded to this PC, the seat. */
export function useForwards(): Forward[] {
  return useForwardList(loadViewed);
}

/** The ports of this PC that people's seats on other PCs have open. */
export function useHostedForwards(): Forward[] {
  return useForwardList(loadHosted);
}

/** Opens a forward in this PC's browser, through the link gate like any web address. */
export function openForward(f: Forward, chatId: string | null): void {
  const href = forwardAddress(f);
  if (href) void handleLink({ kind: 'url', href }, { chatId }, { skipWebRoutes: true });
}
