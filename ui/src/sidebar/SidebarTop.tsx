// The top of the sidebar: the 48 px title strip with the hide-sidebar button, the beacon (wheel
// mark, wordmark, chevron) that opens the Workspace status popover, and the tile row: New and
// Search, then Flagged, Pages, Library, Queue, Tasks, Schedules and Health in most-recently-used
// order, with More for the ones that do not fit.
//
// The hide button runs the shell's `sidebar.toggle` command (Ctrl+B) and is drawn only once that
// command is registered; the sidebar does not own its own width or visibility.

import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { AttentionRow, AttentionSummary } from '../api/types.ts';
import { dragHandlers } from '../topbar/caption.tsx';
import { GroupHead, Item, ItemList, keys, useChord, useLayer, type Tone } from '../ui/index.ts';
import { IconBoard, IconChevronDown, IconClock, IconFlag, IconGrid, IconHand, IconHealth, IconImage, IconNewChat, IconPause, IconPlay, IconSearch, IconSidebarClose, IconSuccess, IconX } from '../ui/icons.tsx';
import { WheelMark, Wordmark } from '../ui/status/index.ts';
import { mayMove } from '../shell/motion.ts';
import { useLibraryEntry } from '../library/LibraryEntry.tsx';
import { badgeText } from '../library/model.ts';
import { panelStore } from '../panel/registry.ts';
import type { PlaceId } from '../panel/model.ts';
import { usePagesEntry } from '../pages/PagesEntry.tsx';
import { useSchedulesEntry } from '../schedules/SchedulesEntry.tsx';
import { useTasksEntry } from '../tasks/TasksEntry.tsx';
import { flaggedTile } from './model.ts';
import { TileRow, type TileSpec } from './Tiles.tsx';
import { mergeOrder, orderViews, readOrder, touchView, writeOrder, DEFAULT_VIEW_ORDER, type ViewTileId } from './tiles.ts';

/** The shell command the hide button runs (registered by the shell with Ctrl+B). */
export const SIDEBAR_TOGGLE = 'sidebar.toggle';
/** Command ids whose chords the tile tooltips show. */
export const NEW_CHAT_COMMAND = 'chat.new';
export const SEARCH_COMMAND = 'search.toggle';

/** How long the brand wheel takes to turn once when it is clicked. */
export const WHEEL_SPIN_MS = 600;

export interface SidebarTopProps {
  api: Api;
  bus: EventBus;
  attention: AttentionSummary | null;
  /** Chats of another PC shown in the sidebar that wait on the person: its own attention summary
   *  never counts them, so the Flagged tile adds them. */
  remoteCount?: number;
  /** How many chats wait in the capacity queue. */
  queueCount: number;
  onNewChat: () => void;
  onSearch?: () => void;
  onOpenChat: (chatId: string) => void;
  /** The open chat's id when it runs on another PC: Tasks then shows that PC's board. */
  remoteChatId?: string | null;
  /** The active profile whose pinned pages the Pages tile counts; nothing for every page. */
  profileId?: string | null;
}

function useCommand(id: string): (() => void) | null {
  useSyncExternalStore(keys.subscribe, keys.getVersion);
  const b = keys.list().find((x) => x.id === id);
  return b?.run ?? null;
}

const tipWith = (name: string, chord: string | null | undefined) => (chord ? `${name} · ${chord}` : name);


export function SidebarTop({ api, bus, attention, remoteCount = 0, queueCount, onNewChat, onSearch, onOpenChat, remoteChatId, profileId }: SidebarTopProps) {
  const hide = useCommand(SIDEBAR_TOGGLE);
  const hideChord = useChord(SIDEBAR_TOGGLE);
  const newChord = useChord(NEW_CHAT_COMMAND);
  const searchChord = useChord(SEARCH_COMMAND);
  const { count, text: countLabel } = flaggedTile(attention, remoteCount);
  const tasks = useTasksEntry(api, bus, remoteChatId);
  const pages = usePagesEntry(api, bus, profileId);
  const library = useLibraryEntry(api, bus);
  const libraryBadge = badgeText(library.unseen);
  const remindersWaiting = useSchedulesEntry(api, bus, onOpenChat);
  const place = useSyncExternalStore(panelStore.subscribe, () => panelStore.model.place);
  /** A tile's place: pressed while it is open, and a press opens or closes it. */
  const opens = (id: PlaceId) => ({ onActivate: () => panelStore.togglePlace(id), pressed: place === id });
  const [saved, setSaved] = useState<string[]>(() => readOrder());

  const lead: TileSpec[] = [
    { id: 'new', label: 'New', icon: <IconNewChat size={20} />, testId: 'new-chat', title: tipWith('New chat', newChord), onActivate: onNewChat },
    ...(onSearch ? [{ id: 'search', label: 'Search', icon: <IconSearch size={20} />, testId: 'nav-search', title: tipWith('Search chats', searchChord), onActivate: onSearch }] : []),
  ];
  const all: Record<ViewTileId, TileSpec | null> = {
    flagged: {
      id: 'flagged',
      label: 'Flagged',
      icon: <IconFlag size={20} />,
      testId: 'nav-attention',
      title: attention ? 'Flagged: unfinished work, independent of read state' : 'Checking for unfinished work…',
      ...opens('flagged'),
      badge: count > 0 ? { text: countLabel, label: `${count} need attention` } : null,
      disabled: attention === null,
    },
    pages: {
      id: 'pages',
      label: 'Pages',
      icon: <IconGrid size={20} />,
      testId: 'nav-pages',
      title: 'Pages',
      ...opens('pages'),
      badge: pages.count > 0 ? { text: String(pages.count), label: `${pages.count} pinned pages`, testId: 'nav-pages-count' } : null,
    },
    library: {
      id: 'library',
      label: 'Library',
      icon: <IconImage size={20} />,
      testId: 'nav-library',
      title: 'Library: pictures and files sent from the phone or filed by chats',
      onActivate: library.toggle,
      pressed: place === 'library',
      badge: libraryBadge ? { text: libraryBadge, label: `${library.unseen} new in the Library`, testId: 'nav-library-count' } : null,
    },
    queue: {
      id: 'queue',
      label: 'Queue',
      icon: <IconPause size={20} />,
      testId: 'nav-queue',
      title: 'Chats waiting for a place to open',
      ...opens('queue'),
      badge: queueCount > 0 ? { text: String(queueCount > 99 ? '99+' : queueCount), label: `${queueCount} waiting`, testId: 'nav-queue-count' } : null,
    },
    tasks: tasks.ready ? { id: 'tasks', label: 'Tasks', icon: <IconBoard size={20} />, testId: 'nav-tasks', title: 'Tasks', onActivate: tasks.toggle, pressed: place === 'tasks' } : null,
    schedules: {
      id: 'schedules',
      label: 'Schedules',
      icon: <IconClock size={20} />,
      testId: 'nav-schedules',
      title: 'Schedules',
      ...opens('schedules'),
      badge: remindersWaiting > 0 ? { text: String(remindersWaiting), label: `${remindersWaiting} reminders waiting`, testId: 'nav-schedules-count' } : null,
    },
    health: {
      id: 'health',
      label: 'Health',
      icon: <IconHealth size={20} />,
      testId: 'nav-health',
      title: 'Health: the hub line, local models, tool servers and schedules at a glance',
      ...opens('health'),
    },
  };
  const available = DEFAULT_VIEW_ORDER.filter((id) => all[id] !== null);
  const order = orderViews(saved, available);
  const views = order.map((id) => all[id]!);
  const remember = (next: string[]) => {
    const full = mergeOrder(saved, next);
    setSaved(full);
    writeOrder(full);
  };

  return (
    <div className="sb-top">
      <div className="sb-titlestrip" data-testid="sidebar-titlestrip" {...dragHandlers()}>
        {hide && (
          <button
            type="button"
            className="sb-icon-btn"
            aria-label="Hide sidebar"
            title={hideChord ? `Hide sidebar · ${hideChord}` : 'Hide sidebar'}
            onClick={hide}
          >
            <IconSidebarClose size={16} />
          </button>
        )}
      </div>
      <Beacon attention={attention} onOpenChat={onOpenChat} />
      <TileRow lead={lead} views={views} onOrder={remember} onUsed={(id) => remember(touchView(order, id as ViewTileId))} />
      {pages.place}
    </div>
  );
}

/** The app's mark and wordmark with a chevron; opens Workspace status. The mark turns once on a click. */
function Beacon({ attention, onOpenChat }: { attention: AttentionSummary | null; onOpenChat: (chatId: string) => void }) {
  const [open, setOpen] = useState(false);
  const [spin, setSpin] = useState(0);
  const btn = useRef<HTMLButtonElement>(null);
  const pop = useRef<HTMLDivElement>(null);
  const close = () => {
    setOpen(false);
    btn.current?.focus();
  };
  useLayer('popover', open, () => {
    close();
  });
  useEffect(() => {
    if (!spin) return;
    const t = setTimeout(() => setSpin(0), WHEEL_SPIN_MS);
    return () => clearTimeout(t);
  }, [spin]);
  useEffect(() => {
    if (!open) return;
    pop.current?.focus();
    const away = (e: Event) => {
      const t = e.target as Node | null;
      if (t && (pop.current?.contains(t) || btn.current?.contains(t))) return;
      setOpen(false);
    };
    const shut = () => setOpen(false);
    window.addEventListener('pointerdown', away, true);
    window.addEventListener('focusin', away, true);
    window.addEventListener('blur', shut);
    window.addEventListener('resize', shut);
    return () => {
      window.removeEventListener('pointerdown', away, true);
      window.removeEventListener('focusin', away, true);
      window.removeEventListener('blur', shut);
      window.removeEventListener('resize', shut);
    };
  }, [open]);
  return (
    <div className="sb-beacon-wrap">
      <button
        ref={btn}
        type="button"
        className="sb-beacon"
        data-testid="sidebar-beacon"
        aria-label="Workspace status"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => {
          setOpen((v) => !v);
          if (mayMove()) setSpin((n) => n + 1);
        }}
      >
        <span className="sb-beacon-wheel" data-spin={spin > 0 ? 'true' : undefined}>
          <WheelMark size={23} />
        </span>
        <Wordmark className="sb-wordmark" />
        <IconChevronDown size={12} className="sb-beacon-chevron" />
      </button>
      {open && (
        <div ref={pop} className="sb-status" role="dialog" aria-label="Workspace status" tabIndex={-1} data-testid="workspace-status">
          <WorkspaceStatus
            attention={attention}
            onClose={close}
            onOpen={(id) => {
              setOpen(false);
              onOpenChat(id);
            }}
          />
        </div>
      )}
    </div>
  );
}

const FIRST = 8;

function WorkspaceStatus({ attention, onClose, onOpen }: { attention: AttentionSummary | null; onClose: () => void; onOpen: (chatId: string) => void }) {
  // The chats worth opening: the marked-unread and the just-finished ones. The two groups
  // never share a chat.
  const ready: AttentionRow[] = attention ? [...attention.unread, ...attention.finished] : [];
  const finished = new Set(attention?.finished ?? []);
  // The counts take the Tasks tones: what runs on another agent, what needs the person, what is
  // done and waiting to be opened.
  const counts: { label: string; n: number | null; tone: Tone; icon: ReactNode }[] = [
    { label: 'Running', n: attention ? attention.busy : null, tone: 'second', icon: <IconPlay size={15} /> },
    { label: 'Needs input', n: attention ? attention.needsYou.length : null, tone: 'accent', icon: <IconHand size={15} /> },
    { label: 'Unread', n: attention ? ready.length : null, tone: 'ok', icon: <IconSuccess size={15} /> },
  ];
  const sections: { key: string; title: string; rows: AttentionRow[]; state: (r: AttentionRow) => string }[] = attention
    ? [
        { key: 'input', title: 'Needs your input', rows: attention.needsYou, state: () => 'Needs input' },
        { key: 'progress', title: 'In progress', rows: attention.running, state: () => 'Running' },
        {
          key: 'ready',
          title: 'Ready to open',
          rows: ready,
          state: (r: AttentionRow) => (finished.has(r) ? 'Finished' : 'Marked unread'),
        },
      ].filter((s) => s.rows.length > 0)
    : [];
  return (
    <>
      <div className="sb-status-head">
        <span>Workspace status</span>
        <button type="button" className="sb-icon-btn" aria-label="Close" onClick={onClose}>
          <IconX size={13} />
        </button>
      </div>
      <div className="sb-status-counts">
        {counts.map((c) => (
          <div key={c.label} className="sb-status-count" data-tone={c.tone}>
            <span className="sb-status-num tabular">
              {c.icon}
              <b>{c.n === null ? '—' : c.n}</b>
            </span>
            <span className="sb-status-label">{c.label}</span>
          </div>
        ))}
      </div>
      {!attention && <p className="sb-status-note">Checking tasks…</p>}
      {attention && sections.length === 0 && (
        <div className="sb-status-quiet">
          <IconSuccess size={20} />
          <strong>All quiet</strong>
          <span>New results and active tasks appear here.</span>
        </div>
      )}
      {sections.map((s) => (
        <section key={s.key} className="sb-status-section">
          <GroupHead>{s.title}</GroupHead>
          <ItemList label={s.title}>
            {s.rows.slice(0, FIRST).map((r) => (
              <Item key={r.chatId} title={r.title || 'Untitled'} sub={`${r.project} · ${s.state(r)}`} onOpen={() => onOpen(r.chatId)} />
            ))}
          </ItemList>
        </section>
      ))}
      <div className="sb-status-foot">
        <span>
          <span className="sb-status-dot" aria-hidden="true" /> On this machine
        </span>
        <span>Esc to close</span>
      </div>
    </>
  );
}
