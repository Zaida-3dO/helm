// What is left in the chat once a popup question is over: one line saying what was answered, which
// opens to every question with its options, the chosen ones marked. It reads like an answered
// option board. Nothing in it can be pressed but the line that opens it.

import { useState } from 'react';
import type { AskedRecord, MessageRow } from '../api/types.ts';
import { AskOption } from '../ask/AskFrame.tsx';
import { splitRecommended } from '../ask/model.ts';
import { IconCheck } from '../ui/icons.tsx';
import { askedChoice } from './cards.ts';
import { Glyph } from './icons.tsx';
import './cards.css';

export function AskedCard({ row, asked, open: kept, setOpen: keep }: { row: MessageRow; asked: AskedRecord; open?: boolean; setOpen?: (rowId: number, open: boolean) => void }) {
  // A view that does not keep the chat's open cards (a preview) folds its own.
  const [own, setOwn] = useState(false);
  const open = keep ? !!kept : own;
  const [first] = asked.questions;
  if (!first) return null;
  const more = asked.questions.length - 1;
  const answer = asked.dismissed ? undefined : first.answer;
  return (
    <div className="asked-card" data-testid="asked-card" data-state={asked.dismissed ? 'dismissed' : 'answered'} data-open={open || undefined}>
      <button type="button" className="asked-head" aria-expanded={open} data-testid="asked-toggle" title={row.text} onClick={() => (keep ? keep(row.id, !open) : setOwn(!own))}>
        <Glyph name="chevron" size={11} className="rc-chevron" />
        <span>{asked.dismissed ? 'Dismissed' : 'Answered'}</span>
        <span className="asked-quote">
          ‘<span className="asked-cut">{first.question}</span>’
        </span>
        {answer !== undefined && (
          <>
            <span>with</span>
            <span className="asked-quote asked-choice">
              ‘<span className="asked-cut">{splitRecommended(answer).label}</span>’
            </span>
          </>
        )}
        {more > 0 && <span className="asked-more">+{more} more</span>}
      </button>
      {open &&
        asked.questions.map((q, at) => {
          const choice = askedChoice(q);
          return (
            <section key={at} className="asked-question" data-testid="asked-question">
              <div className="ob-question">{q.question}</div>
              <div className="ask-options" role="group" aria-label={q.question}>
                {q.options.map((o, n) => {
                  const on = choice.picked.includes(o.label);
                  return <AskOption key={n} n={n} label={splitRecommended(o.label).label} desc={o.description} chip={on ? 'Chosen' : null} data-on={on ? '' : undefined} data-testid="asked-option" disabled />;
                })}
              </div>
              {choice.typed !== undefined && (
                <div className="ob-own" data-testid="asked-typed">
                  <IconCheck size={14} /> You said: {choice.typed}
                </div>
              )}
              {(asked.dismissed || q.answer === undefined) && <div className="asked-none">Not answered</div>}
            </section>
          );
        })}
    </div>
  );
}
