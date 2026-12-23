// The decision card under an "Answered for you" transcript row: the question Helm answered for
// the user, the choices as they were asked, and — while the record is unsettled — the way to
// change the answer from right here. The Needs attention dialog keeps its own text field; this
// card is the row's own view of the same record, and a change from either one lands the same
// correction in the chat.

import { useEffect, useState } from 'react';
import { gateOps } from './api.ts';
import { askIdOfRow, canChangeAnswer, changeToSend, decisionOptions, decisionStatus } from './model.ts';
import type { GateAsk } from './types.ts';
import { GatekeeperReviewLink, openGatekeeperSettings } from './ReviewLink.tsx';
import { Markdown } from '../transcript/Markdown.tsx';
import { Button, TextInput } from '../ui/controls.tsx';
import { useShell } from '../shell/context.ts';
import '../composer/dock.css';
import './gatekeeper.css';

export interface GateReviewProps {
  rowId: number;
  /** The row's source key: `c:<record id>` names the decision this row belongs to. */
  sourceKey: string;
  chatId: string;
  /** The chat runs on another device (its name): the decision is changed there, not here. */
  remoteDevice?: string;
  /** The chat's fold state, when the view tracks it (the page card's pattern). */
  openCards?: ReadonlySet<number>;
  setCardOpen?: (rowId: number, open: boolean) => void;
}

/** The "(Review)" link on an "Answered for you" row, and the decision card it opens. */
export function GateReview({ rowId, sourceKey, chatId, remoteDevice, openCards, setCardOpen }: GateReviewProps) {
  const shell = useShell();
  // The fold state rides on the chat when the view tracks it (folded the same on every PC, and
  // it survives the row scrolling away); otherwise the card keeps its own.
  const [local, setLocal] = useState(false);
  const open = openCards ? openCards.has(rowId) : local;
  const fold = () => (setCardOpen ? setCardOpen(rowId, false) : setLocal(false));
  const toggle = () => (setCardOpen ? setCardOpen(rowId, !open) : setLocal(!local));

  // A chat that runs on another device waits there: the row says so instead of offering a card.
  if (remoteDevice)
    return (
      <span className="muted">
        {' (change it on '}
        {remoteDevice}
        {')'}
      </span>
    );
  // A row that names no record — an older row, or a copy from another chat — opens Settings.
  const askId = askIdOfRow(sourceKey);
  if (!askId)
    return (
      <span className="muted">
        {' ('}
        <GatekeeperReviewLink />
        {')'}
      </span>
    );
  return (
    <>
      <span className="muted">
        {' ('}
        <GatekeeperReviewLink onClick={toggle} expanded={open} />
        {')'}
      </span>
      {open && (
        <GateDecisionPanel
          askId={askId}
          chatId={chatId}
          onClose={fold}
          onMissing={() => {
            fold();
            openGatekeeperSettings(shell);
          }}
        />
      )}
    </>
  );
}

interface GateDecisionPanelProps {
  askId: string;
  chatId: string;
  /** Fold the card (Cancel). */
  onClose: () => void;
  /** The record is gone or unreadable: fold the row and open Settings → Gatekeeper instead. */
  onMissing: () => void;
}

function GateDecisionPanel({ askId, chatId, onClose, onMissing }: GateDecisionPanelProps) {
  const shell = useShell();
  const [ask, setAsk] = useState<GateAsk | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const [other, setOther] = useState('');
  const [why, setWhy] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = () => {
    gateOps(shell.api)
      .get(askId)
      .then(setAsk)
      .catch(() => onMissing());
  };
  useEffect(() => {
    load();
    // The record can change elsewhere (the Needs attention dialog changes its answer too);
    // the gate event refreshes this card.
    return shell.bus.on('gate', (e) => {
      if (e.askId === askId) load();
    });
    // The load reads shell.api and askId, both fixed for as long as the card is open.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [askId]);

  if (!ask) return null;

  // A copy of the row in another chat stays read-only: a change belongs to the chat that asked.
  const changeable = canChangeAnswer(ask) && ask.chatId === chatId;
  const options = decisionOptions(ask);
  const sendValue = changeToSend(ask, picked, other);
  const status = decisionStatus(ask);

  const send = async () => {
    if (sendValue === null || busy) return;
    setBusy(true);
    setError(null);
    try {
      const updated = await gateOps(shell.api).changeAnswer(ask.id, sendValue, why.trim() || undefined);
      setAsk(updated);
      setPicked(null);
      setOther('');
      setWhy('');
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The change did not go through.');
    } finally {
      setBusy(false);
    }
  };

  const cancel = () => {
    setPicked(null);
    setOther('');
    setWhy('');
    setError(null);
    onClose();
  };

  return (
    <div className="gk-decision">
      <div
        className="ia-card ia-question"
        data-testid="gate-decision"
        data-ask-id={ask.id}
        data-state={ask.state}
        data-can-change={changeable ? 'true' : 'false'}
      >
        <div className="ia-head">
          <span className="ia-eyebrow">Answered for you</span>
          {ask.card?.header && <span className="ia-chip">{ask.card.header}</span>}
        </div>
        <div className="ia-body">
          <div className="ia-title">{ask.card?.title || ask.question}</div>
          {ask.card?.message && (
            <div className="ia-message">
              <Markdown text={ask.card.message} />
            </div>
          )}
          {options.length > 0 && (
            <div className="ia-options" role="group" aria-label="Choices">
              {options.map((o, n) => (
                <button
                  key={o.option}
                  type="button"
                  className="ia-option"
                  data-testid="gate-decision-option"
                  data-option={o.option}
                  data-chosen={o.helm ? 'helm' : o.yours ? 'yours' : undefined}
                  aria-pressed={picked === o.option ? 'true' : undefined}
                  title={o.desc}
                  disabled={!changeable || o.helm}
                  onClick={() => {
                    setPicked(o.option);
                    setOther('');
                  }}
                >
                  <span className="ia-num">{n < 9 ? n + 1 : ''}</span>
                  <span className="ia-option-text">
                    <span className="ia-option-label">{o.label}</span>
                    {o.desc && <span className="ia-option-desc">{o.desc}</span>}
                  </span>
                  {o.recommended && <span className="ia-pill">Recommended</span>}
                  {o.helm && <span className="ia-pill">Helm chose</span>}
                  {o.yours && <span className="ia-pill">Your answer</span>}
                </button>
              ))}
            </div>
          )}
          {ask.reason && <div className="gk-decision-because">Because: {ask.reason}</div>}
          {status && <div className="gk-decision-status">{status}</div>}
          {changeable && (
            <>
              <form
                className="ia-other"
                onSubmit={(e) => {
                  e.preventDefault();
                  void send();
                }}
              >
                <input
                  value={other}
                  onChange={(e) => {
                    setOther(e.target.value);
                    setPicked(null);
                  }}
                  placeholder="Something else…"
                  type="text"
                  data-testid="gate-decision-other"
                  aria-label="Your own answer"
                />
              </form>
              <TextInput
                className="gk-decision-why"
                value={why}
                onChange={(e) => setWhy(e.target.value)}
                placeholder="Why (optional)"
                maxLength={300}
                aria-label="Why (optional)"
                data-testid="gate-decision-why"
              />
              <div className="gk-decision-buttons">
                <Button variant="primary" busy={busy} disabled={sendValue === null} onClick={() => void send()} data-testid="gate-decision-send">
                  Send
                </Button>
                <Button variant="secondary" onClick={cancel} data-testid="gate-decision-cancel">
                  Cancel
                </Button>
              </div>
            </>
          )}
          {error && (
            <div className="gk-decision-error" data-testid="gate-decision-error" role="alert">
              {error}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}