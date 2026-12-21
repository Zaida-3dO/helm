// A message body that can be read in Spanish. The transcript hands it the English it would draw
// anyway; while the layer is off, or the Spanish is not there yet, the English is returned as it is
// (a pending one gets a small wheel in its corner). Display only: the row, its copy and what the
// agent receives are never touched.

import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { MouseEvent, ReactNode } from 'react';
import type { MessageRow } from '../api/types.ts';
import type { EsRendering } from '../api/generated/spanish/index.ts';
import { Markdown } from '../markdown/index.ts';
import type { LinkTarget } from '../markdown/index.ts';
import { useShell } from '../shell/context.ts';
import { WheelMark } from '../ui/status/WheelMark.tsx';
import { decorate } from './decorate.ts';
import { Gloss, type GlossAt } from './Gloss.tsx';
import { fixLines, noteFor, showsSpanish, wordLines } from './model.ts';
import { spanishStoreFor, type SpanishStore } from './store.ts';
import { observeRow } from './views.ts';
import './spanish.css';

/** How long the pointer rests on a word before its card shows, and on his own bubble before the original does. */
export const WORD_DWELL_MS = 350;
export const OWN_DWELL_MS = 600;

export interface SpanishBodyProps {
  row: MessageRow;
  /** The chat in the window: its state decides whether Spanish is shown. */
  chatId: string;
  /** `own`: the reader's own message. */
  kind: 'reply' | 'own';
  /** The English exactly as the transcript draws it without the layer. */
  english: ReactNode;
  /** What the reader typed, shown on hover over their own bubble. */
  original?: string;
  streaming?: boolean;
  mentionRepo?: string;
  onLink: (target: LinkTarget) => void;
}

export function SpanishBody(p: SpanishBodyProps) {
  const { row, chatId } = p;
  const shell = useShell();
  const store = spanishStoreFor(shell.api, shell.bus);
  const eligible = row.status === 'complete' && !p.streaming && row.text.trim() !== '';
  const key = useSyncExternalStore(store.subscribe, () => store.rowKey(row.id, chatId));
  useEffect(() => {
    if (eligible) store.watch(chatId);
  }, [store, chatId, eligible]);
  useEffect(() => (eligible ? store.track(row.id, row.chatId, chatId) : undefined), [store, eligible, row.id, row.chatId, chatId]);
  useEffect(() => {
    if (eligible) store.want(row.id, row.chatId, chatId);
  }, [store, eligible, row.id, row.chatId, chatId, key]);
  if (!eligible) return <>{p.english}</>;

  const state = store.state(chatId);
  const flags = store.flags(row.id);
  const r = store.rendering(row.id);
  if (r && showsSpanish(state, r, flags)) return <SpanishView {...p} store={store} r={r} />;
  const note = noteFor(state, r, flags);
  if (!note) return <>{p.english}</>;
  return (
    <div className="es-wrap" data-testid="es-wrap" data-es-note={note.kind}>
      {p.english}
      {note.kind === 'pending' ? (
        <span className="es-mark" data-testid="es-pending" title="Putting this into Spanish…">
          <WheelMark size={14} simple state="working" />
        </span>
      ) : (
        <span className="es-mark es-note" data-testid="es-note" tabIndex={0} title={note.reason ?? 'This stays in English.'}>
          ES
        </span>
      )}
    </div>
  );
}

function SpanishView({ store, r, row, kind, english, original, mentionRepo, onLink }: SpanishBodyProps & { store: SpanishStore; r: EsRendering }) {
  const root = useRef<HTMLDivElement>(null);
  const timer = useRef<number | null>(null);
  const [card, setCard] = useState<GlossAt | null>(null);
  const [wrote, setWrote] = useState(false);
  const { words, fixes } = r;
  const mark = useMemo(() => (el: HTMLElement) => void decorate(el, words, fixes), [words, fixes]);
  const dialectLabel = store.settings()?.dialect === 'es-419' ? 'Spain' : 'Latin America';

  // A view that counts: on screen in Spanish.
  useEffect(() => (root.current ? observeRow(root.current, store.views, row.chatId, row.id) : undefined), [store, row.chatId, row.id]);
  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

  const clear = () => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
  };
  const show = (el: HTMLElement) => {
    const box = el.getBoundingClientRect();
    const rect = { left: box.left, bottom: box.bottom };
    if (el.classList.contains('es-fix')) {
      setCard({ rect, kind: 'fix', lines: fixLines({ written: el.dataset.written ?? '', fixed: el.dataset.fixed ?? '' }) });
      return;
    }
    const w = words.find((x) => x.key === el.dataset.key);
    const lemma = w?.lemma ?? el.dataset.lemma ?? '';
    if (lemma) store.views.hover(row.chatId, row.id, lemma);
    setCard({ rect, kind: 'word', lines: w ? wordLines(w, dialectLabel) : wordLines({ gloss: null, strength: 0, variant: null }) });
  };
  const markOf = (e: { target: EventTarget | null }): HTMLElement | null => {
    const el = (e.target as Element | null)?.closest?.('.es-w, .es-fix') as HTMLElement | null;
    return el && root.current?.contains(el) ? el : null;
  };
  const over = (e: MouseEvent<HTMLElement>) => {
    const el = markOf(e);
    if (!el) return;
    clear();
    timer.current = window.setTimeout(() => show(el), WORD_DWELL_MS);
  };
  const out = (e: MouseEvent<HTMLElement>) => {
    if (!markOf(e)) return;
    clear();
    setCard(null);
  };

  const own = kind === 'own' && original !== undefined;
  const enter = () => {
    if (!own) return;
    clear();
    timer.current = window.setTimeout(() => setWrote(true), OWN_DWELL_MS);
  };
  const leave = () => {
    if (!own) return;
    clear();
    setWrote(false);
  };

  return (
    <>
      <div
        ref={root}
        className={`es-body${kind === 'own' ? ' es-own' : ''}`}
        data-testid="es-body"
        data-es-body=""
        data-mode={r.mode ?? ''}
        onMouseOver={over}
        onMouseOut={out}
        onFocus={(e) => {
          const el = markOf(e);
          if (el) show(el);
        }}
        onBlur={(e) => {
          if (markOf(e)) setCard(null);
        }}
        onMouseEnter={enter}
        onMouseLeave={leave}
      >
        <Markdown text={r.spanish ?? ''} interactive={kind === 'reply'} mentionRepo={mentionRepo} onLink={onLink} decorate={mark} />
        {r.mode === 'summary' && (
          <details className="es-details" data-testid="es-details" data-es-original="">
            <summary>Detalles (en inglés)</summary>
            {english}
          </details>
        )}
        {wrote && (
          <div className="es-wrote" data-testid="es-own-original">
            You wrote: {original}
          </div>
        )}
      </div>
      {card && <Gloss at={card} />}
    </>
  );
}
