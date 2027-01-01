// The small card under a selection that shows its translation: a wheel while it is made, then the
// text, or the reason there is none. It is drawn in a root of its own, so the selection action can
// open it from outside the transcript.

import { useEffect, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import type { EsSpanAnswer } from '../api/generated/spanish/index.ts';
import { QuickMark } from './marks.tsx';
import { WheelMark } from '../ui/status/WheelMark.tsx';
import type { SpanishStore } from './store.ts';
import './spanish.css';

export interface SpanShown {
  text: string;
  to: 'en' | 'es';
  chatId: string;
  /** The selection's box on screen. */
  rect: { left: number; bottom: number };
}

const CARD_WIDTH = 340;

function Card({ store, shown, onClose }: { store: SpanishStore; shown: SpanShown; onClose: () => void }) {
  const [answer, setAnswer] = useState<EsSpanAnswer | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    let id: number | null = null;
    const take = (a: EsSpanAnswer) => {
      if (!live) return;
      id = a.id;
      setAnswer(a);
    };
    const fail = (e: unknown) => live && setError(String((e as { message?: unknown })?.message ?? e));
    store.ops.span(shown.text, shown.to, shown.chatId).then(take).catch(fail);
    const off = store.bus.on('spanish', (e) => {
      if (e.what === 'span' && id !== null && e.id === id) store.ops.spanGet(id).then(take).catch(fail);
    });
    // The event can beat the first answer; look again now and then while it is still being made.
    const poll = window.setInterval(() => {
      if (id !== null) store.ops.spanGet(id).then((a) => a.state !== 'pending' && take(a)).catch(() => undefined);
    }, 4_000);
    return () => {
      live = false;
      off();
      window.clearInterval(poll);
    };
  }, [store, shown]);

  useEffect(() => {
    const key = (e: KeyboardEvent) => e.key === 'Escape' && onClose();
    const away = (e: MouseEvent) => {
      if (!(e.target as Element).closest?.('[data-testid="es-span"]')) onClose();
    };
    document.addEventListener('keydown', key);
    document.addEventListener('mousedown', away);
    return () => {
      document.removeEventListener('keydown', key);
      document.removeEventListener('mousedown', away);
    };
  }, [onClose]);

  const left = Math.max(8, Math.min(shown.rect.left, innerWidth - CARD_WIDTH - 8));
  const done = answer?.state === 'ready' && answer.text !== null;
  const pending = !error && !done && (answer === null || answer.state === 'pending');
  return (
    <div className="es-span" data-testid="es-span" data-state={error ? 'failed' : (answer?.state ?? 'pending')} style={{ left, top: shown.rect.bottom + 8, width: CARD_WIDTH }}>
      <div className="es-span-from muted">{shown.to === 'en' ? 'In English' : 'En español'}</div>
      {pending && (
        <div className="es-span-wait" data-testid="es-span-pending">
          <WheelMark size={16} simple state="working" />
        </div>
      )}
      {done && (
        <div className="es-span-text" data-testid="es-span-text">
          {answer.text}
        </div>
      )}
      {done && answer.rough && <QuickMark improving={answer.improving} />}
      {!pending && !done && (
        <div className="es-span-reason muted" data-testid="es-span-reason">
          {error ?? answer?.reason ?? 'This could not be translated.'}
        </div>
      )}
    </div>
  );
}

let root: Root | null = null;
let host: HTMLElement | null = null;

/** Closes the card, if one is open. */
export function closeSpanPopover(): void {
  root?.unmount();
  host?.remove();
  root = null;
  host = null;
}

/** Opens the card for a selection (replacing an open one) and starts the translation. */
export function showSpanPopover(store: SpanishStore, shown: SpanShown): void {
  closeSpanPopover();
  host = document.createElement('div');
  host.id = 'es-span-host';
  document.body.append(host);
  root = createRoot(host);
  root.render(<Card store={store} shown={shown} onClose={closeSpanPopover} />);
}
