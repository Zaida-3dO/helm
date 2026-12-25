// The choices an ordinary reply ends on, as an ask card: the question and every option in full. The
// answer is sent as a message.

import { useState } from 'react';
import { answerText, type ReplyQuestion } from '../actions/options.ts';
import { Markdown } from '../transcript/Markdown.tsx';
import { Button } from '../ui/index.ts';
import { AskFrame, AskOption, AskOther } from './AskFrame.tsx';
import type { AskBodyProps } from './Asks.tsx';
import { useSettle } from './useSettle.ts';

export function ReplyAsk({ asked, draft, setDraft, onPutAway, onSend }: AskBodyProps & { asked: ReplyQuestion; onSend: (text: string) => Promise<void> }) {
  const { options, multi } = asked;
  const settle = useSettle('reply');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const picked = draft.picked ?? [];
  const other = draft.other ?? '';
  const focusAt = Math.max(0, options.findIndex((o) => o.recommended));

  const send = (labels: string[], typed: string) => {
    const text = answerText(options.filter((o) => labels.includes(o.label)), typed);
    if (!text || busy) return;
    setBusy(true);
    setError(null);
    onSend(text).catch((e: unknown) => {
      setBusy(false);
      setError(String((e as Error).message ?? e));
    });
  };

  return (
    <AskFrame
      boxRef={settle.box}
      kind="question"
      title={<Markdown text={asked.question || 'Which one?'} />}
      onPutAway={onPutAway}
      data-testid="answer-popup"
      foot={
        <>
          <AskOther value={other} onChange={(v) => setDraft({ other: v })} onSend={() => send(picked, other)} disabled={busy} inputId="answer-other" sendId="answer-send" />
          {multi && !other.trim() && (
            <Button variant="primary" data-testid="answer-send" disabled={picked.length === 0} busy={busy} onClick={() => send(picked, '')}>
              Send
            </Button>
          )}
        </>
      }
    >
      <div className="ask-options" role="group" aria-label="Choices">
        {options.map((o, n) => {
          const on = picked.includes(o.label);
          return (
            <AskOption
              key={o.label}
              n={n}
              label={o.text || `Option ${o.label}`}
              chip={o.recommended ? 'Recommended' : null}
              slotRef={settle.slot(o.label)}
              role={multi ? 'checkbox' : undefined}
              aria-checked={multi ? on : undefined}
              data-testid="answer-option"
              data-label={o.label}
              data-autofocus={n === focusAt ? '' : undefined}
              data-on={on || (!multi && o.recommended) ? '' : undefined}
              disabled={busy}
              onClick={(e) => {
                if (!settle.counts(e, o.label)) return;
                if (multi) setDraft({ picked: on ? picked.filter((x) => x !== o.label) : [...picked, o.label] });
                else send([o.label], other);
              }}
            />
          );
        })}
      </div>
      {error && (
        <div className="ask-error" role="alert">
          {error}
        </div>
      )}
    </AskFrame>
  );
}
