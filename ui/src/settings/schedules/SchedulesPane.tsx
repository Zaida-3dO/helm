// The Schedules place: Reminders (everything that happens once — the notes that came due and the
// one-off schedules), then Recurring, each ordered by next run, then what is off, then the
// ready-made ones. The time is the biggest thing on a row and a switch turns one on or off; the
// rest of its actions sit in More. The editor opens one level down inside the place and always
// shows the next two run times. Every change goes to the host; the list follows its `schedules`
// event.
// The line on top says when they run and in which time zone; Settings → Schedules only says where
// they are.

import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import type { Run, Schedule, Template } from '../../schedules/api.ts';
import {
  clock,
  clockOf,
  dayWord,
  destinationText,
  endSummary,
  intervalText,
  needsApproval,
  runText,
  statusText,
  timingText,
  troubledRun,
} from '../../schedules/model.ts';
import { scheduleStoreFor, type ScheduleStore } from '../../schedules/store.ts';
import { approvalChat } from '../../schedules/approval.ts';
import { panelStore } from '../../panel/registry.ts';
import { useSelection, useShell } from '../../shell/context.ts';
import { Place } from '../../panel/Place.tsx';
import { Button, ConfirmDialog, EmptyState, GroupHead, Item, ItemList, LoadingItems, LoadFailed, Picker, Switch, Tile, toast, type MenuItem } from '../../ui/index.ts';
import { IconChat, IconCheck, IconCopy, IconEdit, IconHistory, IconPlus, IconRemind, IconRestart, IconSchedules, IconSend, IconTerminal, IconTrash, IconWarning } from '../../ui/icons.tsx';
import { projectOps } from '../../api/projects.ts';
import { ScheduleEditor, type EditorStart, type ProjectChoice, type SavePatch } from './ScheduleEditor.tsx';
import '../../schedules/schedules.css';
import './schedules-pane.css';

/** The machine's time zone, e.g. "Europe/London, UTC+01:00". */
function timeZoneText(): string {
  const name = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const off = -new Date().getTimezoneOffset();
  const sign = off < 0 ? '-' : '+';
  const hh = String(Math.floor(Math.abs(off) / 60)).padStart(2, '0');
  const mm = String(Math.abs(off) % 60).padStart(2, '0');
  return `${name}, UTC${sign}${hh}:${mm}`;
}

function errorText(e: unknown): string {
  return String((e as Error)?.message ?? e);
}

function requestId(): string {
  return globalThis.crypto.randomUUID();
}

/** Settings → Schedules: what schedules are, and the way to the list and its health. */
export function SchedulesSettings() {
  const shell = useShell();
  return (
    <div className="sched-pane" data-testid="schedules-settings">
      <p className="sched-intro">A schedule sends a message, runs a program or reminds you, at the times you choose. They are in the sidebar's Schedules view.</p>
      <div>
        <Button
          variant="secondary"
          onClick={() => {
            shell.closeDialog();
            panelStore.openPlace('schedules');
          }}
          data-testid="schedules-open-view"
        >
          <IconSchedules size={14} />
          Open schedules
        </Button>
        <Button
          variant="secondary"
          onClick={() => {
            shell.closeDialog();
            panelStore.openPlace('health');
          }}
          data-testid="schedules-open-health"
        >
          Open health
        </Button>
      </div>
    </div>
  );
}

/** The run each listed schedule is in trouble with (as the Health page judges it), so its row can
 *  say why. Read again with every new list: a run can end in failure without the schedule itself
 *  changing. */
function useTroubledRuns(store: ScheduleStore, list: Schedule[] | undefined): Map<string, Run | null> {
  const [runs, setRuns] = useState<Map<string, Run | null>>(new Map());
  useEffect(() => {
    const wanted = (list ?? []).filter((s) => s.state === 'active' || s.state === 'paused');
    if (wanted.length === 0) {
      setRuns(new Map());
      return;
    }
    let live = true;
    void Promise.all(
      wanted.map(async (s): Promise<readonly [string, Run | null]> => {
        try {
          const r = await store.runs(s.id);
          return [s.id, troubledRun(s.definition.timing, r.runs)];
        } catch {
          return [s.id, null];
        }
      }),
    ).then((pairs) => {
      if (live) setRuns(new Map(pairs));
    });
    return () => {
      live = false;
    };
  }, [store, list]);
  return runs;
}

/** The compact time a row's big figure shows when there is no next run: the clock a weekly or
 *  monthly timing names, else how often it runs. */
function timingFace(t: Schedule['definition']['timing']): string {
  switch (t.kind) {
    case 'weekly':
    case 'monthly':
      return clock(t.hour, t.minute);
    case 'interval':
      return intervalText(t.seconds);
    case 'once':
      return clockOf(t.at);
  }
}

export function SchedulesPane() {
  const shell = useShell();
  const selected = useSelection().chatId;
  const store = scheduleStoreFor(shell.api, shell.bus);
  useEffect(() => {
    store.start();
  }, [store]);
  const list = useSyncExternalStore(store.subscribe, () => store.list);
  const error = useSyncExternalStore(store.subscribe, () => store.error);
  const chats = useSyncExternalStore(shell.store.subscribe, () => shell.store.chatList());
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 15_000);
    return () => clearInterval(t);
  }, []);
  useEffect(() => setNow(Date.now()), [list]);
  const [editing, setEditing] = useState<EditorStart | null>(null);
  const reminders = useSyncExternalStore(store.subscribe, () => store.reminders);
  // Folder projects a new-chat schedule can start chats in, and the boards it can show them on,
  // read when the editor opens.
  const [projects, setProjects] = useState<ProjectChoice[]>([]);
  const [boards, setBoards] = useState<ProjectChoice[]>([]);
  const editorOpen = editing !== null;
  useEffect(() => {
    if (!editorOpen) return;
    projectOps(shell.api)
      .list()
      .then((all) => {
        const named = (ps: typeof all) => ps.map((p) => ({ id: p.id, name: p.name }));
        setProjects(named(all.filter((p) => p.kind === 'folder' && p.path && !p.archived)));
        setBoards(named(all.filter((p) => p.kind === 'board' && !p.archived)));
      })
      .catch(() => {
        setProjects([]);
        setBoards([]);
      });
  }, [editorOpen, shell.api]);
  const [showInactive, setShowInactive] = useState(false);
  const troubled = useTroubledRuns(store, list?.schedules);

  const all = list?.schedules ?? [];
  const live = all.filter((s) => s.state === 'active' || s.state === 'paused');
  const defaultChat = selected && chats.some((c) => c.id === selected) ? selected : (chats[0]?.id ?? null);

  const openChat = (chatId: string | null) => {
    if (chatId) shell.chooseChat(chatId);
  };
  const save = async (patch: SavePatch) => {
    const target = editing;
    if (!target) return;
    if (target.schedule) {
      const s = target.schedule;
      await store.update({
        scheduleId: s.id,
        revision: s.revision,
        title: patch.title,
        message: patch.message,
        description: patch.description,
        kind: patch.kind,
        destination: patch.destination,
        chatId: patch.chatId,
        projectId: patch.projectId,
        boardId: patch.boardId || null,
        models: patch.models,
        muted: patch.muted,
        script: patch.script,
        ...(patch.timingChanged ? { timing: patch.timing } : {}),
        ...patch.end,
      });
    } else {
      await store.create({
        requestId: requestId(),
        title: patch.title,
        message: patch.message,
        description: patch.description,
        timing: patch.timing,
        kind: patch.kind,
        destination: patch.destination,
        chatId: patch.chatId,
        ...(patch.projectId ? { projectId: patch.projectId } : {}),
        ...(patch.boardId ? { boardId: patch.boardId } : {}),
        ...(patch.models.length > 0 ? { models: patch.models } : {}),
        ...(patch.muted ? { muted: true } : {}),
        ...(patch.script !== null ? { script: patch.script } : {}),
        ...(target.template ? { template: target.template } : {}),
        ...(patch.end.endAt !== null ? { endAt: patch.end.endAt } : {}),
        ...(patch.end.maxRuns !== null ? { maxRuns: patch.end.maxRuns } : {}),
        ...(patch.end.endScript !== null ? { endScript: patch.end.endScript } : {}),
        ...(patch.end.endWords !== null ? { endWords: patch.end.endWords } : {}),
      });
    }
    setEditing(null);
  };

  // What happens once and what recurs, each by next run; then what is off.
  const groups = useMemo(() => {
    const active = all
      .filter((s) => s.state === 'active')
      .sort((a, b) => (a.nextRunAt ?? Number.MAX_SAFE_INTEGER) - (b.nextRunAt ?? Number.MAX_SAFE_INTEGER));
    const once = active.filter((s) => s.definition.timing.kind === 'once');
    const recurring = active.filter((s) => s.definition.timing.kind !== 'once');
    const off = all.filter((s) => s.state === 'paused');
    const ended = all.filter((s) => s.state === 'completed' || s.state === 'cancelled');
    return { once, recurring, off, ended };
  }, [all]);

  const row = (s: Schedule) => (
    <ScheduleRow
      key={s.id}
      schedule={s}
      store={store}
      now={now}
      badRun={troubled.get(s.id)}
      maker={chats.find((c) => c.id === s.definition.createdByChat)?.id ?? null}
      onOpenChat={openChat}
      onEdit={() =>
        setEditing({
          schedule: s,
          title: s.definition.title,
          message: s.definition.message,
          description: s.definition.description ?? '',
          chatId: s.definition.chatId,
          timing: s.definition.timing,
          kind: s.definition.kind,
          destination: s.definition.destination,
          projectId: s.definition.projectId ?? null,
        })
      }
    />
  );

  const group = (title: string, rows: Schedule[], kind?: 'soft' | 'plain') =>
    rows.length > 0 && (
      <>
        <GroupHead count={rows.length} kind={kind}>
          {title}
        </GroupHead>
        <ItemList label={title}>{rows.map(row)}</ItemList>
      </>
    );

  return (
    <Place
      id="schedules"
      icon={<IconSchedules size={15} />}
      testId="schedules-pane"
      count={live.length}
      inside={editing ? { title: editing.schedule ? 'Edit schedule' : 'New schedule', onBack: () => setEditing(null) } : undefined}
      actions={
        editing ? undefined : (
          <Button
            variant="primary"
            small
            onClick={() => setEditing({ title: '', message: '', description: '', chatId: defaultChat, timing: null })}
            data-testid="schedule-new"
          >
            <IconPlus size={14} />
            Schedule
          </Button>
        )
      }
    >
      <div className="sched-body">
        {editing ? (
          <ScheduleEditor start={editing} chats={chats} projects={projects} boards={boards} now={now} onSave={save} onClose={() => setEditing(null)} />
        ) : (
          <>
            <p className="sched-fine" data-testid="schedule-zone">
              Schedules run while Helm is open and this computer is awake. Missed runs are made once. Times are {timeZoneText()}.
            </p>
            {error && <LoadFailed what="Schedules" why={error} onRetry={() => void store.refresh()} />}
            {!error && !list && <LoadingItems rows={3} />}
            {!error && list && reminders.length + groups.once.length > 0 && (
              <>
                <GroupHead
                  count={reminders.length + groups.once.length}
                  end={
                    reminders.length > 0 ? (
                      <Button variant="text" onClick={() => void store.dismiss().catch((e) => toast.show({ kind: 'error', text: errorText(e) }))} data-testid="reminder-dismiss-all">
                        Dismiss all
                      </Button>
                    ) : undefined
                  }
                >
                  Reminders
                </GroupHead>
                <ItemList label="Reminders">
                  {reminders.map((r) => (
                    <Item
                      key={r.id}
                      testId="reminder-row"
                      data={{ 'data-reminder-id': r.id }}
                      lead={<Tile icon={<IconRemind size={15} />} tone="timer" />}
                      title={r.title}
                      titleText={r.title}
                      sub={r.message}
                      twoLines
                      meta={new Date(r.createdAt).toLocaleString()}
                      onOpen={r.chatId ? () => openChat(r.chatId) : undefined}
                      actions={[
                        ...(r.chatId
                          ? [{ id: 'open', icon: <IconChat size={15} />, label: `Open ${r.chatTitle || 'the chat'}`, onClick: () => openChat(r.chatId), testId: `reminder-${r.id}-open` }]
                          : []),
                        { id: 'dismiss', icon: <IconCheck size={15} />, label: 'Dismiss', onClick: () => void store.dismiss(r.id).catch((e) => toast.show({ kind: 'error', text: errorText(e) })), testId: `reminder-${r.id}-dismiss` },
                      ]}
                    />
                  ))}
                  {groups.once.map(row)}
                </ItemList>
              </>
            )}
            {!error && list && (
              <>
                {group('Recurring', groups.recurring)}
                {group('Off', groups.off)}
                {reminders.length + groups.once.length + groups.recurring.length + groups.off.length === 0 && (
                  <EmptyState icon={<IconSchedules size={22} />} tone="timer" title="Nothing scheduled" testId="schedule-empty">
                    Have a chat start by itself, or get a reminder.
                  </EmptyState>
                )}
                {(list.templates ?? []).length > 0 && (
                  <>
                    <GroupHead kind="plain">Ready-made</GroupHead>
                    <ItemList label="Ready-made">
                      {(list.templates ?? []).map((t) => (
                        <TemplateRow
                          key={t.id}
                          template={t}
                          chats={chats}
                          defaultChat={defaultChat}
                          store={store}
                          enabledFor={live.filter((s) => s.definition.template === t.id)}
                          onCustomise={(chatId) => setEditing({ title: t.title, message: t.message, description: t.summary, chatId, timing: t.timing, template: t.id })}
                        />
                      ))}
                    </ItemList>
                  </>
                )}
                {all.length > live.length && showInactive && group('Finished and cancelled', groups.ended, 'plain')}
                {all.length > live.length && (
                  <div className="sched-show">
                    <Switch checked={showInactive} onChange={setShowInactive} label="Show finished and cancelled" testId="schedule-show-inactive" />
                    <span className="sched-fine">Show finished and cancelled</span>
                  </div>
                )}
              </>
            )}
          </>
        )}
      </div>
    </Place>
  );
}

function TemplateRow({
  template,
  chats,
  defaultChat,
  store,
  enabledFor,
  onCustomise,
}: {
  template: Template;
  chats: { id: string; title: string }[];
  defaultChat: string | null;
  store: ScheduleStore;
  enabledFor: Schedule[];
  onCustomise: (chatId: string | null) => void;
}) {
  const [picked, setPicked] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const chatId = picked ?? defaultChat;
  const turnOn = async () => {
    if (!chatId) return;
    setBusy(true);
    try {
      // The template's summary is what it does: it becomes the new schedule's description.
      await store.create({ requestId: requestId(), title: template.title, message: template.message, description: template.summary, timing: template.timing, chatId, template: template.id });
    } catch (e) {
      toast.show({ kind: 'error', text: errorText(e) });
    } finally {
      setBusy(false);
    }
  };
  return (
    <Item
      testId={`template-${template.id}`}
      lead={<Tile icon={<IconSend size={15} />} tone="second" />}
      title={template.title}
      titleText={template.title}
      sub={template.summary}
      twoLines
      onOpen={() => onCustomise(chatId)}
    >
      <div className="sched-template-acts">
        <Picker<string>
                      label={`Chat for ${template.title}`}
          value={chatId}
          options={chats.map((c) => ({ value: c.id, title: c.title || 'Untitled chat', text: c.title }))}
          onChange={setPicked}
          searchable
          placeholder={chats.length === 0 ? 'No chats yet' : 'Pick a chat'}
          testId={`template-${template.id}-chat`}
        />
        <Button small variant="secondary" disabled={!chatId || busy} onClick={() => void turnOn()} data-testid={`template-${template.id}-on`}>
          Turn on
        </Button>
        <Button small variant="text" disabled={!chatId} onClick={() => onCustomise(chatId)} data-testid={`template-${template.id}-customise`}>
          Customise…
        </Button>
      </div>
      {enabledFor.length > 0 && (
        <p className="sched-fine" data-testid={`template-${template.id}-enabled`}>
          On for: {enabledFor.map((s) => s.chatTitle || 'a chat').join(', ')}
        </p>
      )}
    </Item>
  );
}

function ScheduleRow({
  schedule: s,
  store,
  now,
  badRun,
  maker,
  onOpenChat,
  onEdit,
}: {
  schedule: Schedule;
  store: ScheduleStore;
  now: number;
  badRun: Run | null | undefined;
  /** The chat that made it, while it is listed: where to look when no approval card is waiting. */
  maker: string | null;
  onOpenChat: (chatId: string) => void;
  onEdit: () => void;
}) {
  const shell = useShell();
  const [runs, setRuns] = useState<Run[] | null>(null);
  const [open, setOpen] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [busy, setBusy] = useState(false);
  const inactive = s.state === 'completed' || s.state === 'cancelled';
  // The host refuses every change to a cancelled one; a finished one can still be given a new time.
  const cancelled = s.state === 'cancelled';
  // A schedule that finished by itself can be switched back on (the same as Undo on its notice).
  const ended = s.state === 'completed' && !!s.endedReason;
  const ends = endSummary(s.definition, s.runCount);
  const failed = !!badRun;
  const trouble = badRun?.error && `Last run${badRun.status === 'failed' ? ' failed' : `: ${runText(badRun, s.definition).toLowerCase()}`}: ${badRun.error.split('\n')[0]}`;

  useEffect(() => {
    if (!open) return;
    let live = true;
    store.runs(s.id).then(
      (r) => live && setRuns(r.runs),
      (e) => live && toast.show({ kind: 'error', text: errorText(e) }),
    );
    // Re-read with every new list: a run was claimed, or one ended.
    return () => {
      live = false;
    };
  }, [open, store, s]);

  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await f();
    } catch (e) {
      toast.show({ kind: 'error', text: errorText(e) });
    } finally {
      setBusy(false);
      setConfirmDelete(false);
    }
  };

  const Glyph = failed ? IconWarning : s.definition.kind === 'reminder' ? IconRemind : s.definition.kind === 'script' ? IconTerminal : IconSend;
  const status = s.state !== 'active' || needsApproval(s) || s.nextRunAt == null || s.nextRunAt <= now ? statusText(s, now) : null;

  // To the Approve card; with none waiting, to the chat that made it, or to typing the program.
  const approve = async () => {
    const chat = await approvalChat(shell.api, s).catch(() => null);
    const where = chat ?? maker;
    if (where) onOpenChat(where);
    else onEdit();
  };

  const more: () => MenuItem[] = () => [
    ...(needsApproval(s) ? [{ id: 'approve', label: 'Open the approval', icon: <IconTerminal size={14} />, onSelect: () => void approve() }] : []),
    ...(ended ? [{ id: 'reopen', label: 'Reopen', icon: <IconRestart size={14} />, onSelect: () => void act(async () => { const out = await store.reopen(s); if (out.note) toast.show({ kind: 'info', text: out.note }); }) }] : []),
    { id: 'runs', label: open ? 'Hide past runs' : 'Past runs', icon: <IconHistory size={14} />, onSelect: () => setOpen((o) => !o) },
    {
      id: 'copy',
      label: 'Copy',
      icon: <IconCopy size={14} />,
      onSelect: () =>
        void act(() =>
          store.create({
            requestId: requestId(),
            title: s.definition.title,
            message: s.definition.message,
            timing: s.definition.timing,
            kind: s.definition.kind,
            destination: s.definition.destination,
            chatId: s.definition.chatId,
            ...(s.definition.script ? { script: s.definition.script } : {}),
            ...(s.definition.projectId ? { projectId: s.definition.projectId } : {}),
            ...(s.definition.boardId ? { boardId: s.definition.boardId } : {}),
            ...(s.definition.models?.length ? { models: s.definition.models } : {}),
            ...(s.definition.muted ? { muted: true } : {}),
          }),
        ),
    },
    // Deleting is cancelling: on one that is already over it would change nothing on screen.
    ...(inactive ? [] : [{ id: 'delete', label: 'Delete schedule', icon: <IconTrash size={14} />, danger: true, onSelect: () => setConfirmDelete(true) }]),
  ];

  return (
    <Item
      testId="schedule-row"
      data={{ 'data-schedule-id': s.id, 'data-state': s.state }}
      off={inactive || s.state === 'paused'}
      lead={
        <>
          <span className="sched-when">
            <b>{s.nextRunAt != null ? clockOf(s.nextRunAt) : timingFace(s.definition.timing)}</b>
            {s.nextRunAt != null && <small>{dayWord(s.nextRunAt, now)}</small>}
          </span>
          <Tile icon={<Glyph size={15} />} tone={failed ? 'danger' : inactive ? 'plain' : 'timer'} />
        </>
      }
      title={s.definition.title}
      titleText={s.definition.title}
      sub={trouble || `${timingText(s.definition.timing)} · ${destinationText(s)}`}
      twoLines
      meta={status ? <span data-testid={`schedule-${s.id}-status`}>{status}</span> : undefined}
      onOpen={() => setExpanded((e) => !e)}
      more={more}
      end={
        !inactive ? (
          <Switch
            checked={s.state === 'active'}
            disabled={busy}
            onChange={() => void act(() => store.update({ scheduleId: s.id, revision: s.revision, paused: s.state === 'active' }))}
            label={s.state === 'active' ? 'Pause this schedule' : 'Resume this schedule'}
            testId={`schedule-${s.id}-toggle`}
          />
        ) : undefined
      }
    >
      {expanded && (
        <div className="sched-detail" data-testid={`schedule-${s.id}-detail`}>
          <p>{s.definition.description || 'No description.'}</p>
          {!cancelled && (
            <Button small variant="secondary" onClick={onEdit} data-testid={`schedule-${s.id}-edit`}>
              <IconEdit size={14} />
              Edit
            </Button>
          )}
        </div>
      )}
      {ends && <p className="sched-fine" data-testid={`schedule-${s.id}-ends`}>{ends}</p>}
      {confirmDelete && (
        <ConfirmDialog
          spec={{
            title: 'Delete this schedule?',
            body: 'It stops running. Its past runs stay.',
            confirm: 'Delete',
            danger: true,
            onConfirm: () => act(() => store.cancel(s)),
          }}
          onClose={() => setConfirmDelete(false)}
        />
      )}
      {open && (
        <ul className="sched-runs" data-testid={`schedule-${s.id}-runs`}>
          {runs === null && <li className="sched-fine">Loading…</li>}
          {runs?.length === 0 && <li className="sched-fine">It has not run yet.</li>}
          {runs?.map((r) => (
            <li key={r.scheduledAt} className="sched-run" data-status={r.status}>
              <span>{new Date(r.scheduledAt).toLocaleString()}</span>
              <span>{runText(r, s.definition)}</span>
              {r.error && <span className="sched-fine">{r.error}</span>}
            </li>
          ))}
        </ul>
      )}
    </Item>
  );
}