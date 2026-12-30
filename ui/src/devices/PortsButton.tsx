// The top bar's ports button, there once the household has another PC, whatever chat is open. It
// counts what is forwarded either way; its popup lists each port with Open and Stop, and forwards a
// new one. A forward is asked for through a chat of the other PC: the open chat when it runs there.

import { useEffect, useMemo, useState, type MouseEvent } from 'react';
import { useProfiles } from '../profiles/hooks.ts';
import { forwardRows, hostedRows } from '../settings/devices/model.ts';
import { useSelection, useShell } from '../shell/context.ts';
import { AnchoredDialog, Button, Picker, TextInput, toast, type Rect } from '../ui/index.ts';
import { IconLink } from '../ui/icons.tsx';
import { deviceOps, type DevicesList, type Forward, type RemoteChatRecord } from './api.ts';
import { openForward, typedPort, useForwards, useHostedForwards } from './forwards.ts';
import { useDevices, useRemoteChat } from './hooks.ts';
import { otherDevices } from './model.ts';
import { deviceState } from './state.ts';
import './ports.css';

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String((e as { message?: unknown })?.message ?? e);
}

// The popup is portalled out of the top bar, but its events still bubble to it in React: without
// this a press on the popup or its backdrop would drag the window.
const stop = (e: MouseEvent) => e.stopPropagation();

export function PortsButton() {
  const shell = useShell();
  const { snap } = useDevices(shell.api, shell.bus);
  if (!snap.list || otherDevices(snap.list).length === 0) return null;
  return <Ports list={snap.list} />;
}

function Ports({ list }: { list: DevicesList }) {
  const forwards = useForwards();
  const hosted = useHostedForwards();
  const [anchor, setAnchor] = useState<Rect | null>(null);
  const count = forwards.length + hosted.length;
  const label = count === 0 ? 'Forwarded ports' : `Forwarded ports: ${count}`;
  return (
    <span className="ports" onMouseDown={stop} onDoubleClick={stop}>
      <Button variant="icon" label={label} pressed={anchor !== null} data-testid="ports-button" onClick={(e) => setAnchor(e.currentTarget.getBoundingClientRect())}>
        <IconLink size={16} />
        {count > 0 && (
          <span className="ports-count" data-testid="ports-count">
            {count}
          </span>
        )}
      </Button>
      {anchor && (
        <AnchoredDialog title="Forwarded ports" anchor={anchor} onClose={() => setAnchor(null)} testId="ports-dialog">
          <PortLists forwards={forwards} hosted={hosted} />
          <ForwardForm list={list} />
        </AnchoredDialog>
      )}
    </span>
  );
}

function PortLists({ forwards, hosted }: { forwards: Forward[]; hosted: Forward[] }) {
  const shell = useShell();
  const { chatId } = useSelection();
  const ops = useMemo(() => deviceOps(shell.api), [shell.api]);
  const now = Date.now();
  const failed = (e: unknown) => toast.show({ kind: 'error', text: errorText(e) });
  const rows = [
    ...forwardRows(forwards, now).map((r) => ({ ...r, testId: 'remote-forward', close: () => ops.forwardClose(r.forward.forwardId) })),
    ...hostedRows(hosted, now).map((r) => ({ ...r, testId: 'hosted-forward', close: () => ops.forwardHostedStop(r.forward.forwardId) })),
  ];
  if (rows.length === 0) {
    return (
      <p className="ports-note" data-testid="ports-empty">
        No ports are forwarded to or from this PC.
      </p>
    );
  }
  return (
    <ul className="ports-list">
      {rows.map(({ forward: f, line, use, testId, close }) => (
        <li key={`${testId}-${f.forwardId}`} className="ports-row" data-testid={testId} data-port={f.port}>
          <span className="ports-text">
            {line}
            <span className="ports-use">{use}</span>
          </span>
          <Button data-testid={`${testId}-open`} title={`Open 127.0.0.1:${f.localPort} in the browser`} onClick={() => openForward(f, chatId)}>
            Open
          </Button>
          <Button data-testid={`${testId}-stop`} title="Stop forwarding this port" onClick={() => void close().catch(failed)}>
            Stop
          </Button>
        </li>
      ))}
    </ul>
  );
}

function ForwardForm({ list }: { list: DevicesList }) {
  const shell = useShell();
  const ops = useMemo(() => deviceOps(shell.api), [shell.api]);
  const { chatId } = useSelection();
  const open = chatId ? (shell.store.view(chatId).chat ?? shell.store.chatList().find((c) => c.id === chatId) ?? null) : null;
  const here = useRemoteChat(shell.api, shell.bus, open);
  const profileId = useProfiles(shell.api, shell.bus).snap.view?.activeId ?? null;
  const live = otherDevices(list).filter((d) => deviceState(d) === 'live');
  const [pickedPc, setPickedPc] = useState<string | null>(null);
  const pc = live.find((d) => d.uid === pickedPc) ?? live.find((d) => d.uid === here?.uid) ?? live[0] ?? null;
  const uid = pc?.uid ?? null;
  const [chats, setChats] = useState<{ uid: string; chats: RemoteChatRecord[] } | null>(null);
  const [pickedChat, setPickedChat] = useState<string | null>(null);
  const [port, setPort] = useState('');
  const [busy, setBusy] = useState(false);
  const wanted = typedPort(port);

  useEffect(() => {
    if (uid === null) return;
    let current = true;
    ops.chats({ deviceUid: uid, profileId }).then(
      (r) => current && setChats({ uid, chats: r.chats }),
      (e: unknown) => {
        if (!current) return;
        setChats({ uid, chats: [] });
        toast.show({ kind: 'error', text: errorText(e) });
      },
    );
    return () => {
      current = false;
    };
  }, [ops, uid, profileId]);

  if (!pc) {
    return (
      <p className="ports-note ports-form" data-testid="ports-unreachable">
        No other PC can be reached right now, so there is nothing to forward from.
      </p>
    );
  }
  const listed = chats?.uid === uid ? chats.chats : null;
  const options = (listed ?? []).map((c) => ({ value: c.id, title: c.title }));
  // The open chat is offered when it runs there, even if the list's page does not hold it.
  const openThere = open && here?.uid === uid ? open : null;
  if (openThere && !options.some((o) => o.value === openThere.id)) options.unshift({ value: openThere.id, title: openThere.title });
  const chat = options.find((o) => o.value === pickedChat)?.value ?? openThere?.id ?? options[0]?.value ?? null;

  const forward = () => {
    if (wanted === null || chat === null || busy) return;
    setBusy(true);
    ops
      .forwardOpen({ chatId: chat, port: wanted })
      .then(() => setPort(''))
      .catch((e: unknown) => toast.show({ kind: 'error', text: `Port ${wanted} was not forwarded: ${errorText(e)}` }))
      .finally(() => setBusy(false));
  };

  return (
    <div className="ports-form">
      <strong className="ports-heading">Forward a port to this PC</strong>
      {live.length > 1 && (
        <label className="ports-field">
          <span>From</span>
          <Picker value={pc.uid} options={live.map((d) => ({ value: d.uid, title: d.name }))} onChange={setPickedPc} label="PC to forward from" testId="ports-pc" />
        </label>
      )}
      {chat === null ? (
        <p className="ports-note">{listed === null ? `Reading ${pc.name}'s chats…` : `${pc.name} has no chat to forward a port for.`}</p>
      ) : (
        <>
          <label className="ports-field">
            <span>For chat</span>
            <Picker value={chat} options={options} onChange={setPickedChat} label={`Chat on ${pc.name}`} searchable testId="ports-chat" />
          </label>
          <div className="ports-go">
            <TextInput
              className="ports-port"
              data-testid="remote-forward-port"
              aria-label={`Port on ${pc.name}`}
              inputMode="numeric"
              placeholder={`Port on ${pc.name}`}
              value={port}
              onChange={(e) => setPort(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') forward();
              }}
            />
            <Button data-testid="remote-forward-go" disabled={wanted === null || busy} onClick={forward}>
              Forward
            </Button>
          </div>
        </>
      )}
    </div>
  );
}
