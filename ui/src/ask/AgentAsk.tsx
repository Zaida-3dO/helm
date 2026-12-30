// A card the agent is stopped on: a question, a tool that needs permission, or a plan.
//
// Approvals offer exactly the answers the worker sent (a request over 64 KiB comes with only Deny
// and Stop turn), and show the agent's words as plain text. Questions show one at a time, with
// the user's own words when allowed, and Previous and Next to read them all before answering any.
// The worker removing the request from the thread removes the card.

import { useRef, useState, type KeyboardEvent } from 'react';
import type { InteractionAnswer } from '../api/ops.ts';
import type { Interaction } from '../api/types.ts';
import { Markdown } from '../transcript/Markdown.tsx';
import { Button } from '../ui/index.ts';
import { AskFrame, AskOption, AskOther } from './AskFrame.tsx';
import { inertLines } from './inert.ts';
import { agentKind, defaultIndex, joinPicked, KEY_GUARD_MS, moveIndex, optionAnswer, pickedFrom, pickIndex, recommendedIndex, sameChoice, splitRecommended } from './model.ts';
import type { AskBodyProps } from './Asks.tsx';
import { useSettle } from './useSettle.ts';

/** The agent's words as plain text, one element per line, with any hidden character shown. */
export function Inert({ text }: { text: string }) {
  return (
    <>
      {inertLines(text).map((line, i) => (
        <div key={i} className="ask-inert" dir="auto">
          {line}
        </div>
      ))}
    </>
  );
}

function Context({ i, plain }: { i: Interaction; plain: boolean }) {
  if (!i.context?.length) return null;
  return (
    <dl className="ask-context">
      {i.context.map((c, n) => (
        <div key={n}>
          <dt>{c.label}</dt>
          <dd>{c.markdown && !plain ? <Markdown text={c.text} /> : <pre className="mono"><Inert text={c.text} /></pre>}</dd>
        </div>
      ))}
    </dl>
  );
}

/** What speaks for and against a choice, as one line with no full stops to run into its dots. */
function points(about: { pros: string; cons: string; cost: string } | undefined): string {
  const bare = (s: string | undefined) => (s ?? '').trim().replace(/[.;]+$/, '');
  const parts = [['Good', bare(about?.pros)], ['Bad', bare(about?.cons)], ['Cost', bare(about?.cost)]] as const;
  return parts.filter(([, s]) => s && s.toLowerCase() !== 'none').map(([k, s]) => `${k}: ${s}`).join(' · ');
}

/** An answer that lets something happen: never given by Enter or a number key. */
const allows = (option: string) => option !== 'Deny' && option !== 'Stop turn' && option !== 'Keep planning';

export function AgentAsk({ card: i, onAnswer, lock, draft, setDraft, onPutAway, byUser, by }: AskBodyProps & { card: Interaction; onAnswer: (requestId: string, answer: InteractionAnswer) => void; lock: string | null }) {
  const kind = agentKind(i);
  const step = `${i.id}:${i.step ?? 0}`;
  const settle = useSettle(step);
  const shown = useRef({ step, at: performance.now() });
  if (shown.current.step !== step) shown.current = { step, at: performance.now() };
  const answer = (a: InteractionAnswer) => {
    if (!lock) onAnswer(i.id, a);
  };
  const options = i.options ?? [];
  // Going back to a step brings the user's own words back; a chosen option is marked in the list.
  // A secret is kept nowhere but in the open card, and only for its own step.
  const [secret, setSecret] = useState({ step, text: '' });
  const typed = i.secret ? (secret.step === step ? secret.text : undefined) : draft.other;
  // Several choices: the options toggle, and one Send takes what is ticked with anything typed.
  const multi = kind === 'question' && i.multiSelect === true && options.length > 0;
  const before = multi ? pickedFrom(i.prefill ?? '', options) : null;
  const other = typed ?? (before ? before.other : i.prefill && !options.includes(i.prefill) ? i.prefill : '');
  const picked = draft.picked ?? before?.picked ?? [];
  const toggle = (o: string) => setDraft({ picked: picked.includes(o) ? picked.filter((x) => x !== o) : [...picked, o] });
  const given = multi ? joinPicked(picked, other, options) : other;
  const sendGiven = () => answer({ value: given });
  const brief = i.gate?.state === 'escalated' ? i.gate.brief : undefined;
  const recommended = kind === 'question' ? recommendedIndex(options, brief?.recommendation) : null;
  const helmPick = brief && recommended !== null && sameChoice(options[recommended]!, brief.recommendation);
  const problem = brief?.problem.trim();
  const message = problem && problem !== i.title?.trim() ? problem : i.message;
  const focusAt = byUser ? defaultIndex(kind, options, recommended) : null;
  const testId = kind === 'plan' ? 'plan-button' : kind === 'question' ? 'question-button' : 'approval-button';

  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (performance.now() - shown.current.at < KEY_GUARD_MS) return e.preventDefault();
    const target = e.target as HTMLElement;
    if (target.closest('input, textarea') || e.ctrlKey || e.altKey || e.metaKey) return;
    if (kind !== 'question') {
      if (e.key === 'Enter' && target.closest('[data-allows]')) e.preventDefault();
      return;
    }
    const buttons = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('.ask-option'));
    const to = moveIndex(e.key, buttons.indexOf(target as HTMLButtonElement), buttons.length);
    const n = pickIndex(e.key, options.length);
    if (to === null && n === null) return;
    e.preventDefault();
    if (to !== null) buttons[to]!.focus();
    else if (multi) toggle(options[n!]!);
    else answer(optionAnswer(kind, options[n!]!));
  };

  const button = (option: string, primary: boolean, send: () => void) => (
    <Button
      key={option}
      variant={primary ? 'primary' : 'secondary'}
      ref={settle.slot(option)}
      data-testid={testId}
      data-option={option}
      data-allows={allows(option) ? '' : undefined}
      disabled={!!lock}
      onClick={(e) => settle.counts(e, option) && send()}
    >
      {option}
    </Button>
  );
  const steps = i.steps ?? 1;
  const at = i.step ?? 0;
  const move = (name: string, to: number) => (
    <Button variant="text" ref={settle.slot(name)} data-testid={`question-${name}`} disabled={!!lock} onClick={(e) => settle.counts(e, name) && answer({ goto: to, value: i.secret ? undefined : given || undefined })}>
      {name === 'back' ? 'Previous' : 'Next'}
    </Button>
  );
  // The answers as they came, the one that goes ahead last and filled.
  const answers =
    options.length === 0
      ? [button('No', false, () => answer({ confirmed: false })), button('Confirm', true, () => answer({ confirmed: true }))]
      : [...options].reverse().map((o) => button(o, o === options[0] && allows(o), () => answer(optionAnswer(kind, o))));

  return (
    <AskFrame
      boxRef={settle.box}
      kind={kind}
      meta={[steps > 1 ? `${at + 1} of ${steps}` : '', i.header ?? ''].filter(Boolean).join(' · ')}
      title={kind === 'question' ? i.title || 'Your agent needs an answer' : <Inert text={i.title ?? ''} />}
      by={by}
      onPutAway={onPutAway}
      data-testid="interaction-card"
      data-attention={kind === 'approve' ? 'approval' : kind}
      data-locked={lock ? 'true' : undefined}
      onKeyDown={onKey}
      foot={
        kind === 'question' ? (
          <>
            {at > 0 && move('back', at - 1)}
            {i.allowOther ? (
              <AskOther value={other} onChange={(v) => (i.secret ? setSecret({ step, text: v }) : setDraft({ other: v }))} onSend={sendGiven} secret={i.secret} disabled={!!lock} inputId="question-other" sendId="question-button" />
            ) : (
              <span className="grow" />
            )}
            {multi && !other.trim() && (
              <Button variant="primary" ref={settle.slot('send')} data-testid="question-send" disabled={!!lock || picked.length === 0} onClick={(e) => settle.counts(e, 'send') && sendGiven()}>
                Send
              </Button>
            )}
            {at < steps - 1 && move('next', at + 1)}
            <Button variant="text" ref={settle.slot('skip')} data-testid="question-cancel" onClick={(e) => settle.counts(e, 'skip') && answer({ cancelled: true })}>
              {steps > 1 ? 'Skip all' : 'Skip'}
            </Button>
          </>
        ) : (
          <>
            <span className="grow" />
            {answers}
          </>
        )
      }
    >
      {message && (
        <div className="ask-message" data-testid={problem ? 'gate-brief' : undefined}>
          {kind === 'approve' ? <Inert text={message} /> : <Markdown text={message.replace(/\n/g, '  \n')} />}
        </div>
      )}
      <Context i={i} plain={kind === 'approve'} />
      {i.secret && steps > 1 && other && (
        <div className="ask-message" role="status">
          Send this before you look at another question: until you do, it is kept nowhere.
        </div>
      )}
      {lock && (
        <div className="ask-message" role="status" data-testid="interaction-locked">
          {lock}
        </div>
      )}
      {multi && <div className="ask-message">Pick one or more.</div>}
      {kind === 'question' && options.length > 0 && (
        <div className="ask-options" role="group" aria-label="Choices">
          {options.map((o, n) => {
            const about = brief?.options.find((b) => sameChoice(b.label, o));
            const on = picked.includes(o);
            const yours = !brief && !multi && i.prefill === o;
            return (
              <AskOption
                key={o}
                n={n}
                label={splitRecommended(o).label}
                desc={i.optionDescriptions?.[n] || about?.means}
                points={points(about)}
                why={helmPick && n === recommended ? brief?.why : undefined}
                chip={yours ? 'Your answer' : n === recommended ? 'Recommended' : null}
                slotRef={settle.slot(o)}
                data-testid={testId}
                data-option={o}
                data-autofocus={focusAt === n ? '' : undefined}
                role={multi ? 'checkbox' : undefined}
                aria-checked={multi ? on : undefined}
                data-on={(multi ? on : yours || n === recommended) ? '' : undefined}
                disabled={!!lock}
                onClick={(e) => settle.counts(e, o) && (multi ? toggle(o) : answer(optionAnswer(kind, o)))}
              />
            );
          })}
        </div>
      )}
    </AskFrame>
  );
}
