// An approval a chat asked Helm for: one step it may take, or a change Helm makes itself.
//
// - Deny and Approve count only after the settle guard (useSettle.ts). Neither is focused, Enter
//   never approves, there is no shortcut, and the card is not a form.
// - The title and the change rows are Helm's own words, but they name things the agent chose, so
//   they are drawn as plain text like the agent's reason and evidence.
// - A card may carry a picture Helm took of what it acts on (a browser step's control). It is
//   loaded from the chat's own stored pictures; until it loads, and on another device's copy, the
//   rows alone say what is approved.

import { useEffect, useRef, useState, type MouseEvent } from 'react';
import type { ConsentRequest } from '../api/consent.ts';
import { cardOps } from '../api/ops.ts';
import { handleLink } from '../panel/links.ts';
import { settingsPanes } from '../settings/registry.ts';
import { useShell } from '../shell/context.ts';
import { Button, TextInput } from '../ui/index.ts';
import { IconSettings } from '../ui/icons.tsx';
import { Inert } from './AgentAsk.tsx';
import { AskFrame, AskWhy } from './AskFrame.tsx';
import type { AskBodyProps } from './Asks.tsx';
import { inertLines, summaryParts } from './inert.ts';
import { expiresIn } from './model.ts';
import { useSettle } from './useSettle.ts';

/** The picture Helm stored for a card. Its arrival changes the card's size, which starts the
 * settle wait over, so a button never moves under a click. */
function CardPicture({ chatId, gallery }: { chatId: string; gallery: string }) {
  const shell = useShell();
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    cardOps(shell.api)
      .thumb(chatId, gallery, 0)
      .then((p) => live && setSrc(`data:${p.mime};base64,${p.bytes}`))
      .catch(() => live && setSrc(null));
    return () => {
      live = false;
    };
  }, [shell.api, chatId, gallery]);
  return src ? <img className="ask-picture" src={src} alt="What this card approves, as Helm saw it" data-testid="allow-picture" /> : null;
}

/** What the request is about: the changes, the reason and the way to the page it is on. */
function About({ request: c, chatId, picture }: { request: ConsentRequest; chatId: string; picture: boolean }) {
  const { changes } = summaryParts(c);
  const page = c.page && settingsPanes().find((p) => p.id === c.page);
  const tip = 'Its words; Helm has not checked them';
  return (
    <>
      {changes.length > 0 && (
        <div className="ask-changes" role="list">
          {changes.map((line, i) => (
            <div key={i} className="ask-inert" role="listitem" data-testid="allow-change" dir="auto">
              {inertLines(line).join(' ')}
            </div>
          ))}
        </div>
      )}
      {c.picture && picture && <CardPicture chatId={chatId} gallery={c.picture} />}
      {c.reason.trim() && (
        <AskWhy tip={tip}>
          <Inert text={c.reason} />
        </AskWhy>
      )}
      {c.evidence.trim() && (
        <AskWhy label="Evidence:" tip={tip}>
          <Inert text={c.evidence} />
        </AskWhy>
      )}
      {page && (
        <button type="button" className="ask-place" data-tone="second" data-testid="ask-place" data-page={page.id} onClick={() => void handleLink({ kind: 'helm', href: `helm://settings/${page.id}` }, { chatId })}>
          <IconSettings size={13} />
          {page.title}
        </button>
      )}
    </>
  );
}

export function ConsentAsk({ request: c, chatId, remote, now, draft, setDraft, onPutAway, by, onDecide }: AskBodyProps & { request: ConsentRequest; chatId: string; remote: boolean; now: number; onDecide: (decision: 'allow' | 'deny', grantMinutes: number | null, note: string | null) => Promise<void> }) {
  const settle = useSettle(c.id);
  const [error, setError] = useState<string | null>(null);
  // One decision in flight at a time: a double click sends one, not a refused second.
  const inFlight = useRef(false);
  const minutes = draft.minutes ?? c.grantMinutes;
  const decide = (decision: 'allow' | 'deny') => (e: MouseEvent) => {
    if (inFlight.current || !settle.counts(e, decision)) return;
    inFlight.current = true;
    onDecide(decision, decision === 'allow' ? minutes : null, draft.other?.trim() || null)
      .then(() => setError(null))
      .catch((err: unknown) => setError(String((err as { message?: unknown })?.message ?? err)))
      .finally(() => {
        inFlight.current = false;
      });
  };
  return (
    <AskFrame
      boxRef={settle.box}
      kind="approve"
      meta={expiresIn(c.expiresAt, now)}
      title={<Inert text={summaryParts(c).title} />}
      by={by}
      onPutAway={onPutAway}
      data-testid="allow-card"
      data-request={c.id}
      data-applies={c.appliesOnAllow ? 'true' : undefined}
      foot={
        <>
          <TextInput className="ask-note" maxLength={500} placeholder="Add a note…" aria-label="Add a note" value={draft.other ?? ''} onChange={(e) => setDraft({ other: e.target.value })} />
          {!c.appliesOnAllow && (
            <label className="ask-minutes">
              for
              <input type="number" className="ui-input" min={5} max={240} value={minutes} onChange={(e) => setDraft({ minutes: Math.max(5, Math.min(240, Number(e.target.value) || c.grantMinutes)) })} />
              min
            </label>
          )}
          <Button ref={settle.slot('deny')} data-testid="allow-deny" onClick={decide('deny')}>
            Deny
          </Button>
          <Button ref={settle.slot('allow')} variant="primary" data-testid="allow-allow" onKeyDown={(e) => e.key === 'Enter' && e.preventDefault()} onClick={decide('allow')}>
            Approve
          </Button>
        </>
      }
    >
      <About request={c} chatId={chatId} picture={!remote} />
      {error && (
        <div className="ask-error" role="alert">
          {error}
        </div>
      )}
    </AskFrame>
  );
}

/** A request that ran out unanswered. */
export function ExpiredAsk({ request: c, at, onPutAway, onClear, onAskAgain }: { request: ConsentRequest; at: string; onPutAway: () => void; onClear: () => void; onAskAgain: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Once it is sent, the card is cleared and gone.
  const again = () => {
    setBusy(true);
    setError(null);
    onAskAgain().catch((e: unknown) => {
      setBusy(false);
      setError(String((e as { message?: unknown })?.message ?? e));
    });
  };
  return (
    <AskFrame
      kind="approve"
      expired
      label={`Expired at ${at}`}
      title={<Inert text={summaryParts(c).title} />}
      onPutAway={onPutAway}
      onClear={onClear}
      data-testid="ask-expired"
      foot={
        <>
          <span className="grow" />
          <Button data-testid="ask-again" busy={busy} onClick={again}>
            Ask me again
          </Button>
        </>
      }
    >
      <div className="ask-message">Nothing was changed.</div>
      {error && (
        <div className="ask-error" role="alert">
          {error}
        </div>
      )}
    </AskFrame>
  );
}
