// Settings → Projects: the Agent Standup connection, the default board, the boards (where chats
// are shown) and the folders (where chats run), each with archive and restore, close, and a Closed
// section to reopen from. The token field is
// write-only: the pane only ever learns "set" or "not set".

import { useEffect, useMemo, useState } from 'react';
import { projectOps, type BoardConnection, type BoardSyncState, type ProjectNode } from '../../api/projects.ts';
import { useShell } from '../../shell/context.ts';
import { Button, ConfirmDialog, Picker, type ConfirmSpec, type PickerOption } from '../../ui/index.ts';
import { closeProjectConfirm } from '../../sidebar/Sidebar.tsx';
import { syncOnOpen } from '../../sidebar/sync.ts';
import { ASK_EACH_TIME, getDefaultBoard, NO_DEFAULT_BOARD, setDefaultBoard, type DefaultBoardState } from '../../newchat/boards.ts';
import { openAddFolder, openNewProject, openPrimaryFolder } from '../../newchat/index.ts';
import { needsFolder, pickerProjects, primaryFolder, sharedFolders } from '../../newchat/places.ts';
import { StartupSection } from './StartupSection.tsx';

function errorText(e: unknown): string {
  return String((e as Error)?.message ?? e);
}

/** The default board picker's "let the host choose" value. */
const AUTOMATIC = '__auto__';
/** Its "ask on the new-chat page" value. */
const ASK = '__ask__';

export function ProjectsPane() {
  const shell = useShell();
  const ops = useMemo(() => projectOps(shell.api), [shell.api]);
  const [projects, setProjects] = useState<ProjectNode[]>([]);
  const [conn, setConn] = useState<BoardConnection | null>(null);
  const [url, setUrl] = useState('');
  const [token, setToken] = useState('');
  const [sync, setSync] = useState<BoardSyncState | null>(null);
  const [boards, setBoards] = useState<DefaultBoardState>(NO_DEFAULT_BOARD);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<ConfirmSpec | null>(null);
  const syncBoards = useMemo(() => syncOnOpen(() => void ops.sync().catch(() => undefined)), [ops]);

  const reload = () => {
    ops
      .list(true, true)
      .then(setProjects)
      .catch((e: unknown) => setError(errorText(e)));
    void getDefaultBoard(shell.api).then(setBoards);
  };

  useEffect(() => {
    let live = true;
    const load = () => {
      ops
        .list(true, true)
        .then((p) => live && setProjects(p))
        .catch((e: unknown) => setError(errorText(e)));
      void getDefaultBoard(shell.api).then((b) => live && setBoards(b));
    };
    load();
    ops
      .connection()
      .then((c) => {
        if (!live) return;
        setConn(c);
        setUrl(c.url);
      })
      .catch((e: unknown) => setError(errorText(e)));
    const offs = [
      shell.bus.on('board_sync', (e) => {
        setSync(e.state as BoardSyncState);
        load();
      }),
      // A board made or given a folder from this pane's dialogs, or anywhere else.
      shell.bus.on('project', load),
    ];
    return () => {
      live = false;
      offs.forEach((o) => o());
    };
  }, [ops, shell.api, shell.bus]);

  const save = async (clearToken = false) => {
    setBusy(true);
    setError(null);
    try {
      const c = await ops.saveConnection(url, clearToken ? '' : token || undefined);
      setConn(c);
      setUrl(c.url);
      setToken('');
    } catch (e) {
      setError(errorText(e));
    }
    setBusy(false);
  };

  const test = async () => {
    setBusy(true);
    setError(null);
    try {
      setSync(await ops.sync());
      reload();
    } catch (e) {
      setError(errorText(e));
    }
    setBusy(false);
  };

  const toggleArchive = async (p: ProjectNode) => {
    try {
      await (p.archived ? ops.restore(p.id) : ops.archive(p.id));
      reload();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const setClosed = async (p: ProjectNode, closed: boolean) => {
    setError(null);
    try {
      await (closed ? ops.close(p.id) : ops.reopen(p.id));
      reload();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const chooseDefault = async (v: string) => {
    setError(null);
    try {
      setBoards(await setDefaultBoard(shell.api, v === AUTOMATIC ? null : v === ASK ? ASK_EACH_TIME : v));
    } catch (e) {
      setError(errorText(e));
    }
  };

  const closedList = projects.filter((p) => p.closed);
  const boardList = projects.filter((p) => p.kind === 'board' && !p.closed);
  const folderList = projects.filter((p) => p.kind !== 'board' && !p.closed);
  const shared = sharedFolders(projects);
  const fallbackName = boards.chosen ? null : boards.name;
  const defaultOptions: PickerOption<string>[] = [
    { value: AUTOMATIC, title: 'Automatic', subtitle: fallbackName ? `Now ${fallbackName}` : 'No board found yet' },
    { value: ASK, title: 'Ask each time', subtitle: 'The new-chat page opens its project picker with nothing chosen' },
    ...pickerProjects(projects, true, boards.chosen, boards.hiddenBoardIds).map((p) => ({ value: p.id, title: p.name, text: p.name })),
  ];
  const defaultShown = boards.ask
    ? 'Ask each time'
    : boards.chosen
      ? (projects.find((p) => p.id === boards.chosen)?.name ?? boards.name ?? 'A board')
      : `Automatic${fallbackName ? ` (${fallbackName})` : ''}`;

  const shownError = sync?.error ?? error;
  return (
    <div className="sp-pane">
      <section className="sp-section" aria-labelledby="sp-board">
        <h3 id="sp-board">Agent Standup</h3>
        <p className="sp-help">
          Projects on the task board are read from Agent Standup and are where chats are shown. Renames, icons, colours and
          nesting stay in Helm; New project makes a project on the board.
        </p>
        <label className="sp-row">
          <span>Address</span>
          <input
            data-testid="board-url"
            type="url"
            value={url}
            placeholder="https://standup.example.com"
            spellCheck={false}
            onChange={(e) => setUrl(e.target.value)}
          />
          <span />
        </label>
        <label className="sp-row">
          <span>Token</span>
          <input
            data-testid="board-token"
            type="password"
            autoComplete="off"
            value={token}
            placeholder={conn?.hasToken ? 'Set; enter a new one to replace it' : 'Not set'}
            onChange={(e) => setToken(e.target.value)}
          />
          <span className="sp-state" data-testid="board-token-state">
            {conn?.hasToken ? 'set' : 'not set'}
          </span>
        </label>
        <div className="sp-actions">
          <button type="button" disabled={busy} onClick={() => void save()}>
            Save
          </button>
          <button type="button" disabled={busy || !conn?.hasToken} onClick={() => void save(true)}>
            Remove token
          </button>
          <button
            type="button"
            data-testid="board-test"
            title="Check the address and token, and fetch the board's projects now"
            disabled={busy}
            onClick={() => void test()}
          >
            Test connection
          </button>
        </div>
        <p className="sp-help" data-testid="board-last-sync">
          {sync?.lastSyncAt
            ? `Last sync ${new Date(sync.lastSyncAt).toLocaleString()}, ${sync.projectCount} projects`
            : 'Not synced yet'}
        </p>
        {shownError && <p className="sp-error">{shownError}</p>}
      </section>
      <section className="sp-section" aria-labelledby="sp-default">
        <h3 id="sp-default">Default board</h3>
        <p className="sp-help">
          Where a chat with no project of its own goes: a quick question, a message from your phone, a scheduled run.
          “Ask each time” leaves the new-chat page's project picker empty so you choose; those other chats still go to the
          board Automatic would pick.
        </p>
        <Picker
          value={boards.ask ? ASK : (boards.chosen ?? AUTOMATIC)}
          options={defaultOptions}
          onChange={(v) => void chooseDefault(v)}
          label={`Default board: ${defaultShown}`}
          display={defaultShown}
          heading="Default board"
          onOpen={syncBoards}
          searchable
          settings
          testId="default-board"
        />
      </section>
      <section className="sp-section" aria-labelledby="sp-projects">
        <h3 id="sp-projects">Boards</h3>
        <p className="sp-help">Where chats are shown. Each board has one folder on this PC, and its chats work in it.</p>
        <div className="sp-actions">
          <Button onClick={() => openNewProject({ noChat: true })} data-testid="settings-new-project">
            New project…
          </Button>
        </div>
        <ul className="sp-list" data-testid="settings-boards">
          {boardList.map((p) => (
            <li key={p.id} className="sp-project" data-project-id={p.id}>
              <span className="sp-name">
                {p.name}
                <span className="sp-meta">
                  {` · ${primaryFolder(p, projects)?.folder ?? 'no folder yet'}`}
                  {p.board?.stale ? ' · not on the board' : ''}
                  {p.archived ? ' · archived' : ''}
                </span>
              </span>
              <span className="sp-actions">
                {!p.archived && !p.board?.stale && (
                  <button type="button" data-testid={needsFolder(p, projects) ? 'settings-set-folder' : undefined} onClick={() => openPrimaryFolder(p.id)}>
                    {needsFolder(p, projects) ? 'Set folder' : 'Change folder'}
                  </button>
                )}
                <button type="button" onClick={() => void toggleArchive(p)}>
                  {p.archived ? 'Restore' : 'Archive'}
                </button>
                <button type="button" onClick={() => setConfirm(closeProjectConfirm(p, () => setClosed(p, true)))}>
                  Close
                </button>
              </span>
            </li>
          ))}
        </ul>
        {shared.length > 0 && (
          <div className="sp-warning" role="note" data-testid="shared-folder-warning">
            {shared.map((g) => (
              <p key={g.folder} className="sp-help">
                {`${g.boards.map((b) => b.name).join(' and ')} start their chats in the same folder (${g.folder}). That works, but a chat started from the folder cannot tell which board it belongs to, so it goes to the default board. Give each board its own folder to avoid that.`}
              </p>
            ))}
          </div>
        )}
      </section>
      {/* With task boards a folder is only ever a project's own, set on the board above. */}
      {boardList.length === 0 && (
        <section className="sp-section" aria-labelledby="sp-folders">
          <h3 id="sp-folders">Folders</h3>
          <p className="sp-help">Where chats run. A folder is not shown in the sidebar; pick a board to show a chat under.</p>
          <div className="sp-actions">
            <Button onClick={() => openAddFolder()} data-testid="settings-add-folder">
              Add folder…
            </Button>
          </div>
          <ul className="sp-list" data-testid="settings-folders">
            {folderList.map((p) => (
              <li key={p.id} className="sp-project" data-project-id={p.id}>
                <span className="sp-name">
                  {p.name}
                  <span className="sp-meta">
                    {p.path ? ` · ${p.path}` : ' · local group'}
                    {p.archived ? ' · archived' : ''}
                  </span>
                </span>
                <span className="sp-actions">
                  <button type="button" onClick={() => void toggleArchive(p)}>
                    {p.archived ? 'Restore' : 'Archive'}
                  </button>
                  <button type="button" onClick={() => setConfirm(closeProjectConfirm(p, () => setClosed(p, true)))}>
                    Close
                  </button>
                </span>
              </li>
            ))}
          </ul>
        </section>
      )}
      <StartupSection projects={projects} onSaved={reload} />
      {closedList.length > 0 && (
        <section className="sp-section" aria-labelledby="sp-closed">
          <h3 id="sp-closed">Closed</h3>
          <p className="sp-help">
            Hidden from the sidebar and every picker, and nothing new can be added to them. Chats already inside keep working.
          </p>
          <ul className="sp-list" data-testid="settings-closed">
            {closedList.map((p) => (
              <li key={p.id} className="sp-project" data-project-id={p.id}>
                <span className="sp-name">
                  {p.name}
                  <span className="sp-meta">{p.kind === 'board' ? ' · board' : p.path ? ` · ${p.path}` : ' · local group'}</span>
                </span>
                <button type="button" data-testid="settings-reopen" onClick={() => void setClosed(p, false)}>
                  Reopen
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
      {confirm && <ConfirmDialog spec={confirm} onClose={() => setConfirm(null)} />}
    </div>
  );
}
