// The services list editor on the Health page. The list itself is read and drawn by the Health
// snapshot (host/crates/health); this edits the saved list, and a save looks again.

import { useState } from 'react';
import { useShell } from '../shell/context.ts';
import { Button } from '../ui/index.ts';

const EXAMPLE = '[\n  { "name": "My service", "health": "http://127.0.0.1:8000/health" },\n  { "name": "Nightly job", "task": "My scheduled task" }\n]';

export function ServicesEdit({ onSaved }: { onSaved: () => void }) {
  const shell = useShell();
  const [draft, setDraft] = useState<string | null>(null);
  const [why, setWhy] = useState('');

  // The list to seed the editor with, without a look at the services (that is the snapshot's job).
  const open = async () => {
    try {
      const status = (await shell.api('local_services_list', {})) as { services: unknown[] };
      setDraft(status.services.length ? JSON.stringify(status.services, null, 2) : EXAMPLE);
      setWhy('');
    } catch (e) {
      setWhy(String((e as Error)?.message ?? e));
    }
  };

  const save = async () => {
    try {
      const services: unknown = JSON.parse(draft?.trim() || '[]');
      await shell.api('local_services_save', { services });
      setDraft(null);
      setWhy('');
      onSaved();
    } catch (e) {
      setWhy(String((e as Error)?.message ?? e));
    }
  };

  return (
    <div className="health-services">
      {why && (
        <p className="health-problem" role="alert">
          {why}
        </p>
      )}
      {draft === null ? (
        <Button data-testid="health-services-edit" onClick={() => void open()}>
          Edit the list
        </Button>
      ) : (
        <div className="health-edit">
          <textarea aria-label="The list of services" data-testid="health-services-list" rows={10} spellCheck={false} value={draft} onChange={(e) => setDraft(e.target.value)} />
          <p className="health-when">For each: a name, and any of health (a URL on this PC), port, process and task (a scheduled task).</p>
          <Button data-testid="health-services-save" onClick={() => void save()}>
            Save
          </Button>{' '}
          <Button onClick={() => setDraft(null)}>Cancel</Button>
        </div>
      )}
    </div>
  );
}