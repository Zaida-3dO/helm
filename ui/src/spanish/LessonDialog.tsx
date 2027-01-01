// The "Learn more" dialog: a mini lesson on exactly what the reader selected, made by a local
// model that thinks. The dialog opens at once with the phrase, its translation and the speaker;
// the chips come in after a couple of seconds, and the sections fill in as each arrives, one at
// a time with arrows, keys and swipe. Closing does not lose it: the lesson is stored, and opening
// it again is instant. "Make it again" is there for a bad one.
//
// Every Spanish word in a lesson behaves like Spanish text in a message: the speaker, the card on
// hover or focus, the card on selecting. A card inside a lesson does not offer another lesson.

import { createRoot, type Root } from 'react-dom/client';
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type MouseEvent,
  type ReactNode,
} from 'react';
import type { EsLessonAnswer, EsLessonBlock, EsSpeechState, EsWord } from '../api/generated/spanish/index.ts';
import { Dialog } from '../ui/Dialog.tsx';
import { IconChevronLeft, IconChevronRight, IconSpeaker, IconStop, IconThumbsDown, IconThumbsUp } from '../ui/icons.tsx';
import { decorate } from './decorate.ts';
import { endingSplit, VOTE_REASONS } from './model.ts';
import { closeCard, openCard } from './WordCard.tsx';
import { fetchSound } from './speak.ts';
import type { SpanishStore } from './store.ts';
import './spanish.css';

/** How long the pointer rests on a lesson word before its card shows. */
const WORD_DWELL_MS = 350;
/** How often the dialog looks again while the lesson is pending. */
const LESSON_POLL_MS = 2_000;
/** A horizontal swipe this long steps through the sections. */
const SWIPE_PX = 50;

export interface LessonPayload {
  /** What was selected: the word, the unit, or the selection itself. */
  selection: string;
  /** The sentence it sits in, when it does. */
  sentence?: string | null;
  /** The English original of the message, when there is one. */
  english?: string | null;
  /** The translation the card already had, shown at once. */
  translation?: string | null;
  /** The chat it was read in: the lesson is forgotten with it. */
  chatId?: string;
}

/** One dialog at a time, in a root of its own. */
let root: Root | null = null;
let host: HTMLElement | null = null;

export function closeLesson(): void {
  root?.unmount();
  root = null;
  host?.remove();
  host = null;
}

export function openLesson(store: SpanishStore, at: LessonPayload): void {
  closeLesson();
  closeCard();
  host = document.createElement('div');
  host.id = 'es-lesson-host';
  document.body.append(host);
  root = createRoot(host);
  root.render(<Lesson store={store} at={at} />);
}

/** The Spanish texts of one section: the pieces, the compare lines, the roles, the table forms
 * and the examples — the words a lesson word may be looked up in. */
function sectionTexts(blocks: EsLessonBlock[]): string[] {
  const out: string[] = [];
  for (const b of blocks) {
    switch (b.kind) {
      case 'pieces':
        b.parts.forEach((p) => out.push(p.es));
        break;
      case 'compare':
        out.push(...b.spanish);
        break;
      case 'roles':
        b.nodes.forEach((n) => out.push(n.es));
        break;
      case 'table':
        b.forms.forEach((f) => out.push(f.form));
        break;
      case 'examples':
        b.items.forEach((i) => out.push(i.es));
        break;
      default:
        break;
    }
  }
  return out;
}

function Lesson({ store, at }: { store: SpanishStore; at: LessonPayload }) {
  const [answer, setAnswer] = useState<EsLessonAnswer | null>(null);
  const [view, setView] = useState(0);
  const [speech, setSpeech] = useState<EsSpeechState | null>(null);
  const [speakError, setSpeakError] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [downOpen, setDownOpen] = useState(false);
  const [reasons, setReasons] = useState<string[]>([]);
  const [note, setNote] = useState('');
  const [run, setRun] = useState(0);
  const [readError, setReadError] = useState(false);
  const sound = useRef<HTMLAudioElement | null>(null);
  const body = useRef<HTMLDivElement>(null);
  const blocks = useRef<HTMLDivElement>(null);
  const touch = useRef<{ x: number; y: number } | null>(null);
  // The store's version: the dictionary entries the lesson's words are looked up with arrive
  // through it, and the marks are drawn once they do.
  useSyncExternalStore(store.subscribe, () => store.version);

  const ask = useCallback(
    (again: boolean): Promise<void> =>
      store.ops
        .lesson({
          selection: at.selection,
          sentence: at.sentence ?? null,
          english: at.english ?? null,
          chatId: at.chatId,
          ...(again ? { again: true } : {}),
        })
        .then((a) => setAnswer(a))
        .catch(() => undefined),
    [store, at],
  );

  // The lesson: asked at once, looked again while it is pending, and again on every `lesson`
  // event (the events only say a lesson moved; the answer is read here). `run` starts the loop
  // over after "Make it again" or "Try again", so the new lesson is polled too.
  useEffect(() => {
    let live = true;
    let misses = 0;
    const loop = async () => {
      while (live) {
        // A refused call is looked at again too: the lesson may be there a moment later. Three
        // in a row and the dialog says it could not read the lesson, rather than spin for ever.
        const a = await store.ops
          .lesson({ selection: at.selection, sentence: at.sentence ?? null, english: at.english ?? null, chatId: at.chatId })
          .catch(() => undefined);
        if (!live) return;
        if (a) {
          setAnswer(a);
          setReadError(false);
          misses = 0;
        } else {
          misses += 1;
          if (misses >= 3) {
            setReadError(true);
            return;
          }
        }
        if (a && a.state !== 'pending') return;
        await new Promise((r) => setTimeout(r, LESSON_POLL_MS));
      }
    };
    void loop();
    const off = store.bus.on('spanish', (e) => {
      if ((e as unknown as { what?: string }).what === 'lesson') void ask(false);
    });
    return () => {
      live = false;
      off();
      sound.current?.pause();
    };
  }, [store, at, ask, run]);

  useEffect(() => {
    let live = true;
    void store.ops
      .speechState()
      .then((s) => live && setSpeech(s))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [store]);

  const sections = answer?.sections ?? [];
  const parts = answer?.parts ?? [];
  // The view never points past the sections there are.
  const shown = sections.length === 0 ? 0 : Math.min(view, sections.length - 1);

  // The dictionary entries the lesson's words need, fetched once per change of the sections.
  const tokens = useMemo(() => {
    const set = new Set<string>();
    for (const sec of sections) {
      for (const t of sectionTexts(sec.blocks)) {
        for (const m of t.matchAll(/\p{L}[\p{L}\p{M}]*/gu)) set.add(m[0]);
      }
    }
    return [...set];
  }, [sections]);
  useEffect(() => {
    if (tokens.length > 0) store.wordInfoFor(tokens);
  }, [tokens, store]);

  // Which of them have arrived: the marks are drawn again when that changes, and only then.
  const known = tokens.filter((w) => store.readingsFor(w).length > 0).join(' ');
  const lessonWords = useMemo<EsWord[]>(() => {
    const out: EsWord[] = [];
    for (const w of tokens) {
      const info = store.readingsFor(w)[0];
      if (info) {
        out.push({
          surface: w,
          key: w.toLowerCase(),
          lemma: info.lemma,
          gloss: info.senses[0] ?? null,
          strength: 0,
          weak: true,
          isNew: false,
          variant: null,
        });
      }
    }
    return out;
  }, [tokens, known, store]);

  // Mark the words of the drawn section that the table knows; hover and focus open their card.
  // Marking rewrites text nodes, so it is kept to the blocks, which never change once drawn (the
  // wrapper is replaced with the section): text the dialog updates itself must stay its own.
  useEffect(() => {
    if (blocks.current && lessonWords.length > 0) decorate(blocks.current, lessonWords, []);
  }, [lessonWords, shown, answer]);

  // A new section: the vote row of the last one goes away.
  useEffect(() => {
    setDownOpen(false);
    setReasons([]);
    setNote('');
  }, [shown]);

  const openWordCard = useCallback(
    (el: HTMLElement) => {
        openCard(store, {
        kind: 'word',
        head: el.textContent ?? '',
        lines: Array.from(el.getClientRects()),
        sentence: el.closest('[data-es-sentence]')?.getAttribute('data-es-sentence') ?? null,
        english: null,
        chatId: at.chatId,
        noLesson: true,
        keep: () => undefined,
      });
    },
    [store, at],
  );

  // The pointer's rest on a word before its card opens; left early, or the dialog closed, it
  // opens nothing.
  const dwell = useRef<number | undefined>(undefined);
  const stopDwell = useCallback(() => window.clearTimeout(dwell.current), []);
  useEffect(() => stopDwell, [stopDwell]);

  const onOver = useCallback(
    (e: MouseEvent) => {
      const el = (e.target as Element | null)?.closest?.('.es-w') as HTMLElement | null;
      if (!el || !body.current?.contains(el)) return;
      // A nudge of the pointer on the same word leaves the card be.
      if (store.cardState()?.head === (el.textContent ?? '')) return;
      stopDwell();
      dwell.current = window.setTimeout(() => openWordCard(el), WORD_DWELL_MS);
    },
    [openWordCard, store, stopDwell],
  );

  const speak = (text: string) => {
    if (sound.current && !sound.current.paused) {
      sound.current.pause();
      return;
    }
    void fetchSound(store.ops, speech?.voice, text)
      .then((data) => {
        sound.current?.pause();
        const a = new Audio(data);
        a.onplay = () => setPlaying(true);
        a.onpause = () => setPlaying(false);
        a.onended = () => setPlaying(false);
        sound.current = a;
        void a.play().catch(() => setSpeakError(true));
      })
      .catch(() => setSpeakError(true));
  };

  const step = (delta: number) => {
    if (sections.length <= 1) return;
    setView((v) => Math.min(sections.length - 1, Math.max(0, v + delta)));
  };

  const voteFor = (section: number) => answer?.votes.find((v) => v.section === section)?.up ?? null;

  const castVote = (up: boolean, nextReasons: string[] = reasons, nextNote: string = note) => {
    if (!answer) return;
    setDownOpen(!up);
    if (!up) {
      setReasons(nextReasons);
      setNote(nextNote);
    }
    void store.ops
      .lessonVote({
        lessonId: answer.id,
        section: shown,
        up,
        reasons: up ? [] : nextReasons,
        note: up || nextNote.trim() === '' ? null : nextNote.trim(),
      })
      .then(() => ask(false))
      .catch(() => undefined);
  };

  const state = answer?.state ?? 'pending';
  const pending = state === 'pending';
  const failed = state === 'failed' || state === 'waiting' || readError;
  const moreComing = pending && sections.length > 0 && sections.length < parts.length;
  // What the selection says: the card's translation, else what the lesson's one part says.
  const translation = at.translation || (parts.length === 1 ? sections[0]?.en : null);

  return (
    <Dialog
      title={at.selection}
      onClose={closeLesson}
      wide
      padded
      testId="es-lesson"
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') step(-1);
        if (e.key === 'ArrowRight') step(1);
      }}
      headerActions={
        speech?.available && (
          <button
            type="button"
            className="es-card-say"
            aria-label={playing ? 'Stop' : 'Hear it'}
            title={playing ? 'Stop' : 'Hear it'}
            data-testid="es-lesson-say"
            data-playing={playing ? '' : undefined}
            onClick={() => speak(at.selection)}
          >
            {playing ? <IconStop size={14} filled /> : <IconSpeaker size={16} />}
          </button>
        )
      }
      footer={
        answer && sections.length > 0 && !failed ? (
          <div className="es-lesson-foot">
            <span className="es-lesson-votes">
              <button
                type="button"
                className={`es-lesson-thumb${voteFor(shown) === true ? ' on' : ''}`}
                aria-label="Good lesson"
                data-testid="es-lesson-up"
                onClick={() => castVote(true)}
              >
                <IconThumbsUp size={15} />
              </button>
              <button
                type="button"
                className={`es-lesson-thumb${voteFor(shown) === false ? ' on' : ''}`}
                aria-label="Bad lesson"
                data-testid="es-lesson-down"
                onClick={() => castVote(false)}
              >
                <IconThumbsDown size={15} />
              </button>
            </span>
            <button
              type="button"
              className="ui-btn ui-btn-secondary"
              data-testid="es-lesson-again"
              onClick={() => {
                setView(0);
                void ask(true).then(() => setRun((r) => r + 1));
              }}
            >
              Make it again
            </button>
          </div>
        ) : undefined
      }
    >
      <div
        className="es-lesson-body"
        data-es-lesson=""
        ref={body}
        onMouseOver={onOver}
        onMouseOut={stopDwell}
        onFocus={(e) => {
          const el = (e.target as Element | null)?.closest?.('.es-w') as HTMLElement | null;
          if (el) openWordCard(el);
        }}
        onTouchStart={(e) => {
          const t = e.touches[0];
          touch.current = t ? { x: t.clientX, y: t.clientY } : null;
        }}
        onTouchEnd={(e) => {
          const start = touch.current;
          touch.current = null;
          const t = e.changedTouches[0];
          if (!start || !t) return;
          const dx = t.clientX - start.x;
          const dy = t.clientY - start.y;
          if (Math.abs(dx) > SWIPE_PX && Math.abs(dx) > Math.abs(dy)) step(dx < 0 ? 1 : -1);
        }}
      >
        {translation && (
          <div className="es-lesson-translate" data-testid="es-lesson-translate">
            {translation}
          </div>
        )}
        {speakError && <div className="es-lesson-error muted">It could not be read aloud.</div>}

        {parts.length > 1 && (
          <div className="es-lesson-chips" data-testid="es-lesson-chips">
            {parts.map((p, i) => (
              <button
                type="button"
                key={p.text}
                className={`es-lesson-chip${i === shown && sections.length > 0 ? ' on' : ''}`}
                data-testid="es-lesson-chip"
                onClick={() => setView(i)}
              >
                {p.text}
              </button>
            ))}
          </div>
        )}

        {failed && (
          <div className="es-lesson-failed" data-testid="es-lesson-failed">
            <p>{state === 'waiting' ? 'Only a local model can write a lesson, and none can be asked right now. Try again in a while.' : 'Only a local model can write a lesson, and it did not finish this one.'}</p>
            <button
              type="button"
              className="ui-btn ui-btn-secondary"
              data-testid="es-lesson-retry"
              onClick={() => {
                setView(0);
                void ask(true).then(() => setRun((r) => r + 1));
              }}
            >
              Try again
            </button>
          </div>
        )}

        {!failed && sections.length === 0 && (
          <div className="es-lesson-loading" data-testid="es-lesson-loading">
            <p className="muted">Making the lesson… about half a minute, longer when the model is busy.</p>
            <div className="es-lesson-skeleton" aria-hidden="true">
              <span />
              <span />
              <span />
            </div>
          </div>
        )}

        {sections.length > 0 && (
          <div className="es-lesson-section" data-testid="es-lesson-section">
            {sections.length > 1 && (
              <div className="es-lesson-nav">
                <button type="button" className="ui-btn ui-btn-icon" aria-label="Previous" disabled={shown === 0} onClick={() => step(-1)} data-testid="es-lesson-prev">
                  <IconChevronLeft size={15} />
                </button>
                <span className="muted" data-testid="es-lesson-count">
                  {shown + 1} of {sections.length}
                </span>
                <button
                  type="button"
                  className="ui-btn ui-btn-icon"
                  aria-label="Next"
                  disabled={shown >= sections.length - 1}
                  onClick={() => step(1)}
                  data-testid="es-lesson-next"
                >
                  <IconChevronRight size={15} />
                </button>
              </div>
            )}
            <div key={`${answer?.id}-${shown}`} ref={blocks}>
              {(sections[shown]?.blocks ?? []).map((b, i) => (
                <div className="es-lesson-block" key={i}>
                  <div className="es-lesson-label">{BLOCK_LABELS[b.kind]}</div>
                  <BlockView b={b} speak={speak} />
                </div>
              ))}
            </div>
          </div>
        )}

        {moreComing && (
          <p className="es-lesson-more muted" data-testid="es-lesson-more">
            More is coming…
          </p>
        )}

        {downOpen && voteFor(shown) === false && (
          <div className="es-lesson-reasons" data-testid="es-lesson-reasons">
            {VOTE_REASONS.map((r) => (
              <button
                type="button"
                key={r.value}
                className={`es-lesson-reason${reasons.includes(r.value) ? ' on' : ''}`}
                data-testid={`es-lesson-reason-${r.value}`}
                onClick={() => {
                  const next = reasons.includes(r.value) ? reasons.filter((x) => x !== r.value) : [...reasons, r.value];
                  castVote(false, next, note);
                }}
              >
                {r.label}
              </button>
            ))}
            <input
              className="ui-input"
              placeholder="In your own words (optional)"
              value={note}
              aria-label="Your words"
              data-testid="es-lesson-note"
              onChange={(e) => setNote(e.target.value)}
              onBlur={() => note.trim() !== '' && castVote(false, reasons, note)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') castVote(false, reasons, note);
              }}
            />
          </div>
        )}
      </div>
    </Dialog>
  );
}

const BLOCK_LABELS: Record<EsLessonBlock['kind'], string> = {
  meaning: 'What it means',
  pieces: 'How it is built',
  compare: 'Next to English',
  roles: 'Who does what',
  table: 'Forms',
  scene: 'Picture it',
  watchOut: 'Watch out',
  examples: 'Examples',
};

/** The colour of a part, the same in both languages. */
const tone = (i: number): string => `es-tone-${i % 6}`;

/** Spanish above English with a line between the matching parts, so another order or a missing
 * word shows. The lines are measured from where the parts landed. */
function Compare({ b }: { b: Extract<EsLessonBlock, { kind: 'compare' }> }): ReactNode {
  const box = useRef<HTMLDivElement>(null);
  const [lines, setLines] = useState<Array<{ from: number; to: number; part: number }>>([]);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    // Offsets, not screen rectangles: the dialog may still be scaling in.
    const middle = (name: string) => {
      const part = el.querySelector<HTMLElement>(`[data-part="${name}"]`);
      return part ? part.offsetLeft + part.offsetWidth / 2 : 0;
    };
    const measure = () =>
      setLines(
        b.english.flatMap((m, i) => (m.of == null ? [] : [{ from: middle(`es${m.of}`), to: middle(`en${i}`), part: m.of }])),
      );
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const seen = new ResizeObserver(measure);
    el.querySelectorAll('[data-part]').forEach((n) => seen.observe(n));
    return () => seen.disconnect();
  }, [b]);
  return (
    <div className="es-lesson-compare" data-testid="es-block-compare" ref={box}>
      <div className="es-lesson-crow">
        {b.spanish.map((es, i) => (
          <span className={`es-lesson-cpart ${tone(i)}`} data-part={`es${i}`} key={i}>
            <span className="es-es" data-es-sentence={es}>
              {es}
            </span>
          </span>
        ))}
      </div>
      <svg className="es-lesson-links" aria-hidden="true">
        {lines.map((l, i) => (
          <line className={tone(l.part)} x1={l.from} y1="0" x2={l.to} y2="100%" key={i} />
        ))}
      </svg>
      <div className="es-lesson-crow">
        {b.english.map((m, i) => (
          <span className={`es-lesson-cpart ${m.of == null ? 'alone' : tone(m.of)}`} data-part={`en${i}`} key={i}>
            {m.en}
          </span>
        ))}
      </div>
    </div>
  );
}

/** One block of a section, drawn in Helm's own look. The Spanish pieces carry their sentence for
 * the card; nothing the model wrote is drawn as HTML or SVG. */
function BlockView({ b, speak }: { b: EsLessonBlock; speak: (text: string) => void }): ReactNode {
  switch (b.kind) {
    case 'meaning':
      return (
        <p className="es-lesson-meaning" data-testid="es-block-meaning">
          {b.text}
        </p>
      );
    case 'pieces':
      return (
        <div className="es-lesson-pieces" data-testid="es-block-pieces">
          {b.parts.map((p, i) => (
            <span className={`es-lesson-piece ${tone(i)}`} key={i}>
              <span className="es-es" data-es-sentence={p.es}>
                {p.es}
              </span>
              <span className="es-en">{p.en}</span>
            </span>
          ))}
        </div>
      );
    case 'compare':
      return <Compare b={b} />;
    case 'roles':
      return (
        <div className="es-lesson-roles" data-testid="es-block-roles">
          {b.nodes.map((n, i) => (
            <span className="es-lesson-role" key={i}>
              {i > 0 && (
                <span className="es-lesson-arrow" aria-hidden="true">
                  →
                </span>
              )}
              <span className="es-lesson-role-node">
                <span className="es-es" data-es-sentence={n.es}>
                  {n.es}
                </span>
                {n.en && <span className="es-en muted">{n.en}</span>}
              </span>
            </span>
          ))}
        </div>
      );
    case 'table':
      return (
        <div className="es-lesson-table" data-testid="es-block-table">
          <span className="es-lesson-lemma">{b.lemma}</span>
          <span className="es-lesson-forms">
            {b.forms.map((f, i) => {
              const [base, ending] = endingSplit(b.lemma, f.form);
              return (
                <span className={`es-lesson-form${f.marked ? ' marked' : ''}`} key={i} data-es-sentence={f.form}>
                  {base}
                  {ending && <mark className="es-lesson-ending">{ending}</mark>}
                </span>
              );
            })}
          </span>
        </div>
      );
    case 'scene':
      return (
        <div className="es-lesson-scene" data-testid="es-block-scene">
          {b.icons.map((ic, i) => (
            <span key={i} aria-hidden="true">
              {`${ic}\u{fe0f}`}
            </span>
          ))}
        </div>
      );
    case 'watchOut':
      return (
        <div className="es-lesson-watch" data-testid="es-block-watch">
          {b.text}
        </div>
      );
    case 'examples':
      return (
        <div className="es-lesson-examples" data-testid="es-block-examples">
          {b.items.map((it, i) => (
            <span className="es-lesson-example" key={i}>
              <span className="es-es" data-es-sentence={it.es}>
                {it.es}
              </span>
              <button
                type="button"
                className="es-card-say es-card-say-slow"
                aria-label="Hear it"
                title="Hear it"
                data-testid="es-example-say"
                onClick={() => speak(it.es)}
              >
                <IconSpeaker size={14} />
              </button>
              <span className="es-en muted">{it.en}</span>
            </span>
          ))}
        </div>
      );
  }
}