// A chat changed settings: one notice with Undo, which puts back every value the chat changed (all or
// nothing, and only if unchanged since). Pressing its text opens the chat that did it.

import { useEffect } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { toast } from '../ui/toasts.ts';
import { noticeFrom } from './settingsToast.ts';

export function SettingsNotices({ api, bus, onOpenChat }: { api: Api; bus: EventBus; onOpenChat: (chatId: string) => void }) {
  useEffect(
    () =>
      bus.on('external_settings', (e) => {
        const n = noticeFrom(e);
        if (!n) return;
        const undo = () =>
          void api<unknown>('settings_undo', { changeIds: n.changeIds }).catch((err: unknown) =>
            toast.show({ kind: 'error', text: err instanceof Error ? err.message : String((err as { message?: unknown })?.message ?? err) }),
          );
        toast.show({ kind: 'info', tone: 'second', icon: 'settings', text: n.text, open: () => onOpenChat(n.chatId), action: { label: 'Undo', run: undo } });
      }),
    [api, bus, onOpenChat],
  );
  return null;
}
