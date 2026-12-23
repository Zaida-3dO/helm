// The `library` panel kind: the household Library as one app-wide tab that opens maximised and stays
// mounted (it keeps its scroll place and selection), and Settings → Library: what happens when new
// items arrive, whether new arrivals are fetched at once, and the hub's own numbers, read-only.

import { useEffect, useSyncExternalStore } from 'react';
import { registerPanelKind } from '../panel/registry.ts';
import { usePref } from '../settings/appearance/usePref.ts';
import { registerSettingsPane } from '../settings/registry.ts';
import { useShell } from '../shell/context.ts';
import { Checkbox, Picker, Segmented, SettingRow } from '../ui/index.ts';
import { IconImage } from '../ui/icons.tsx';
import { LIBRARY_PREFS, type ArrivalAction } from './api.ts';
import { LibraryView } from './LibraryView.tsx';
import { blockedText, formatBytes, inboxRule, quotaLine } from './model.ts';
import { LIBRARY_KIND, libraryStoreFor } from './store.ts';
import './library.css';

registerPanelKind({
  kind: LIBRARY_KIND,
  title: 'Library',
  icon: () => <IconImage size={14} />,
  scope: 'app',
  maxTabs: 1,
  defaultMaximized: true,
  keepMounted: true,
  render: (_tab, ctx) => <LibraryView visible={ctx.visible} />,
});

const parseArrival = (v: unknown): ArrivalAction => (v === 'notify' || v === 'chat' ? v : 'off');
const parseChat = (v: unknown): string => (typeof v === 'string' ? v : '');
const parsePrefetch = (v: unknown): boolean => v !== false;

function LibraryPane() {
  const shell = useShell();
  const store = libraryStoreFor(shell.api);
  const s = useSyncExternalStore(store.subscribe, store.snapshot);
  const chats = useSyncExternalStore(shell.store.subscribe, () => shell.store.chatList());
  const [arrival, setArrival] = usePref<ArrivalAction>(LIBRARY_PREFS.onArrival, parseArrival);
  const [arrivalChat, setArrivalChat] = usePref<string>(LIBRARY_PREFS.arrivalChat, parseChat);
  const [prefetch, setPrefetch] = usePref<boolean>(LIBRARY_PREFS.prefetch, parsePrefetch);
  useEffect(() => {
    void store.refreshStatus();
  }, [store]);
  const blocked = s.status || !s.available ? blockedText(s.status, s.available) : null;
  const rule = inboxRule(s.status?.inboxDays);
  const quota = quotaLine(s.status);
  const chatOptions = [
    { value: '', title: 'A new chat each time' },
    ...chats.filter((c) => !c.archived).map((c) => ({ value: c.id, title: c.title || 'Untitled chat', text: c.title || 'Untitled chat' })),
  ];
  return (
    <div className="lib-pane" data-testid="library-settings">
      <p className="lib-pane-intro">
        The Library holds the pictures and files sent from the phone app with Send to Helm, and anything a chat files for later. It lives on the
        hub; every computer keeps a copy of the list and fetches files when they are opened.
      </p>
      <SettingRow title="When new items arrive" description="Only items sent by this computer's people count." testId="library-on-arrival">
        <Segmented<ArrivalAction>
          label="When new items arrive"
          value={arrival}
          onChange={setArrival}
          options={[
            { value: 'off', label: 'Nothing' },
            { value: 'notify', label: 'Show a notice' },
            { value: 'chat', label: 'Tell a chat' },
          ]}
        />
      </SettingRow>
      {arrival === 'chat' && (
        <SettingRow title="Chat to tell" description="A short note naming the new items goes to this chat." testId="library-arrival-chat">
          <Picker<string> label="Chat to tell" value={arrivalChat} options={chatOptions} onChange={setArrivalChat} searchable settings />
        </SettingRow>
      )}
      <SettingRow title="Fetch new arrivals at once" description="New items of 25 MB or less are copied to this computer as soon as they arrive, so they open straight away." testId="library-prefetch">
        <Checkbox label="Fetch at once" checked={prefetch} onChange={setPrefetch} />
      </SettingRow>
      <SettingRow title="On the hub" description="Set on the hub itself." testId="library-hub-numbers">
        <div className="lib-pane-facts">
          {blocked ? (
            <span>{blocked}</span>
          ) : (
            <>
              {rule && <span>Sent from mobile: {rule.toLowerCase()}</span>}
              {quota && <span>{quota}</span>}
              {s.status?.maxItemBytes !== undefined && <span>Up to {formatBytes(s.status.maxItemBytes)} per item</span>}
              {!rule && !quota && <span>The hub has not answered yet.</span>}
            </>
          )}
        </div>
      </SettingRow>
    </div>
  );
}

registerSettingsPane({ id: 'library', title: 'Library', order: 63, render: () => <LibraryPane /> });
