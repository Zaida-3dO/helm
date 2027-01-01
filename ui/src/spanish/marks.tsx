// Two small marks: the one under a quick answer, and the one in the reader's own bubble that shows
// the English the agent got.

import { useState } from 'react';
import type { TypedEnglish } from '../api/generated/index.ts';
import { WheelMark } from '../ui/status/WheelMark.tsx';
import './spanish.css';

/** Under an answer of the offline translator: what it is, and whether the model's is on its way. */
export function QuickMark({ improving }: { improving: boolean }) {
  return (
    <div className="es-quick" data-testid="es-card-rough" data-improving={improving ? '' : undefined}>
      {improving && <WheelMark size={12} simple state="working" />}
      <span>Quick machine translation{improving && ' · a better one is coming'}</span>
    </div>
  );
}

/** In the reader's own bubble: what they typed reached the agent in English. */
export function SentEnglish({ english }: { english: TypedEnglish }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="es-sent">
      {open && (
        <div className="es-sent-text" data-testid="es-sent-text">
          <span className="es-card-label">The agent got{english.rough && ' (quick machine translation)'}</span>
          <div>{english.text}</div>
        </div>
      )}
      <button type="button" className="es-sent-button" data-testid="es-sent" aria-expanded={open} title="What the agent got, in English" onClick={() => setOpen(!open)}>
        EN
      </button>
    </div>
  );
}
