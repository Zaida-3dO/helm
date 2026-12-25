// The bar over the composer once a chat is large, with a Roll over button, and for an outgrown
// local model first a Switch to the model Settings suggests. Rolling over hands the work to a fresh
// chat (see sidebar/actions.ts); it is offered only on an idle, unarchived chat. The composer's
// gauge shows how full a chat is before that.

import type { ChatRecord, MessageRow } from '../api/types.ts';
import { Button } from '../ui/index.ts';
import { compactCount, contextSize, contextVerdict, type ChatContextReading } from './rowMeta.ts';

export interface ContextBarProps {
  chat: ChatRecord;
  rows: MessageRow[];
  /** The host's reading: the last measured turn, the model's real window, and what the user said
   * this model works well up to and suggests in its place. */
  host: ChatContextReading | null;
  /** The newest rows are not loaded (the user scrolled back): the size would be old. */
  hasNewer: boolean;
  busy: boolean;
  onRollOver: () => void;
  /** Move this chat to another model, keeping the conversation. Offered first: it costs no
   * hand-off. Only passed when a switch makes sense (the host knows both models). */
  onSwitchModel?: (modelId: string) => void;
  /** The display names of the chat's own model and the suggested one, as the picker shows them. */
  modelLabel?: string | null;
  suggestLabel?: string | null;
}

/** While a turn runs the buttons wait for it: said on the bar and on each button, so a greyed-out
 * button does not read as broken. */
const WAIT_HINT = 'Available when the turn ends';

/** The wait, on its own beside the buttons it is about, where it is seen with them. */
function Hint() {
  return (
    <span className="context-bar-wait" data-testid="context-bar-wait">
      {WAIT_HINT}
    </span>
  );
}

export function ContextBar({ chat, rows, host, hasNewer, busy, onRollOver, onSwitchModel, modelLabel, suggestLabel }: ContextBarProps) {
  if (hasNewer || chat.archived || chat.sideSourceId) return null;
  const size = contextSize(rows, host, chat.id);
  if (!size) return null;
  const verdict = contextVerdict(size, host);
  if (verdict.kind === 'small') return null;
  const { tokens, window, pct } = size;
  const label = pct !== null ? `${compactCount(tokens)} of ${compactCount(window!)} tokens` : `${compactCount(tokens)} tokens`;
  if (verdict.kind === 'tooBig' && onSwitchModel) {
    const mine = modelLabel ?? chat.model;
    const stepUp = suggestLabel ?? verdict.suggest;
    return (
      <div className="context-bar" data-testid="context-too-big" role="status">
        <span>
          This chat is bigger than {mine} handles well ({compactCount(tokens)} tokens; it works well up to about{' '}
          {compactCount(verdict.comfort)}). Consider {stepUp}.
        </span>
        {busy && <Hint />}
        <Button variant="primary" disabled={busy} title={busy ? WAIT_HINT : undefined} onClick={() => onSwitchModel(verdict.suggest)} data-testid="switch-model-button">
          Switch to {stepUp}
        </Button>
        <Button variant="secondary" disabled={busy} title={busy ? WAIT_HINT : undefined} onClick={onRollOver} data-testid="roll-over-button">
          Roll over
        </Button>
      </div>
    );
  }
  return (
    <div className="context-bar" data-testid="context-bar" role="status">
      <span>This chat is large ({label}). A fresh chat with a hand-off keeps the work moving faster.</span>
      {busy && <Hint />}
      <Button variant="secondary" disabled={busy} title={busy ? WAIT_HINT : undefined} onClick={onRollOver} data-testid="roll-over-button">
        Roll over
      </Button>
    </div>
  );
}
