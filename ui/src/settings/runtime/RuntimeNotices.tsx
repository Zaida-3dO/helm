// One-line notices about Claude Code itself, wherever the user is in the app: it was updated, or a
// saved model is no longer offered. The host sends them as `runtime_notice`.

import { useEffect } from 'react';
import type { EventBus } from '../../api/events.ts';
import { toast } from '../../ui/index.ts';

const SHOWN_MS = 10_000;

export function RuntimeNotices({ bus }: { bus: EventBus }) {
  useEffect(
    () =>
      bus.on('runtime_notice', (e) => {
        if (typeof e.text === 'string' && e.text) toast.show({ kind: 'info', text: e.text, ttlMs: SHOWN_MS });
      }),
    [bus],
  );
  return null;
}
