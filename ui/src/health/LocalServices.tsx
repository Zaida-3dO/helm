// The background services of this PC, one card each. It looks only while it is on screen (the
// Health place is mounted only while open), and the list is edited here as it is stored.

import { useCallback, useEffect, useRef, useState } from 'react';
import { useShell } from '../shell/context.ts';
import { Button, GroupHead } from '../ui/index.ts';
import { serviceCard, type ServicesStatus } from './services.ts';

const EVERY_MS = 15_000;
const EXAMPLE = '[\n  { "name": "My service", "health": "http://127.0.0.1:8000/health" },\n  { "name": "Nightly job", "task": "My scheduled task" }\n]';

export function LocalServices({ looked }: { looked: number | null }) {
  const shell = useShell();
  const [status, setStatus] = useState<ServicesStatus | null>(null);
  const [why, setWhy] = useState('');
  const [draft, setDraft] = useState<string | null>(null);
  const busy = useRef(false);

  const load = useCallback(async () => {
    if (busy.current) return;
    busy.current = true;
    try {
      setStatus((await shell.api('local_services_status', {})) as ServicesStatus);
      setWhy('');
    } catch (e) {
      setWhy(String((e as Error)?.message ?? e));
    } finally {
      busy.current = false;
    }
  }, [shell.api]);

  // `looked` changes on the page's own Re-check.
  useEffect(() => {
    void load();
    const timer = setInterval(() => {
      if (!document.hidden) void load();
    }, EVERY_MS);
    return () => clearInterval(timer);
  }, [load, looked]);

  const save = async () => {
    try {
      const services: unknown = JSON.parse(draft?.trim() || '[]');
      await shell.api('local_services_save', { services });
      setDraft(null);
      setWhy('');
      await load();
    } catch (e) {
      setWhy(String((e as Error)?.message ?? e));
    }
  };

  const problem = why || status?.problem || '';
  return (
    <div data-testid="health-group-services">
      <GroupHead>Services on this PC</GroupHead>
      {problem && (
        <p className="health-problem" role="alert">
          {problem}
        </p>
      )}
      {!status ? (
        !why && <p className="health-when">Looking…</p>
      ) : status.services.length === 0 ? (
        <p className="health-when">No services are listed yet.</p>
      ) : (
        <div className="health-cards">
          {status.services.map((s, i) => {
            const card = serviceCard(s, status.looks[i]);
            return (
              <section key={`${s.name}-${i}`} className="health-card" data-testid="health-service">
                <header>
                  <strong>{card.name}</strong>
                  <span data-tone={card.tone}>{card.state}</span>
                </header>
                {card.lines.map((line) => (
                  <div key={line}>{line}</div>
                ))}
              </section>
            );
          })}
        </div>
      )}
      {draft === null ? (
        <Button data-testid="health-services-edit" disabled={!status} onClick={() => setDraft(status?.services.length ? JSON.stringify(status.services, null, 2) : EXAMPLE)}>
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
