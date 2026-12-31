// Marks the words of a Spanish text the reader may not know. `splitWords` is the pure part: it cuts
// one string into plain pieces and marked words. `decorate` is the thin DOM walker that applies it
// to rendered Markdown, leaving code, links and anything else that must stay as written alone.

import type { EsFix, EsWord } from '../api/generated/spanish/index.ts';

export interface Segment {
  text: string;
  /** Set when the piece is a word below the known line. */
  word?: EsWord;
  /** Set when the piece is a word of the reader's own Spanish that was put right. */
  fix?: EsFix;
  /** Set when the piece is one of the open card's unit words: lightly marked, and it opens nothing. */
  unit?: true;
}

/**
 * Lower case with accents kept: what words are matched on. `esta` (this) and `está` (is) are
 * different words, so a weak `está` never marks `esta`; the host sends one entry per form.
 */
export function wordKey(word: string): string {
  return word.normalize('NFC').toLowerCase();
}

/** Lower case, accents and diaeresis removed, ñ kept. */
export function fold(word: string): string {
  return word
    .toLowerCase()
    .normalize('NFC')
    .replace(/ñ/g, '\u0001')
    .normalize('NFD')
    .replace(/\p{M}/gu, '')
    .replace(/\u0001/g, 'ñ');
}

const WORD = /\p{L}[\p{L}\p{M}]*/gu;

/** Cuts `text` into pieces; a word that matches a rendering word, a fix, or the open card's unit
 * becomes its own piece. */
export function splitWords(
  text: string,
  words: readonly EsWord[],
  fixes: readonly EsFix[] = [],
  units: ReadonlySet<string> = new Set(),
): Segment[] {
  const byKey = new Map<string, EsWord>();
  for (const w of words) byKey.set(wordKey(w.key || w.surface), w);
  const fixKey = new Map<string, EsFix>();
  for (const f of fixes) for (const t of f.fixed.match(WORD) ?? []) fixKey.set(wordKey(t), f);
  const out: Segment[] = [];
  let last = 0;
  const plain = (to: number) => {
    if (to > last) out.push({ text: text.slice(last, to) });
  };
  for (const m of text.matchAll(WORD)) {
    const key = wordKey(m[0]);
    const fix = fixKey.get(key);
    const word = byKey.get(key);
    if (!fix && !word) {
      if (units.has(key)) {
        const at = m.index ?? 0;
        plain(at);
        out.push({ text: m[0], unit: true });
        last = at + m[0].length;
      }
      continue;
    }
    const at = m.index ?? 0;
    plain(at);
    out.push({ text: m[0], ...(fix ? { fix } : { word }) });
    last = at + m[0].length;
  }
  plain(text.length);
  return out;
}

/** Where a marked word must never be drawn: code, links, keys, and what the Markdown hydrates later. */
const SKIP =
  'code, pre, a, kbd, samp, script, style, button, math, .es-w, .es-fix, .md-code-tools, .md-math, .md-mermaid, .md-diagram, .md-embed';

function unwrap(root: HTMLElement): void {
  const marks = root.querySelectorAll('.es-w, .es-fix');
  if (marks.length === 0) return;
  marks.forEach((m) => m.replaceWith(document.createTextNode(m.textContent ?? '')));
  root.normalize();
}

function textNodes(root: HTMLElement): Text[] {
  const out: Text[] = [];
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement?.closest(SKIP) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  for (let n = walker.nextNode(); n; n = walker.nextNode()) out.push(n as Text);
  return out;
}

/**
 * Wraps each marked word of `root`'s text in a span the hover reads (`es-w`, dotted underline) or a
 * correction (`es-fix`, wavy underline). Runs again on text it already marked: the old marks are
 * taken off first, so new strengths replace old ones. Returns how many words were marked.
 */
export function decorate(root: HTMLElement, words: readonly EsWord[], fixes: readonly EsFix[] = []): number {
  unwrap(root);
  if (words.length === 0 && fixes.length === 0) return 0;
  let count = 0;
  for (const node of textNodes(root)) {
    const parts = splitWords(node.data, words, fixes);
    if (!parts.some((p) => p.word || p.fix)) continue;
    const frag = document.createDocumentFragment();
    for (const p of parts) {
      if (!p.word && !p.fix) {
        frag.append(document.createTextNode(p.text));
        continue;
      }
      count += 1;
      const span = document.createElement('span');
      span.textContent = p.text;
      if (p.fix) {
        span.className = 'es-fix';
        span.setAttribute('data-testid', 'es-fix');
        span.setAttribute('data-written', p.fix.written);
        span.setAttribute('data-fixed', p.fix.fixed);
      } else if (p.word) {
        span.className = p.word.isNew ? 'es-w es-new' : 'es-w';
        span.setAttribute('data-testid', 'es-word');
        span.setAttribute('data-key', p.word.key || wordKey(p.text));
        span.setAttribute('data-lemma', p.word.lemma);
        span.setAttribute('data-gloss', p.word.gloss ?? '');
      }
      span.tabIndex = 0;
      frag.append(span);
    }
    node.replaceWith(frag);
  }
  return count;
}

/** What `decorate` draws of a text's words and fixes: the same key means the same marks. Strengths
 * move with every word looked at, and are not drawn. */
export function marksKey(words: readonly EsWord[], fixes: readonly EsFix[]): string {
  return JSON.stringify([words.map((w) => [w.key, w.surface, w.lemma, w.gloss, w.isNew]), fixes.map((f) => [f.written, f.fixed])]);
}

let pressed = false;
/** The pointer went down in a Spanish text, on `word` if it is a marked one: a selection may be
 * starting. A pressed word that takes the focus leaves the browser no selection to extend when the
 * press is on the edge of its first letter, so it cannot be focused until the pointer is up. */
export function pressStarts(word: HTMLElement | null): void {
  pressed = true;
  word?.removeAttribute('tabindex');
  const over = () => {
    pressed = false;
    if (word) word.tabIndex = 0;
    document.removeEventListener('pointerup', over, true);
    document.removeEventListener('pointercancel', over, true);
  };
  document.addEventListener('pointerup', over, true);
  document.addEventListener('pointercancel', over, true);
}

/** Runs `draw` now, or, while the reader is selecting in `root` or has something selected there,
 * once that is over: drawing replaces the text nodes, and the selection would go with them.
 * Returns what calls a waiting one off. */
export function whenUnselected(root: HTMLElement, draw: () => void): () => void {
  const held = () => {
    const s = document.getSelection();
    return pressed || (!!s && !s.isCollapsed && s.rangeCount > 0 && s.getRangeAt(0).intersectsNode(root));
  };
  if (!held()) {
    draw();
    return () => undefined;
  }
  // After the event, so the click that follows a mouse-up still finds its word.
  const look = () => window.setTimeout(() => live && !held() && (stop(), draw()), 0);
  let live = true;
  const stop = () => {
    live = false;
    document.removeEventListener('selectionchange', look);
    document.removeEventListener('mouseup', look);
  };
  document.addEventListener('selectionchange', look);
  document.addEventListener('mouseup', look);
  return stop;
}

/** Where the open card's unit words stand in `root`, the words already marked left out. */
export function unitRanges(root: HTMLElement, units: ReadonlySet<string>): Range[] {
  if (units.size === 0) return [];
  const out: Range[] = [];
  for (const node of textNodes(root)) {
    let at = 0;
    for (const p of splitWords(node.data, [], [], units)) {
      if (p.unit) {
        const range = document.createRange();
        range.setStart(node, at);
        range.setEnd(node, at + p.text.length);
        out.push(range);
      }
      at += p.text.length;
    }
  }
  return out;
}
