// The dev fake host's project and sidebar ops, for checking
// the sidebar in a plain browser. fakeHost.ts registers it through `registerFakeOps`; chats come
// from the fake host's own `chat_list`. It seeds a three-level tree of board and folder projects,
// plus one board project whose work is all finished (shown only while it holds chats), a board with
// no folder yet, a default board and a catch-all inbox that pickers leave out. A new chat goes on
// the board it names, else the one board over its folder, else the default board, as on the host.
//
// Dev builds only. fakeHost.ts imports this file, so this file only imports types from it.

import { ApiError } from '../api/client.ts';
import type { BoardSyncState, ProjectNode, SidebarRow } from '../api/projects.ts';
import type { ChatRecord } from '../api/types.ts';
import type { FakeOpContext, FakeOpHandler } from './fakeHost.ts';

type Emit = (payload: unknown) => void;

export function projectsFakeOps(opts: { seedBoard?: boolean } = { seedBoard: true }): { prefixes: string[]; handler: FakeOpHandler } {
  const projects = new Map<string, ProjectNode>();
  const chats = new Map<string, { chat: ChatRecord; group: string | null; parent: string | null; pinned: boolean; archived: boolean; position: number | null }>();
  let rev = 1;
  let url = 'https://standup.example';
  // `?board=1` starts with a saved connection, so Tasks shows.
  let hasToken = typeof location !== 'undefined' && new URLSearchParams(location.search).get('board') === '1';
  let sync: BoardSyncState = { configured: false, syncing: false, lastSyncAt: null, error: null, projectCount: 0 };
  /** The default board the user chose (null: the board named like the seeded fallback). */
  let chosenDefault: string | null = null;
  /** "Ask each time": the new-chat page leaves its picker empty. */
  let askDefault = false;
  /** Chats already placed on a board, so a chat the user moved back is left where it is. */
  const placed = new Set<string>();
  /** Project pictures (base64 PNG), by project id. */
  const pictures = new Map<string, string>();

  const node = (id: string, name: string, over: Partial<ProjectNode> = {}): ProjectNode => ({
    id,
    kind: 'folder',
    name,
    path: null,
    parentId: null,
    parentSource: null,
    description: null,
    defaultDevice: null, startupInstructions: null, startupFiles: [], startupServers: [],
    icon: null,
    colour: null,
    pinned: false,
    collapsed: false,
    position: null,
    archived: false,
    closed: false,
    board: null,
    primaryFolderProjectId: null,
    chatCount: 0,
    createdAt: Date.now(),
    revision: 0,
    ...over,
  });
  const board = (id: string, title: string, completed = false): ProjectNode =>
    node(id, title, {
      kind: 'board',
      board: { boardProjectId: id, url, title, headline: null, area: 'desktop-app', repo: 'helm', priority: 'p2', lastActivity: new Date().toISOString(), stale: false, completed, editedLocally: false, titlePending: false },
    });
  if (opts.seedBoard) {
    for (const p of [
      node('f-helm', 'helm', { path: 'C:/Users/me/Documents/Coding/helm' }),
      node('f-notes', 'notes', { path: 'C:/Users/me/Documents/notes' }),
      { ...board('b-helm', 'Helm'), primaryFolderProjectId: 'f-helm', colour: 'green' },
      { ...board('b-site', 'Client Website'), colour: 'orange' },
      board('b-launch', 'Launch checklist', true),
      { ...board('b-life', 'Life Admin'), primaryFolderProjectId: 'f-notes', colour: 'purple' },
      board('b-inbox', 'Inbox'),
      node('f-w3', 'Release 3', { parentId: 'b-helm', parentSource: 'local', colour: 'teal' }),
      node('f-side', 'Sidebar', { parentId: 'f-w3', parentSource: 'local' }),
    ]) {
      projects.set(p.id, p);
    }
  }
  const openBoard = (id: string | null | undefined): ProjectNode | undefined => {
    const p = id ? projects.get(id) : undefined;
    return p && p.kind === 'board' && !p.archived && !p.board?.stale ? p : undefined;
  };
  const defaultBoard = (): ProjectNode | undefined =>
    openBoard(chosenDefault) ?? [...projects.values()].find((p) => openBoard(p.id) && p.name.toLowerCase() === 'life admin');
  const hiddenBoardIds = () => [...projects.values()].filter((p) => p.kind === 'board' && p.name.toLowerCase() === 'inbox').map((p) => p.id);
  const defaultState = () => {
    const d = defaultBoard();
    return { boardId: d?.id ?? null, name: d?.name ?? null, chosen: openBoard(chosenDefault) ? chosenDefault : null, ask: askDefault, hiddenBoardIds: hiddenBoardIds() };
  };
  /** The board a new chat in `folderProjectId` goes on: the one board over that folder, else the default. */
  const homeBoard = (folderProjectId: string): string | null => {
    const over = [...projects.values()].filter((b) => openBoard(b.id) && !b.board?.completed && b.primaryFolderProjectId === folderProjectId);
    return over.length === 1 ? over[0]!.id : (defaultBoard()?.id ?? null);
  };

  const groupOf = (id: string) => {
    const c = chats.get(id)!;
    return c.group ?? c.chat.projectId;
  };
  const toRow = (id: string): SidebarRow => {
    const c = chats.get(id)!;
    const busy = c.chat.status === 'starting' || c.chat.status === 'running' || c.chat.status === 'stopping';
    return {
      chatId: id,
      title: c.chat.title,
      groupProjectId: groupOf(id),
      folderProjectId: c.chat.projectId,
      folderPath: c.chat.cwd,
      depth: 0,
      parentChatId: c.parent,
      hasChildren: [...chats.values()].some((k) => k.parent === id),
      status: c.chat.status,
      attention: busy ? 'running' : c.chat.status === 'interrupted' ? 'interrupted' : c.pinned ? 'pinned' : null,
      pinned: c.pinned,
      unread: c.chat.unread.markToken !== null || c.chat.unread.completionId !== null,
      muted: c.chat.muted,
      stalled: c.chat.stalled,
      local: (c.chat.model ?? '').startsWith('local/'),
      localAhead: c.chat.localAhead,
      hasDraft: c.chat.draft.trim() !== '',
      lastActivityAt: c.chat.lastActivityAt,
      archived: c.archived,
      position: c.position,
      createdAt: c.chat.createdAt,
      updatedAt: c.chat.updatedAt,
      revision: rev++,
    };
  };
  const list = (): ProjectNode[] =>
    [...projects.values()]
      .map((p) => ({ ...p, chatCount: [...chats.keys()].filter((id) => groupOf(id) === p.id && !chats.get(id)!.archived).length }))
      .sort((a, b) => Number(b.pinned) - Number(a.pinned) || (a.position ?? 1e9) - (b.position ?? 1e9) || b.createdAt - a.createdAt);
  const observe = (c: ChatRecord) => {
    const prev = chats.get(c.id);
    chats.set(c.id, { chat: c, group: prev?.group ?? null, parent: prev?.parent ?? null, pinned: prev?.pinned ?? false, archived: prev && prev.chat.archived === c.archived ? prev.archived : c.archived, position: prev?.position ?? null });
    if (!projects.has(c.projectId)) {
      projects.set(c.projectId, node(c.projectId, c.cwd.split(/[\\/]/).filter(Boolean).pop() ?? c.cwd, { path: c.cwd }));
    }
    // A chat seen for the first time goes on a board, as the host does when it makes one.
    if (!prev && !placed.has(c.id) && !c.sideSourceId) {
      placed.add(c.id);
      const home = homeBoard(c.projectId);
      if (home) chats.get(c.id)!.group = home;
    }
  };

  const handler: FakeOpHandler = (op, args, ctx: FakeOpContext) => {
    const emit: Emit = ctx.emit;
    for (const c of (ctx.call('chat_list', { archived: true }) as ChatRecord[] | undefined) ?? []) observe(c);
    switch (op) {
      case 'project_list':
        return list().filter((p) => (args.includeArchived || !p.archived) && (args.includeClosed || !p.closed));
      case 'project_close':
      case 'project_reopen': {
        const p = projects.get(String(args.projectId));
        if (!p) throw new ApiError('not_found', 'That project does not exist.');
        const next: ProjectNode = { ...p, closed: op === 'project_close', revision: p.revision + 1 };
        projects.set(p.id, next);
        emit({ kind: 'project', project: next });
        return next;
      }
      case 'project_create': {
        const p = node(`p-${rev++}`, String(args.name), { path: (args.path as string) ?? null, parentId: (args.parentId as string) ?? null });
        projects.set(p.id, p);
        emit({ kind: 'project', project: p });
        return p;
      }
      case 'project_update': {
        const p = projects.get(String(args.projectId));
        if (!p) throw new ApiError('not_found', 'That project does not exist.');
        const next: ProjectNode = { ...p, revision: p.revision + 1 };
        if (typeof args.name === 'string') next.name = args.name;
        if ('icon' in args) next.icon = (args.icon as string) ?? null;
        if ('colour' in args) next.colour = (args.colour as string) ?? null;
        if ('description' in args) next.description = typeof args.description === 'string' ? args.description : null;
        if ('defaultDevice' in args) next.defaultDevice = typeof args.defaultDevice === 'string' && args.defaultDevice !== '' ? args.defaultDevice : null;
        if ('startupInstructions' in args) next.startupInstructions = typeof args.startupInstructions === 'string' && args.startupInstructions !== '' ? args.startupInstructions : null;
        if (Array.isArray(args.startupFiles)) next.startupFiles = args.startupFiles.filter((f): f is string => typeof f === 'string');
        if (Array.isArray(args.startupServers)) next.startupServers = args.startupServers.filter((f): f is string => typeof f === 'string');
        if (typeof args.pinned === 'boolean') next.pinned = args.pinned;
        if (typeof args.collapsed === 'boolean') next.collapsed = args.collapsed;
        if ('parentId' in args) next.parentId = (args.parentId as string) ?? null;
        if ('path' in args) next.path = (args.path as string) ?? null;
        if ('primaryFolderProjectId' in args) next.primaryFolderProjectId = (args.primaryFolderProjectId as string) ?? null;
        if (next.board && typeof args.name === 'string') next.board = { ...next.board, editedLocally: args.name !== next.board.title };
        projects.set(p.id, next);
        emit({ kind: 'project', project: next });
        return next;
      }
      case 'project_icon_image_set': {
        const p = projects.get(String(args.projectId));
        if (!p) throw new ApiError('not_found', 'That project does not exist.');
        if (typeof args.pngBase64 !== 'string' || args.pngBase64.length === 0) throw new ApiError('bad_args', 'A picture is needed.');
        pictures.set(p.id, args.pngBase64);
        const next: ProjectNode = { ...p, icon: 'img', revision: p.revision + 1 };
        projects.set(p.id, next);
        emit({ kind: 'project', project: next });
        return next;
      }
      case 'project_icon_image_get':
        return { pngBase64: pictures.get(String(args.projectId)) ?? null };
      case 'project_archive':
      case 'project_restore': {
        const p = projects.get(String(args.projectId))!;
        const archived = op === 'project_archive';
        const ids = [...chats.keys()].filter((id) => groupOf(id) === p.id);
        ids.forEach((id) => (chats.get(id)!.archived = archived));
        const next = { ...p, archived, revision: p.revision + 1 };
        projects.set(p.id, next);
        emit({ kind: 'project', project: next });
        emit({ kind: 'sidebar', chatIds: ids });
        return next;
      }
      case 'sidebar_page': {
        const view = String(args.view);
        const ids = [...chats.keys()].filter((id) => (view === 'archived' ? chats.get(id)!.archived : !chats.get(id)!.archived));
        const rows = ids.map(toRow).sort((a, b) => (view === 'activity' ? b.updatedAt - a.updatedAt : b.createdAt - a.createdAt));
        const at = Number(args.cursor ?? 0);
        return { rows: rows.slice(at, at + 500), nextCursor: at + 500 < rows.length ? String(at + 500) : null };
      }
      case 'sidebar_rows':
        // The by-id read carries the hover preview: the last reply and, while busy, a step.
        return (args.chatIds as string[])
          .filter((id) => chats.has(id))
          .map((id) => {
            const row = toRow(id);
            const page = ctx.call('transcript_page', { chatId: id }) as { messages: { role: string; text: string; status?: string; toolName?: string | null }[] };
            const msgs = page?.messages ?? [];
            const reply = [...msgs].reverse().find((m) => m.role === 'assistant' && m.text);
            const last = msgs[msgs.length - 1];
            const busy = row.status === 'starting' || row.status === 'running' || row.status === 'stopping';
            // Same rules as the host (projects store.rs row_preview): a streaming tool row is running.
            const step = !busy
              ? null
              : last?.role === 'toolResult'
                ? last.status === 'streaming' && last.toolName
                  ? `Running ${last.toolName}`
                  : 'Thinking…'
                : last?.role === 'assistant' && last.text
                  ? 'Writing a reply'
                  : 'Working';
            const folded = reply ? reply.text.replace(/\s+/g, ' ').trim() : null;
            const excerpt = folded && folded.length > 280 ? `${folded.slice(0, 280).trimEnd()}…` : folded;
            return { ...row, preview: { excerpt, step } };
          });
      case 'chat_organize': {
        const id = String(args.chatId);
        const c = chats.get(id)!;
        // As the host: chats are shown on boards only; naming the chat's own group (a reorder) is fine.
        if (typeof args.groupProjectId === 'string' && args.groupProjectId !== groupOf(id) && projects.get(args.groupProjectId)?.kind !== 'board') {
          throw new ApiError('bad_args', 'Pick a board; folders are where chats run, not where they are shown.');
        }
        if (typeof args.groupProjectId === 'string') c.group = args.groupProjectId === c.chat.projectId ? null : args.groupProjectId;
        if ('parentChatId' in args) c.parent = (args.parentChatId as string) ?? null;
        if (typeof args.pinned === 'boolean' && args.pinned !== c.pinned) {
          c.pinned = args.pinned;
          c.position = null;
        }
        const changed = [id];
        if (typeof args.beforeChatId === 'string') {
          // The host's rule: a chat is reordered only among chats of its own group, pin state, parent
          // chat and archived state, shown newest first unless positioned.
          const same = (k: string) => groupOf(k) === groupOf(id) && chats.get(k)!.pinned === c.pinned && chats.get(k)!.parent === c.parent && chats.get(k)!.archived === c.archived;
          const order = [...chats.keys()]
            .filter(same)
            .sort((a, b) => (chats.get(a)!.position ?? 1e9) - (chats.get(b)!.position ?? 1e9) || chats.get(b)!.chat.createdAt - chats.get(a)!.chat.createdAt);
          const rest = order.filter((k) => k !== id);
          const at = rest.indexOf(args.beforeChatId);
          if (at < 0) throw new ApiError('refused', 'A chat can only be reordered among chats of its own project and pin state.');
          rest.splice(at, 0, id);
          rest.forEach((k, i) => {
            chats.get(k)!.position = i;
            if (k !== id) changed.push(k);
          });
        }
        emit({ kind: 'sidebar', chatIds: changed });
        return changed.map(toRow);
      }
      case 'board_connection_get':
        return { url, hasToken };
      case 'board_connection_save':
        url = String(args.url);
        if (typeof args.token === 'string') hasToken = args.token.length > 0;
        return { url, hasToken };
      case 'board_project_create': {
        const title = String(args.title ?? '').trim();
        if (!title) throw new ApiError('bad_args', 'A project needs a title.');
        const id = `b-${rev++}`;
        let primary: string | null = null;
        if (typeof args.folder === 'string' && args.folder.trim()) {
          const path = args.folder.trim();
          const same = (a: string) => a.replace(/[\\/]+/g, '/').replace(/\/$/, '').toLowerCase();
          const open = [...projects.values()].find((p) => p.kind === 'folder' && !p.archived && p.path && same(p.path) === same(path));
          const folder = open ?? node(`p-${rev++}`, path.split(/[\\/]/).filter(Boolean).pop() ?? path, { path });
          projects.set(folder.id, folder);
          primary = folder.id;
        }
        const p = { ...board(id, title), primaryFolderProjectId: primary };
        projects.set(id, p);
        emit({ kind: 'project', project: p });
        return p;
      }
      case 'board_sync':
        sync = { configured: hasToken, syncing: false, lastSyncAt: Date.now(), error: hasToken ? null : 'Set a token first.', projectCount: [...projects.values()].filter((p) => p.kind === 'board').length };
        emit({ kind: 'board_sync', state: sync });
        return sync;
      case 'default_board_get':
        return defaultState();
      case 'default_board_set': {
        const want = (args.boardId as string | null) ?? null;
        if (want === 'ask') {
          askDefault = true;
          chosenDefault = null;
          return defaultState();
        }
        if (want !== null && !openBoard(want)) throw new ApiError('refused', 'Pick an open board.');
        askDefault = false;
        chosenDefault = want;
        return defaultState();
      }
    }
    throw new ApiError('refused', `fake-projects has no op ${op}`);
  };
  return { prefixes: ['project_', 'sidebar_', 'chat_organize', 'board_', 'default_board_'], handler };
}
