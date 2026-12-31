// The word card opens by itself when a selection inside one Spanish message is let go: no button
// to press first. The range snaps to whole words (a word even partly covered counts), the snapped
// range gets a light mark of its own while the browser's selection is left alone, and code, paths
// and links inside the selection are not translated. A selection reaching into another message,
// or into the English fold, gets no card: the ordinary toolbar works as now.

import { closeCard, markRange, openCard } from './WordCard.tsx';
import { sentenceAt, snapOffsets, splitSentences } from './model.ts';
import { currentSpanishStore, type SpanishStore } from './store.ts';

/** Where a marked word must never be taken from: code, links, keys, the English fold, and what
 * Markdown hydrates. */
const SKIP =
  'code, pre, a, kbd, samp, script, style, button, math, .es-card, .selection-toolbar, [data-es-original]';

function rowIdOf(node: Node | null): number | null {
  const el = node instanceof Element ? node : node?.parentElement;
  const row = el?.closest('[data-row-id]');
  const id = row ? Number(row.getAttribute('data-row-id')) : NaN;
  return Number.isFinite(id) ? id : null;
}

interface Piece {
  node: Text;
  from: number;
  to: number;
  text: string;
}

/** The selected text node by node, in order, without code, links and keys: their offsets are into
 * the joined text, which is what the card snaps and the sentence is cut from. */
function selectedPieces(body: HTMLElement, range: Range): Piece[] {
  const out: Piece[] = [];
  const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement?.closest(SKIP) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const node = n as Text;
    const whole = document.createRange();
    whole.selectNodeContents(node);
    // No overlap either way.
    if (range.compareBoundaryPoints(Range.END_TO_START, whole) >= 0) continue;
    if (whole.compareBoundaryPoints(Range.END_TO_START, range) >= 0) continue;
    const before = whole.cloneRange();
    before.setEnd(range.startContainer, range.startOffset);
    const upto = whole.cloneRange();
    upto.setEnd(range.endContainer, range.endOffset);
    const from = before.toString().length;
    const to = Math.min(node.data.length, upto.toString().length);
    if (to > from) out.push({ node, from, to, text: node.data.slice(from, to) });
  }
  return out;
}

/** A range over `text` offsets [s, e) built back from the pieces' own offsets. */
function rangeFor(pieces: Piece[], s: number, e: number): Range | null {
  let acc = 0;
  for (const p of pieces) {
    const len = p.to - p.from;
    if (s < acc + len && e > acc) {
      const r = document.createRange();
      const from = Math.max(0, s - acc) + p.from;
      const to = Math.min(len, e - acc) + p.from;
      r.setStart(p.node, from);
      r.setEnd(p.node, to);
      return r;
    }
    acc += len;
  }
  return null;
}

/** A selection inside a lesson: the card opens as it does in a message, but with the lesson's own
 * Spanish string as the sentence, no row to score, and no lesson of its own. */
function openLessonCard(store: SpanishStore, lesson: Element, range: Range): void {
  const pieces = selectedPieces(lesson as HTMLElement, range);
  if (pieces.length === 0) return;
  const text = pieces.map((p) => p.text).join('');
  const [s0, e0] = snapOffsets(text, 0, text.length);
  const snapped = text.slice(s0, e0);
  if (!snapped.trim()) return;
  const snappedRange = rangeFor(pieces, s0, e0);
  const box = snappedRange?.getBoundingClientRect() ?? range.getBoundingClientRect();
  const holder = (range.startContainer instanceof Element
    ? range.startContainer
    : range.startContainer.parentElement)?.closest('[data-es-sentence]');
  const sentence = holder?.textContent?.trim() ?? null;
  const whole = sentence === null || snapped.trim() === sentence;
  store.noteCard(snapped, whole ? null : sentence);
  openCard(store, {
    kind: 'span',
    head: snapped,
    rect: { left: box.left, bottom: box.bottom },
    sentence: whole ? null : sentence,
    english: null,
    whole,
    noLesson: true,
    keep: () => undefined,
  });
  if (snappedRange) markRange(snappedRange.getClientRects());
}

/** Installs the listener; the returned function removes it. */
export function installSelectionCard(): () => void {
  const onUp = (e: MouseEvent) => {
    const t = e.target as Element | null;
    if (t?.closest?.('.selection-toolbar, .es-card, .es-card-mark-layer')) return;
    const store = currentSpanishStore();
    if (!store) return;
    const s = document.getSelection();
    if (!s || s.isCollapsed || s.rangeCount === 0) return;
    const range = s.getRangeAt(0);
    const anchorNode = s.anchorNode instanceof Element ? s.anchorNode : s.anchorNode?.parentElement;
    const lesson = anchorNode?.closest('[data-es-lesson]');
    if (lesson) {
      if (lesson.contains(range.commonAncestorContainer)) openLessonCard(store, lesson, range);
      return;
    }
    const anchorRow = rowIdOf(s.anchorNode);
    const focusRow = rowIdOf(s.focusNode);
    if (anchorRow === null || anchorRow !== focusRow) return;
    const body = anchorNode?.closest('[data-es-body]');
    if (!body || !body.contains(range.commonAncestorContainer)) return;
    const pieces = selectedPieces(body as HTMLElement, range);
    if (pieces.length === 0) return;
    const text = pieces.map((p) => p.text).join('');
    const [s0, e0] = snapOffsets(text, 0, text.length);
    const snapped = text.slice(s0, e0);
    if (!snapped.trim()) return;
    const snappedRange = rangeFor(pieces, s0, e0);
    const sentences = splitSentences(text);
    const sentence = sentenceAt(sentences, s0, e0);
    const whole = snapped.trim() === text.trim() || !sentence;
    const box = snappedRange?.getBoundingClientRect() ?? range.getBoundingClientRect();
    const toolbar = document.querySelector<HTMLElement>('[data-testid="selection-toolbar"]');
    const english = store.englishFor(anchorRow) ?? null;
    store.noteSpan([anchorRow], snapped);
    openCard(store, {
      kind: 'span',
      head: snapped,
      rect: { left: box.left, bottom: box.bottom },
      toolbarTop: toolbar ? toolbar.getBoundingClientRect().top : undefined,
      sentence: whole ? undefined : sentence?.text,
      english,
      whole,
      keep: () => undefined,
    });
    if (snappedRange) markRange(snappedRange.getClientRects());
  };
  const onDown = (e: MouseEvent) => {
    const t = e.target as Element | null;
    if (t?.closest?.('.es-card, .selection-toolbar')) return;
    closeCard();
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === 'Escape') closeCard();
  };
  document.addEventListener('mouseup', onUp);
  document.addEventListener('mousedown', onDown);
  document.addEventListener('keydown', onKey);
  return () => {
    document.removeEventListener('mouseup', onUp);
    document.removeEventListener('mousedown', onDown);
    document.removeEventListener('keydown', onKey);
  };
}