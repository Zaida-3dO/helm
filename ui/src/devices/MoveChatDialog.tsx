// "Move to another PC…": pick the PC, see where the chat will open there, then how far it is. The
// sidebar mounts it once; both chat menus open it through the moves store.

import { useEffect, useState, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import { Button, Dialog, Progress, toast } from '../ui/index.ts';
import { WheelMark } from '../ui/status/index.ts';
import type { DevicesList, MoveLanding } from './api.ts';
import { menuOrder, stateText } from './model.ts';
import { followMoves, landingText, movesStoreFor, moveText, type MovesStore, type MovingChat } from './moves.ts';
import { deviceState } from './state.ts';
import { errorText } from './store.ts';
import './move-chat.css';

export function MoveChatHost({ api, bus, list, onOpen }: { api: Api; bus: EventBus; list: DevicesList | null; onOpen: (chatId: string) => void }) {
  const store = movesStoreFor(api);
  const { asking, move } = useSyncExternalStore(store.subscribe, () => store.snapshot);
  useEffect(
    () =>
      followMoves(bus, (m) => {
        const notice = store.heard(m, onOpen, (text) => toast.show({ kind: 'error', text }));
        if (notice) toast.show(notice);
      }),
    [store, bus, onOpen],
  );
  if (!asking) return null;
  const close = () => store.close();
  if (!move) return list && <PickPc key={asking.chatId} store={store} chat={asking} list={list} onClose={close} />;
  const finished = move.phase === 'done' || move.phase === 'failed';
  return (
    <Dialog
      title={`Move “${asking.title || 'Untitled chat'}”`}
      onClose={close}
      padded
      testId="move-chat"
      footer={
        <>
          <Button variant="secondary" onClick={close}>
            {finished ? 'Close' : 'Hide'}
          </Button>
          {move.phase === 'failed' && (
            <Button variant="primary" onClick={() => store.again()}>
              Try again
            </Button>
          )}
          {move.phase === 'done' && (
            <Button
              variant="primary"
              data-testid="move-chat-open"
              onClick={() => {
                close();
                onOpen(move.chatId);
              }}
            >
              Open chat
            </Button>
          )}
        </>
      }
    >
      <div className="move-chat-state" data-testid="move-chat-state" data-phase={move.phase} role={move.phase === 'failed' ? 'alert' : 'status'}>
        {!finished && <WheelMark size={16} state="working" />}
        <span>{moveText(move)}</span>
      </div>
      {move.phase === 'copying' && <Progress value={move.done} max={Math.max(move.total, 1)} label="Copied" />}
    </Dialog>
  );
}

function PickPc({ store, chat, list, onClose }: { store: MovesStore; chat: MovingChat; list: DevicesList; onClose: () => void }) {
  const now = Date.now();
  const pcs = menuOrder(list).filter((d) => d.uid !== chat.from);
  const takes = (uid: string) => pcs.some((d) => d.uid === uid && (d.isSelf || deviceState(d) === 'live'));
  const [picked, setPicked] = useState<string | null>(() => pcs.find((d) => takes(d.uid))?.uid ?? null);
  const [land, setLand] = useState<MoveLanding | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [asked, setAsked] = useState(0);
  const [starting, setStarting] = useState(false);
  const nameOf = (uid: string | null) => list.devices.find((d) => d.uid === uid)?.name ?? 'the other PC';
  useEffect(() => {
    if (!picked) return;
    let live = true;
    setLand(null);
    setProblem(null);
    store.ops.moveCheck({ chatId: chat.chatId, deviceUid: picked }).then(
      (l) => live && setLand(l),
      (e) => live && setProblem(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [store, chat.chatId, picked, asked]);
  const move = async () => {
    if (!picked) return;
    setStarting(true);
    try {
      await store.start(chat.chatId, picked);
    } catch (e) {
      setProblem(errorText(e));
    }
    setStarting(false);
  };
  return (
    <Dialog
      title={`Move “${chat.title || 'Untitled chat'}”`}
      onClose={onClose}
      busy={starting}
      padded
      testId="move-chat"
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={starting}>
            Cancel
          </Button>
          {problem ? (
            <Button variant="primary" onClick={() => setAsked((n) => n + 1)}>
              Try again
            </Button>
          ) : (
            <Button variant="primary" onClick={() => void move()} disabled={!land} busy={starting} data-testid="move-chat-go">
              Move
            </Button>
          )}
        </>
      }
    >
      <fieldset className="move-chat-pcs" disabled={starting}>
        <legend>Move it to</legend>
        {pcs.map((d) => (
          <label key={d.uid} data-testid="move-chat-pc" data-uid={d.uid} data-off={takes(d.uid) ? undefined : ''}>
            <input type="radio" name="move-chat-pc" checked={picked === d.uid} disabled={!takes(d.uid)} onChange={() => setPicked(d.uid)} />
            <span>{d.name}</span>
            <span className="move-chat-pc-state">{stateText(d, now) ?? 'On'}</span>
          </label>
        ))}
      </fieldset>
      {picked && (
        <p className="move-chat-note" data-testid="move-chat-lands" role={problem ? 'alert' : 'status'} data-error={problem ? '' : undefined}>
          {problem ?? (land ? landingText(land, nameOf(picked)) : `Asking ${nameOf(picked)}…`)}
        </p>
      )}
      {!problem &&
        land?.leftBehind?.map((line) => (
          <p key={line} className="move-chat-note" data-testid="move-chat-left">
            {line}
          </p>
        ))}
      {land && !problem && <p className="move-chat-note">Its history, side chats and attachments go with it. The files in its folder stay on {nameOf(chat.from)}.</p>}
    </Dialog>
  );
}
