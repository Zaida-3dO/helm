// The app frame: sidebar | main pane (top bar, chat, terminal
// dock) | side panel, plus the toast overlay and the dialogs.

import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties } from 'react';
import type { Api } from './api/client.ts';
import type { EventBus } from './api/events.ts';
import { ActionRow, LeafSlots } from './actions/index.ts';
import { CheckpointSlot } from './checkpoints/index.ts';
import { ClaudeChatViewer } from './claudechats/index.ts';
import { SearchDialog } from './search/index.ts';
import { chatOps, type ChatOps } from './api/ops.ts';
import { Sidebar } from './sidebar/index.ts';
import { ChatView } from './ChatView.tsx';
import { applyPanelOpen, openInPanel, panelStore, SidePanel, registerLinkRoute } from './panel/index.ts';
import { PANEL_COVERS, showSlot } from './panel/registry.ts';
import { pageOps } from './pages/api.ts';
import { openPageTab, openRemotePageTab } from './pages/open.ts';
import { openTasks, TasksPlace } from './tasks/index.ts';
import { LibraryPlace } from './library/LibraryPlace.tsx';
import { devicesStoreFor } from './devices/store.ts';
import { remoteHostOf } from './devices/state.ts';
import type { SendShortcut } from './composer/keymap.ts';
import { requestPane, SETTINGS_DIALOG, SettingsDialog, settingsPanes } from './settings/index.ts';
import './settings/general.tsx';
import './settings/shell/ShellPane.tsx';
import './settings/keyboard/index.tsx';
import './settings/mcp/index.tsx';
import './settings/hub/index.tsx';
import './settings/profiles/index.tsx';
import './settings/devices/index.tsx';
import './settings/usage/index.tsx';
import './settings/schedules/index.tsx';
import './settings/queue/index.tsx';
import { RuntimeNotices } from './settings/runtime/index.tsx';
import './settings/github/index.tsx';
import './settings/websearch/index.tsx';
import './settings/passwords/index.tsx';
import { LoginNotices } from './settings/passwords/LoginNotices.tsx';
import { LoginCards } from './settings/passwords/LoginCards.tsx';
import './settings/skills/index.tsx';
import './settings/data/index.tsx';
import './settings/localmodels/index.tsx';
import './settings/imagegen/index.tsx';
import './settings/payg/index.tsx';
import './settings/memory/index.tsx';
import './settings/gatekeeper/index.tsx';
import './settings/spanish/index.tsx';
import './saved/SavedPane.tsx';
import './gather/index.ts'; // the composer's Gather only switch
import { AfkPresence } from './afk/index.tsx'; // Settings → AFK and presence
import { GLOBAL_HOTKEY_BINDING, shellOps } from './api/shell.ts';
import { ShellController, ShellProvider, useSelection, useShell } from './shell/context.ts';
import type { Flushers } from './shell/quit.ts';
import { connectAppearance } from './shell/theme.ts';
import { connectSounds } from './shell/sounds.ts';
import { KEYBINDINGS_PREF, keys, layers, toast, ToastSlotView } from './ui/index.ts';
import { ChatStore } from './state/store.ts';
import { TopBar } from './topbar/TopBar.tsx';
import { ShellShortcuts } from './shell/Shortcuts.tsx';
import { SidebarResizer } from './shell/SidebarResizer.tsx';
import { decideOpen, followRollOver, resolveChat, type OpenEvent } from './shell/follow.ts';
import { rollOverDeps } from './shell/rollOver.ts';
import { SIDEBAR_VISIBLE_PREF, SIDEBAR_WIDTH_PREF, sidebarLayout } from './shell/layout.ts';
import { TerminalDock } from './terminal/TerminalDock.tsx';
import { SavedDueNotice } from './saved/SavedDueNotice.tsx';
import { SettingsNotices } from './hosttools/SettingsToast.tsx';
import { followSendShortcut } from './hosttools/sendShortcut.ts';
import './transcript/copyLink.ts'; // Copy link in the message menu
import './spanish/index.ts'; // the Spanish view: composer chip, message menu, Translate
import { HomeGate, NewChatHost } from './newchat/index.ts';
import { installPointTalk } from './composer/pointTalk.ts';
import { IconPickerHost } from './projects/index.ts';
import { SchedulesPlace } from './schedules/SchedulesPlace.tsx';
import { HealthPlace } from './health/HealthPlace.tsx';
import { ArchivedPlace } from './sidebar/ArchivedPlace.tsx';
import { FrameStats } from './perf/index.ts'; // the frame-stats overlay (Mod+Shift+P)
import { ErrorBoundary } from './safety/ErrorBoundary.tsx';
import { Delight } from './delight/index.tsx'; // celebrations, the first-run intro, the pet's settings

/**
 * Open a chat window by id. A session that rolled over points at where the chat moved: the
 * stack's newest session opens instead — one window spans the whole stack — and a message to
 * land on is taken along, since a jump resolves to any session of the stack. `show` is the shell's
 * `chooseChat` when a person opens it, and `select` when Helm moves there by itself.
 */
async function openChatWindow(ops: ChatOps, show: ShellController['chooseChat'], chatId: string, messageId?: string): Promise<void> {
  // When it cannot be read, the id we were given still opens; ChatView reports what it cannot load.
  const target = await resolveChat(ops, chatId).catch(() => chatId);
  show(target, messageId ? { messageId } : {});
}

export function App({ api, bus, flushers }: { api: Api; bus: EventBus; flushers: Flushers }) {
  const ops = useMemo(() => chatOps(api), [api]);
  const store = useMemo(() => new ChatStore(), []);
  const shell = useMemo(() => new ShellController(api, bus, store, ops), [api, bus, store, ops]);

  useEffect(() => store.connect(bus), [store, bus]);
  useEffect(() => {
    void shell.restore();
    return flushers.add(() => shell.flush());
  }, [shell, flushers]);
  // Colour mode, and the user's key map; both re-read when a preference changes.
  useEffect(() => connectAppearance(api, bus, document.documentElement), [api, bus]);
  // Quiet cues for a finished chat and a chat needing attention, while the window is unfocused.
  useEffect(() => connectSounds(api, bus), [api, bus]);
  useEffect(() => {
    const load = () =>
      api<unknown>('preference_get', { key: KEYBINDINGS_PREF })
        .then((v) => keys.loadUserMap(v))
        .catch(() => undefined);
    void load();
    return bus.on('preferences', (e) => {
      const changed = (e as { changed?: Record<string, unknown> }).changed ?? {};
      if (KEYBINDINGS_PREF in changed) keys.loadUserMap(changed[KEYBINDINGS_PREF]);
    });
  }, [api, bus]);
  // The tray, a toast or the hotkey asked to open a chat; a chat another chat started follows
  // the window only while the user is still looking at the one it came from, else it notices.
  useEffect(
    () =>
      bus.on('shell_open_chat', (e) => {
        const d = decideOpen(e as OpenEvent, shell.selection.chatId);
        if (!d) return;
        const notice = (chatId: string, title: string | null) => {
          toast.show({
            kind: 'info',
            text: title ? `New chat started: ${title}` : 'A new chat is ready',
            action: { label: 'Open', run: () => void openChatWindow(ops, shell.chooseChat, chatId) },
          });
        };
        // A roll over's successor takes over in place: the window on the old session goes on as
        // it is, and the side panel and typed text go with it, whether or not it is on screen.
        void followRollOver(e as OpenEvent, rollOverDeps(shell, flushers)).then((rolled) => {
          // Followed already, or just now: there is nothing to open.
          if (rolled && shell.selection.chatId === d.chatId) return;
          if (d.kind === 'notice') return notice(d.chatId, d.title);
          return openChatWindow(ops, d.byPerson ? shell.chooseChat : shell.select, d.chatId, d.messageId);
        });
      }),
    [bus, ops, shell, flushers],
  );
  // A roll over that could not finish says why (the old chat is left as it was).
  useEffect(
    () =>
      bus.on('chat_roll_over_failed', (e) => {
        const message = (e as { message?: unknown }).message;
        toast.show({ kind: 'error', text: `Roll over stopped: ${typeof message === 'string' ? message : 'something went wrong.'}` });
      }),
    [bus],
  );
  // Helm's own links, each checked by the link gate first (panel/links.ts). File links need no route
  // here: they go to the host's resolve, as a path written in a reply does.
  // Chat links in replies (`helm://chats/<id>`) open that chat, if it still exists.
  useEffect(
    () =>
      registerLinkRoute('chat', async (req) => {
        try {
          await ops.get(req.chatId);
        } catch {
          return 'That chat no longer exists.';
        }
        // A rolled-over session's link opens the window the chat lives in now, at the message it names.
        await openChatWindow(ops, shell.chooseChat, req.chatId, req.messageId !== undefined ? String(req.messageId) : undefined);
        return true;
      }),
    [ops, shell],
  );
  // Page links (`helm://pages/<pin id>`) open that pinned page: on this PC for a chat that runs
  // here, else on the PC the chat runs on (its pin ids are that PC's).
  useEffect(() => {
    const hostOf = async (chatId: string | null): Promise<string | null> => {
      if (!chatId) return null;
      const { chat } = await ops.get(chatId);
      const devices = devicesStoreFor(api, bus);
      devices.start();
      return remoteHostOf(chat, devices.snapshot.list, devices.snapshot.selfUid);
    };
    const noRoom = 'The side panel has no room for another tab.';
    // The PC a link's file lives on is decided by the session that wrote the link, not by the
    // chat in the window: an earlier session of a roll-over may have run on a different PC.
    const resolveId = (ctx: { chatId: string | null; resolveIn?: string | null }) => ctx.resolveIn ?? ctx.chatId;
    const offPage = registerLinkRoute('page', async (req, ctx) => {
      const pages = pageOps(api);
      const host = await hostOf(resolveId(ctx));
      if (host) {
        // The list names only the person's own pins; a pin of someone else's still opens by id.
        const listed = await pages.devicePages().catch(() => null);
        const found = listed?.devices.find((d) => d.deviceUid === host)?.pages.find((p) => p.id === req.pageId);
        return openRemotePageTab(host, found ?? { id: req.pageId, path: '', title: 'Page' }, ctx.chatId) || noRoom;
      }
      const found = (await pages.list()).pages.find((p) => p.id === req.pageId);
      if (!found) return 'That page is not pinned on this PC any more.';
      return openPageTab(found.path, ctx.chatId) || noRoom;
    });
    // Panel links (`helm://panel/changes|files|tasks`) show that view for the chat.
    const offPanel = registerLinkRoute('panel', async (req, ctx) => {
      if (req.view === 'tasks') {
        const host = await hostOf(resolveId(ctx));
        openTasks(api, undefined, host ? ctx.chatId : null);
        return true;
      }
      if (!ctx.chatId) return 'Open a chat first: that view belongs to a chat.';
      showSlot(req.view);
      return true;
    });
    // Settings links (`helm://settings/<page>`) open Settings on that page.
    const offSettings = registerLinkRoute('settings', (req) => {
      if (!settingsPanes().some((p) => p.id === req.pane)) return 'Settings has no page by that name.';
      requestPane(req.pane);
      shell.openDialog(SETTINGS_DIALOG);
      return true;
    });
    return () => {
      offPage();
      offPanel();
      offSettings();
    };
  }, [api, bus, ops, shell]);
  // A chat that shows the user a file or a page (app_open_panel) pushes it through a `panel_open`
  // event naming that chat: it lands in the chat's own panel, even while another chat is on screen.
  useEffect(
    () =>
      bus.on('panel_open', (e) =>
        applyPanelOpen(e, {
          openTab: (kind, key, data, opts) => openInPanel(kind, key, data, opts),
          openPage: (path, chatId) => openPageTab(path, chatId),
          openModal: (path, opts) => panelStore.openModal(path, opts),
          notice: (text) => panelStore.showNotice(text),
          current: () => panelStore.current,
        }),
      ),
    [bus],
  );
  // The global hotkey lives in the same key map as every other shortcut (scope "global": the host
  // registers it with Windows; the window listener never fires it).
  useEffect(() => {
    let off = () => {};
    shellOps(api)
      .get()
      .then((v) => {
        off = keys.register({ id: GLOBAL_HOTKEY_BINDING, title: 'Show or hide Helm (anywhere in Windows)', defaultKeys: v.settings.globalHotkey, scope: 'global' });
      })
      .catch(() => undefined);
    return () => off();
  }, [api]);
  // The window is created hidden and shown once the first frame is ready.
  useEffect(() => {
    requestAnimationFrame(() => void api('window_ready').catch(() => undefined));
  }, [api]);
  // The one Escape router and the one shortcut dispatcher (ui/layers.ts, ui/keys.ts).
  useEffect(() => layers.install(document), []);
  useEffect(() => keys.install(window), []);
  useEffect(() => installPointTalk(shell), [shell]);
  useEffect(
    () =>
      shell.registerCommand('settings.toggle', {
        title: 'Settings',
        keys: 'Ctrl+,',
        run: () => (shell.openDialogId === SETTINGS_DIALOG ? shell.closeDialog(SETTINGS_DIALOG) : shell.openDialog(SETTINGS_DIALOG)),
      }),
    [shell],
  );

  return (
    <ErrorBoundary name="app" fatal>
      <ShellProvider shell={shell}>
        <Frame flushers={flushers} />
      </ShellProvider>
    </ErrorBoundary>
  );
}

function Frame({ flushers }: { flushers: Flushers }) {
  const shell = useShell();
  const { chatId } = useSelection();
  const [sendShortcut, setSendShortcut] = useState<SendShortcut>('mod-enter');
  // The send shortcut setting, read once and followed live (a chat can change it).
  useEffect(() => followSendShortcut(shell.api, shell.bus, setSendShortcut), [shell]);
  // The sidebar's width and visibility, read once and saved on change.
  const layout = useSyncExternalStore(sidebarLayout.subscribe, sidebarLayout.get);
  useEffect(() => {
    sidebarLayout.connect((key, value) => {
      shell.api('preference', { key, value }).catch((e: unknown) => toast.show({ kind: 'error', text: `Could not save the sidebar layout: ${String((e as Error).message ?? e)}` }));
    });
    const read = (key: string) => shell.api<unknown>('preference_get', { key }).catch(() => undefined);
    void Promise.all([read(SIDEBAR_WIDTH_PREF), read(SIDEBAR_VISIBLE_PREF)]).then(([w, v]) => sidebarLayout.load(w, v));
    return () => sidebarLayout.connect(() => undefined);
  }, [shell]);
  // The frame's width and the side panel beside the chat fit the sidebar (a panel that covers the
  // chat takes no room from the sidebar); the chat area's top places the toasts
  // under the top bar and whatever the tag strip takes (nothing with no chat, two lines when it wraps).
  const frame = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = frame.current;
    const main = el?.querySelector<HTMLElement>(':scope > .shell-main');
    const body = main?.querySelector<HTMLElement>(':scope > .shell-body');
    if (!el || !main || !body) return;
    const measure = () => {
      const m = panelStore.model;
      const beside = m.visible(panelStore.current) && !m.maximized && !matchMedia(PANEL_COVERS).matches;
      sidebarLayout.setRoom(el.getBoundingClientRect().width, beside ? (panelStore.width ?? 'share') : 0);
      main.style.setProperty('--toast-top', `${body.offsetTop}px`);
    };
    measure();
    const ro = new ResizeObserver(measure);
    for (const x of [el, main, body]) ro.observe(x);
    const off = panelStore.subscribe(measure);
    return () => {
      ro.disconnect();
      off();
    };
  }, []);

  return (
    <div ref={frame} className="shell" data-testid="shell">
      <aside className="shell-sidebar" aria-label="Sidebar" hidden={!layout.visible} style={{ '--sidebar-width': `${layout.width}px` } as CSSProperties}>
        <ErrorBoundary name="sidebar">
          <Sidebar /> {/* chat and project tree */}
        </ErrorBoundary>
        <SidebarResizer />
      </aside>
      <main className="shell-main">
        <TopBar actionRow={<ActionRow chatId={chatId} />} />
        <div className="shell-body">
          <div className="shell-work">
            <div className="shell-chat">
              <ErrorBoundary name="chat" resetKey={chatId}>
                {chatId ? (
                  <ChatView key={shell.viewKey} chatId={chatId} store={shell.store} ops={shell.ops} flushers={flushers} sendShortcut={sendShortcut} />
                ) : (
                  <HomeGate />
                )}
              </ErrorBoundary>
              <NewChatHost flushers={flushers} sendShortcut={sendShortcut} /> {/* the new-chat page */}
              <IconPickerHost /> {/* the project icon picker */}
            </div>
            <TerminalDock />
          </div>
          <ErrorBoundary name="side panel" resetKey={chatId}>
            <SidePanel api={shell.api} chatId={chatId} />
          </ErrorBoundary>
        </div>
        {/* The places that need nothing from the sidebar; it renders the others. */}
        <TasksPlace />
        <LibraryPlace />
        <SchedulesPlace />
        <HealthPlace />
        <ArchivedPlace />
        <SavedDueNotice /> {/* the one notice for saved items that came due */}
        {/* Ahead of the toasts, which go below it: CSS can only anchor to what comes first. */}
        <LoginCards /> {/* a login shared as a link: open it, save it or not */}
        {/* Toasts sit in the main area, below the tag strip, so they never cover the title or the project chips. */}
        <ToastSlotView />
        <RuntimeNotices bus={shell.bus} /> {/* Claude Code was updated, or a saved model is gone */}
        <SettingsNotices api={shell.api} bus={shell.bus} onOpenChat={shell.chooseChat} /> {/* a chat changed settings */}
        <LoginNotices bus={shell.bus} onOpenChat={shell.chooseChat} /> {/* a saved login was used */}
      </main>
      <ShellShortcuts />
      <SettingsDialog />
      <SearchDialog /> {/* Mod+K search */}
      <ClaudeChatViewer /> {/* one of Claude Code's own chats, read */}
      <LeafSlots /> {/* registers the action slots */}
      <CheckpointSlot /> {/* go back to before a message */}
      <AfkPresence /> {/* AFK presence */}
      <FrameStats /> {/* frame-stats overlay */}
      <Delight /> {/* celebrations and the first-run intro */}
      {null /* the saved-items dialog mounts here */}
    </div>
  );
}
