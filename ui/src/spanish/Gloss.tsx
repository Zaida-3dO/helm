// The hover card for a marked word: its meaning and nothing else (the strength lives on the
// Progress page, the other dialect's word is not shown); or, for a word of the reader's own Spanish
// that was put right, what they wrote.

import { createPortal } from 'react-dom';

export interface GlossAt {
  /** The word's box on screen. */
  rect: { left: number; bottom: number };
  lines: string[];
  kind: 'word' | 'fix';
}

const CARD_WIDTH = 260;

export function Gloss({ at }: { at: GlossAt }) {
  const left = Math.max(8, Math.min(at.rect.left, innerWidth - CARD_WIDTH - 8));
  return createPortal(
    <div className={`es-gloss es-gloss-${at.kind}`} role="tooltip" data-testid="es-gloss" style={{ left, top: at.rect.bottom + 6 }}>
      {at.lines.map((l) => (
        <div key={l}>{l}</div>
      ))}
    </div>,
    document.body,
  );
}
