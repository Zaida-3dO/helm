// The confirmation Helm shows before a page's request takes effect. A link always asks: it
// leaves the machine for the open browser. A message asks only for a page that runs by itself in
// the file viewer, where nobody chose to run it. The dialog belongs to Helm, not to the page: the
// page cannot style, dismiss or answer it.

import { useState } from 'react';
import { Button, Dialog } from '../ui/index.ts';

export type HandoffRequest = { kind: 'link'; url: string } | { kind: 'send'; text: string };

interface Props {
  request: HandoffRequest;
  /** Runs the chosen action; a rejection's message is shown and the dialog stays open. */
  onChoose: () => Promise<void>;
  onCancel: () => void;
}

export function HandoffDialog({ request, onChoose, onCancel }: Props) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async () => {
    setBusy(true);
    setError(null);
    try {
      await onChoose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  const link = request.kind === 'link';
  return (
    <Dialog
      title={link ? 'Open this link?' : 'Send this to the chat?'}
      busy={busy}
      onClose={onCancel}
      padded
      testId="page-handoff"
      footer={
        <>
          <Button variant="secondary" onClick={onCancel} disabled={busy} data-testid="page-handoff-cancel">
            Cancel
          </Button>
          <Button variant="primary" busy={busy} onClick={() => void run()} data-testid="page-handoff-open">
            {link ? 'Open link' : 'Send'}
          </Button>
        </>
      }
    >
      <p className="pg-handoff-note">{link ? 'This page asked to open this address in your browser.' : 'This page asked to send this message to the chat.'}</p>
      <p className="pg-handoff-url" data-testid="page-handoff-url">
        {request.kind === 'link' ? request.url : request.text}
      </p>
      {error && <p className="pg-handoff-error">{error}</p>}
    </Dialog>
  );
}
