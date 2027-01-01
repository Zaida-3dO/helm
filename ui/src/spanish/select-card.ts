// The word card opens by itself when a selection inside one Spanish message is let go: no button
// to press first. The range snaps to whole words (a word even partly covered counts), the snapped
// range gets a light mark behind it while the browser's selection is left alone, and code, paths
// and links inside the selection are not translated. A selection reaching into another message,
// or into the English fold, gets no card: the ordinary toolbar works as now.

import { closeCard, markRange, openCard } from './WordCard.tsx';
import { lettersOf, sentenceAt, sentencesOf, snapOffsets, type SentenceSpan } from './model.ts';
import { currentSpanishStore } from './store.ts';

/** What is no part of a message's text. */
const OUTSIDE = 'script, style, .es-mark, .es-card, .selection-toolbar, [data-es-original], [data-testid="es-own-original"], .md-code-tools';
/** What stands in a sentence but is never translated as a word. */
const SKIP = 'code, pre, a, kbd, samp, button, math';
/** Where one line of text ends and the next begins. */
const BLOCK = 'p, li, h1, h2, h3, h4, h5, h6, td, th, pre, blockquote, div';

interface Run {
  node: Text;
  /** Where the node's text starts in the whole. */
  at: number;
  skip: boolean;
}

/** A message's text as it is drawn, its lines apart, and which text node each part is. */
export function bodyText(body: HTMLElement): { text: string; runs: Run[] } {
  const runs: Run[] = [];
  let text = '';
  let block: Element | null = null;
  const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement?.closest(OUTSIDE) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const node = n as Text;
    const here = node.parentElement?.closest(BLOCK) ?? null;
    // The line breaks Markdown leaves between blocks are not text of theirs.
    if (!node.data.trim() && /^(UL|OL|TABLE|TBODY|TR)$|md/.test(`${node.parentElement?.tagName} ${node.parentElement?.className}`)) continue;
    if (runs.length && here !== block) text += '\n';
    block = here;
    runs.push({ node, at: text.length, skip: !!node.parentElement?.closest(SKIP) });
    text += node.data.replace(/\n/g, ' ');
  }
  return { text, runs };
}

/** The sentence of a drawn message a node stands in, and the text it is a place in. */
export function sentenceIn(body: HTMLElement, node: Node): (SentenceSpan & { drawn: string }) | undefined {
  const { text, runs } = bodyText(body);
  const run = runs.find((r) => r.node === node || node.contains(r.node));
  const found = run && sentenceAt(sentencesOf(text), run.at, run.at + 1);
  return found && { ...found, drawn: text };
}

/** The part of the message's text a range covers, leaving out what is never translated. */
function covered(runs: Run[], range: Range): [number, number] | null {
  let start = -1;
  let end = -1;
  for (const r of runs) {
    if (r.skip || !range.intersectsNode(r.node)) continue;
    const from = range.startContainer === r.node ? range.startOffset : 0;
    const to = range.endContainer === r.node ? range.endOffset : r.node.data.length;
    if (to <= from) continue;
    if (start < 0) start = r.at + from;
    end = r.at + to;
  }
  return start < 0 ? null : [start, end];
}

/** The range over the text offsets `[s, e)`. */
function rangeFor(runs: Run[], s: number, e: number): Range | null {
  const first = runs.find((r) => s < r.at + r.node.data.length);
  const last = [...runs].reverse().find((r) => e > r.at);
  if (!first || !last) return null;
  const range = document.createRange();
  range.setStart(first.node, Math.max(0, s - first.at));
  range.setEnd(last.node, Math.min(last.node.data.length, e - last.at));
  return range;
}

function rowIdOf(node: Node | null): number | null {
  const el = node instanceof Element ? node : node?.parentElement;
  const row = el?.closest('[data-row-id]');
  const id = row ? Number(row.getAttribute('data-row-id')) : NaN;
  return Number.isFinite(id) ? id : null;
}

/** Installs the listener; the returned function removes it. */
export function installSelectionCard(): () => void {
  // The Spanish text the mouse went down in. A selection outlives a click on a button, in a lesson
  // over it say, and that click must not open its card again.
  let pressedIn: Element | null = null;
  const onUp = (e: MouseEvent) => {
    const t = e.target as Element | null;
    if (t?.closest?.('.selection-toolbar, .es-card')) return;
    const store = currentSpanishStore();
    if (!store) return;
    const s = document.getSelection();
    if (!s || s.isCollapsed || s.rangeCount === 0) return;
    const range = s.getRangeAt(0);
    const anchor = s.anchorNode instanceof Element ? s.anchorNode : s.anchorNode?.parentElement;
    const body = anchor?.closest<HTMLElement>('[data-es-body]');
    const row = rowIdOf(s.anchorNode);
    // A triple click ends just past the message: it is still a selection of this one.
    const end = range.endOffset === 0 ? null : rowIdOf(range.endContainer);
    if (!body || body !== pressedIn || row === null || rowIdOf(s.focusNode) === null || (end !== null && end !== row)) return;
    const { text, runs } = bodyText(body);
    const at = covered(runs, range);
    if (!at) return;
    let [from, to] = snapOffsets(text, at[0], at[1]);
    // Spaces and marks at either edge are no part of what was asked about.
    while (from < to && !/[\p{L}\p{N}¿¡]/u.test(text[from] ?? '')) from += 1;
    while (to > from && /\s/.test(text[to - 1] ?? '')) to -= 1;
    const drawn = runs
      .map((r, i) => {
        if (r.skip) return '';
        const gap = i > 0 && r.at > (runs[i - 1]?.at ?? 0) + (runs[i - 1]?.node.data.length ?? 0) ? ' ' : '';
        return gap + text.slice(Math.max(from, r.at), Math.max(from, Math.min(to, r.at + r.node.data.length)));
      })
      .join('')
      .replace(/\s+/g, ' ')
      .trim();
    if (!/\p{L}/u.test(drawn)) return;
    const sentence = sentenceAt(sentencesOf(text), from, to);
    // The whole of a sentence, or more than one: its translation is the thing, on its own.
    const whole = !sentence || lettersOf(drawn) === lettersOf(sentence.text);
    const head = whole ? drawn : drawn.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, '');
    const snapped = rangeFor(runs, from, to) ?? range;
    const lines = Array.from(snapped.getClientRects()).filter((r) => r.width > 0);
    store.noteSpan([row], head);
    const original = store.originalOf(row, text, from, to);
    openCard(store, {
      kind: 'span',
      head,
      lines: lines.length ? lines : [snapped.getBoundingClientRect()],
      sentence: whole ? undefined : sentence?.text,
      english: store.englishFor(row) ?? null,
      chatId: store.chatOfRow(row),
      original: original && original.whole === whole ? original.text : undefined,
      whole,
      keep: () => undefined,
    });
    markRange(snapped);
  };
  const onDown = (e: MouseEvent) => {
    const t = e.target as Element | null;
    pressedIn = t?.closest?.('[data-es-body]') ?? null;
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
