// The composer toolbar's "ES" chip: filled while the Spanish view is on for the chat, outlined while
// it is off. Its menu sets this chat's own switch, pauses the view for the day, and opens the
// settings. It is not drawn for a person who has the layer off, or for a chat on another computer.

import { useEffect, useState, useSyncExternalStore } from 'react';
import type { AccessoryContext } from '../composer/slots.ts';
import { DRAFT_PREFIX } from '../newchat/controller.ts';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/SettingsDialog.tsx';
import { requestSpanishTab } from '../settings/spanish/model.ts';
import { useShell } from '../shell/context.ts';
import { ContextMenu, toast, type MenuItem } from '../ui/index.ts';
import { chipModel } from './model.ts';
import { spanishStoreFor } from './store.ts';
import type { EsChatMode } from './api.ts';
import './spanish.css';

const MENU_HEIGHT = 190;

export function ComposerChip({ ctx }: { ctx: AccessoryContext }) {
  const shell = useShell();
  const store = spanishStoreFor(shell.api, shell.bus);
  const chatId = ctx.chat.id;
  const unusable = ctx.remote === true || chatId.startsWith(DRAFT_PREFIX);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  useEffect(() => {
    if (unusable) return;
    store.watch(chatId);
    // Closing the chat takes its "Show original" choices with it.
    return () => store.chatClosed(chatId);
  }, [store, chatId, unusable]);
  useSyncExternalStore(store.subscribe, () => store.version);
  if (unusable) return null;
  const state = store.state(chatId);
  const m = chipModel(store.settings(), state, Date.now());
  if (!m.visible) return null;

  const mode: EsChatMode = state?.reason === 'chatOn' ? 'on' : state?.reason === 'chatOff' ? 'off' : 'follow';
  const fail = (e: unknown) => toast.show({ kind: 'error', text: String((e as { message?: unknown })?.message ?? e) });
  const openSpanishPage = (tab: 'settings' | 'progress') => {
    requestSpanishTab(tab);
    requestPane('spanish');
    shell.openDialog(SETTINGS_DIALOG);
  };
  const items: MenuItem[] = [
    { id: 'chat-follow', label: 'In this chat: follow my setting', checked: mode === 'follow', onSelect: () => void store.setChatMode(chatId, 'follow').catch(fail) },
    { id: 'chat-on', label: 'In this chat: always', checked: mode === 'on', onSelect: () => void store.setChatMode(chatId, 'on').catch(fail) },
    { id: 'chat-off', label: 'In this chat: never', checked: mode === 'off', onSelect: () => void store.setChatMode(chatId, 'off').catch(fail) },
    ...(m.canPause
      ? [
          m.pausedToday
            ? { id: 'back-on', label: 'Back on', separator: true, onSelect: () => void store.setOffToday(false).catch(fail) }
            : { id: 'off-today', label: 'Off for today', separator: true, onSelect: () => void store.setOffToday(true).catch(fail) },
        ]
      : []),
    { id: 'settings', label: 'Spanish settings…', separator: true, onSelect: () => openSpanishPage('settings') },
    { id: 'progress', label: 'Progress…', onSelect: () => openSpanishPage('progress') },
  ];
  return (
    <>
      <button
        type="button"
        className={`es-chip${m.on ? ' on' : ''}`}
        data-testid="es-chip"
        data-on={m.on ? 'true' : 'false'}
        aria-haspopup="menu"
        aria-expanded={menu !== null}
        aria-label="Spanish view"
        title={m.tooltip}
        onClick={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setMenu({ x: r.left, y: r.top - MENU_HEIGHT });
        }}
      >
        ES
      </button>
      {menu && <ContextMenu x={menu.x} y={menu.y} items={items} label="Spanish view" testId="es-chip-menu" onClose={() => setMenu(null)} />}
    </>
  );
}
