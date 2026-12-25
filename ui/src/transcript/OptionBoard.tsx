// An option board the agent put in the chat (app_offer_options). An option with a picture is a tile:
// its picture enlarges and "Choose this" chooses; one without is a row that chooses. Number keys
// choose too, a board that allows several has a Send button, and the user may answer in their own
// words. The choice goes out as the user's own message (sendActionText), then the host records it, so
// the card shows what was chosen. It never blocks the agent: an answer while a turn runs steers in
// like any message.

import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { ApiError } from '../api/client.ts';
import { cardOps, type OptionBoard as Board } from '../api/ops.ts';
import { sendActionText } from '../actions/send.ts';
import { AskOption, AskOther } from '../ask/AskFrame.tsx';
import { useShell } from '../shell/context.ts';
import { Button } from '../ui/index.ts';
import { IconCheck } from '../ui/icons.tsx';
import { optionForKey, optionMessage } from './cards.ts';
import { ShownViewer } from './ShownViewer.tsx';
import { useShownImage } from './shownImages.ts';
import './cards.css';

type Fetched = { state: 'loading' } | { state: 'ready'; board: Board } | { state: 'failed' };

/** An option with a picture. The picture only ever enlarges; choosing is the button under it. */
function PictureTile({ chatId, board, index, selected, disabled, onPick, onOpen }: { chatId: string; board: Board; index: number; selected: boolean; disabled: boolean; onPick: () => void; onOpen: () => void }) {
  const option = board.options[index]!;
  const image = useShownImage(chatId, board.boardId, option.index, true);
  return (
    <div className="ob-tile" data-on={selected ? '' : undefined} data-testid="option-tile" data-label={option.label}>
      <button type="button" className="ob-tile-image" aria-label={`Enlarge ${option.label}`} title="Enlarge" data-testid="option-picture" onClick={onOpen}>
        {image.state === 'ready' && <img src={image.url} alt="" draggable={false} />}
      </button>
      <span className="ob-tile-label">{option.label}</span>
      {option.detail && <span className="ob-tile-detail">{option.detail}</span>}
      {board.answer
        ? selected && (
            <span className="ob-tile-chosen" data-testid="option-choose">
              <IconCheck size={14} /> Chosen
            </span>
          )
        : (
          <Button small variant={selected ? 'primary' : 'secondary'} aria-pressed={selected} disabled={disabled} data-testid="option-choose" onClick={onPick}>
            {selected && <IconCheck size={14} />}
            {selected ? 'Chosen' : 'Choose this'}
          </Button>
        )}
    </div>
  );
}

export function OptionBoardCard({ chatId, boardId, remote = false }: { chatId: string; boardId: string; remote?: boolean }) {
  const { api } = useShell();
  const ops = useMemo(() => cardOps(api), [api]);
  const [fetched, setFetched] = useState<Fetched>({ state: 'loading' });
  const [picked, setPicked] = useState<number[]>([]);
  const [other, setOther] = useState('');
  const [viewing, setViewing] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const root = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let live = true;
    setFetched({ state: 'loading' });
    ops
      .board(chatId, boardId)
      .then((board) => live && setFetched({ state: 'ready', board }))
      .catch(() => live && setFetched({ state: 'failed' }));
    return () => {
      live = false;
    };
  }, [ops, chatId, boardId]);

  const board = fetched.state === 'ready' ? fetched.board : null;
  const answered = board?.answer != null;

  // A board that has just appeared takes keyboard focus when nothing else has it, so the number
  // keys work straight away; a reader typing in the composer is never interrupted.
  const fresh = board !== null && board.answer === null && Date.now() - board.createdAt < 120_000;
  useEffect(() => {
    if (!fresh) return;
    const active = document.activeElement;
    if (!active || active === document.body) root.current?.focus({ preventScroll: true });
  }, [fresh]);

  if (fetched.state === 'loading') return <div className="option-board option-board-wait" data-testid="option-board" data-state="loading" aria-busy="true" />;
  if (!board) {
    return (
      <div className="option-board muted" data-testid="option-board" data-state="failed">
        This choice is no longer available.
      </div>
    );
  }

  const send = async (labels: string[], text?: string) => {
    if (busy || board.answer) return;
    setBusy(true);
    setError(null);
    try {
      await sendActionText(api, chatId, optionMessage(board, labels, text));
    } catch (e) {
      setBusy(false);
      setError(`Your choice was not sent: ${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    try {
      setFetched({ state: 'ready', board: await ops.answer(chatId, boardId, text !== undefined ? { other: text.trim() } : { labels }) });
    } catch (e) {
      // The message is out already. A board answered elsewhere just shows what was recorded.
      if (e instanceof ApiError && e.code === 'conflict') {
        await ops.board(chatId, boardId).then(
          (b) => setFetched({ state: 'ready', board: b }),
          () => undefined,
        );
      } else {
        setError('Your choice was sent, but the card could not record it.');
      }
    } finally {
      setBusy(false);
    }
  };

  const labelOf = (i: number) => board.options[i]!.label;
  const pick = (i: number) => {
    if (answered || busy) return;
    if (board.multiSelect) setPicked((p) => (p.includes(i) ? p.filter((x) => x !== i) : [...p, i]));
    else {
      setPicked([i]);
      void send([labelOf(i)]);
    }
  };
  const submitMulti = () => {
    const labels = [...picked].sort((a, b) => a - b).map(labelOf);
    if (labels.length > 0) void send(labels);
  };
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (answered || e.altKey || e.ctrlKey || e.metaKey || e.target instanceof HTMLInputElement) return;
    const i = optionForKey(e.key, board.options.length);
    if (i === null) return;
    e.preventDefault();
    pick(i);
  };
  const pictures = board.options.filter((o) => o.hasImage).map((o) => ({ name: o.label, index: o.index }));
  const selected = (i: number) => (board.answer ? board.answer.labels.includes(labelOf(i)) : picked.includes(i));

  return (
    <div
      ref={root}
      className={`option-board${answered ? ' answered' : ''}`}
      data-testid="option-board"
      data-state={answered ? 'answered' : 'open'}
      data-board={board.boardId}
      tabIndex={answered ? undefined : 0}
      aria-label={board.question}
      onKeyDown={onKeyDown}
    >
      <div className="ob-question">{board.question}</div>
      <div className={pictures.length > 0 ? 'ob-grid' : 'ask-options'} role="group" aria-label={board.question}>
        {board.options.map((o, i) =>
          o.hasImage ? (
            <PictureTile key={o.index} chatId={chatId} board={board} index={i} selected={selected(i)} disabled={answered || busy} onPick={() => pick(i)} onOpen={() => setViewing(pictures.findIndex((p) => p.index === o.index))} />
          ) : (
            <AskOption
              key={o.index}
              n={i}
              label={o.label}
              desc={o.detail ?? undefined}
              chip={answered && selected(i) ? 'Chosen' : null}
              role={board.multiSelect ? 'checkbox' : undefined}
              aria-checked={board.multiSelect ? selected(i) : undefined}
              data-on={selected(i) ? '' : undefined}
              data-testid="option-tile"
              data-label={o.label}
              disabled={answered || busy}
              onClick={() => pick(i)}
            />
          ),
        )}
      </div>
      {board.allowOther && !answered && <AskOther value={other} onChange={setOther} onSend={() => void send([], other)} disabled={busy} inputId="option-other-input" sendId="option-other-send" />}
      {board.multiSelect && !answered && (
        <div className="ob-actions">
          <Button variant="primary" disabled={picked.length === 0} busy={busy} data-testid="option-send" onClick={submitMulti}>
            Send{picked.length > 0 ? ` (${picked.length})` : ''}
          </Button>
        </div>
      )}
      {board.answer?.other && (
        <div className="ob-own" data-testid="option-chosen">
          <IconCheck size={14} /> You said: {board.answer.other}
        </div>
      )}
      {error && (
        <div className="ob-error" role="alert" data-testid="option-error">
          {error}
        </div>
      )}
      {viewing !== null && <ShownViewer chatId={chatId} galleryId={boardId} pictures={pictures} index={viewing} onIndex={setViewing} onClose={() => setViewing(null)} remote={remote} />}
    </div>
  );
}
