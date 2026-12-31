// The word card: what a word or a selection means in its sentence, with the speaker beside it.
// It replaces the one-line hover tooltip and the selection popover inside Spanish text. The shape
// follows the reference card Duolingo shows its learners, in Helm's own look: the heading (the unit, not just
// the word), the translation that fits this sentence with its place reserved from the start, the
// other meanings quieter under it, then the sentence with the unit marked and its English, and
// "Learn more" for the lesson. A card inside a lesson does not offer another lesson.

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { createPortal } from 'react-dom';
import type { EsSpeechState, EsWordMeaning } from './api.ts';
import { openLesson } from './LessonDialog.tsx';
import { enParts, formLine, otherMeanings, unitParts } from './model.ts';
import { fetchSound } from './speak.ts';
import { currentSpanishStore, type SpanishStore } from './store.ts';
import './spanish.css';

/** How long a pending answer waits before the card says the local model is busy. */
export const BUSY_LINE_MS = 3_000;
/** How often the card looks again while an answer is pending. */
export const CARD_POLL_MS = 2_000;
const CARD_WIDTH = 340;

export type CardKind = 'word' | 'fix' | 'span';

export interface CardPayload {
  kind: CardKind;
  /** The marked word as written, the snapped selection, or the word that was put right. */
  head: string;
  /** Where the head sits on screen, and where the selection toolbar is when there is one. */
  rect: { left: number; bottom: number };
  toolbarTop?: number;
  /** The sentence the head sits in, and the English original of the message: the model's context. */
  sentence?: string | null;
  english?: string | null;
  /** The selection is a whole sentence or several: the translation is the main thing, and the
   * sentence is not drawn again under it. */
  whole?: boolean;
  /** The rendering's own gloss, when the bundled table has nothing for the word. */
  gloss?: string | null;
  /** A card inside a lesson: it does not offer another lesson. */
  noLesson?: boolean;
  /** The pointer moved into the card: hold it open. */
  keep: () => void;
}

/** One card at a time, in a root of its own, so the transcript and the selection can open it. */
let root: Root | null = null;
let host: HTMLElement | null = null;
let overlay: HTMLElement | null = null;

export function closeCard(): void {
  root?.unmount();
  root = null;
  host?.remove();
  host = null;
  clearOverlay();
  currentSpanishStore()?.clearCard();
}

export function openCard(store: SpanishStore, at: CardPayload): void {
  closeCard();
  // Only a hovered word marks its unit in the text: a selection card's light mark is the overlay
  // over the snapped range, and re-marking the text would replace the selected nodes and clear
  // the browser's own selection, so copying would copy nothing.
  store.noteCard(at.head, at.kind === 'word' ? at.sentence ?? null : null);
  host = document.createElement('div');
  host.id = 'es-card-host';
  document.body.append(host);
  root = createRoot(host);
  root.render(<Card store={store} at={at} />);
}

/** The light mark over a snapped selection while the card is open: the browser's own selection is
 * left alone, so copying still copies what was selected. */
export function markRange(rects: ArrayLike<DOMRect>): void {
  clearOverlay();
  overlay = document.createElement('div');
  overlay.className = 'es-card-mark-layer';
  for (const r of Array.from(rects)) {
    const box = document.createElement('div');
    box.className = 'es-card-mark';
    box.style.left = `${r.left}px`;
    box.style.top = `${r.top}px`;
    box.style.width = `${r.width}px`;
    box.style.height = `${r.height}px`;
    overlay.append(box);
  }
  document.body.append(overlay);
}

function clearOverlay(): void {
  overlay?.remove();
  overlay = null;
}

function Card({ store, at }: { store: SpanishStore; at: CardPayload }) {
  const [meaning, setMeaning] = useState<EsWordMeaning | null>(() =>
    at.sentence ? store.meaningFor(at.sentence) ?? null : null,
  );
  const [busy, setBusy] = useState(false);
  const [speech, setSpeech] = useState<EsSpeechState | null>(null);
  const [speakError, setSpeakError] = useState<string | null>(null);
  const [slow, setSlow] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [spanText, setSpanText] = useState<string | null>(null);
  const [pos, setPos] = useState({ left: 8, top: 8 });
  const box = useRef<HTMLDivElement>(null);
  const sound = useRef<HTMLAudioElement | null>(null);
  const info = store.infoFor(at.head);

  // The dictionary part at once, and the in-sentence answer behind it: prepared answers are
  // instant, anything else is one call now and looked again while it is pending.
  useEffect(() => {
    setBusy(false);
    if (at.sentence) store.wordInfoFor([at.head]);
    if (!at.sentence) return;
    const sentence = at.sentence;
    let live = true;
    let handle: number | null = null;
    const ask = (again: boolean) =>
      store
        .askWord(sentence, [at.head], at.english ?? null, again)
        .then((m) => {
          if (!live) return;
          setMeaning(m);
          if (m && m.state === 'pending') handle = window.setTimeout(() => ask(false), CARD_POLL_MS);
        })
        .catch(() => undefined);
    void ask(false);
    const slowTimer = window.setTimeout(() => live && setBusy(true), BUSY_LINE_MS);
    return () => {
      live = false;
      window.clearTimeout(slowTimer);
      if (handle !== null) window.clearTimeout(handle);
    };
  }, [store, at.head, at.sentence, at.english]);

  useEffect(() => {
    let live = true;
    void store.ops
      .speechState()
      .then((s) => live && setSpeech(s))
      .catch(() => undefined);
    return () => {
      live = false;
      sound.current?.pause();
    };
  }, [store]);

  // A selection of a whole sentence or several has no sentence to ask about: the translation of
  // the selection itself is the answer, looked again while it is being made.
  useEffect(() => {
    if (at.kind !== 'span' || at.sentence) return;
    let live = true;
    let handle: number | null = null;
    const ask = () =>
      void store.ops
        .span(at.head, 'en')
        .then((a) => {
          if (!live) return;
          if (a.state === 'ready' && a.text) setSpanText(a.text);
          else handle = window.setTimeout(ask, CARD_POLL_MS);
        })
        .catch(() => undefined);
    ask();
    const slowTimer = window.setTimeout(() => live && setBusy(true), BUSY_LINE_MS);
    return () => {
      live = false;
      window.clearTimeout(slowTimer);
      if (handle !== null) window.clearTimeout(handle);
    };
  }, [store, at.kind, at.head, at.sentence]);

  const unit = meaning?.units.find((u) => u.key.toLowerCase() === at.head.trim().toLowerCase());
  const heading = unit?.unit ?? at.head;

  // Below the head, above it when there is no room, never over the toolbar or out of the window.
  useLayoutEffect(() => {
    const h = box.current?.offsetHeight ?? 240;
    const below = at.rect.bottom + 6;
    const above = (at.toolbarTop ?? at.rect.bottom) - h - 6;
    const fits = below + h <= window.innerHeight - 8;
    setPos({
      left: Math.max(8, Math.min(at.rect.left, window.innerWidth - CARD_WIDTH - 8)),
      top: fits ? below : Math.max(8, above),
    });
  }, [at, heading, meaning]);

  const speak = () => {
    if (sound.current && !sound.current.paused) {
      sound.current.pause();
      return;
    }
    const text = at.kind === 'span' && at.whole ? at.head : heading;
    void fetchSound(store.ops, speech?.voice, text, slow)
      .then((data) => {
        sound.current?.pause();
        const a = new Audio(data);
        a.playbackRate = slow ? 0.75 : 1;
        a.onplay = () => setPlaying(true);
        a.onpause = () => setPlaying(false);
        a.onended = () => setPlaying(false);
        sound.current = a;
        void a.play().catch(() => setSpeakError('The voice service answer could not be played.'));
      })
      .catch((e: unknown) => setSpeakError(String((e as Error)?.message ?? e)));
  };

  const entry = unit;
  const pending = meaning === null || meaning.state === 'pending';
  const others =
    at.kind === 'span' || at.whole
      ? []
      : otherMeanings(entry?.meaning ?? at.gloss ?? '', entry?.other ?? [], info?.senses ?? []);
  const en = entry?.en ? enParts(entry.en) : null;
  const parts = entry ? unitParts(entry.unit) : [];
  const spanish = at.sentence && !at.whole ? at.sentence : null;
  const retry = (
    <button
      type="button"
      className="es-card-btn"
      onClick={() => at.sentence && void store.askWord(at.sentence, [at.head], at.english ?? null, true).then((m) => m && setMeaning(m))}
    >
      Try again
    </button>
  );

  return createPortal(
    <div
      ref={box}
      className="es-card"
      data-testid="es-card"
      data-kind={at.kind}
      onMouseEnter={at.keep}
      onMouseDown={(e) => e.stopPropagation()}
      style={{ left: pos.left, top: pos.top, width: CARD_WIDTH }}
    >
      <div className="es-card-head">
        <span className="es-card-word">{heading}</span>
        {speech?.available && (
          <span className="es-card-say">
            <button type="button" className="es-card-btn" aria-label="Hear it" data-testid="es-say" onClick={speak}>
              {playing ? 'Stop' : 'Hear it'}
            </button>
            <button type="button" className="es-card-btn es-card-slow" aria-label="Slower" data-testid="es-say-slow" onClick={() => setSlow((s) => !s)}>
              slower
            </button>
          </span>
        )}
      </div>
      {at.kind !== 'span' && at.kind !== 'fix' && !at.whole && (
        <div className="es-card-form muted" data-testid="es-card-form">
          {formLine(info, at.head)}
        </div>
      )}
      <div className="es-card-meaning" data-testid="es-card-meaning">
        {entry ? (
          entry.meaning
        ) : spanText ? (
          spanText
        ) : at.kind === 'fix' ? (
          <span className="muted">You wrote: {at.head}</span>
        ) : pending ? (
          busy ? (
            <span className="es-card-busy" data-testid="es-card-busy">
              The local model is busy; the dictionary part is here. {retry}
            </span>
          ) : (
            <span className="muted" data-testid="es-card-waiting">
              Asking the local model…
            </span>
          )
        ) : (
          <span className="es-card-busy" data-testid="es-card-busy">
            {meaning?.reason ?? 'This could not be answered.'} {retry}
          </span>
        )}
      </div>
      {others.length > 0 && (
        <ul className="es-card-other" data-testid="es-card-other">
          {others.map((o) => (
            <li key={o}>{o}</li>
          ))}
        </ul>
      )}
      {speakError && <div className="es-card-error muted">{speakError}</div>}
      {spanish && (
        <div className="es-card-sentence" data-testid="es-card-sentence">
          <div className="es-card-es">{parts.length ? splitMarking(spanish, parts) : spanish}</div>
          {en && (
            <div className="es-card-en muted">
              {en.before}
              <mark className="es-card-unit-en">{en.marked}</mark>
              {en.after}
            </div>
          )}
        </div>
      )}
      {!at.noLesson && at.kind !== 'fix' && (
        <button
          type="button"
          className="es-card-btn es-card-learn"
          data-testid="es-card-learn"
          onClick={() =>
            openLesson(store, {
              selection: heading,
              sentence: at.sentence ?? null,
              english: at.english ?? null,
              translation: entry?.meaning ?? spanText ?? null,
            })
          }
        >
          Learn more
        </button>
      )}
    </div>,
    document.body,
  );
}

/** The Spanish sentence with the unit's words lightly marked, every word marked or not. */
function splitMarking(text: string, parts: string[]): ReactNode[] {
  const lower = new Set(parts.map((p) => p.toLowerCase()));
  const out: ReactNode[] = [];
  let last = 0;
  let k = 0;
  for (const m of text.matchAll(/[\p{L}\p{M}ñ]+/gu)) {
    const at = m.index ?? 0;
    if (at > last) out.push(text.slice(last, at));
    if (lower.has(m[0].toLowerCase())) out.push(<mark key={k++} className="es-card-unit">{m[0]}</mark>);
    else out.push(m[0]);
    last = at + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}