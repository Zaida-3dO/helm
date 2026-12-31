// A saved login was used: one quiet notice saying where and how it went. Pressing it opens the
// chat that asked.

import { useEffect } from 'react';
import type { EventBus } from '../../api/events.ts';
import { toast } from '../../ui/toasts.ts';

export function LoginNotices({ bus, onOpenChat }: { bus: EventBus; onOpenChat: (chatId: string) => void }) {
  useEffect(
    () =>
      bus.on('login_notice', (e) => {
        const { text, chatId } = e as { text?: unknown; chatId?: unknown };
        if (typeof text !== 'string') return;
        toast.show({ kind: 'info', text, open: typeof chatId === 'string' ? () => onOpenChat(chatId) : undefined });
      }),
    [bus, onOpenChat],
  );
  return null;
}
