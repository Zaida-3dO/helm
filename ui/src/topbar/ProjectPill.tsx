// The chat's project pill in the top bar, drawn after the title. It names the board the chat is
// shown under; the popover also carries the chat's folder moves: picking a board re-shelves the
// chat (chat_organize), which also moves it to that project's folder; a project with no folder
// yet is asked for one. "New project…" opens the New project form. Only for a chat on no project,
// "Change folder…" points it at another folder (the native folder dialog, then chat_set_folder).
//
// For a chat that runs on another PC the same pill offers the boards that PC has too, by their ids
// here; its folder is on that PC, so there is no folder to pick.

import { useEffect, useMemo, useState } from 'react';
import { projectOps, type ProjectNode, type SidebarRow } from '../api/projects.ts';
import type { ChatRecord } from '../api/types.ts';
import { deviceOps, type RemoteChatRecord, type RemoteProject } from '../devices/api.ts';
import { remoteProject } from '../devices/model.ts';
import { useShell } from '../shell/context.ts';
import { Picker, projectColour, toast, type PickerOption } from '../ui/index.ts';
import { getDefaultBoard } from '../newchat/boards.ts';
import { pickerProjects } from '../newchat/places.ts';
import { openNewProject, openPrimaryFolder } from '../newchat/index.ts';
import { syncOnOpen } from '../sidebar/sync.ts';
import { baseName } from '../sidebar/ProjectTags.tsx';

/** The popover's action row after the board list, which no search filters out. */
const NEW_PROJECT = '__new-project__';

/** What the pill needs to know of the chat, wherever it runs. */
type Place = Pick<SidebarRow, 'chatId' | 'groupProjectId' | 'folderPath'>;

export function ProjectPill({ chat, pc }: { chat: ChatRecord | null; pc: string | null }) {
  const shell = useShell();
  const pops = useMemo(() => projectOps(shell.api), [shell.api]);
  // Opening the picker syncs the boards quietly (at most every 30 seconds); the list updates when it reports in.
  const syncBoards = useMemo(() => syncOnOpen(() => void pops.sync().catch(() => undefined)), [pops]);
  const [row, setRow] = useState<Place | null>(null);
  const [projects, setProjects] = useState<ProjectNode[]>([]);
  const [hidden, setHidden] = useState<string[]>([]);
  const chatId = chat?.id ?? null;
  // A chat of another PC as its own record places it: that PC's ids, turned into this PC's below.
  const its = pc && chat ? ((chat as RemoteChatRecord).boardId ?? chat.projectId) : null;
  const cwd = chat?.cwd ?? '';

  useEffect(() => {
    let live = true;
    const load = () => {
      if (!chatId) {
        setRow(null);
        return;
      }
      Promise.all([pc ? deviceOps(shell.api).projects(pc) : pops.rows([chatId]), pops.list(false, true), getDefaultBoard(shell.api)])
        .then(([found, list, boards]) => {
          if (!live) return;
          if (pc) {
            const there = found as RemoteProject[];
            const shown = new Set(there.map((p) => p.shownId ?? p.id));
            const own = there.find((p) => p.id === its);
            const group = own?.shownId ?? its ?? '';
            setRow({ chatId, groupProjectId: group, folderPath: cwd });
            const both = list.filter((p) => shown.has(p.id));
            // Its board, when only that PC has it.
            setProjects(own && !both.some((p) => p.id === group) ? [...both, remoteProject({ ...own, id: group }, 0)] : both);
          } else {
            setRow((found as SidebarRow[])[0] ?? null);
            setProjects(list);
          }
          setHidden(boards.hiddenBoardIds);
        })
        .catch(() => undefined);
    };
    load();
    const offs = [
      shell.bus.on('sidebar', (e) => {
        if (chatId && ((e.chatIds as string[]) ?? []).includes(chatId)) load();
      }),
      shell.bus.on('project', load),
      shell.bus.on('board_sync', load),
    ];
    return () => {
      live = false;
      offs.forEach((o) => o());
    };
  }, [chatId, pc, its, cwd, pops, shell.api, shell.bus]);

  if (!chatId || !row) return null;
  const group = projects.find((p) => p.id === row.groupProjectId);
  // A chat not on a board yet (still under its folder) shows that folder's name until it is moved.
  const shown = group ? group.name : baseName(row.folderPath);
  const options: PickerOption<string>[] = pickerProjects(projects, false, row.groupProjectId, hidden).map((p) => ({
    value: p.id,
    title: p.name,
    text: p.name,
    subtitle: p.kind === 'board' ? 'Agent Standup' : 'A folder, not a board',
  }));
  const err = (e: unknown) => toast.show({ kind: 'error', text: String((e as Error)?.message ?? e) });
  const choose = (id: string, query: string) => {
    if (id === NEW_PROJECT) {
      // The New project form, with whatever was typed in the search as its name.
      openNewProject(query.trim() ? { title: query.trim() } : {});
      return;
    }
    if (id === row.groupProjectId) return;
    pops
      .organize({ chatId: row.chatId, groupProjectId: id, parentChatId: null })
      .then((rows) => setRow(pc ? { ...row, groupProjectId: id } : (rows.find((r) => r.chatId === row.chatId) ?? row)))
      .catch((e: unknown) => {
        if (!pc && (e as { code?: string })?.code === 'needs_folder') openPrimaryFolder(id);
        err(e);
      });
  };
  // Move the chat's folder: the native dialog picks it, then the host repoints the chat at it.
  // A working chat is refused by the host ("stop it first"), which the toast repeats.
  const changeFolder = async () => {
    const picked = await shell.ops.pickFolder().catch((e: unknown) => {
      err(e);
      return null;
    });
    if (!picked?.path) return;
    try {
      await shell.api('chat_set_folder', { chatId: row.chatId, cwd: picked.path });
    } catch (e) {
      err(e);
    }
  };
  return (
    <Picker
      className="project-pill"
      value={row.groupProjectId}
      options={options}
      onChange={choose}
      label={`Project: ${shown}`}
      title={`${shown} · ${row.folderPath}`}
      display={
        <>
          <span className="project-pill-dot" style={group?.colour ? { background: projectColour(group.colour) } : undefined} aria-hidden="true" />
          <span className="project-pill-name">{shown}</span>
        </>
      }
      heading="Show this chat under"
      searchable
      onOpen={syncBoards}
      testId="project-pill"
      extraOption={pc ? undefined : (query) => ({
        value: NEW_PROJECT,
        title: query ? `New project “${query.trim()}”…` : 'New project…',
        text: 'new project',
      })}
      footer={pc || group?.kind === 'board' ? undefined : (
        <div className="project-pill-footer">
          <button type="button" data-testid="project-pill-folder" onClick={() => void changeFolder()}>
            Change folder… ({baseName(row.folderPath)})
          </button>
        </div>
      )}
    />
  );
}
