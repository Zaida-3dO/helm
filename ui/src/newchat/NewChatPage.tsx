// The new-chat page: the wheel, the heading, one row (the project the chat is shown under, and the
// PC it runs on when there is more than one) and the ordinary composer, together in the middle.
// The folder is the project's tooltip and, under "Change folder", part of its menu. `NewChatHost`
// is mounted once in the app frame's chat area; it draws the page only while it is open, and
// registers Ctrl+N.

import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import { projectOps, type ProjectNode } from '../api/projects.ts';
import { Composer } from '../composer/Composer.tsx';
import type { SendShortcut } from '../composer/keymap.ts';
import type { Flushers } from '../shell/quit.ts';
import { useSelection, useShell } from '../shell/context.ts';
import { EmptyMain } from '../shell/EmptyMain.tsx';
import { Checkbox, ContextMenu, Picker, projectColour, toast, useBinding, type MenuItem, type PickerOption } from '../ui/index.ts';
import { WheelMark } from '../ui/status/index.ts';
import { deviceOps } from '../devices/api.ts';
import { useDevices } from '../devices/hooks.ts';
import { newChatDevice } from '../devices/model.ts';
import { PcPicker } from '../devices/PcPicker.tsx';
import { composerFor, deviceState, remoteChatState, type RemoteChatState } from '../devices/state.ts';
import { useProfiles } from '../profiles/index.ts';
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
        .catch(() => live && newChat.projectsSettled());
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

  // The PC this profile's new chats start on. While that PC is off, or takes no chats, they start here.
  const { snap: devices } = useDevices(shell.api, shell.bus);
  const { snap: prof } = useProfiles(shell.api, shell.bus);
  const usual = newChatDevice(devices.list, devices.newChatPcs, prof.view?.activeId ?? prof.view?.homeId ?? null);
  const usualUid = usual && deviceState(usual) === 'live' ? usual.uid : null;
  useEffect(() => {
    newChat.setDefaultDevice(usual && usualUid ? { uid: usual.uid, name: usual.name } : null);
  }, [usualUid, usual?.name]);
  useEffect(() => {
    newChat.setDevices(devices.list);
  }, [devices.list]);
  useSyncExternalStore(newChat.subscribe, newChat.getVersion);
  // Another PC brings its own projects: what this PC last heard of them, kept current.
  const deviceUid = newChat.device?.uid ?? null;
  useEffect(() => {
    if (!deviceUid) return;
    let live = true;
    const load = () => {
      void deviceOps(shell.api)
        .projects(deviceUid)
        .then((l) => live && newChat.device?.uid === deviceUid && newChat.setDeviceProjects(l))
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

  // Home is the new-chat page: with no chat open and a project to start in, the page is home. An
  // untouched draft leaves nothing behind, so opening it as home costs nothing until the first send.
  const selection = useSelection();
  useEffect(() => {
    if (newChat.open || selection.chatId || newChat.projects.length === 0) return;
    newChat.show();
  }, [newChat.open, selection.chatId, newChat.projects.length]);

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
  const { folder } = newChat.place();
  // The board the chat will be shown on: the one picked, else the board over the folder shown
  // below, else the default board. The trigger names it instead of asking the user to choose.
  const boardId = newChat.board();
  const owner = projects.find((p) => p.id === boardId);
  const isDefault = !draft.projectId && !!boardId && boardId === newChat.boards.boardId;
  const shownName = owner ? (isDefault ? `${owner.name} (default)` : owner.name) : null;
  const hidden = newChat.boards.hiddenBoardIds;
  // Another PC says its projects only when this one connects to it; ask again as the page opens.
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
    else newChat.pickProject(v);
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
    return items;
  };

  // On another PC a chat runs in its project's folder, so what is changed is that board's folder.
  const remoteProject = newChat.deviceProjects.find((p) => p.id === newChat.remoteProjectId);
  const remoteFolder = newChat.remoteFolder();
  const setRemoteFolder = async (uid: string, projectId: string, folderProjectId: string) => {
    const ops = deviceOps(shell.api);
    try {
      await ops.setProject({ deviceUid: uid, projectId, folderProjectId });
      const l = await ops.projects(uid);
      if (newChat.device?.uid === uid) newChat.setDeviceProjects(l);
    } catch (e) {
      toast.show({ kind: 'error', text: String((e as Error)?.message ?? e) });
    }
  };
  const remoteMenuItems = (): MenuItem[] => {
    const folders = newChat.deviceProjects.filter((p) => p.kind === 'folder' && !!p.path);
    if (!device || !remoteProject || folders.length === 0) return [{ id: 'none', label: `${device?.name ?? 'That PC'} has no folders to choose from`, disabled: true }];
    return folders.map((f) => ({
      id: `folder:${f.id}`,
      label: <FolderLabel name={f.name} path={f.path!} />,
      checked: f.id === remoteProject.folderId,
      onSelect: () => void setRemoteFolder(device.uid, remoteProject.id, f.id),
    }));
  };

  const needsRemoteFolder = !!device && remoteProject?.kind === 'board' && !remoteFolder;
  const openFolderMenu = () => {
    const r = document.querySelector('[data-testid="newchat-project"]')?.getBoundingClientRect();
    if (r) setMenu({ x: r.left, y: r.bottom + 4 });
  };
  const changeFolder = (
    <button type="button" className="nc-change-folder" data-testid="newchat-folder" title={(device ? remoteFolder : folder) ?? undefined} onClick={openFolderMenu}>
      Change folder…
    </button>
  );
  const thisPc = devices.list?.self ?? '';
  const pickPc = (uid: string) => {
    const d = uid === thisPc ? undefined : devices.list?.devices.find((x) => x.uid === uid);
    newChat.pickDevice(d ? { uid: d.uid, name: d.name } : null);
  };
  // What stands between the person and a first message, in words; nothing when all is well.
  const note = !device
    ? newChat.deviceNote()
    : hostState?.text
      ? newChatBlocked(hostState)
      : newChat.deviceProjects.length === 0
        ? `${device.name} has no projects yet. Make one from the project menu.`
        : null;

  return (
    <div className="nc-page" data-testid="newchat-page">
      <div className="nc-center">
        <div className="nc-column">
          <WheelMark size={44} />
          <h1 className="nc-title">{isPictureModelId(chat.model) ? 'What shall we make?' : 'What are we building?'}</h1>
          <div className="nc-row-pills" data-testid="newchat-row">
            {device ? (
              <Picker
                className="nc-pill"
                value={newChat.remoteProjectId}
                options={newChat.deviceProjects.map((p) => ({ value: p.id, title: p.name, text: p.name, ...(p.kind === 'folder' ? { subtitle: 'Folder' } : {}) }))}
                onChange={(v, query) => (v === NEW_PROJECT ? newChat.newProject({ title: query }) : newChat.pickRemoteProject(v))}
                extraOption={(query, matches) => {
                  const typed = query.trim();
                  return { value: NEW_PROJECT, title: matches === 0 && typed ? `Create project “${typed}”` : 'New project…' };
                }}
                footer={remoteProject?.kind === 'board' && <PickerFooter>{changeFolder}</PickerFooter>}
                label={remoteProject ? `Project: ${remoteProject.name}` : 'Choose a project'}
                title={remoteFolder ?? undefined}
                display={remoteProject && <ProjectName colour={remoteProject.colour} name={remoteProject.name} />}
                heading="Start the chat in"
                searchable
                placeholder="Choose a project"
                testId="newchat-project"
              />
            ) : (
              <Picker
                className="nc-pill"
                value={owner ? owner.id : null}
                options={options}
                onChange={onPick}
                extraOption={createRow}
                footer={
                  <PickerFooter>
                    {hasCompleted && <Checkbox label="Show completed" checked={showCompleted} onChange={setShowCompleted} data-testid="newchat-show-completed" />}
                    {owner?.kind !== 'board' && changeFolder}
                  </PickerFooter>
                }
                label={shownName ? `Project: ${shownName}` : 'Choose a project'}
                title={folder ?? 'No folder yet'}
                display={owner && shownName ? <ProjectName colour={owner.colour} name={shownName} /> : undefined}
                heading="Start the chat in"
                searchable
                placeholder="Choose a project"
                onOpen={syncBoards}
                testId="newchat-project"
              />
            )}
            <PcPicker className="nc-pill" list={devices.list} value={device?.uid ?? thisPc} onChange={pickPc} heading="Run the chat on" testId="newchat-pc" />
          </div>
          {note && (
            <div className="nc-note" data-testid="newchat-note" data-tone={hostState?.tone}>
              {note}
            </div>
          )}
          {!note && needsRemoteFolder && (
            <div className="nc-note" data-testid="newchat-note">
              {remoteProject!.name} has no folder on {device!.name} yet.{' '}
              <button type="button" className="nc-link" onClick={openFolderMenu}>
                Choose folder
              </button>
            </div>
          )}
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
        </div>
      </div>
      {menu && <ContextMenu x={menu.x} y={menu.y} items={device ? remoteMenuItems() : menuItems()} onClose={() => setMenu(null)} label="Folder" testId="newchat-folder-menu" />}
    </div>
  );
}

/** A project picker's extra controls; keys pressed on them are theirs, not the list's. */
function PickerFooter({ children }: { children: ReactNode }) {
  return (
    <div className="nc-footer" onKeyDown={(e) => e.stopPropagation()}>
      {children}
    </div>
  );
}

function ProjectName({ colour, name }: { colour: string | null | undefined; name: string }) {
  return (
    <>
      <span className="nc-dot" style={colour ? { background: projectColour(colour) } : undefined} aria-hidden="true" />
      <span className="nc-pill-name">{name}</span>
    </>
  );
}

/** Why a new chat cannot start on a device right now; null when it can. */
function newChatBlocked(st: RemoteChatState): string | null {
  if (st.live) return null;
  if (st.state === 'offline') return `${st.deviceName} is off. Pick another PC.`;
  if (st.state === 'readonly') return `${st.deviceName} doesn’t run chats for other PCs. Pick another PC.`;
  return st.text;
}

function FolderLabel({ name, path }: { name: string; path: string }) {
  return (
    <span className="nc-menu-folder">
      <span className="nc-menu-name">{name}</span>
      <span className="nc-menu-path">{path}</span>
    </span>
  );
}

/** What the chat area shows with no chat open: nothing while the project list is on its way (the
 *  new-chat page opens over it), and the open-a-project page only on a first launch with nothing
 *  yet. Once a project exists, home is the new-chat page. */
export function HomeGate() {
  useSyncExternalStore(newChat.subscribe, newChat.getVersion);
  if (!newChat.projectsLoaded || newChat.projects.length > 0) return null;
  return <EmptyMain />;
}

function subtitleOf(p: ProjectNode): string {
  if (p.kind !== 'board') return p.path ?? 'Local group';
  const folder = newChat.projects.find((f) => f.id === p.primaryFolderProjectId)?.path;
  return [isFinished(p) ? 'Finished' : null, folder ?? 'No folder yet'].filter(Boolean).join(' · ');
}
