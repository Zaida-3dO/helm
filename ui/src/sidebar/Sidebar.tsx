// The sidebar: one grouped tree of
// board projects with their chats (a folder project only while chats are still shown under it),
// virtualised, with the Projects / Activity / Archived views, menus, drag and drop, hover preview
// and undo. Its test ids stay stable: `new-chat`, `chat-item`.

import { Fragment, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type PointerEvent as ReactPointerEvent, type ReactNode } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { ChatOps } from '../api/ops.ts';
import { projectOps, type ProjectNode, type SidebarRow, type SidebarView } from '../api/projects.ts';
import type { RowPreview } from '../api/generated/projects/index.ts';
import type { AttentionKind, AttentionSummary } from '../api/types.ts';
import type { ChatStore } from '../state/store.ts';
import { SETTINGS_DIALOG } from '../settings/index.ts';
import { SEARCH_DIALOG } from '../search/index.ts';
import { AttentionInbox, inboxRows, nextAttention } from '../attention/index.ts';
import { scopeAttention } from '../attention/model.ts';
import { QueuePanel } from '../queue/QueuePanel.tsx';
import { QueueStore } from '../queue/store.ts';
import { queueOps } from '../queue/api.ts';
import { queueCount } from '../queue/model.ts';
import { ProfileDisc } from '../profiles/Disc.tsx';
import { ProfileItem, moveChatToProfile, profileChoices, rowsForProfile, shareChatWith, shareChoices, sharedFrom, useProfiles } from '../profiles/index.ts';
import { ALL_DEVICES, type DeviceInfo } from '../devices/api.ts';
import { remoteChatOps } from '../api/devices.ts';
import { DeviceToggle } from '../devices/DeviceToggle.tsx';
import { useDevices, useRemoteList } from '../devices/hooks.ts';
import { remoteProfileChoices, remoteShareChoices, scopeNote, shownRemoteGroups } from '../devices/model.ts';
import { useSelection, useShell } from '../shell/context.ts';
import { ConfirmDialog, ContextMenu, useBinding, type ConfirmSpec, type MenuItem } from '../ui/index.ts';
import { SidebarActions, compactChat, exportChatMarkdown, rollOverChat, rollOverConfirm } from './actions.ts';
import { SidebarData, errorText } from './data.ts';
import { canSitUnder, dropAction, passedThreshold, type DragSource, type DropTarget } from './drag.ts';
import { chatMenuItems, projectMenuItems } from './menus.ts';
import { buildList, chatAncestors, chatIndent, effectiveExpanded, groupStatus, projectsHolding, pruneToggled, remoteInboxRows, rightCluster, titleCluster, visibleChatOrder, type GroupMarks, type ListView, type ListItem } from './model.ts';
import { patchExpanded } from './state.ts';
import { setVisibleOrder } from './rowOrder.ts';
import { SidebarTop } from './SidebarTop.tsx';
import { PromptDialog, type Prompt } from './PromptDialog.tsx';
import { ItemFolderRow, ItemPickerHost, useItemRefs, useOpenItem } from '../itemlinks/ItemUi.tsx'; // item links
import { refsByChat, type ItemRef } from '../itemlinks/folders.ts';
import type { ItemLink } from '../api/itemlinks.ts';
import {
  IconArchive,
  IconChevronDown,
  IconChevronRight,
  IconEdit,
  IconFlag,
  IconGrip,
  IconMore,
  IconMute,
  IconPause,
  IconPin,
  IconPlus,
  IconQuit,
  IconRename,
  IconRestore,
  IconSettings,
  IconX,
} from '../ui/icons.tsx';
import { withChatIcons, withProjectIcons } from './menuIcons.tsx';
import { StarMark, WheelMark } from '../ui/status/index.ts';
import { openNewChat, openPrimaryFolder } from '../newchat/index.ts';
import { ProjectIcon, openIconPicker } from '../projects/index.ts';
import { getDefaultBoard } from '../newchat/boards.ts';
import { age, foldStatus, isBusy, needsYouLabel, rowStateLabel, rowStatusLabel, STATUS_LABEL, type RowStatus } from './status.ts';
import { freshAnswer, freshSummary, SUMMARY_DELAY_MS, SUMMARY_POLLS, SUMMARY_POLL_MS, type SummaryAnswer } from './summary.ts';
import { isPictureModelId, localWaitLabel, pictureWorkingLabel } from '../state/localModel.ts';
import { modelDisplayName, snapshotVersion as modelNamesVersion, subscribe as subscribeModelNames } from '../state/modelNames.ts';
import { countsFor, useSubagentsRunning } from '../transcript/subagents/counts.ts';
import { startSyncTriggers, syncOnOpen, type SyncHost } from './sync.ts';
import { sidebarUndo } from './undo.ts';
import { CostDialog, type CostTarget } from '../usage/CostDialog.tsx';
import { schedulesView } from '../schedules/view.ts';
import { layout, visibleRange } from './virtual.ts';
import './sidebar.css';

export { PromptDialog, type Prompt } from './PromptDialog.tsx';

export const PREVIEW_DELAY_MS = 300;
/** The longest project description, in characters. */
export const DESCRIPTION_MAX = 200;
/** The longest startup instructions text, in characters. */
export const STARTUP_MAX = 4000;
/** The space between one project's block and the next, in pixels. */
const BLOCK_GAP = 4;

export interface SidebarProps {
  api: Api;
  bus: EventBus;
  store: ChatStore;
  ops: ChatOps;
  selected: string | null;
  onSelect: (chatId: string) => void;
  /** The person picked a chat in the list, the open one included. */
  onChoose: (chatId: string) => void;
  openSettings?: () => void;
  openSearch?: () => void;
}

/** The frame's mount: everything comes from the shell context. */
export function Sidebar() {
  const shell = useShell();
  const { chatId } = useSelection();
  return (
    <SidebarView
      api={shell.api}
      bus={shell.bus}
      store={shell.store}
      ops={shell.ops}
      selected={chatId}
      onSelect={(id) => {
        schedulesView.close(); // opening a chat, even the one already selected, leaves the schedules view
        shell.select(id);
      }}
      onChoose={(id) => {
        schedulesView.close();
        shell.chooseChat(id);
      }}
      openSettings={() => shell.openDialog(SETTINGS_DIALOG)}
      openSearch={() => shell.openDialog(SEARCH_DIALOG)}
    />
  );
}

/** A project colour as CSS: a named colour reads its design token, a custom one is the stored hex. */
export function colourCss(c: string | null | undefined): string | null {
  if (!c) return null;
  return c.startsWith('#') ? c : `var(--project-${c})`;
}

type Menu = { x: number; y: number; items: MenuItem[]; label: string };
type Preview = { row: SidebarRow; top: number; left: number };
type Drag = { src: DragSource; x0: number; y0: number; active: boolean; title: string; target: DropTarget | null; x: number; y: number };

export function SidebarView({ api, bus, store, ops, selected, onSelect, onChoose, openSettings, openSearch }: SidebarProps) {
  const pops = useMemo(() => projectOps(api), [api]);
  const data = useMemo(() => new SidebarData(pops), [pops]);
  const snap = useSyncExternalStore(data.subscribe, data.getSnapshot);
  const { store: profileStore, snap: prof } = useProfiles(api, bus);
  // The profile choice filters the chats drawn: its own and those shared with it. The sidebar's
  // data keeps every row it has loaded.
  const activeProfile = prof.view?.activeId ?? null;
  const localRows = useMemo(() => rowsForProfile(snap.rows, activeProfile, prof.ids) as SidebarRow[], [snap.rows, activeProfile, prof.ids]);
  // The Flagged tile, the inbox and Workspace status speak for the profile on screen; the taskbar
  // badge, the tray and keep-awake keep counting every chat on the PC.
  const scopedAttention = useMemo(
    () => scopeAttention(snap.attention, { activeId: activeProfile, homeId: prof.view?.homeId ?? null, ids: prof.ids }),
    [snap.attention, activeProfile, prof.view?.homeId, prof.ids],
  );
  const [view, setView] = useState<'projects' | 'activity'>('projects');
  // The archived list offers the same Projects / Activity pair and opens in the Activity view.
  const [archived, setArchived] = useState(false);
  const [archivedView, setArchivedView] = useState<'projects' | 'activity'>('activity');
  const currentView = archived ? archivedView : view;
  // Paging stays keyed on the host's three views: the archived list reads archived rows either way.
  const pagingView: SidebarView = archived ? 'archived' : view;
  const listView: ListView = archived
    ? archivedView === 'activity'
      ? 'archivedActivity'
      : 'archivedProjects'
    : view;
  // Another device's chats: read through the mirror for the active profile, drawn by the same
  // tree. "All devices" mixes them with this PC's own rows; the person filter is the profile
  // picker above — a named profile sees that person's chats, no profile sees everyone's.
  const { store: devStore, snap: dev } = useDevices(api, bus);
  const remote = dev.remote;
  const allDevices = dev.allDevices;
  const { snap: other, loadMore: loadMoreRemote } = useRemoteList(api, bus, remote?.uid ?? (allDevices ? ALL_DEVICES : null), activeProfile, archived);
  // A chat this PC runs is listed once, even when this PC's copy of the list holds it too.
  const shownRows = useMemo(() => {
    if (remote) return other.rows;
    if (!allDevices) return localRows;
    const mine = new Set(localRows.map((r) => r.chatId));
    return [...localRows, ...other.rows.filter((r) => !mine.has(r.chatId))];
  }, [remote, allDevices, other.rows, localRows]);
  // Another device's groups collapse on this screen only: its projects are not ours to change.
  const [remoteShut, setRemoteShut] = useState<ReadonlySet<string>>(() => new Set());
  const remoteProjectIds = useMemo(() => new Set(other.projects.map((p) => p.id)), [other.projects]);
  // Only the groups that computer listed can be changed there: one it did not list (a board that is
  // closed or off its task board) is known from a chat alone, with no folder to ask about.
  const remoteListedIds = useMemo(() => new Set(other.projects.filter((p) => !other.unlisted.has(p.id)).map((p) => p.id)), [other.projects, other.unlisted]);
  const shutRemote = (list: ProjectNode[]) => list.map((p) => (remoteShut.has(p.id) ? { ...p, collapsed: true } : p));
  // A group of another PC is drawn by the same rule as one here: it holds a chat in the current
  // view (or the open chat), or it is a pinned board — a board pinned over there keeps its place
  // here while empty, exactly as it does on its own PC.
  const shownProjects = useMemo(() => {
    if (remote) return shutRemote(shownRemoteGroups(other.projects, other.rows, selected));
    if (allDevices) {
      const mine = new Set(snap.projects.map((p) => p.id));
      return [...snap.projects, ...shutRemote(shownRemoteGroups(other.projects, shownRows, selected).filter((p) => !mine.has(p.id)))];
    }
    return snap.projects;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [remote, allDevices, other.projects, shownRows, selected, remoteShut, snap.projects]);
  // A row or group that runs on another computer: read here, changed there.
  // One object per (name, online) so a row's props stay equal between renders and ChatRow's memo holds.
  const remoteTags = useRef(new Map<string, { name: string; online: boolean }>());
  const tagOf = (name: string, online: boolean) => {
    const key = `${online ? 1 : 0}${name}`;
    let t = remoteTags.current.get(key);
    if (!t) remoteTags.current.set(key, (t = { name, online }));
    return t;
  };
  const remoteOfRow = (chatId: string): { name: string; online: boolean } | null => {
    if (remote) return tagOf(remote.name, remote.online);
    const uid = other.hosts.get(chatId);
    if (!uid) return null;
    const d = dev.list?.devices.find((x) => x.uid === uid);
    return d ? tagOf(d.name, d.online) : tagOf('Another device', false);
  };
  // Chats that run on other PCs keep their board-item links and their flags there: read both
  // from the PCs that run them (mirror reads, allowed even while that PC's switch is off).
  const devOps = useMemo(() => remoteChatOps(api), [api]);
  const remoteIds = useMemo(() => [...other.chats.keys()], [other.chats]);
  const remoteKey = remoteIds.join(',');
  const [remoteRefs, setRemoteRefs] = useState<ReadonlyMap<string, ItemRef>>(() => new Map());
  const [remoteAttn, setRemoteAttn] = useState<{ needsYou: { chatId: string; kind: AttentionKind; reason: string }[]; flagged: { chatId: string; kind: AttentionKind; reason: string }[] }>({ needsYou: [], flagged: [] });
  useEffect(() => {
    if (!remoteIds.length) {
      setRemoteRefs(new Map());
      setRemoteAttn({ needsYou: [], flagged: [] });
      return;
    }
    let live = true;
    void devOps
      .itemLinks(remoteIds)
      .then((r) => live && setRemoteRefs(refsByChat(r.links ?? [])))
      .catch(() => undefined);
    void devOps
      .attention(remoteIds)
      .then((r) => live && setRemoteAttn({ needsYou: r.needsYou ?? [], flagged: r.flagged ?? [] }))
      .catch(() => undefined);
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [devOps, remoteKey]);
  const remoteNeedsYouIds = useMemo(() => new Set([...remoteIds.filter((id) => other.chats.get(id)?.needsAttention), ...remoteAttn.needsYou.map((r) => r.chatId)]), [remoteIds, other.chats, remoteAttn]);
  const remoteFlagReasons = useMemo(() => new Map(remoteAttn.flagged.map((f) => [f.chatId, f.reason])), [remoteAttn]);
  // The other PC's chats shown here that wait on the person: this PC's summary never holds them, so
  // the Flagged tile counts them and the Flagged list shows them (read only), the same chats both times.
  const remoteInbox = useMemo(
    () =>
      remoteInboxRows(
        other.rows,
        new Set(remoteIds.filter((id) => other.chats.get(id)?.unread.markToken != null)),
        remoteNeedsYouIds,
        remoteFlagReasons,
      ),
    [other.rows, other.chats, remoteIds, remoteNeedsYouIds, remoteFlagReasons],
  );
  const remoteCount = remoteInbox.length;
  const [error, setError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [collapsedItems, setCollapsedItems] = useState<Set<string>>(() => new Set());
  const [compact, setCompact] = useState(false);
  const [menu, setMenu] = useState<Menu | null>(null);
  const [prompt, setPrompt] = useState<Prompt | null>(null);
  const [confirm, setConfirm] = useState<ConfirmSpec | null>(null);
  const [cost, setCost] = useState<CostTarget | null>(null);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [drag, setDrag] = useState<Drag | null>(null);
  const [inboxOpen, setInboxOpen] = useState(false);
  const [queueOpen, setQueueOpen] = useState(false);
  const queueStore = useMemo(() => new QueueStore(queueOps(api)), [api]);
  const queueSnap = useSyncExternalStore(queueStore.subscribe, queueStore.getSnapshot);
  const undo = sidebarUndo;
  const act = useMemo(() => new SidebarActions({ api, pops, ops, data, undo, onError: setError }), [api, pops, ops, data, undo]);
  const now = useNow();

  useEffect(() => data.connect(bus), [data, bus]);

  // The boards pickers leave out (the catch-all inbox), for "Move to project".
  const [hiddenBoards, setHiddenBoards] = useState<string[]>([]);
  useEffect(() => {
    let live = true;
    const load = () => void getDefaultBoard(api).then((b) => live && setHiddenBoards(b.hiddenBoardIds));
    load();
    const offs = [bus.on('board_sync', load), bus.on('project', load)];
    return () => {
      live = false;
      offs.forEach((o) => o());
    };
  }, [api, bus]);
  useEffect(() => {
    void data.loadProjects();
    void data.page('projects');
    ops
      .attention()
      .then((s: AttentionSummary) => data.attention(s))
      .catch(() => undefined);
    const readCompact = () =>
      api<unknown>('preference_get', { key: 'compactSidebar' })
        .then((v) => setCompact(v === true))
        .catch(() => undefined);
    void readCompact();
    return bus.on('preferences', () => void readCompact());
  }, [data, api, ops, bus]);
  useEffect(() => {
    if (!snap.paging[pagingView].started) void data.page(pagingView);
  }, [pagingView, data, snap.paging]);

  // Agent Standup sync triggers. Quiet: nothing is drawn, and a failure shows in Settings → Projects.
  const runSync = useCallback(() => {
    pops
      .sync()
      .then((s) => {
        data.setSync(s);
        void data.loadProjects();
      })
      .catch(() => undefined);
  }, [pops, data]);
  // The chat menu lists boards to move to, so opening it syncs too (at most every 30 seconds).
  const syncBoardsOnOpen = useMemo(() => syncOnOpen(runSync), [runSync]);
  useEffect(
    () =>
      startSyncTriggers({
        sync: runSync,
        state: () => data.snapshot.sync,
        host: window as unknown as SyncHost,
        visible: () => document.visibilityState === 'visible',
      }),
    [runSync, data],
  );

  // The open chat's ancestors expand so it is visible, unless the user collapsed them this
  // session; one whose own record already says open draws open without the aid.
  const userCollapsed = useRef(new Set<string>());
  const autoAids = useMemo(() => new Set(selected ? chatAncestors(snap.rows, selected) : []), [selected, snap.rows]);
  useEffect(() => {
    if (!selected) return;
    const openOf = new Map(snap.rows.map((r) => [r.chatId, r.expanded === true]));
    const up = chatAncestors(snap.rows, selected).filter((id) => !userCollapsed.current.has(id) && openOf.get(id) !== true);
    if (up.some((id) => !expanded.has(id))) setExpanded((s) => new Set([...s, ...up]));
  }, [selected, snap.rows, expanded]);
  // A local toggle rides on the window's own sets only until the chat's record carries the
  // state it asked for; then the bridge is dropped, so the next change from another PC —
  // whose record arrives as a row refresh — is followed instead of ignored. See pruneToggled.
  useEffect(() => {
    const p = pruneToggled(snap.rows, expanded, userCollapsed.current, autoAids);
    if (!p.changed) return;
    userCollapsed.current = p.shut;
    setExpanded(p.ephemeral);
  }, [snap.rows, expanded, autoAids]);

  // The open chat's project, and the projects it sits in, draw expanded even where they were left
  // collapsed, so a chat opened from search, a link or a notification can be seen. A project the
  // user collapses stays collapsed (only that one, not the projects around it) until another chat
  // is opened.
  const [keptShut, setKeptShut] = useState<{ chat: string | null; ids: ReadonlySet<string> }>({ chat: null, ids: new Set() });
  useEffect(() => setKeptShut({ chat: null, ids: new Set() }), [selected]);

  const openItem = useOpenItem();
  const itemRefs = useItemRefs(useMemo(() => snap.rows.map((r) => r.chatId), [snap.rows]));
  const allItemRefs = useMemo(() => new Map([...itemRefs, ...remoteRefs]), [itemRefs, remoteRefs]);
  const flaggedIds = useMemo(() => new Set([...snap.needsYou, ...snap.flagged.keys(), ...remoteNeedsYouIds, ...remoteFlagReasons.keys()]), [snap.needsYou, snap.flagged, remoteNeedsYouIds, remoteFlagReasons]);
  // Each row carries its chat's own open state; the window's set adds the auto-expansions
  // that bring the open chat into view; a chat shut in this window stays shut until its
  // write answers. See effectiveExpanded.
  const expandedNow = useMemo(() => effectiveExpanded(shownRows, expanded, userCollapsed.current), [shownRows, expanded]);
  // Chats that finished a reply nobody has opened: the animated done status. The summary comes
  // from this PC, so chats of another PC never read as done (their read state lives over there).
  const finishedIds = useMemo(() => new Set((snap.attention?.finished ?? []).map((r) => r.chatId)), [snap.attention]);
  const items = useMemo(
    () =>
      buildList(shownProjects, shownRows, {
        view: listView,
        compact,
        expandedChats: expandedNow,
        selectedChatId: selected,
        keptShut: keptShut.chat === selected ? keptShut.ids : undefined,
        flagged: flaggedIds,
        finished: finishedIds,
        closed: remote ? undefined : snap.closed,
        itemLinks: currentView === 'activity' ? undefined : { refs: allItemRefs, collapsed: collapsedItems },
      }),
    [shownProjects, shownRows, listView, currentView, compact, expandedNow, selected, keptShut, flaggedIds, finishedIds, snap.closed, allItemRefs, collapsedItems, remote],
  );
  useEffect(() => setVisibleOrder(visibleChatOrder(items)), [items]);
  const projectsById = useMemo(() => new Map(shownProjects.map((p) => [p.id, p])), [shownProjects]);
  const slotProject = (it: ListItem): ProjectNode | undefined =>
    projectsById.get(it.kind === 'header' ? it.project.id : it.kind === 'chat' ? it.row.groupProjectId : it.kind === 'itemFolder' ? it.groupId : '');
  const groupDepth = useMemo(() => {
    const m = new Map<string, number>();
    for (const it of items) if (it.kind === 'header') m.set(it.project.id, it.depth);
    return m;
  }, [items]);

  // a project's "+" and New chat open the new-chat page in that project; nothing is
  // created until the first send.
  const newChatIn = (p: ProjectNode) => openNewChat({ projectId: p.id });

  // The nav's New chat: the new-chat page, in the open chat's project when one is open.
  const navNewChat = () => {
    const projectId = remote ? undefined : selectedLocalRow?.groupProjectId;
    openNewChat(projectId ? { projectId } : {});
  };

  // The chat's own expanded state rides on its record (the row carries it, and a `chat`
  // refresh re-patches it), so a chat is expanded the same on every PC. The window's own
  // set adds the auto-expansions that made this chat visible (aids for this screen only);
  // a chat collapsed here stays shut even while its record still says open, until that
  // shut write answers and the record says shut too.
  const toggleChat = (id: string) => {
    const open = !expandedNow.has(id);
    setExpanded((s) => {
      const n = new Set(s);
      if (open) {
        n.add(id);
        userCollapsed.current.delete(id);
      } else {
        n.delete(id);
        userCollapsed.current.add(id);
      }
      return n;
    });
    void ops.setSidebarState(id, patchExpanded(open)).catch(() => undefined);
  };

  // A running chat is archived through a confirmation that stops its task first.
  const archiveRow = (row: SidebarRow) => void act.archive(row);

  // ---- menus ----
  // Alt+Up and Alt+Down on a project header move it among its siblings (the same pinned group and parent).
  const moveProject = (p: ProjectNode, dir: -1 | 1) => {
    const sibs = items.flatMap((i) => (i.kind === 'header' && i.project.parentId === p.parentId && i.project.pinned === p.pinned ? [i.project] : []));
    const at = sibs.findIndex((x) => x.id === p.id);
    const to = at + dir;
    if (at < 0 || to < 0 || to >= sibs.length) return;
    void act.reorderProject(p, dir < 0 ? sibs[to]!.id : (sibs[to + 1]?.id ?? null));
  };
  const promptRename = (row: SidebarRow) => setPrompt({ title: 'Rename chat', label: 'Title', value: row.title, suggestFor: row.chatId, onSave: (t) => act.renameChat(row, t) });
  // The device a chat runs on, for the menu's profile and sharing choices.
  const deviceOfRow = (chatId: string): DeviceInfo | null => {
    if (remote && remoteOfRow(chatId)) return remote;
    const uid = other.hosts.get(chatId);
    if (!uid) return null;
    return dev.list?.devices.find((x) => x.uid === uid) ?? null;
  };
  // Depth helpers over whichever row list a chat sits in (ours, or one device's copy).
  const nesting = (list: readonly SidebarRow[], row: SidebarRow) => {
    const siblings = list.filter((r) => r.groupProjectId === row.groupProjectId && r.archived === row.archived);
    const byId = new Map(siblings.map((r) => [r.chatId, r]));
    const depthOf = (id: string) => {
      let d = 0;
      let cur = byId.get(id)?.parentChatId;
      const seen = new Set([id]);
      while (cur && byId.has(cur) && !seen.has(cur)) {
        seen.add(cur);
        d++;
        cur = byId.get(cur)!.parentChatId;
      }
      return d;
    };
    const heightOf = (id: string): number => {
      const kids = siblings.filter((r) => r.parentChatId === id);
      return kids.length === 0 ? 0 : 1 + Math.max(...kids.map((k) => heightOf(k.chatId)));
    };
    return { siblings, depthOf, heightOf };
  };
  const remoteFail = (e: unknown) => setError(String((e as Error)?.message ?? e));
  // A project of the other PC shown: pin it there, or give its board one of that PC's folders.
  const pinRemoteProject = (uid: string, p: ProjectNode) => void devStore.ops.setProject({ deviceUid: uid, projectId: p.id, pinned: !p.pinned }).catch(remoteFail);
  const chooseRemoteFolder = (uid: string, p: ProjectNode, x: number, y: number) => {
    const folders = other.projects.filter((f) => f.kind === 'folder' && !!f.path);
    const items: MenuItem[] = folders.length
      ? folders.map((f) => ({
          id: f.id,
          label: <span title={f.path ?? undefined}>{f.name}</span>,
          onSelect: () => void devStore.ops.setProject({ deviceUid: uid, projectId: p.id, folderProjectId: f.id }).catch(remoteFail),
        }))
      : [{ id: 'none', label: `${remote?.name ?? 'That PC'} has no folders to choose from`, disabled: true }];
    openMenu(x, y, items, `Folder for ${p.name}`);
  };
  const rowMenuItems = (row: SidebarRow): MenuItem[] => {
    // A chat on another device: the same menu, carried across the wire. The ops route through
    // the mirror, which answers with the device's own words.
    const device = deviceOfRow(row.chatId);
    let items: MenuItem[];
    if (device) {
      const record = other.chats.get(row.chatId);
      if (!record) return withChatIcons([{ id: 'rename', label: 'Rename chat…', onSelect: () => promptRename(row) }]);
      const { siblings, depthOf, heightOf } = nesting(other.rows, row);
      items = withChatIcons(chatMenuItems(
        { row, projects: other.projects, siblings, heightOf, depthOf, expanded: expandedNow.has(row.chatId), view: archived ? 'archived' : currentView, profiles: remoteProfileChoices(device, record), shares: remoteShareChoices(device, record) },
        {
          fork: () => void act.fork(row),
          rename: () => promptRename(row),
          compact: () => void compactChat(ops, row.chatId, setError),
          rollOver: () => setConfirm(rollOverConfirm(row.title, () => rollOverChat(ops, row.chatId, setError))),
          cost: () => setCost({ chatId: row.chatId }),
          exportMarkdown: () => void exportChatMarkdown(api, row.chatId, setError),
          moveTo: (id) => void act.moveTo(row, id),
          moveToProfile: (id) => void devStore.ops.moveProfile({ chatId: row.chatId, profileId: id }).catch(remoteFail),
          shareWith: (id) => void devStore.ops.shareChat({ chatId: row.chatId, personId: id, shared: !(record.sharedWithPeople ?? []).includes(id) }).catch(remoteFail),
          nestUnder: (id) => {
            userCollapsed.current.delete(id);
            setExpanded((s) => new Set(s).add(id));
            // The parent opens to show its new child, and that opening follows the chat.
            void ops.setSidebarState(id, patchExpanded(true)).catch(() => undefined);
            void act.nestUnder(row, id);
          },
          topLevel: () => void act.topLevel(row),
          toggleChildren: () => toggleChat(row.chatId),
          markUnread: () => void act.markUnread(row),
          pin: (p) => void act.pin(row, p),
          mute: (m) => void act.mute(row, m),
          archive: () => archiveRow(row),
          restore: () => void act.restore(row),
          remove: () => setConfirm(deleteChatConfirm(row, () => act.remove(row), device.name)),
        },
      ));
    } else {
      const { siblings, depthOf, heightOf } = nesting(snap.rows, row);
      items = withChatIcons(chatMenuItems(
        { row, projects: snap.projects, hidden: hiddenBoards, siblings, heightOf, depthOf, expanded: expandedNow.has(row.chatId), view: archived ? 'archived' : currentView, profiles: profileChoices(prof, row.chatId, snap.rows), shares: shareChoices(prof, row.chatId, snap.rows) },
        {
          fork: () => void act.fork(row),
          rename: () => promptRename(row),
          compact: () => void compactChat(ops, row.chatId, setError),
          rollOver: () => setConfirm(rollOverConfirm(row.title, () => rollOverChat(ops, row.chatId, setError))),
          cost: () => setCost({ chatId: row.chatId }),
          exportMarkdown: () => void exportChatMarkdown(api, row.chatId, setError),
          moveTo: (id) => void act.moveTo(row, id),
          moveToProfile: (id) => moveChatToProfile(profileStore, row.chatId, id, setError),
          shareWith: (id) => shareChatWith(profileStore, row.chatId, shareChoices(prof, row.chatId, snap.rows), id, setError),
          nestUnder: (id) => {
            userCollapsed.current.delete(id);
            setExpanded((s) => new Set(s).add(id));
            // The parent opens to show its new child, and that opening follows the chat.
            void ops.setSidebarState(id, patchExpanded(true)).catch(() => undefined);
            void act.nestUnder(row, id);
          },
          topLevel: () => void act.topLevel(row),
          toggleChildren: () => toggleChat(row.chatId),
          markUnread: () => void act.markUnread(row),
          pin: (p) => void act.pin(row, p),
          mute: (m) => void act.mute(row, m),
          archive: () => archiveRow(row),
          restore: () => void act.restore(row),
          remove: () => setConfirm(deleteChatConfirm(row, () => act.remove(row))),
        },
      ));
    }
    // On a hovered row the chip gives way to an "open" button; the menu keeps the entry for the
    // keyboard. A chat on another PC links to its board item over there: its links were read from
    // the PC that runs the chat, so the entry appears for it too.
    const linked = allItemRefs.get(row.chatId);
    if (linked) items.splice(1, 0, { id: 'open-item', label: linked.named ? `Open item: ${linked.title}` : 'Open linked item', onSelect: () => openItem(linked.itemId) });
    return items;
  };
  const projectMenu = (p: ProjectNode): MenuItem[] =>
    withProjectIcons(projectMenuItems(p, snap.projects, {
      newChat: () => newChatIn(p),
      pin: (pinned) => void act.updateProject(p, { pinned }),
      rename: () => setPrompt({ title: 'Rename project', label: 'Name', value: p.name, onSave: (name) => act.editProject(p, { name }) }),
      changeIcon: () => openIconPicker(p.id),
      editDescription: () =>
        setPrompt({
          title: 'Project description',
          label: 'One line telling agents what this project is for',
          value: (p as ProjectNode & { description?: string | null }).description ?? '',
          maxLength: DESCRIPTION_MAX,
          onSave: (v) => act.editProject(p, { description: v.trim() }),
        }),
      editStartup: () =>
        setPrompt({
          title: 'Startup instructions',
          label: 'What every new chat on this project does first, before anything else (a worktree and branch, the local servers, the links to send you)',
          value: p.startupInstructions ?? '',
          maxLength: STARTUP_MAX,
          multiline: true,
          onSave: (v) => act.editProject(p, { startupInstructions: v.trim() }),
        }),
      cost: () => setCost({ projectId: p.id }),
      nestUnder: (id) => void act.nestProject(p, id),
      topLevel: () => void act.nestProject(p, null),
      archive: () => setConfirm(archiveProjectConfirm(p, () => act.archiveProject(p))),
      restore: () => void act.restoreProject(p),
      close: () => setConfirm(closeProjectConfirm(p, () => act.closeProject(p))),
      colour: (c) => void act.updateProject(p, { colour: c }),
      customColour: () =>
        setPrompt({
          title: 'Project colour',
          label: 'Hex colour, like #4a90d9',
          value: p.colour?.startsWith('#') ? p.colour : '#',
          onSave: (v) => {
            const hex = v.trim();
            if (/^#[0-9a-fA-F]{6}$/.test(hex)) void act.updateProject(p, { colour: hex.toLowerCase() });
            else setError('A colour is # followed by six hex digits, like #4a90d9.');
          },
        }),
    }), p);
  const openMenu = (x: number, y: number, items: MenuItem[], label: string) => {
    setPreview(null);
    setMenu({ x, y, items, label });
  };

  // ---- shortcuts (registered with the shell's key registry, never a keydown handler) ----
  // The open chat's row on this PC, and its row wherever it runs: a chat that runs on another PC
  // gets the same shortcuts, since the mirror carries its pin/unread/archive ops there. A project
  // id from the other PC is never a local one, so new-chat and queue placement read this PC's row.
  const selectedLocalRow = selected ? snap.rows.find((r) => r.chatId === selected) : undefined;
  const selectedRow = selectedLocalRow ?? (selected ? other.rows.find((r) => r.chatId === selected) : undefined);
  useBinding({ id: 'sidebar.undo', title: 'Undo archive or move', defaultKeys: 'Mod+Z', inInputs: false, run: () => void act.undo() });
  useBinding({ id: 'sidebar.redo', title: 'Redo archive or move', defaultKeys: 'Mod+Shift+Z', inInputs: false, run: () => void act.redo() });
  useBinding({ id: 'chat.pin', title: 'Pin or unpin chat', defaultKeys: 'Mod+Alt+P', enabled: () => !!selectedRow, run: () => selectedRow && void act.pin(selectedRow, !selectedRow.pinned) });
  useBinding({ id: 'chat.markUnread', title: 'Mark chat as unread', defaultKeys: 'Mod+Shift+U', enabled: () => !!selectedRow, run: () => selectedRow && void act.markUnread(selectedRow) });
  useBinding({
    id: 'attention.next',
    title: 'Next chat needing attention',
    defaultKeys: 'Ctrl+Alt+A',
    // AltGr arrives as Ctrl+Alt on Windows: never take a typed character from a text field.
    inInputs: false,
    run: () => {
      const id = nextAttention(inboxRows(scopedAttention), selected);
      if (id) onSelect(id);
    },
  });
  useBinding({ id: 'chat.archive', title: 'Archive chat', defaultKeys: 'Mod+Shift+Backspace', enabled: () => !!selectedRow && !selectedRow.archived, run: () => selectedRow && archiveRow(selectedRow) });

  // ---- hover preview (300 ms) ----
  const previewTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const scrolling = useRef(0);
  const hoverRow = (row: SidebarRow, el: HTMLElement | null) => {
    clearTimeout(previewTimer.current);
    // No preview for the chat that is already open, or while dragging or a menu is up.
    if (!el || drag || menu || row.chatId === selected) return;
    previewTimer.current = setTimeout(() => {
      if (Date.now() - scrolling.current < 180) return;
      const r = el.getBoundingClientRect();
      setPreview({ row, top: Math.max(12, r.top - 12), left: Math.min(r.right + 14, innerWidth - 12 - Math.min(480, innerWidth - 24)) });
    }, PREVIEW_DELAY_MS);
  };
  useEffect(() => {
    const close = () => {
      clearTimeout(previewTimer.current);
      setPreview(null);
    };
    window.addEventListener('blur', close);
    return () => window.removeEventListener('blur', close);
  }, []);
  const leaveRow = () => {
    clearTimeout(previewTimer.current);
    previewTimer.current = setTimeout(() => setPreview(null), PREVIEW_DELAY_MS);
  };

  // ---- drag and drop ----
  const dragRef = useRef<Drag | null>(null);
  dragRef.current = drag;
  const suppressClick = useRef(false);
  // The device a chat runs on, or null when it runs here — two chats may only trade places
  // with each other when they run on the same computer.
  const hostOf = (chatId: string): string | null => other.hosts.get(chatId) ?? null;
  const rowById = (chatId: string): SidebarRow | undefined =>
    data.row(chatId) ?? other.rows.find((r) => r.chatId === chatId);
  const startDrag = (e: ReactPointerEvent, src: DragSource, title: string) => {
    // A chat on another device drags within that device's list: the mirror carries the move.
    if (e.button !== 0 || e.ctrlKey || e.pointerType === 'touch' || currentView === 'activity') return;
    // Projects on another device are not ours to reorder here.
    if (src.kind === 'project' && remoteProjectIds.has(src.projectId)) return;
    setDrag({ src, title, x0: e.clientX, y0: e.clientY, x: e.clientX, y: e.clientY, active: false, target: null });
  };
  useEffect(() => {
    if (!drag) return;
    const targetAt = (x: number, y: number): DropTarget | null => {
      const el = document.elementFromPoint(x, y) as HTMLElement | null;
      const header = el?.closest<HTMLElement>('[data-testid="sidebar-group"]');
      const chat = el?.closest<HTMLElement>('.sb-chat-wrap');
      const lowerOf = (n: HTMLElement) => {
        const r = n.getBoundingClientRect();
        return y > r.top + r.height / 2;
      };
      if (header) {
        const p = projectsById.get(header.dataset.projectId ?? '');
        if (!p) return null;
        // A chat may only move onto a group that runs where the chat runs.
        const moving = dragRef.current?.src;
        if (moving?.kind === 'chat' && (hostOf(moving.chatId) === null) !== !remoteProjectIds.has(p.id)) return null;
        return { kind: 'header', projectId: p.id, parentId: p.parentId, pinned: p.pinned, lowerHalf: lowerOf(header), board: p.kind === 'board' };
      }
      if (chat) {
        const row = rowById(chat.dataset.chatId ?? '');
        if (!row) return null;
        const moving = dragRef.current?.src;
        const rows = remote ? other.rows : [...data.getSnapshot().rows, ...other.rows];
        const mine = moving?.kind === 'chat' ? moving.chatId : null;
        const sameDevice = !mine || hostOf(mine) === hostOf(row.chatId);
        return {
          kind: 'chat',
          chatId: row.chatId,
          groupId: row.groupProjectId,
          pinned: row.pinned,
          lowerHalf: lowerOf(chat),
          parentChatId: row.parentChatId,
          levelOk: mine ? sameDevice && canSitUnder(rows, mine, row.parentChatId) : true,
          nestOk: mine ? sameDevice && canSitUnder(rows, mine, row.chatId) : true,
          board: projectsById.get(row.groupProjectId)?.kind === 'board',
        };
      }
      return null;
    };
    const move = (e: PointerEvent) => {
      const d = dragRef.current;
      if (!d) return;
      const active = d.active || passedThreshold(e.clientX - d.x0, e.clientY - d.y0);
      setDrag({ ...d, active, x: e.clientX, y: e.clientY, target: active ? targetAt(e.clientX, e.clientY) : null });
      if (active) {
        setPreview(null);
        // Auto-scroll within 32 px of the list's edges, up to 12 px a frame.
        const list = listRef.current;
        if (list) {
          const r = list.getBoundingClientRect();
          if (e.clientY < r.top + 32) list.scrollTop -= Math.min(12, (r.top + 32 - e.clientY) / 3 + 1);
          else if (e.clientY > r.bottom - 32) list.scrollTop += Math.min(12, (e.clientY - r.bottom + 32) / 3 + 1);
        }
      }
    };
    const up = () => {
      const d = dragRef.current;
      setDrag(null);
      if (!d?.active) return;
      suppressClick.current = true;
      setTimeout(() => (suppressClick.current = false), 0);
      const a = d.target ? dropAction(d.src, d.target) : null;
      if (!a) return;
      if (a.kind === 'chat-to-group' || a.kind === 'chat-before' || a.kind === 'chat-nest') {
        const row = rowById(a.chatId);
        if (!row) return;
        if (a.kind === 'chat-to-group') void act.moveTo(row, a.groupId);
        else if (a.kind === 'chat-before') void act.reorderBefore(row, a.beforeChatId, { parentChatId: a.parentChatId, pinned: a.pinned, ...(a.moveGroup ? { groupProjectId: a.groupId } : {}) });
        else {
          userCollapsed.current.delete(a.parentChatId);
          setExpanded((s) => new Set(s).add(a.parentChatId));
          // The parent opens to show its new child, and that opening follows the chat.
          void ops.setSidebarState(a.parentChatId, patchExpanded(true)).catch(() => undefined);
          void act.nestUnder(row, a.parentChatId, a.moveGroup ? a.groupId : undefined);
        }
      } else {
        const p = projectsById.get(a.projectId);
        if (!p) return;
        if (a.kind === 'project-nest') void act.nestProject(p, a.parentId);
        else void act.reorderProject(p, a.beforeProjectId);
      }
    };
    const cancel = (e: Event) => {
      if (e instanceof KeyboardEvent && e.key !== 'Escape') return;
      setDrag(null);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    window.addEventListener('blur', cancel);
    window.addEventListener('keydown', cancel);
    window.addEventListener('resize', cancel);
    return () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('blur', cancel);
      window.removeEventListener('keydown', cancel);
      window.removeEventListener('resize', cancel);
    };
  }, [drag !== null, act, data, projectsById, other.rows, other.hosts]);

  const paging = remote
    ? { loading: other.loading, complete: !other.more, error: other.error, started: true }
    : allDevices
      ? {
          loading: snap.paging[pagingView].loading || other.loading,
          complete: snap.paging[pagingView].complete && !other.more,
          error: snap.paging[pagingView].error ?? other.error,
          started: true,
        }
      : snap.paging[pagingView];
  const loadMoreChats = () => {
    if (remote) return loadMoreRemote();
    if (allDevices) loadMoreRemote();
    void data.page(pagingView);
  };
  const switchView = (v: 'projects' | 'activity') => {
    if (archived) setArchivedView(v);
    else setView(v);
    setMenu(null);
    setPreview(null);
    listRef.current?.scrollTo({ top: 0 });
  };
  const toggleArchived = () => {
    setArchived((a) => !a);
    setMenu(null);
    setPreview(null);
    listRef.current?.scrollTo({ top: 0 });
  };

  // ---- virtual list ----
  const listRef = useRef<HTMLDivElement | null>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState(600);
  useLayoutEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setViewport(el.clientHeight));
    ro.observe(el);
    setViewport(el.clientHeight);
    return () => ro.disconnect();
  }, []);
  const heights = useMemo(() => items.map((i) => i.height), [items]);
  const lay = useMemo(() => layout(heights), [heights]);
  const [start, end] = visibleRange(lay, heights, scrollTop, viewport);

  // After a new chat or any selection, the open chat's row scrolls into view if it is out of view,
  // so it is mounted and findable.
  const selectedIndex = selected ? items.findIndex((i) => i.kind === 'chat' && i.row.chatId === selected) : -1;
  useEffect(() => {
    const el = listRef.current;
    if (!el || selectedIndex < 0) return;
    const top = lay.offsets[selectedIndex]!;
    const bottom = top + heights[selectedIndex]!;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
  }, [selected, selectedIndex]);

  const dropKey = drag?.active && drag.target ? (drag.target.kind === 'header' ? `h:${drag.target.projectId}` : drag.target.chatId) : null;
  const dropOk = drag?.active && drag.target ? dropAction(drag.src, drag.target) !== null : false;

  return (
    <div
      className="sb-root"
      data-view={currentView}
      data-archived={archived ? 'true' : undefined}
      data-compact={compact ? 'true' : 'false'}
      data-dragging={drag?.active ? 'true' : undefined}
      onContextMenu={(e) => {
        if (!(e.target as HTMLElement).closest('input, textarea')) e.preventDefault();
      }}
    >
      <SidebarTop
        api={api}
        bus={bus}
        attention={scopedAttention}
        remoteCount={remoteCount}
        inboxOpen={inboxOpen}
        queueCount={queueCount(queueSnap)}
        queueOpen={queueOpen}
        onQueue={() => setQueueOpen(true)}
        onNewChat={navNewChat}
        onSearch={openSearch}
        onAttention={() => setInboxOpen(true)}
        onOpenChat={onSelect}
        remoteChatId={selected && (remote || other.hosts.has(selected)) ? selected : null}
        profileId={activeProfile}
      />
      {(error ?? snap.error) && (
        <p className="sb-error" role="alert">
          {error ?? snap.error}
          <button type="button" className="sb-error-x" aria-label="Dismiss" onClick={() => setError(null)}>
            <IconX size={12} />
          </button>
        </p>
      )}
      <div className="sb-section">
        {archived && <span>Archived chats</span>}
        <div className="sb-switch" role="group" aria-label="Sidebar view">
          <button type="button" data-testid="sidebar-view-projects" aria-pressed={currentView === 'projects'} title="Chats grouped by project" onClick={() => switchView('projects')}>
            Projects
          </button>
          <button
            type="button"
            data-testid="sidebar-view-activity"
            aria-pressed={currentView === 'activity'}
            title="Recent chat activity across all projects, newest first"
            onClick={() => switchView('activity')}
          >
            Activity
          </button>
        </div>
        <DeviceToggle api={api} bus={bus} onError={setError} />
      </div>
      {remote && (
        <div className="sb-device-note" data-testid="device-scope-note" data-online={remote.online ? 'true' : 'false'}>
          {scopeNote(remote, now)}
        </div>
      )}
      {allDevices && (
        <div className="sb-device-note" data-testid="device-scope-note" data-online="true">
          Chats on all your PCs — the profile above decides whose
        </div>
      )}
      <div
        className="sb-list"
        ref={listRef}
        tabIndex={0}
        aria-label={currentView === 'activity' ? 'Recent activity' : 'Projects and chats'}
        onScroll={(e) => {
          scrolling.current = Date.now();
          setPreview(null);
          setScrollTop(e.currentTarget.scrollTop);
        }}
      >
        <div className="sb-list-inner" style={{ height: lay.total }}>
          {items.slice(start, end).map((it, k) => {
            // A project's header and chats draw as one tinted block: the slot carries the tint and
            // the corners (rounded on the block's first and last slot), and the last slot is
            // shortened by the gap that separates it from the next block.
            const colour = it.block ? colourCss(slotProject(it)?.colour) : null;
            const gap = it.block === 'last' || it.block === 'only' ? BLOCK_GAP : 0;
            return (
              <div
                key={it.key}
                className="sb-slot"
                data-block={it.block}
                data-coloured={colour ? 'true' : undefined}
                data-drop={dropKey === it.key ? (dropOk ? (drag?.target?.lowerHalf ? 'into' : 'before') : 'no') : undefined}
                style={{
                  height: it.height - gap,
                  transform: `translateY(${lay.offsets[start + k]}px)`,
                  ...(colour ? { ['--group-colour' as string]: colour } : {}),
                }}
              >
                {renderItem(it)}
              </div>
            );
          })}
        </div>
        {items.length === 0 && !paging.loading && (
          <div className="sb-empty">
            {remote
              ? remote.online
                ? `No chats on ${remote.name} for this profile`
                : `${remote.name} is offline and no copy of its chats is held here`
              : archived
                ? 'No archived chats'
                : currentView === 'activity'
                  ? 'No recent activity'
                  : 'Add your first project'}
          </div>
        )}
        {(!paging.complete || paging.error) && paging.started && (
          <button type="button" className="sb-more" disabled={paging.loading} onClick={loadMoreChats}>
            {paging.loading ? 'Loading chats…' : paging.error ? 'Retry' : 'Load more chats'}
          </button>
        )}
      </div>
      <div className="sb-footer">
        <ProfileItem api={api} bus={bus} />
        <button
          type="button"
          className="sb-foot"
          aria-pressed={archived}
          data-testid="nav-archived"
          onClick={toggleArchived}
        >
          <IconArchive />
          <span>{archived ? 'Back to projects' : 'Archived chats'}</span>
        </button>
        {openSettings && (
          <button type="button" className="sb-foot" data-testid="nav-settings" onClick={openSettings}>
            <IconSettings />
            <span>Settings</span>
          </button>
        )}
        <button type="button" className="sb-foot" onClick={() => void api('quit_request')}>
          <IconQuit />
          <span>Quit</span>
        </button>
      </div>
      {menu && <ContextMenu x={menu.x} y={menu.y} items={menu.items} label={menu.label} onClose={() => setMenu(null)} testId="sidebar-menu" />}
      {prompt && <PromptDialog prompt={prompt} onClose={() => setPrompt(null)} />}
      {confirm && <ConfirmDialog spec={confirm} onClose={() => setConfirm(null)} />}
      {cost && <CostDialog api={api} target={cost} onClose={() => setCost(null)} />}
      {inboxOpen && <AttentionInbox summary={scopedAttention} remote={remoteInbox} remoteName={remote?.name} ops={ops} onOpen={onSelect} onClose={() => setInboxOpen(false)} />}
      {queueOpen && <QueuePanel store={queueStore} api={api} bus={bus} projects={snap.projects} currentProjectId={selectedLocalRow?.groupProjectId ?? null} profiles={prof.view ?? null} chats={snap.rows} onOpen={onSelect} onClose={() => setQueueOpen(false)} />}
      <ItemPickerHost />
      {preview && !menu && !drag && (
        <PreviewCard
          preview={preview}
          project={projectsById.get(preview.row.groupProjectId)}
          now={now}
          load={(id) => pops.rows([id]).then((rs) => rs[0]?.preview ?? null)}
          ask={(id) => api<SummaryAnswer>('chat_summarize', { chatId: id })}
          onEnter={() => clearTimeout(previewTimer.current)}
          onLeave={leaveRow}
          onOpen={() => {
            setPreview(null);
            onChoose(preview.row.chatId);
          }}
        />
      )}
      {drag?.active && (
        <div className="sb-ghost" style={{ left: drag.x + 8, top: drag.y - 2 }} aria-hidden="true">
          <IconGrip size={12} className="sb-ghost-grip" />
          {drag.title.slice(0, 180)}
        </div>
      )}
    </div>
  );

  /** The owner of a chat that is shared with the active profile (a small disc after the title). */
  function sharedByOf(row: SidebarRow): { name: string; colour: string } | null {
    const owner = sharedFrom(row, activeProfile);
    const p = owner ? prof.view?.profiles.find((x) => x.id === owner) : undefined;
    return p ? { name: p.name, colour: p.colour } : null;
  }

  function renderItem(it: ListItem) {
    if (it.kind === 'pinBreak') return <div className="sb-pin-break" aria-hidden="true" />;
    if (it.kind === 'itemFolder') {
      return (
        <ItemFolderRow
          itemId={it.itemId}
          title={it.title}
          members={it.members}
          collapsed={it.collapsed}
          indent={(groupDepth.get(it.groupId) ?? 0) * 16 + chatIndent(it.depth) + (it.block ? 4 : 0)}
          onToggle={() =>
            setCollapsedItems((s) => {
              const n = new Set(s);
              if (!n.delete(it.itemId)) n.add(it.itemId);
              return n;
            })
          }
        />
      );
    }
    if (it.kind === 'header') {
      const p = it.project;
      return (
        <GroupHeader
          item={it}
          dragging={drag?.active === true && drag.src.kind === 'project' && drag.src.projectId === p.id}
          current={selected ? (rowById(selected)?.groupProjectId ?? '') === p.id : false}
          onToggle={() => {
            if (suppressClick.current) return;
            const collapse = !it.collapsed;
            // Drawn open only because it holds the open chat: stop doing that, so the collapse shows.
            if (collapse && selected && projectsHolding(projectsById, selectedRow?.groupProjectId).has(p.id)) {
              setKeptShut((k) => ({ chat: selected, ids: new Set(k.chat === selected ? k.ids : []).add(p.id) }));
            }
            if (remote || remoteProjectIds.has(p.id)) {
              setRemoteShut((s) => {
                const n = new Set(s);
                if (collapse) n.add(p.id);
                else n.delete(p.id);
                return n;
              });
            } else if (p.collapsed !== collapse) void act.updateProject(p, { collapsed: collapse });
          }}
          readOnly={!!remote || remoteProjectIds.has(p.id)}
          remoteActs={!!remote && remoteListedIds.has(p.id)}
          onPin={() => (remote && remoteProjectIds.has(p.id) ? pinRemoteProject(remote.uid, p) : void act.updateProject(p, { pinned: !p.pinned }))}
          onMove={(dir) => moveProject(p, dir)}
          onNew={() => newChatIn(p)}
          onSetFolder={(x, y) => (remote && remoteProjectIds.has(p.id) ? chooseRemoteFolder(remote.uid, p, x, y) : openPrimaryFolder(p.id))}
          onRestore={() => void act.restoreProject(p)}
          onMenu={(x, y) => openMenu(x, y, projectMenu(p), `Options for ${p.name}`)}
          onPointerDown={(e) => startDrag(e, { kind: 'project', projectId: p.id, parentId: p.parentId, pinned: p.pinned }, p.name)}
        />
      );
    }
    const row = it.row;
    return (
      <ChatRow
        item={it}
        indent={currentView === 'activity' ? 0 : (groupDepth.get(row.groupProjectId) ?? 0) * 16 + (it.block ? 4 : 0)}
        project={projectsById.get(row.groupProjectId)}
        selected={row.chatId === selected}
        needsYou={remoteOfRow(row.chatId) ? remoteNeedsYouIds.has(row.chatId) : snap.needsYou.has(row.chatId)}
        needsLabel={needsYouLabel(remoteOfRow(row.chatId) ? remoteAttn.needsYou.find((r) => r.chatId === row.chatId)?.kind : snap.attention?.needsYou.find((r) => r.chatId === row.chatId)?.kind)}
        flagReason={remoteOfRow(row.chatId) ? remoteFlagReasons.get(row.chatId) : snap.flagged.get(row.chatId)}
        remote={remoteOfRow(row.chatId)}
        sharedBy={sharedByOf(row)}
        dragging={drag?.active === true && drag.src.kind === 'chat' && drag.src.chatId === row.chatId}
        now={now}
        onOpen={() => {
          if (suppressClick.current) return;
          clearTimeout(previewTimer.current);
          setPreview(null);
          onChoose(row.chatId);
        }}
        onToggle={() => toggleChat(row.chatId)}
        onRename={() => promptRename(row)}
        onMenu={(x, y) => {
          syncBoardsOnOpen();
          openMenu(x, y, rowMenuItems(row), `Options for ${row.title}`);
        }}
        onArchive={() => (row.archived ? void act.restore(row) : archiveRow(row))}
        onHover={(el) => hoverRow(row, el)}
        onLeave={leaveRow}
        onPointerDown={(e) => {
          clearTimeout(previewTimer.current);
          setPreview(null);
          startDrag(e, { kind: 'chat', chatId: row.chatId, groupId: row.groupProjectId, pinned: row.pinned }, row.title);
        }}
      />
    );
  }
}

/** What a project's icon looks like in the tree: its emoji, else the board or folder glyph. One
 *  place, so the shared project icon can replace it. */
function projectIconNode(p: ProjectNode): ReactNode {
  return <ProjectIcon project={p} size={16} />;
}

/** The glyph a folded status shows. One shape per status, shared by chat rows and collapsed
 *  headers; an interrupted row carries no glyph (the CSS slot dot says it). A finished chat —
 *  whether the attention summary calls it done or the person marked it unread — wears the old
 *  shimmering star: the animation is the mark, not a still shape. */
function StatusGlyph({ kind, wheel }: { kind: RowStatus; wheel?: 'working' | 'stopping' }) {
  return (
    <>
      {kind === 'running' && <WheelMark simple size={20} state={wheel ?? 'working'} className="sb-ind-wheel" />}
      {kind === 'lingering' && <WheelMark simple size={20} state="calm" className="sb-ind-wheel" />}
      {kind === 'draft' && <IconEdit size={11} />}
      {(kind === 'done' || kind === 'unread') && <StarMark size={26} className="sb-ind-star ui-star-shimmer" />}
      {kind === 'pinned' && <IconPin size={11} />}
    </>
  );
}

/** What a collapsed project header says its single folded status means, with the counts inside. */
const GROUP_MARK_LABEL: Record<'running' | 'draft' | 'done' | 'lingering' | 'unread', (m: GroupMarks) => string> = {
  running: (m) => `${m.running} running`,
  draft: (m) => `${m.draft} chats hold an unsent draft`,
  done: (m) => `${m.done} finished, unread`,
  lingering: () => 'Background work running',
  unread: (m) => `${m.unread} unread`,
};

function GroupHeader({
  item,
  current,
  dragging,
  readOnly,
  remoteActs,
  onToggle,
  onPin,
  onMove,
  onNew,
  onSetFolder,
  onRestore,
  onMenu,
  onPointerDown,
}: {
  item: Extract<ListItem, { kind: 'header' }>;
  current: boolean;
  dragging: boolean;
  /** Another device's project: it collapses here, and has no menu. */
  readOnly: boolean;
  /** A project of the one other device shown: pinning it, starting a chat in it and choosing the
   *  folder a board starts in are asked of that device. */
  remoteActs: boolean;
  onToggle: () => void;
  onPin: () => void;
  onMove: (dir: -1 | 1) => void;
  onNew: () => void;
  onSetFolder: (x: number, y: number) => void;
  onRestore: () => void;
  onMenu: (x: number, y: number) => void;
  onPointerDown: (e: ReactPointerEvent) => void;
}) {
  const p = item.project;
  const colour = colourCss(p.colour);
  const gs = item.marks ? groupStatus(item.marks) : null;
  const gsLabel = item.marks && gs ? GROUP_MARK_LABEL[gs](item.marks) : '';
  const flagLabel = item.marks && item.marks.flagged > 0 ? `${item.marks.flagged} may need you` : null;
  return (
    <div
      className="sb-header"
      data-testid="sidebar-group"
      data-project-id={p.id}
      data-kind={p.kind}
      data-depth={item.depth}
      data-current={current ? 'true' : undefined}
      data-coloured={colour ? 'true' : undefined}
      data-subtitle={item.subtitle ? 'true' : undefined}
      data-drag-source={dragging ? 'true' : undefined}
      style={{ marginLeft: item.depth * 16, ...(colour ? { ['--group-colour' as string]: colour } : {}) }}
      title={[p.path ?? p.board?.title ?? p.name, p.board?.editedLocally ? 'Edited in Helm' : null, 'Drag to reorder or nest (Alt+Up or Down moves it)', p.board?.titlePending ? 'Not saved to the board yet; retrying.' : null]
        .filter(Boolean)
        .join('\n')}
      onContextMenu={(e) => {
        e.preventDefault();
        if (!readOnly) onMenu(e.clientX, e.clientY);
      }}
    >
      <div className="sb-header-line">
        <button
          type="button"
          className="sb-toggle"
          aria-label={`${item.collapsed ? 'Expand' : 'Collapse'} ${p.name}`}
          aria-expanded={!item.collapsed}
          onClick={onToggle}
        >
          {item.collapsed ? <IconChevronRight size={11} strokeWidth={2.4} /> : <IconChevronDown size={11} strokeWidth={2.4} />}
        </button>
        <button
          type="button"
          className="sb-name"
          onClick={onToggle}
          onPointerDown={onPointerDown}
          onKeyDown={(e) => {
            if (!readOnly && e.altKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
              e.preventDefault();
              onMove(e.key === 'ArrowUp' ? -1 : 1);
            }
          }}
          aria-expanded={!item.collapsed}
        >
          <span className="sb-icon" aria-hidden="true">
            {projectIconNode(p)}
          </span>
          <span className="sb-title">{p.name}</span>
          {p.archived && (
            <span className="sb-mark" role="img" aria-label="Archived project" title="Archived project">
              <IconArchive size={12} />
            </span>
          )}
          {p.board?.editedLocally && (
            <span className="sb-edited" role="img" title="Edited in Helm" aria-label="Edited in Helm">
              <IconRename size={11} />
            </span>
          )}
          <span className="sb-agg sb-count" title={`${p.chatCount} non-archived chats`}>
            {p.chatCount}
          </span>
          {flagLabel && (
            <span className="sb-mark" data-kind="flagged" data-testid="group-flag" role="img" aria-label={flagLabel} title={flagLabel}>
              <IconFlag size={12} filled />
            </span>
          )}
          {gs && (
            <span
              className="sb-mark"
              data-kind={gs}
              data-testid="group-marks"
              role="img"
              aria-label={gsLabel}
              title={gsLabel}
            >
              <StatusGlyph kind={gs} />
            </span>
          )}
        </button>
        {item.needsFolder && (!readOnly || remoteActs) && (
          <button
            type="button"
            className="sb-set-folder"
            data-testid="sidebar-set-folder"
            title={`Choose the folder new chats in ${p.name} start in`}
            onClick={(e) => {
              const r = e.currentTarget.getBoundingClientRect();
              onSetFolder(r.left, r.bottom);
            }}
          >
            Set folder
          </button>
        )}
        <span className="sb-actions" hidden={readOnly && !remoteActs}>
          {!p.archived && (
            <button
              type="button"
              className="sb-act sb-pin"
              aria-label={`${p.pinned ? 'Unpin' : 'Pin'} project ${p.name}`}
              aria-pressed={p.pinned}
              title={p.pinned ? 'Unpin project' : 'Pin project'}
              onClick={onPin}
            >
              <IconPin filled={p.pinned} />
            </button>
          )}
          {!readOnly && (
            <button
              type="button"
              className="sb-act"
              aria-label={`Options for ${p.name}`}
              title="Project options"
              onClick={(e) => {
                const r = e.currentTarget.getBoundingClientRect();
                onMenu(r.right, r.bottom);
              }}
            >
              <IconMore />
            </button>
          )}
          {p.archived ? (
            !readOnly && (
              <button type="button" className="sb-act" aria-label={`Restore project ${p.name}`} title="Restore project and its chats" onClick={onRestore}>
                <IconRestore />
              </button>
            )
          ) : (
            <button type="button" className="sb-act" aria-label={`New chat in ${p.name}`} title="New chat" onClick={onNew}>
              <IconPlus />
            </button>
          )}
        </span>
      </div>
      {item.subtitle && (
        <span className="sb-subtitle" title={item.subtitle}>
          {item.subtitle}
        </span>
      )}
    </div>
  );
}

function ChatRow({
  item,
  indent,
  project,
  selected,
  needsYou,
  needsLabel,
  flagReason,
  remote,
  sharedBy,
  dragging,
  now,
  onOpen,
  onToggle,
  onRename,
  onMenu,
  onArchive,
  onHover,
  onLeave,
  onPointerDown,
}: {
  item: Extract<ListItem, { kind: 'chat' }>;
  indent: number;
  project: ProjectNode | undefined;
  selected: boolean;
  needsYou: boolean;
  /** The flag's wording: "Answer question" when the chat waits on an answer, else "Needs you". */
  needsLabel: string;
  /** Why the idle check thinks this quiet chat still needs you. */
  flagReason: string | undefined;
  /** The chat runs on another device: dimmed while that device is offline. Archive, restore and
   *  the rest travel to the PC that runs the chat through the mirror, exactly as the menu's do. */
  remote: { name: string; online: boolean } | null;
  /** Who shared this chat with the active profile, when it is not the active profile's own. */
  sharedBy: { name: string; colour: string } | null;
  dragging: boolean;
  now: number;
  onOpen: () => void;
  onToggle: () => void;
  /** Double-click on the row. */
  onRename: () => void;
  onMenu: (x: number, y: number) => void;
  onArchive: () => void;
  onHover: (el: HTMLElement | null) => void;
  onLeave: () => void;
  onPointerDown: (e: ReactPointerEvent) => void;
}) {
  // A chat whose own turn ended but whose subagents still run reads as running.
  const subagents = useSubagentsRunning(item.row.chatId);
  const r = item.row;
  // The running mark names the model a chat waits on; a label read later re-renders the row.
  useSyncExternalStore(subscribeModelNames, modelNamesVersion);
  const modelName = modelDisplayName(r.model);
  const queued = r.state && r.state.kind === 'queued' ? r.state : null;
  // The live-state text stays a word (a tool's name, or "Quiet") beside the status icon; a queue
  // wait is no longer a tag — it becomes the queue icon and number.
  const chip = r.state && (r.state.kind === 'tool' || r.state.kind === 'silent') ? rowStateLabel(r.state) : null;
  const colour = colourCss(project?.colour);
  // The row's one status icon: its own signals, folded with what rides up from the chats under a
  // collapsed parent. An expanded parent's children read as their own rows instead.
  const folded = !item.expanded && item.children > 0;
  const counts = countsFor(useShell().bus);
  const subagentsUnder = useSyncExternalStore(counts.subscribe, () => folded && (item.under?.some((id) => counts.running(id) > 0) ?? false));
  const ownRunning = isBusy(r.status) || subagents > 0;
  const flagged = needsYou || flagReason !== undefined || (folded && (item.childFlagged ?? 0) > 0);
  const flagLabel = needsYou ? needsLabel : flagReason !== undefined ? `May still need you: ${flagReason}` : `${item.childFlagged ?? 0} underneath may need you`;
  const status = foldStatus({
    running: ownRunning || (folded && ((item.childRunning ?? 0) > 0 || subagentsUnder)),
    draft: r.hasDraft || (folded && (item.childDraft ?? 0) > 0),
    done: item.finished === true || (folded && (item.childDone ?? 0) > 0),
    lingering: r.attention === 'lingering',
    interrupted: r.status === 'interrupted',
    pinned: r.pinned,
    unread: r.unread,
  });
  const statusLabel =
    status === 'running'
      ? ownRunning
        ? rowStatusLabel(r, modelName)
        : 'Running underneath'
      : status === 'done' && item.finished !== true
        ? `${item.childDone ?? 0} finished, unread underneath`
        : status
          ? STATUS_LABEL[status]
          : '';
  // Marks right after the title — they stay put on hover — and the far-right cluster: activity
  // phrase, queue, needs-you flag, the one status icon, and the age hard right. On hover the flag
  // and status stay where they are, the menu button takes the age's place and the archive button
  // shows left of them.
  const titleMarks: Record<string, ReactNode> = {};
  if (r.muted)
    titleMarks.mute = (
      <span className="sb-muted" data-testid="row-muted" role="img" aria-label="Muted: no notices or flags" title="Muted: no notices or flags">
        <IconMute size={11} />
      </span>
    );
  if (folded)
    titleMarks.children = (
      <span className="sb-agg" data-testid="chat-agg" title={`${item.children} started chats under ${r.title}`}>
        {item.children}
      </span>
    );
  if (sharedBy)
    titleMarks.shared = (
      <span className="sb-shared-from" data-testid="chat-shared-from" role="img" aria-label={`Shared by ${sharedBy.name}`} title={`Shared by ${sharedBy.name}`}>
        <ProfileDisc name={sharedBy.name} colour={sharedBy.colour} size={14} />
      </span>
    );
  const rightMarks: Record<string, ReactNode> = {};
  if (chip)
    rightMarks.chip = (
      <span className="sb-chip" data-kind={r.state?.kind} data-testid="chat-state-chip" title={chip}>
        {chip}
      </span>
    );
  if (queued) {
    const queueLabel = rowStateLabel(queued) ?? 'Queued';
    rightMarks.queue = (
      <span className="sb-queue" data-testid="chat-queue" role="img" aria-label={queueLabel} title={queueLabel}>
        <IconPause size={11} />
        {queued.ahead != null && <span className="sb-queue-n">{queued.ahead}</span>}
      </span>
    );
  }
  rightMarks.archive = <span className="sb-archive-slot" aria-hidden="true" />;
  if (flagged)
    rightMarks.flag = (
      <span
        className="sb-mark"
        data-kind="flagged"
        data-testid="chat-flag"
        data-flag-kind={needsYou ? 'you' : flagReason !== undefined ? 'quiet' : 'under'}
        role="img"
        aria-label={flagLabel}
        title={flagLabel}
      >
        <IconFlag size={12} filled />
      </span>
    );
  if (status)
    rightMarks.status = (
      <span
        className="sb-mark"
        data-kind={status}
        data-testid="row-status"
        data-stalled={status === 'running' && ownRunning && r.stalled ? 'true' : undefined}
        data-local={status === 'running' && ownRunning && r.local ? 'true' : undefined}
        data-ahead={status === 'running' && ownRunning && r.local && r.localAhead !== null ? String(r.localAhead) : undefined}
        role="img"
        aria-label={statusLabel}
        title={statusLabel}
      >
        <StatusGlyph kind={status} wheel={r.status === 'stopping' ? 'stopping' : undefined} />
      </span>
    );
  // A flagged row keeps the status place when it has no status, so the flags stand in one column.
  if (flagged && !status) rightMarks.status = <span className="sb-space" />;
  rightMarks.age = <span className="sb-age">{age(r.updatedAt, now)}</span>;
  const tOrder = titleCluster({ muted: r.muted, shared: sharedBy !== null, children: item.children, expanded: item.expanded });
  const order = rightCluster({ chip: chip !== null, queue: queued !== null, flag: flagged, status: status !== null || flagged });
  const wrap = useRef<HTMLDivElement>(null);
  return (
    <div
      ref={wrap}
      className="sb-chat-wrap"
      data-selected={selected ? 'true' : undefined}
      data-linked={item.itemChip ? 'true' : undefined}
      data-coloured={colour ? 'true' : undefined}
      data-unread={r.unread ? 'true' : undefined}
      data-drag-source={dragging ? 'true' : undefined}
      data-offline={remote && !remote.online ? 'true' : undefined}
      data-chat-id={r.chatId}
      style={{
        marginLeft: indent + chatIndent(item.depth),
        ...(colour ? { ['--group-colour' as string]: colour } : {}),
      }}
      onPointerEnter={() => onHover(wrap.current)}
      onPointerLeave={onLeave}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(e.clientX, e.clientY);
      }}
    >
      {item.children > 0 && (
        <button
          type="button"
          className="sb-children"
          aria-expanded={item.expanded}
          aria-label={`${item.expanded ? 'Collapse' : 'Expand'} ${item.children} started chats under ${r.title}`}
          onClick={onToggle}
        >
          {item.expanded ? <IconChevronDown size={12} strokeWidth={2.4} /> : <IconChevronRight size={12} strokeWidth={2.4} />}
        </button>
      )}
      <button
        type="button"
        className="sb-chat"
        data-testid="chat-item"
        data-chat-id={r.chatId}
        data-status={r.status}
        data-depth={item.depth}
        data-group={r.groupProjectId}
        data-muted={r.muted ? 'true' : undefined}
        data-linked={item.itemChip ? 'true' : undefined}
        title={remote && !remote.online ? `${remote.name} is offline` : undefined}
        data-stalled={r.stalled ? 'true' : undefined}
        data-local={r.local ? 'true' : undefined}
        data-ahead={r.local && r.localAhead !== null ? String(r.localAhead) : undefined}
        aria-current={selected ? 'true' : undefined}
        onClick={onOpen}
        onDoubleClick={onRename}
        onPointerDown={onPointerDown}
      >
        <span className="sb-chat-text">
          <span className="sb-chat-title">{r.title}</span>
          {item.twoLine && <span className="sb-chat-sub">{project?.name ?? r.folderPath}</span>}
        </span>
        {tOrder.map((k) => (
          <Fragment key={k}>{titleMarks[k]}</Fragment>
        ))}
        <span className="sb-right">
          {order.map((k) => (
            <Fragment key={k}>{rightMarks[k]}</Fragment>
          ))}
        </span>
      </button>
      {/* Over the row, not beside it, so the highlight keeps its width. The spaces leave the flag
          and status icon showing between the two buttons. */}
      <span className="sb-row-actions">
        <button
          type="button"
          className="sb-act"
          aria-label={r.archived ? `Restore ${r.title}` : `Archive ${r.title}`}
          title={r.archived ? 'Restore chat' : 'Archive chat'}
          onClick={onArchive}
        >
          {r.archived ? <IconRestore /> : <IconArchive />}
        </button>
        {flagged && <span className="sb-space" data-kind="flagged" />}
        {(status || flagged) && <span className="sb-space" data-kind={status ?? undefined} />}
        <button
          type="button"
          className="sb-act"
          aria-label={`Options for ${r.title}`}
          title="Chat options"
          onClick={(e) => {
            const b = e.currentTarget.getBoundingClientRect();
            onMenu(b.right, b.bottom);
          }}
        >
          <IconMore />
        </button>
      </span>
    </div>
  );
}

/** The questions asked before the two actions the sidebar cannot undo or that move a whole project.
 *  A chat that runs on another PC is named by that PC: the delete happens there, for its owner. */
export function deleteChatConfirm(
  row: SidebarRow,
  onConfirm: () => void | Promise<unknown>,
  deviceName?: string,
): ConfirmSpec {
  return {
    title: 'Delete chat permanently?',
    body: deviceName
      ? `Delete this chat on ${deviceName}? This cannot be undone.`
      : `“${row.title || 'Untitled chat'}” and its history are removed from this PC. This cannot be undone.`,
    confirm: 'Delete permanently',
    danger: true,
    onConfirm,
  };
}

export function closeProjectConfirm(p: ProjectNode, onConfirm: () => void | Promise<unknown>): ConfirmSpec {
  return {
    title: 'Close project?',
    body: `“${p.name}” is hidden from the sidebar and every picker, and nothing new can be added to it. Chats already in it keep working. Reopen it from Settings → Projects.`,
    confirm: 'Close project',
    onConfirm,
  };
}

export function archiveProjectConfirm(p: ProjectNode, onConfirm: () => void | Promise<unknown>): ConfirmSpec {
  return {
    title: 'Archive project?',
    body: `“${p.name}” leaves the sidebar and its chats go with it. Restore it from Archived chats, or press Ctrl+Z right after.`,
    confirm: 'Archive project',
    onConfirm,
  };
}

function PreviewCard({
  preview,
  project,
  now,
  load,
  ask,
  onEnter,
  onLeave,
  onOpen,
}: {
  preview: Preview;
  project: ProjectNode | undefined;
  now: number;
  /** The row's hover preview from the host (`sidebar_rows`): last reply and current step. */
  load: (chatId: string) => Promise<RowPreview | null>;
  /** `chat_summarize`: what the host can show and whether it is making one (see `summary.ts`). */
  ask: (chatId: string) => Promise<SummaryAnswer>;
  onEnter: () => void;
  onLeave: () => void;
  onOpen: () => void;
}) {
  const r = preview.row;
  const live = r.status === 'starting' || r.status === 'running' || r.status === 'stopping';
  const [got, setGot] = useState<{ chatId: string; preview: RowPreview | null; failed: boolean } | null>(null);
  useEffect(() => {
    let on = true;
    load(r.chatId)
      .then((p) => on && setGot({ chatId: r.chatId, preview: p, failed: false }))
      .catch(() => on && setGot({ chatId: r.chatId, preview: null, failed: true }));
    return () => {
      on = false;
    };
    // Re-read when the row changes (a new reply or step arrives as a new row revision).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [r.chatId, r.revision, r.status, r.updatedAt]);
  // The summary: a second into the hover, the two-sentence summary takes the last reply's
  // place in the same fixed box. Nothing on screen waits or spins while it is made — the card
  // keeps showing the last reply until it arrives, and gives up quietly if it never does.
  const [sum, setSum] = useState<{ chatId: string; text: string } | null>(null);
  useEffect(() => {
    let on = true;
    setSum(null);
    const timer = setTimeout(() => {
      const cached = freshSummary(r);
      if (cached) {
        if (on) setSum({ chatId: r.chatId, text: cached });
        return;
      }
      void (async () => {
        for (let i = 0; i < SUMMARY_POLLS && on; i += 1) {
          let a: SummaryAnswer | null = null;
          try {
            a = await ask(r.chatId);
          } catch {
            a = null; // a chat that runs elsewhere, or a host that cannot answer: fallback
          }
          if (!on) return;
          const shown = a ? freshAnswer(a, r) : null;
          if (shown) {
            setSum({ chatId: r.chatId, text: shown });
            return;
          }
          if (!a?.generating) return;
          await new Promise((res) => setTimeout(res, SUMMARY_POLL_MS));
        }
      })();
    }, SUMMARY_DELAY_MS);
    return () => {
      on = false;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [r.chatId, r.revision]);
  const mine = got?.chatId === r.chatId ? got : null;
  const step = live ? mine?.preview?.step : null;
  const state = live && isPictureModelId(r.model)
    ? pictureWorkingLabel(modelDisplayName(r.model))
    : r.local && r.localAhead !== null
    ? localWaitLabel(r.localAhead, modelDisplayName(r.model))
    : r.stalled
      ? 'Running, no output for a while'
      : live
      ? (step ?? 'Running')
      : r.status === 'interrupted'
        ? 'Interrupted'
        : r.unread
          ? 'Finished, unread'
          : 'Finished';
  // The summary, when one arrived, shows in the last reply's place: same box, same rules.
  const shown = sum?.chatId === r.chatId ? sum.text : null;
  const body = shown
    ?? (!mine
      ? 'Loading preview…'
      : mine.failed
        ? 'Preview unavailable. Open the chat to view this task.'
        : (mine.preview?.excerpt ?? (live ? 'Waiting for the first update…' : 'No messages yet.')));
  return (
    <div
      className="sb-preview"
      data-testid="sidebar-preview"
      data-chat-id={r.chatId}
      role="dialog"
      aria-label={`Preview of ${r.title}`}
      style={{ top: preview.top, left: preview.left }}
      onPointerEnter={onEnter}
      onPointerLeave={onLeave}
    >
      <div className="sb-preview-head">
        <span className="sb-preview-project">{project?.name ?? r.folderPath}</span>
        <span className="sb-preview-title">{r.title}</span>
        {live && <span className="sb-preview-live">● Live</span>}
      </div>
      <div className="sb-preview-body">
        <p className="sb-preview-excerpt" data-empty={!shown && !mine?.preview?.excerpt ? 'true' : undefined}>
          {body}
        </p>
        <span className="sb-preview-meta">
          {r.folderPath} · Last activity {age(r.lastActivityAt || r.updatedAt, now)}
        </span>
      </div>
      <div className="sb-preview-foot">
        <span>{state}</span>
        <button type="button" className="sb-preview-open" onClick={onOpen}>
          Open chat ↗
        </button>
      </div>
    </div>
  );
}

/** A clock that ticks every 30 seconds, for row ages. */
function useNow(): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);
  return now;
}
