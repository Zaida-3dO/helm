import { useSyncExternalStore } from 'react';
import { useShell } from '../shell/context.ts';
import { Button, useHint } from '../ui/index.ts';
import { IconArrowLeft, IconArrowRight } from '../ui/icons.tsx';

/** Back and forward through the chats and messages opened in this window, before the title. */
export function HistoryArrows() {
  const shell = useShell();
  const back = useSyncExternalStore(shell.subscribe, () => shell.canStep(-1));
  const forward = useSyncExternalStore(shell.subscribe, () => shell.canStep(1));
  const backHint = useHint('Back', 'nav.back');
  const forwardHint = useHint('Forward', 'nav.forward');
  return (
    <div className="history-arrows">
      <Button variant="icon" label={backHint} data-testid="history-back" disabled={!back} onClick={() => void shell.step(-1)}>
        <IconArrowLeft size={15} />
      </Button>
      <Button variant="icon" label={forwardHint} data-testid="history-forward" disabled={!forward} onClick={() => void shell.step(1)}>
        <IconArrowRight size={15} />
      </Button>
    </div>
  );
}
