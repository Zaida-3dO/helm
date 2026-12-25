// A clock beside the composer's buttons while a schedule will send into the open chat: its name
// and next run on hover, and the list of schedules a press away.

import { useEffect, useSyncExternalStore } from 'react';
import { panelStore } from '../panel/registry.ts';
import { useShell } from '../shell/context.ts';
import { Button } from '../ui/index.ts';
import { IconRemind } from '../ui/icons.tsx';
import { needsApproval, nextRunWords } from './model.ts';
import { scheduleStoreFor } from './store.ts';

export function NextTimer({ chatId }: { chatId: string }) {
  const shell = useShell();
  const store = scheduleStoreFor(shell.api, shell.bus);
  useEffect(() => store.start(), [store]);
  const list = useSyncExternalStore(store.subscribe, () => store.list);
  const now = Date.now();
  const due = (list?.schedules ?? []).filter((s) => s.definition.chatId === chatId && s.state === 'active' && (s.nextRunAt ?? 0) > now && s.definition.kind !== 'reminder' && !needsApproval(s));
  const next = due.sort((a, b) => a.nextRunAt! - b.nextRunAt!)[0];
  if (!next) return null;
  return (
    <Button variant="icon" label={`${next.definition.title}: ${nextRunWords(next, now)}`} data-testid="next-timer" onClick={() => panelStore.openPlace('schedules')}>
      <IconRemind size={15} />
    </Button>
  );
}
