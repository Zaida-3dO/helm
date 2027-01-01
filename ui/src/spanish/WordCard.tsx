// The word card: what a word or a selection means in its sentence, with the speaker beside it.
// It replaces the one-line hover tooltip and the selection popover inside Spanish text. From the
// top: the heading with the speaker, the translation that fits this sentence with its place reserved
// from the start, the other translations as quiet rows, then the sentence with the unit marked and its
// English. A word that opens a phrase says what it means by itself and, under that, what the phrase
// does. The quick answer comes first and says so; the chat's own model's takes its place. A small pointer joins the card to its word. Under it
// "Learn more" opens the lesson; a card inside a lesson does not offer another.

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { createPortal } from 'react-dom';
import { IconSlow, IconSpeaker, IconStop } from '../ui/icons.tsx';
import type { EsSpeechState, EsWordMeaning, SpanishEvent } from './api.ts';
import { openLesson } from './LessonDialog.tsx';
import { QuickMark } from './marks.tsx';
import { enParts, formLine, otherTranslations, ownMeaning, readingFor, unitAt, unitParts } from './model.ts';
import { fetchSound } from './speak.ts';
import { currentSpanishStore, type SpanishStore } from './store.ts';
import './spanish.css';

/** How long an answer is on its way before the card says so. */
const SLOW_LINE_MS = 8_000;
/** How often the card looks again while an answer is pending. */
export const CARD_POLL_MS = 2_000;
const CARD_WIDTH = 340;
/** The room the pointer takes between the card and its word. */
const GAP = 10;
const EDGE = 8;
const SLOW_RATE = 0.7;

export type CardKind = 'word' | 'fix' | 'span';

/** A line of the head on screen. */
export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export interface CardPayload {
  kind: CardKind;
  /** The marked word as written, the snapped selection, or a correction's right spelling. */
  head: string;
  /** A correction: what the reader wrote. */
  written?: string;
  /** Where the head sits on screen, line by line. */
  lines: ArrayLike<Box>;
  /** The sentence the head sits in, and the English original of the message: the model's context. */
  sentence?: string | null;
  english?: string | null;
  /** The chat it was read in: the model's answers about it are forgotten with it. */
  chatId?: string;
  /** The message's own English for the sentence, or for the whole selection: nothing is asked then. */
  original?: string;
  /** The selection is a whole sentence or several: the translation is the main thing, and the
   * sentence is not drawn again. */
  whole?: boolean;
  /** A card inside a lesson: it does not offer another lesson. */
  noLesson?: boolean;
  /** The pointer moved into the card: hold it open. */
  keep: () => void;
}

/** One card at a time, in a root of its own, so the transcript and the selection can open it. */
let root: Root | null = null;
let host: HTMLElement | null = null;

const MARK = 'es-card';
const UNIT = 'es-unit';

export function closeCard(): void {
  // A card is often closed from inside a render of the transcript, where React cannot unmount a
  // root at once: it goes as soon as that render is done.
  const gone = root;
  if (gone) queueMicrotask(() => gone.unmount());
  root = null;
  host?.remove();
  host = null;
  markRange(null);
  currentSpanishStore()?.clearCard();
}

export function openCard(store: SpanishStore, at: CardPayload): void {
  closeCard();
  // Only a hovered word marks its unit in the text: a selection has a mark of its own.
  store.noteCard(at.head, at.kind === 'word' ? at.sentence ?? null : null);
  host = document.createElement('div');
  host.id = 'es-card-host';
  document.body.append(host);
  root = createRoot(host);
  root.render(<Card store={store} at={at} />);
}

/** The light mark over a snapped selection while the card is open. It is painted behind the text
 * and changes no node, so the words stay readable and copying still copies what was selected. */
export function markRange(range: Range | null): void {
  if (typeof Highlight === 'undefined' || !CSS.highlights) return;
  if (range) CSS.highlights.set(MARK, new Highlight(range));
  else CSS.highlights.delete(MARK);
}

/** The light mark over the open card's unit words, for as long as the returned function is not
 * called. Painted like the selection's: a mark that changed the nodes would drop what the reader
 * is selecting at that moment. */
export function markUnits(ranges: readonly Range[]): () => void {
  if (ranges.length === 0 || typeof Highlight === 'undefined' || !CSS.highlights) return () => undefined;
  const all = CSS.highlights.get(UNIT) ?? new Highlight();
  CSS.highlights.set(UNIT, all);
  for (const r of ranges) all.add(r);
  return () => {
    for (const r of ranges) all.delete(r);
  };
}

/** What became of a selection's own translation. */
interface SpanSaid {
  text: string | null;
  rough: boolean;
  improving: boolean;
  failed: string | null;
}
const NOTHING: SpanSaid = { text: null, rough: false, improving: false, failed: null };
const NOT_TRANSLATED = 'This could not be translated.';

interface Place {
  left: number;
  top: number;
  width: number;
  /** The most the card may take; past it, it scrolls inside. */
  height: number;
  side: 'above' | 'below';
  /** Where the pointer sits, from the card's left edge; null when the card is not next to the word. */
  pointer: number | null;
}

/** Below the head, above it when there is no room there, never over the word or the selection
 * toolbar. */
export function placeCard(lines: ArrayLike<Box>, natural: number, view: { width: number; height: number }, toolbarTop: number | null): Place {
  const all = Array.from(lines);
  const first = all[0] ?? { left: 0, top: 0, right: 0, bottom: 0 };
  const last = all[all.length - 1] ?? first;
  const top = Math.min(first.top, toolbarTop ?? first.top);
  const under = view.height - EDGE - (last.bottom + GAP);
  const over = top - GAP - EDGE;
  const side = natural <= under || (natural > over && under >= over) ? 'below' : 'above';
  const height = Math.max(120, side === 'below' ? under : over);
  const width = Math.min(CARD_WIDTH, view.width - 2 * EDGE);
  const line = side === 'below' ? last : first;
  const centre = (line.left + line.right) / 2;
  const left = Math.max(EDGE, Math.min(centre - width / 2, view.width - width - EDGE));
  // The toolbar stands between the word and a card above it: a pointer would point at the toolbar.
  const apart = side === 'above' && top < first.top;
  return {
    left,
    top: side === 'below' ? last.bottom + GAP : Math.max(EDGE, top - GAP - Math.min(natural, height)),
    width,
    height,
    side,
    pointer: apart ? null : Math.max(16, Math.min(centre - left, width - 16)),
  };
}

function Card({ store, at }: { store: SpanishStore; at: CardPayload }) {
  const [meaning, setMeaning] = useState<EsWordMeaning | null>(() => (at.sentence ? store.meaningFor(at.sentence) ?? null : null));
  const [span, setSpan] = useState<SpanSaid>(NOTHING);
  const [lost, setLost] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [slow, setSlow] = useState(false);
  const [speech, setSpeech] = useState<EsSpeechState | null>(null);
  const [speakError, setSpeakError] = useState<string | null>(null);
  const [playing, setPlaying] = useState<'normal' | 'slow' | null>(null);
  const [place, setPlace] = useState<Place | null>(null);
  const body = useRef<HTMLDivElement>(null);
  const sound = useRef<HTMLAudioElement | null>(null);
  const alive = useRef(true);
  // A selection of a whole sentence or several has no sentence to ask about: the translation of
  // the selection itself is the answer.
  const asSpan = at.kind === 'span' && !at.sentence;

  // The dictionary part at once, and the in-sentence answer behind it: prepared answers are
  // instant, anything else is one call now, looked at again while it is pending.
  useEffect(() => {
    if (at.kind === 'fix' || (at.whole && at.original)) return;
    let live = true;
    let timer: number | null = null;
    setSlow(false);
    setLost(false);
    const long = window.setTimeout(() => live && setSlow(true), SLOW_LINE_MS);
    const later = (f: () => void) => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(f, CARD_POLL_MS);
    };
    // What to look at again when the host says an answer moved: one that was on its way, or a
    // better one in the place of a rough one.
    let moved: (e: SpanishEvent) => void = () => undefined;
    if (at.sentence) {
      const sentence = at.sentence;
      store.wordInfoFor([at.head]);
      const ask = (again: boolean) =>
        void store.askWord(sentence, [at.head], at.english ?? null, again, at.chatId).then((m) => {
          if (!live) return;
          setLost(!m);
          if (!m) return;
          sha = m.sha;
          setMeaning(m);
          if (m.state === 'pending' || m.improving) later(() => ask(false));
        });
      let sha = '';
      moved = (e) => e.what === 'word' && e.sha === sha && ask(false);
      ask(attempt > 0);
    } else {
      setSpan(NOTHING);
      let mine: number | null = null;
      moved = (e) => e.what === 'span' && e.id === mine && ask(e.id);
      // Asked for once, then looked up: asking again would start a failed one over, unseen.
      const ask = (id?: number) =>
        void (id === undefined ? store.ops.span(at.head, 'en', at.chatId) : store.ops.spanGet(id))
          .then((a) => {
            if (!live) return;
            mine = a.id;
            if (a.state === 'pending' || a.improving) later(() => ask(a.id));
            if (a.state === 'ready' && a.text) setSpan({ text: a.text, rough: a.rough, improving: a.improving, failed: null });
            else if (a.state !== 'pending') setSpan({ ...NOTHING, failed: a.reason ?? NOT_TRANSLATED });
          })
          .catch((e: unknown) => live && setSpan({ ...NOTHING, failed: (e instanceof Error && e.message) || NOT_TRANSLATED }));
      ask();
    }
    const off = store.bus.on('spanish', (e) => live && moved(e as unknown as SpanishEvent));
    return () => {
      live = false;
      off();
      window.clearTimeout(long);
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [store, at, attempt]);

  useEffect(() => {
    alive.current = true;
    void store.ops
      .speechState()
      .then((s) => alive.current && setSpeech(s))
      .catch(() => undefined);
    return () => {
      alive.current = false;
      sound.current?.pause();
    };
  }, [store]);

  const head = at.head.trim();
  const unit = meaning?.units.find((u) => u.key.toLowerCase() === head.toLowerCase());
  // Only a word can open a phrase: a selection is read as the whole of what was selected.
  const own = at.kind === 'word' ? ownMeaning(unit, store.readingsFor(head)) : null;
  const phrase = own && unit ? unit : undefined;
  const whole = unit?.unit ?? head;
  const heading = phrase ? head : whole;
  const single = !at.whole && at.kind !== 'fix' && unitParts(heading).length === 1;
  const readings = single ? store.readingsFor(heading) : [];
  const known = at.whole ? at.original : undefined;
  const meant = own ?? unit?.meaning ?? null;
  const answer = known ?? meant ?? span.text;
  const rough = !known && (unit?.rough ?? span.rough);
  const improving = unit ? !!meaning?.improving : span.improving;
  const others = at.kind === 'fix' || at.whole ? null : otherTranslations(whole, unit?.meaning ?? null, unit?.other ?? [], phrase ? [] : readings);
  const form = single ? formLine(readingFor(readings, meant) ?? readings[0], heading) : '';
  const sentence = at.sentence && !at.whole ? at.sentence : null;
  // The message's own English is better than a rough one made back from its Spanish.
  const made = unit?.en && !(unit.rough && at.original) ? unit.en : null;
  const en = made ? enParts(made) : null;
  const plainEn = en ? null : made ?? at.original;
  const failed = asSpan ? span.failed : lost ? NOT_TRANSLATED : meaning && (meaning.state === 'failed' || meaning.state === 'waiting') ? meaning.reason : null;

  useLayoutEffect(() => {
    const el = body.current;
    if (!el) return;
    const bar = at.kind === 'span' ? document.querySelector('[data-testid="selection-toolbar"]') : null;
    const next = placeCard(at.lines, el.scrollHeight + 2, { width: window.innerWidth, height: window.innerHeight }, bar?.getBoundingClientRect().top ?? null);
    setPlace((was) => (was && JSON.stringify(was) === JSON.stringify(next) ? was : next));
  });

  const stop = () => {
    sound.current?.pause();
    sound.current = null;
    setPlaying(null);
  };
  const say = (speed: 'normal' | 'slow') => {
    const was = playing;
    stop();
    setSpeakError(null);
    if (was === speed) return;
    setPlaying(speed);
    const a = new Audio();
    sound.current = a;
    const done = () => sound.current === a && setPlaying(null);
    const lost = () => {
      if (sound.current !== a || !alive.current) return;
      setPlaying(null);
      setSpeakError('This could not be spoken just now.');
    };
    void fetchSound(store.ops, speech?.voice, (at.whole ? head : heading).replace(/…/g, ' '))
      .then((data) => {
        // Stopped, replaced or closed while the sound was on its way.
        if (sound.current !== a || !alive.current) return;
        a.src = data;
        a.defaultPlaybackRate = speed === 'slow' ? SLOW_RATE : 1;
        a.onended = done;
        return a.play();
      })
      .catch(lost);
  };
  const speaker = (speed: 'normal' | 'slow', label: string, icon: ReactNode) => (
    <button
      type="button"
      className={`es-card-say es-card-say-${speed}`}
      data-testid={speed === 'slow' ? 'es-say-slow' : 'es-say'}
      data-playing={playing === speed ? '' : undefined}
      aria-label={playing === speed ? 'Stop' : label}
      title={playing === speed ? 'Stop' : label}
      onClick={() => say(speed)}
    >
      {playing === speed ? <IconStop size={speed === 'slow' ? 12 : 14} filled /> : icon}
    </button>
  );

  const retry = (
    <button type="button" className="es-card-retry" onClick={() => setAttempt((n) => n + 1)}>
      Try again
    </button>
  );

  return createPortal(
    <div
      className="es-card"
      data-testid="es-card"
      data-kind={at.kind}
      data-side={place?.side}
      onMouseEnter={at.keep}
      onMouseDown={(e) => e.stopPropagation()}
      style={place ? { left: place.left, top: place.top, width: place.width } : { left: 0, top: 0, width: CARD_WIDTH, visibility: 'hidden' }}
    >
      {place && place.pointer !== null && <span className="es-card-pointer" style={{ left: place.pointer }} aria-hidden="true" />}
      <div ref={body} className="es-card-body" style={place ? { maxHeight: place.height } : undefined}>
        <div className="es-card-top">
          <div className="es-card-head">
            <div className="es-card-title">
              {at.whole ? <span className="es-card-label">In English</span> : <span className="es-card-word" lang="es">{heading}</span>}
              {form && (
                <span className="es-card-form" data-testid="es-card-form">
                  {form}
                </span>
              )}
            </div>
            {speech?.available && (
              <div className="es-card-speakers">
                {speaker('slow', 'Hear it slowly', <IconSlow size={14} />)}
                {speaker('normal', 'Hear it', <IconSpeaker size={16} />)}
              </div>
            )}
          </div>
          {speakError && <div className="es-card-error">{speakError}</div>}
          <div className={at.whole ? 'es-card-meaning es-card-meaning-long' : 'es-card-meaning'} data-testid="es-card-meaning" aria-live="polite">
            {at.kind === 'fix' ? (
              <span className="es-card-quiet">You wrote: {at.written}</span>
            ) : answer ? (
              answer
            ) : failed ? (
              <span className="es-card-busy" data-testid="es-card-busy">
                {failed} {retry}
              </span>
            ) : slow ? (
              <span className="es-card-busy" data-testid="es-card-busy">
                Still working on it {retry}
              </span>
            ) : (
              <span className="es-card-waiting" data-testid="es-card-waiting" role="status" aria-label="Translating" />
            )}
          </div>
          {answer && rough && <QuickMark improving={improving} />}
        </div>
        {phrase && (
          <div className="es-card-phrase" data-testid="es-card-phrase">
            <span className="es-card-label">In this phrase</span>
            <div lang="es">{markedSentence(phrase.unit, head)}</div>
            <div className="es-card-phrase-meaning">{phrase.meaning}</div>
          </div>
        )}
        {others && (
          <div className="es-card-others" data-testid="es-card-other">
            <span className="es-card-label">{others.title}</span>
            {others.rows.map((o) => (
              <div key={o} className="es-card-row">
                {o}
              </div>
            ))}
          </div>
        )}
        {sentence && (
          <div className="es-card-sentence" data-testid="es-card-sentence">
            <div lang="es">{markedSentence(sentence, whole)}</div>
            {en && (
              <div className="es-card-en">
                {en.before}
                <mark className="es-card-unit-en">{en.marked}</mark>
                {en.after}
              </div>
            )}
            {plainEn && <div className="es-card-en">{plainEn}</div>}
          </div>
        )}
        {!at.noLesson && at.kind !== 'fix' && (
          <button
            type="button"
            className="es-card-learn"
            data-testid="es-card-learn"
            onClick={() =>
              openLesson(store, {
                selection: at.whole ? head : whole,
                sentence: at.sentence ?? null,
                english: at.english ?? null,
                chatId: at.chatId,
                translation: phrase?.meaning ?? answer ?? null,
              })
            }
          >
            Learn more
          </button>
        )}
      </div>
    </div>,
    document.body,
  );
}

/** The Spanish sentence with the unit's words marked, neighbours in one mark. */
function markedSentence(text: string, unit: string): ReactNode[] {
  const marked = unitAt(text, unit);
  const words = [...text.matchAll(/[\p{L}\p{M}ñ]+/gu)];
  const out: ReactNode[] = [];
  let last = 0;
  for (let i = 0; i < words.length; i++) {
    if (!marked.has(i)) continue;
    let end = i;
    // Words side by side, with only spaces between them, take one mark.
    while (marked.has(end + 1) && /^\s*$/.test(text.slice((words[end]?.index ?? 0) + (words[end]?.[0].length ?? 0), words[end + 1]?.index))) end += 1;
    const from = words[i]?.index ?? 0;
    const to = (words[end]?.index ?? 0) + (words[end]?.[0].length ?? 0);
    out.push(text.slice(last, from), <mark key={from} className="es-card-unit">{text.slice(from, to)}</mark>);
    last = to;
    i = end;
  }
  out.push(text.slice(last));
  return out;
}
