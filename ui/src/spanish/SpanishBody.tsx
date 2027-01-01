// A message body that can be read in Spanish. The transcript hands it the English it would draw
// anyway; while the layer is off, or the Spanish is not there yet, the English is returned as it is
// (a pending one gets a small wheel beside it). Display only: the row and its copy are never touched.
// What the reader typed in Spanish reached the agent in English, and their bubble can show that
// English. A marked word opens the word card on hover or focus; a click
// pins it; the selection opens the same card by itself (see select-card.ts).

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { MouseEvent, ReactNode } from 'react';
import type { MessageRow } from '../api/types.ts';
import type { EsRendering } from '../api/generated/spanish/index.ts';
import { Markdown } from '../markdown/index.ts';
import type { LinkTarget } from '../markdown/index.ts';
import { useShell } from '../shell/context.ts';
import { WheelMark } from '../ui/status/WheelMark.tsx';
import { decorate, marksKey, pressStarts, unitRanges, whenUnselected } from './decorate.ts';
import { lettersOf, noteFor, showsSpanish, splitSentences } from './model.ts';
import { sentenceIn } from './select-card.ts';
import { SentEnglish } from './marks.tsx';
import { closeCard, markUnits, openCard } from './WordCard.tsx';
import { spanishStoreFor, type SpanishStore } from './store.ts';
import { observeRow } from './views.ts';
import './spanish.css';

/** No unit marked. */
const NO_UNITS: ReadonlySet<string> = new Set();

/** What the mark beside a message from the offline translator says. */
const ROUGH_NOTE = 'A quick machine translation, made while the local model was busy or off. A better one replaces it when the model is free.';

/** How long the pointer rests on a word before its card shows, and on his own bubble before the original does. */
export const WORD_DWELL_MS = 350;
export const OWN_DWELL_MS = 600;
/** The pointer may cross to the card without closing it: this long is enough to get there. */
const GRACE_MS = 250;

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
  const sent = p.kind === 'own' ? p.row.details?.english : undefined;
  return (
    <>
      <Body {...p} />
      {sent && <SentEnglish english={sent} />}
    </>
  );
}

function Body(p: SpanishBodyProps) {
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
  const grace = useRef<number | null>(null);
  const [pinned, setPinned] = useState(false);
  const [wrote, setWrote] = useState(false);
  const { words, fixes } = r;
  const card = useSyncExternalStore(store.subscribe, () => store.cardStateKey());
  const cardState = store.cardState();
  const unitKeys = useMemo(() => {
    if (!cardState?.sentence) return NO_UNITS;
    const unit = store.unitFor(cardState.sentence, cardState.head);
    return new Set(unit ? [...unit.matchAll(/[\p{L}\p{M}ñ]+/gu)].map((m) => m[0].toLowerCase()) : []);
  }, [store, cardState?.sentence, cardState?.head, card]);
  // Drawing the marks replaces the text nodes, which drops a selection. So a card that opens or
  // closes only paints over them, fresh words that look the same are not drawn again (every word
  // looked at sends them all anew), and a change waits until nothing is selected here.
  const units = useRef(unitKeys);
  const unpaint = useRef<() => void>(() => undefined);
  const undraw = useRef<() => void>(() => undefined);
  const paint = useCallback(() => {
    unpaint.current();
    unpaint.current = root.current ? markUnits(unitRanges(root.current, units.current)) : () => undefined;
  }, []);
  useEffect(() => {
    units.current = unitKeys;
    paint();
  }, [unitKeys, paint]);
  const drawn = marksKey(words, fixes);
  const mark = useMemo(
    () => (el: HTMLElement) => {
      undraw.current();
      undraw.current = whenUnselected(el, () => {
        decorate(el, words, fixes);
        paint();
      });
    },
    [drawn, paint],
  );
  useEffect(
    () => () => {
      unpaint.current();
      undraw.current();
    },
    [],
  );

  // A view that counts: on screen in Spanish.
  useEffect(() => (root.current ? observeRow(root.current, store.views, row.chatId, row.id) : undefined), [store, row.chatId, row.id]);
  const sent = row.details?.english?.text;
  useEffect(() => {
    // The reader's own Spanish is not its own English: only what the agent got is.
    const typed = r.mode === 'ownSpanish' ? undefined : original ?? row.text;
    store.noteEnglish(row.id, kind === 'own' ? sent ?? typed : row.text);
  }, [store, row.id, kind, original, row.text, r.mode, sent]);
  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
      if (grace.current !== null) window.clearTimeout(grace.current);
    },
    [],
  );

  const clear = () => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
  };
  const hold = () => {
    if (grace.current !== null) window.clearTimeout(grace.current);
    grace.current = null;
  };
  const close = () => {
    hold();
    setPinned(false);
    closeCard();
  };
  const scheduleClose = () => {
    if (pinned) return;
    hold();
    grace.current = window.setTimeout(() => {
      grace.current = null;
      closeCard();
    }, GRACE_MS);
  };
  const open = (el: HTMLElement) => {
    hold();
    const box = el.getBoundingClientRect();
    if (el.classList.contains('es-fix')) {
      openCard(store, {
        kind: 'fix',
        head: el.dataset.fixed ?? '',
        written: el.dataset.written ?? '',
        lines: [box],
        keep: hold,
      });
      return;
    }
    const w = words.find((x) => x.key === el.dataset.key);
    const lemma = w?.lemma ?? el.dataset.lemma ?? '';
    if (lemma) store.views.hover(row.chatId, row.id, lemma);
    const head = w?.surface ?? el.textContent ?? '';
    // The sentence this very word stands in. Its Markdown writing is the one asked about, since
    // the answers prepared ahead are kept under it.
    const place = root.current ? sentenceIn(root.current, el) : undefined;
    const drawn = place?.text;
    const written = drawn ? splitSentences(r.spanish ?? '').find((s) => lettersOf(s.text) === lettersOf(drawn))?.text : undefined;
    openCard(store, {
      kind: 'word',
      head,
      lines: [box],
      sentence: written ?? drawn ?? r.spanish ?? null,
      english: store.englishFor(row.id) ?? null,
      original: place && store.originalOf(row.id, place.drawn, place.start, place.end)?.text,
      chatId: row.chatId,
      keep: hold,
    });
  };
  const markOf = (e: { target: EventTarget | null }): HTMLElement | null => {
    const el = (e.target as Element | null)?.closest?.('.es-w, .es-fix') as HTMLElement | null;
    return el && root.current?.contains(el) ? el : null;
  };
  // Words passed over while something is being selected, or while a selection stands, open
  // nothing: the card there is the selection's.
  const selecting = () => document.getSelection()?.isCollapsed === false;
  const over = (e: MouseEvent<HTMLElement>) => {
    const el = markOf(e);
    if (!el || e.buttons !== 0 || selecting()) return;
    // Both timers: leaving the last word set a grace close that would otherwise shut the card
    // this word is about to open.
    clear();
    hold();
    const cur = store.cardState();
    if (cur && !pinned) {
      // Moving between words while the card is open swaps it at once: no flicker. The same word
      // again — a nudge of the pointer, a re-decoration under it — leaves the card be: reopening
      // it would unmount and remount the portal for a frame.
      if (cur.head === (el.textContent ?? '') && !el.classList.contains('es-fix')) return;
      open(el);
      return;
    }
    // The pin went with the card it was on.
    if (!cur) setPinned(false);
    timer.current = window.setTimeout(() => open(el), WORD_DWELL_MS);
  };
  const out = (e: MouseEvent<HTMLElement>) => {
    if (!markOf(e) || selecting()) return;
    clear();
    scheduleClose();
  };
  const click = (e: MouseEvent<HTMLElement>) => {
    const el = markOf(e);
    // The click that ends a drag or a triple click belongs to the selection's card.
    if (!el || selecting()) return;
    clear();
    open(el);
    setPinned(true);
  };

  // By the first line of a reply, and beside the whole of the reader's own bubble.
  const rough = r.rough && (
    <span className="es-mark es-note" data-testid="es-rough" tabIndex={0} title={ROUGH_NOTE}>
      ES
    </span>
  );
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
        // Pressing is the start of a click or a selection: a card still waiting to open would
        // stand in the way of what is being selected.
        onPointerDown={(e) => {
          clear();
          pressStarts(markOf(e));
        }}
        onClick={click}
        onFocus={(e) => {
          // From the keyboard only: the pointer has its own ways to open the card.
          const el = markOf(e);
          if (el?.matches(':focus-visible')) open(el);
        }}
        onBlur={(e) => {
          if (markOf(e)) close();
        }}
        onMouseEnter={enter}
        onMouseLeave={leave}
      >
        <Markdown text={r.spanish ?? ''} interactive={kind === 'reply'} mentionRepo={mentionRepo} onLink={onLink} decorate={mark} />
        {kind === 'reply' && rough}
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
      {kind === 'own' && rough}
    </>
  );
}

