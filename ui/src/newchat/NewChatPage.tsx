// The new-chat page: heading, one card with the
// project picker (boards only: where the chat is shown) and a place line (the folder it runs in ▾
// and a short hint), and the ordinary composer docked below. `NewChatHost` is mounted once in the
// app frame's chat area; it draws the page only while it is open, and registers Ctrl+N.

import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { projectOps, type ProjectNode } from '../api/projects.ts';
import { Composer } from '../composer/Composer.tsx';
import type { SendShortcut } from '../composer/keymap.ts';
import type { Flushers } from '../shell/quit.ts';
import { useShell } from '../shell/context.ts';
import { Checkbox, ContextMenu, Picker, toast, useBinding, type MenuItem, type PickerOption } from '../ui/index.ts';
import { IconCheck, IconCopy, IconMonitor } from '../ui/icons.tsx';
import { deviceOps } from '../devices/api.ts';
import { useDevices } from '../devices/hooks.ts';
import { composerFor, remoteChatState, type RemoteChatState } from '../devices/state.ts';
import { isFinished } from '../sidebar/model.ts';
import { syncOnOpen } from '../sidebar/sync.ts';
import { pickFolder } from './api.ts';
import { isPictureModelId } from '../state/localModel.ts';
import { getDefaultBoard } from './boards.ts';
import { draftOps, newChat } from './controller.ts';
import { folderMenu, folderName, pickerProjects, samePath } from './places.ts';
import { AddProjectDialog, DeviceProjectDialog, NewProjectDialog, PrimaryFolderDialog } from './ProjectDialogs.tsx';
import { openNewChat } from './index.ts';
import './newchat.css';

const NEW_PROJECT = '__new__';

/** Mounted once in the frame's chat area (App.tsx). */
export function NewChatHost({ flushers, sendShortcut }: { flushers: Flushers; sendShortcut: SendShortcut }) {
  const shell = useShell();
  const pops = useMemo(() => projectOps(shell.api), [shell.api]);

  // Connect the controller to the shell: selection, the chat store, the real ops.
  useEffect(
    () =>
      newChat.attach({
        api: shell.api,
        ops: shell.ops,
        selected: () => shell.selection.chatId,
        select: (id) => shell.select(id),
        onSelection: (f) => shell.subscribe(f),
        chatPlace: (id) => {
          const c = shell.store.view(id).chat;
          return c ? { cwd: c.cwd, projectId: c.projectId } : null;
        },
        storeChat: (c) => shell.store.chat(c),
        chatTitle: (id) => shell.store.view(id).chat?.title ?? null,
        storage: localStorage,
        now: () => Date.now(),
        uid: () => globalThis.crypto.randomUUID(),
      }),
    [shell],
  );

  // The project list and the default board, kept current.
  useEffect(() => {
    let live = true;
    const load = () => {
      void pops
        .list(false)
        .then((l) => live && newChat.setProjects(l))
        .catch(() => undefined);
      void getDefaultBoard(shell.api).then((b) => live && newChat.setBoards(b));
      void pops
        .connection()
        .then((c) => live && newChat.setBoardConnected(c.hasToken))
        .catch(() => live && newChat.setBoardConnected(false));
    };
    load();
    const offs = [shell.bus.on('project', load), shell.bus.on('board_sync', load)];
    return () => {
      live = false;
      offs.forEach((o) => o());
    };
  }, [pops, shell.api, shell.bus]);

  // New creates on the device whose chats the sidebar shows; another device brings its own projects.
  const { snap: devices } = useDevices(shell.api, shell.bus);
  const deviceUid = devices.remote?.uid ?? null;
  const deviceName = devices.remote?.name ?? '';
  useEffect(() => {
    newChat.setDevice(deviceUid ? { uid: deviceUid, name: deviceName } : null);
  }, [deviceUid, deviceName]);
  useEffect(() => {
    if (!deviceUid) return;
    let live = true;
    const load = () => {
      void deviceOps(shell.api)
        .projects(deviceUid)
        .then((l) => live && newChat.setDeviceProjects(l))
        .catch(() => undefined);
    };
    load();
    const offs = [
      shell.bus.on('devices_chats_changed', (e) => {
        if ((e as { deviceUid?: unknown }).deviceUid === deviceUid) load();
      }),
      shell.bus.on('devices_changed', load),
    ];
    return () => {
      live = false;
      offs.forEach((o) => o());
    };
  }, [deviceUid, shell.api, shell.bus]);

  useBinding({ id: 'chat.new', title: 'New chat', defaultKeys: 'Ctrl+N', run: () => openNewChat() });
  useBinding({ id: 'project.add', title: 'New project', defaultKeys: 'Ctrl+O', run: () => newChat.newProject() });

  useSyncExternalStore(newChat.subscribe, newChat.getVersion);
  const d = newChat.dialog;
  const primaryOf = d?.kind === 'primary-folder' ? newChat.projects.find((p) => p.id === d.projectId) : undefined;
  return (
    <>
      {newChat.open && newChat.draft && <NewChatPage flushers={flushers} sendShortcut={sendShortcut} />}
      {d?.kind === 'new-project' && <NewProjectDialog />}
      {d?.kind === 'add-project' && <AddProjectDialog />}
      {d?.kind === 'device-project' && <DeviceProjectDialog />}
      {primaryOf && <PrimaryFolderDialog key={primaryOf.id} project={primaryOf} />}
    </>
  );
}

function NewChatPage({ flushers, sendShortcut }: { flushers: Flushers; sendShortcut: SendShortcut }) {
  const shell = useShell();
  const ops = useMemo(() => draftOps(shell.ops, newChat), [shell.ops]);
  const pops = useMemo(() => projectOps(shell.api), [shell.api]);
  // Opening the picker syncs the boards quietly (at most every 30 seconds); the list updates when it reports in.
  const syncBoards = useMemo(() => syncOnOpen(() => void pops.sync().catch(() => undefined)), [pops]);
  const draft = newChat.draft!;
  const chat = newChat.record()!;
  const projects = newChat.projects;
  const project = projects.find((p) => p.id === draft.projectId);
  const { folder, source } = newChat.place();
  // The board the chat will be shown on: the one picked, else the board over the folder shown
  // below, else the default board. The trigger names it instead of asking the user to choose.
  const boardId = newChat.board();
  const owner = projects.find((p) => p.id === boardId);
  const isDefault = !draft.projectId && !!boardId && boardId === newChat.boards.boardId;
  const shownName = owner ? (isDefault ? `${owner.name} (default)` : owner.name) : null;
  const hidden = newChat.boards.hiddenBoardIds;
  // A device says its projects only when this PC connects to it; ask again as the page opens.
  const aimedAt = newChat.device?.uid ?? null;
  useEffect(() => {
    if (!aimedAt) return;
    let live = true;
    void deviceOps(shell.api)
      .refreshProjects(aimedAt)
      .then((l) => live && newChat.setDeviceProjects(l))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [aimedAt, shell.api]);
  const folderBtn = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const [showCompleted, setShowCompleted] = useState(false);

  // "Ask each time": a new draft with no project opens the picker, search field focused, once.
  const device = newChat.device;
  const { snap: devices } = useDevices(shell.api, shell.bus);
  const hostState = device ? remoteChatState(devices.list?.devices.find((d) => d.uid === device.uid) ?? null, Date.now()) : null;
  const askFirst = newChat.boards.ask && !boardId && !device;
  const asked = useRef<string | null>(null);
  useEffect(() => {
    if (!askFirst || asked.current === draft.id) return;
    asked.current = draft.id;
    document.querySelector<HTMLButtonElement>('[data-testid="newchat-project"]')?.click();
  }, [askFirst, draft.id]);

  useBinding({
    id: 'newchat.projectPicker',
    title: 'Choose the new chat’s project',
    defaultKeys: 'Ctrl+Alt+Shift+O',
    run: () => document.querySelector<HTMLButtonElement>('[data-testid="newchat-project"]')?.click(),
  });

  const options: PickerOption<string>[] = useMemo(
    () =>
      pickerProjects(projects, showCompleted, owner?.id ?? null, hidden).map((p) => ({
        value: p.id,
        title: p.name,
        text: `${p.name} ${p.board?.title ?? ''}`,
        subtitle: subtitleOf(p),
      })),
    [projects, showCompleted, owner?.id, hidden],
  );
  const hasCompleted = projects.some((p) => isFinished(p));
  // The row after the matches: always there; with nothing found it offers to create what was typed.
  const createRow = (query: string, matches: number): PickerOption<string> => {
    const typed = query.trim();
    const what = newChat.boardConnected ? 'project' : 'folder';
    return { value: NEW_PROJECT, title: matches === 0 && typed ? `Create ${what} “${typed}”` : newChat.boardConnected ? 'New project…' : 'Add folder…' };
  };
  const onPick = (v: string, query: string) => {
    if (v === NEW_PROJECT) newChat.newProject({ title: query });
    else newChat.move(v);
  };

  const browse = async () => {
    try {
      const path = await pickFolder(shell.api, { title: 'Choose a folder for the new chat', startIn: folder ?? undefined });
      if (path) newChat.setFolder(path);
    } catch (e) {
      toast.show({ kind: 'error', text: `Could not open the folder dialog: ${String((e as Error)?.message ?? e)}` });
    }
  };

  const menuItems = (): MenuItem[] => {
    const m = folderMenu(projects, project, newChat.recents());
    const items: MenuItem[] = m.open.map((o, i) => ({
      id: `open:${o.path}`,
      label: <FolderLabel name={o.name} path={o.path} />,
      checked: !!folder && samePath(o.path, folder),
      separator: i === 0 ? false : undefined,
      onSelect: () => newChat.setFolder(o.path),
    }));
    m.recent.forEach((r, i) =>
      items.push({
        id: `recent:${r}`,
        label: <FolderLabel name={folderName(r)} path={r} />,
        checked: !!folder && samePath(r, folder),
        separator: i === 0 && items.length > 0,
        onSelect: () => newChat.setFolder(r),
      }),
    );
    items.push({ id: 'browse', label: 'Choose another folder…', separator: items.length > 0, onSelect: () => void browse() });
    items.push({ id: 'copy', label: 'Copy path', disabled: !folder, onSelect: () => folder && void copyPath(folder) });
    return items;
  };

  const openMenu = () => {
    const r = folderBtn.current?.getBoundingClientRect();
    if (r) setMenu({ x: r.left, y: r.bottom + 4 });
  };

  return (
    <div className="nc-page" data-testid="newchat-page">
      <div className="nc-center">
        <div className="nc-column">
          <div className="nc-perch" aria-hidden="true" />
          <h1 className="nc-title">{isPictureModelId(chat.model) ? 'What shall we make?' : 'What are we building?'}</h1>
          {device && hostState ? (
            <div className="nc-card" data-testid="newchat-card">
              <div className="nc-device" data-testid="newchat-device" data-tone={hostState.tone}>
                <IconMonitor size={13} />
                <span>New chat on {device.name}</span>
              </div>
              <div className="nc-project">
                <Picker
                  value={newChat.remoteProjectId}
                  options={newChat.deviceProjects.map((p) => ({ value: p.id, title: p.name, text: p.name, ...(p.kind === 'folder' ? { subtitle: 'Folder' } : {}) }))}
                  onChange={(v, query) => (v === NEW_PROJECT ? newChat.newProject({ title: query }) : newChat.pickRemoteProject(v))}
                  extraOption={(query, matches) => {
                    const typed = query.trim();
                    return { value: NEW_PROJECT, title: matches === 0 && typed ? `Create project “${typed}”` : 'New project…' };
                  }}
                  label={`Project on ${device.name}`}
                  display={newChat.deviceProjects.find((p) => p.id === newChat.remoteProjectId)?.name}
                  heading={`Start the chat on ${device.name} in`}
                  searchable
                  placeholder="Choose a project"
                  testId="newchat-project"
                />
              </div>
              {hostState.text ? (
                <div className="nc-device-note" data-testid="newchat-device-note" data-tone={hostState.tone}>
                  {newChatBlocked(hostState)}
                </div>
              ) : (
                newChat.deviceProjects.length === 0 && (
                  <div className="nc-device-note" data-testid="newchat-device-note">
                    {device.name} has no projects to start a chat in yet. Add one there first.
                  </div>
                )
              )}
            </div>
          ) : (
          <div className="nc-card" data-testid="newchat-card">
            <div className="nc-project">
              <Picker
                value={owner ? owner.id : null}
                options={options}
                onChange={onPick}
                extraOption={createRow}
                footer={
                  hasCompleted && (
                    <div className="nc-completed" onKeyDown={(e) => e.stopPropagation()}>
                      <Checkbox label="Show completed" checked={showCompleted} onChange={setShowCompleted} data-testid="newchat-show-completed" />
                    </div>
                  )
                }
                label={shownName ? `Project: ${shownName}` : 'Choose a project'}
                display={shownName ?? undefined}
                heading="Start the chat in"
                searchable
                placeholder="Choose a project"
                onOpen={syncBoards}
                testId="newchat-project"
              />
            </div>
            <div className="nc-place">
              <button
                ref={folderBtn}
                type="button"
                className="nc-folder"
                data-testid="newchat-folder"
                aria-haspopup="menu"
                aria-expanded={!!menu}
                title={folder ?? 'Choose a folder for the chat to work in'}
                onClick={openMenu}
              >
                <span className="nc-folder-path">{folder ?? 'Choose a folder'}</span>
                <span className="nc-chevron" aria-hidden="true">
                  ▾
                </span>
              </button>
              {folder && <CopyPath path={folder} />}
              {hintFor(source, folder) && <span className="nc-hint">· {hintFor(source, folder)}</span>}
            </div>
          </div>
          )}
        </div>
      </div>
      <div className="composer-dock nc-dock" role="region" aria-label="Composer">
        <Composer
          chat={chat}
          thread={null}
          pending={[]}
          ops={ops}
          flushers={flushers}
          sendShortcut={sendShortcut}
          registerSetText={() => undefined}
          remote={device && hostState ? { ...composerFor(device.uid, hostState), blocked: newChatBlocked(hostState), holds: false } : null}
          newChatDraft
        />
      </div>
      {menu && <ContextMenu x={menu.x} y={menu.y} items={menuItems()} onClose={() => setMenu(null)} label="Folder" testId="newchat-folder-menu" />}
    </div>
  );
}

/** Why a new chat cannot start on a device right now; null when it can. */
function newChatBlocked(st: RemoteChatState): string | null {
  if (st.live) return null;
  if (st.state === 'offline') return `${st.deviceName} is offline. Pick another device or try later.`;
  if (st.state === 'readonly') return `${st.deviceName} doesn’t let other devices run its chats.`;
  return st.text;
}

async function copyPath(path: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(path);
    return true;
  } catch {
    toast.show({ kind: 'error', text: 'Could not copy the path.' });
    return false;
  }
}

/** The place line's copy button: a check shows for 1.3 s. */
function CopyPath({ path }: { path: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1300);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <button
      type="button"
      className="nc-copy"
      data-testid="newchat-copy-path"
      data-copied={copied || undefined}
      aria-label={copied ? 'Copied project path' : 'Copy project path'}
      title="Copy path"
      onClick={() => void copyPath(path).then((ok) => ok && setCopied(true))}
    >
      {copied ? <IconCheck size={11} /> : <IconCopy size={11} />}
    </button>
  );
}

function FolderLabel({ name, path }: { name: string; path: string }) {
  return (
    <span className="nc-menu-folder">
      <span className="nc-menu-name">{name}</span>
      <span className="nc-menu-path">{path}</span>
    </span>
  );
}

function subtitleOf(p: ProjectNode): string {
  if (p.kind !== 'board') return p.path ?? 'Local group';
  const folder = newChat.projects.find((f) => f.id === p.primaryFolderProjectId)?.path;
  return [isFinished(p) ? 'Finished' : null, folder ?? 'No folder yet'].filter(Boolean).join(' · ');
}

/** The place line's short hint: only when the folder needs explaining. */
function hintFor(source: ReturnType<typeof newChat.place>['source'], folder: string | null): string | null {
  if (!folder) return 'no folder yet';
  if (source === 'open-chat') return 'the open chat’s folder';
  if (source === 'primary') return 'primary folder';
  return null;
}
