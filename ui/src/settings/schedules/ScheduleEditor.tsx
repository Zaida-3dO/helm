// The schedule editor, one level down inside the Schedules place: name, what it does, where, when
// and how it ends. Used for a new schedule, for editing one and for tweaking a ready-made one before
// it is turned on. Only the kit's controls. Under "when" it always shows the next two run times.

import { useMemo, useState } from 'react';
import type { ChatRecord } from '../../api/generated/ChatRecord.ts';
import type { Destination, ModelChoice, Schedule, ScheduleKind, Timing } from '../../schedules/api.ts';
import {
  DAY_LABELS,
  defaultDraft,
  descriptionProblem,
  draftToEnd,
  draftToTiming,
  endToDraft,
  newChatPaceProblem,
  nextRunsText,
  sameTiming,
  sends,
  textProblem,
  timingToDraft,
  withKind,
  type Draft,
  type EndDraft,
  type EndFields,
  type Kind,
} from '../../schedules/model.ts';
import { Button, Checkbox, Picker, Segmented, SettingRow, Switch, TextArea, TextInput } from '../../ui/index.ts';
import { ModelList } from './ModelList.tsx';
import '../../schedules/schedules.css';
import './schedules-pane.css';

/** A folder project a new-chat schedule can start its chats in. */
export interface ProjectChoice {
  id: string;
  name: string;
}

export interface EditorStart {
  /** Set when editing; absent for a new schedule or a template. */
  schedule?: Schedule;
  title: string;
  message: string;
  /** What it does and why; empty for a new schedule, the saved words when editing. */
  description: string;
  chatId: string | null;
  timing: Timing | null;
  kind?: ScheduleKind;
  destination?: Destination;
  projectId?: string | null;
  template?: string;
}

export interface SavePatch {
  title: string;
  message: string;
  /** What it does and why, trimmed. Required when a schedule is made; empty on an edit takes it away. */
  description: string;
  kind: ScheduleKind;
  destination: Destination;
  /** The chat to send into or open; empty for a new-chat destination or a reminder with none. */
  chatId: string;
  /** The project a new-chat destination uses; empty otherwise. */
  projectId: string;
  /** The board its new chats are listed under; empty for the one over the folder. */
  boardId: string;
  /** The models new chats open on, first choice first; empty for any other destination. */
  models: ModelChoice[];
  muted: boolean;
  /** The program a `script` schedule runs; null for the other kinds. */
  script: string | null;
  timing: Timing;
  /** True when the timing differs from what the schedule had (an update then re-times it). */
  timingChanged: boolean;
  /** How it ends by itself; each field is null when it does not. */
  end: EndFields;
}

/** The project a new-chat schedule picks by default: one named "Schedules" when there is one,
 * else the first of the list. Saving still refuses a new-chat schedule with no project, so this
 * only saves the pick; nothing here creates a project. */
const defaultProject = (projects: ProjectChoice[]): ProjectChoice | undefined =>
  projects.find((p) => p.name.trim().toLowerCase() === 'schedules') ?? projects[0];

export function ScheduleEditor({
  start,
  chats,
  projects,
  boards,
  now,
  onSave,
  onClose,
}: {
  start: EditorStart;
  chats: ChatRecord[];
  projects: ProjectChoice[];
  boards: ProjectChoice[];
  now: number;
  onSave: (patch: SavePatch) => Promise<void>;
  onClose: () => void;
}) {
  const [title, setTitle] = useState(start.title);
  const [message, setMessage] = useState(start.message);
  const [description, setDescription] = useState(start.description);
  const [chatId, setChatId] = useState<string | null>(start.chatId);
  const [kind, setKind] = useState<ScheduleKind>(start.kind ?? 'prompt');
  const [destination, setDestination] = useState<Destination>(start.destination ?? 'chat');
  const [projectId, setProjectId] = useState<string | null>(start.projectId ?? defaultProject(projects)?.id ?? null);
  const [boardId, setBoardId] = useState(start.schedule?.definition.boardId ?? '');
  const [draft, setDraft] = useState<Draft>(() => (start.timing ? timingToDraft(start.timing, now) : defaultDraft(now)));
  const [end, setEnd] = useState<EndDraft>(() => endToDraft(start.schedule?.definition ?? null));
  const [models, setModels] = useState<ModelChoice[]>(start.schedule?.definition.models ?? []);
  const [muted, setMuted] = useState(start.schedule?.definition.muted ?? false);
  const [script, setScript] = useState(start.schedule?.definition.script ?? '');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const reminder = kind === 'reminder';
  const program = kind === 'script';
  const newChat = !reminder && destination === 'newChat';
  // A program with no message sends nothing, so its chat is optional like a reminder's.
  const silent = !sends({ kind, message });
  const options = useMemo(
    () => chats.map((c) => ({ value: c.id, title: c.title || 'Untitled chat', text: c.title })),
    [chats],
  );
  // A destination that is archived or deleted is not in the list: keep it visible so it can be changed.
  const known = !chatId || options.some((o) => o.value === chatId);
  const withGone = known ? options : [{ value: chatId ?? '', title: start.schedule?.chatTitle || 'Unavailable chat', text: '' }, ...options];
  // An optional chat can be cleared.
  const shown = silent ? [{ value: '', title: 'No chat', text: '' }, ...withGone] : withGone;

  const set = (patch: Partial<Draft>) => setDraft((d) => ({ ...d, ...patch }));
  const setEndField = (patch: Partial<EndDraft>) => setEnd((e) => ({ ...e, ...patch }));

  const save = async () => {
    const problem = textProblem(title, message, kind);
    if (problem) return setError(problem);
    const desc = descriptionProblem(description, !start.schedule);
    if (desc) return setError(desc);
    if (program && !script.trim()) return setError('Type the program to run.');
    if (!silent && destination === 'chat' && !chatId) return setError('Pick the chat to send into.');
    if (newChat && !projectId) return setError('Pick the project the new chats start in.');
    const t = draftToTiming(draft, now);
    if (!t.ok) return setError(t.error);
    const pace = newChat && !program ? newChatPaceProblem(t.value) : null;
    if (pace) return setError(pace);
    const ends = draftToEnd(silent ? { ...end, endWords: '' } : end, now, kind, start.schedule?.definition ?? null);
    if (!ends.ok) return setError(ends.error);
    setBusy(true);
    setError(null);
    try {
      await onSave({
        title: title.trim(),
        message,
        description: description.trim(),
        kind,
        destination: reminder ? 'chat' : destination,
        chatId: newChat ? '' : (chatId ?? ''),
        projectId: newChat ? (projectId ?? '') : '',
        boardId: newChat ? boardId : '',
        models: newChat ? models : [],
        muted: newChat && muted,
        script: program ? script.trim() : null,
        timing: t.value,
        timingChanged: !start.schedule || !sameTiming(t.value, start.schedule.definition.timing),
        end: ends.value,
      });
    } catch (e) {
      setError(String((e as Error)?.message ?? e));
      setBusy(false);
    }
  };

  const timing = draftToTiming(draft, now);
  const nextText = timing.ok ? nextRunsText(timing.value, now) : null;

  return (
    <div className="sched-form" data-testid="schedule-editor">
      <div className="sched-fields">
        <label className="sched-field">
          <span>Name</span>
          <TextInput value={title} onChange={(e) => setTitle(e.target.value)} maxLength={160} data-testid="schedule-title" />
        </label>
        <label className="sched-field">
          <span>Description</span>
          <TextInput
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="What it does and why, in a sentence or two."
            maxLength={200}
            data-testid="schedule-description"
          />
        </label>
        <div className="sched-field">
          <span>What it does</span>
          <Segmented<ScheduleKind>
            label="What it does"
            testId="schedule-type"
            value={kind}
            onChange={setKind}
            options={[
              { value: 'prompt', label: 'Send a message' },
              { value: 'reminder', label: 'Remind me' },
              { value: 'script', label: 'Run a program' },
            ]}
          />
        </div>
        {program && (
          <label className="sched-field">
            <span>Program</span>
            <TextInput value={script} onChange={(e) => setScript(e.target.value)} placeholder="python new-mail.py" maxLength={500} data-testid="schedule-script" />
            <span className="sched-fine">
              Exit code 0: nothing to do. 10: send the message with what it printed. Anything else, or over 10 minutes: it failed, and you are told.
            </span>
          </label>
        )}
        {!reminder && (
          <div className="sched-field">
            <span>Send to</span>
            <Segmented<Destination>
              label="Where it goes"
              testId="schedule-destination"
              value={destination}
              onChange={setDestination}
              options={[
                { value: 'chat', label: 'An existing chat' },
                { value: 'newChat', label: 'A new chat each time' },
              ]}
            />
          </div>
        )}
        {newChat && (
          <p className="sched-fine" data-testid="schedule-newchat-note">
            At most one chat an hour.
          </p>
        )}
        {newChat ? (
          <div className="sched-field">
            <span>Folder</span>
            <Picker<string>
              label="Folder the new chats run in"
              value={projectId}
              options={projects.map((p) => ({ value: p.id, title: p.name, text: p.name }))}
              onChange={setProjectId}
              searchable
              placeholder={projects.length === 0 ? 'No folders yet' : 'Pick a folder'}
              testId="schedule-project"
            />
          </div>
        ) : (
          <div className="sched-field">
            <span>{reminder ? 'Chat to open (optional)' : silent ? 'Chat (optional)' : 'Chat'}</span>
            <Picker<string>
              label={reminder ? 'Chat to open from the reminder' : 'Chat to send into'}
              value={chatId ?? (silent ? '' : null)}
              options={shown}
              onChange={setChatId}
              searchable
              placeholder="Pick a chat"
              testId="schedule-chat"
            />
          </div>
        )}
        {newChat && (
          <div className="sched-field">
            <span>Project</span>
            <Picker<string>
              label="Project the new chats are listed under"
              value={boardId}
              options={[
                { value: '', title: "The folder's own", text: "The folder's own" },
                ...boards.map((b) => ({ value: b.id, title: b.name, text: b.name })),
                ...(boardId && !boards.some((b) => b.id === boardId) ? [{ value: boardId, title: 'Closed project', text: '' }] : []),
              ]}
              onChange={setBoardId}
              searchable
              testId="schedule-board"
            />
          </div>
        )}
        {newChat && <ModelList value={models} onChange={setModels} />}
        {newChat && (
          <SettingRow title="No notifications from its chats">
            <Switch label="No notifications from its chats" checked={muted} onChange={setMuted} testId="schedule-muted" />
          </SettingRow>
        )}
        <label className="sched-field">
          <span>{reminder ? 'Note' : program ? 'Message (optional)' : 'Message'}</span>
          <TextArea value={message} onChange={(e) => setMessage(e.target.value)} rows={5} data-testid="schedule-message" />
          {program && <span className="sched-fine">Leave it empty if the program does the whole job.</span>}
        </label>
        <div className="sched-field">
          <span>When</span>
          <Segmented<Kind>
            label="How often"
            testId="schedule-kind"
            value={draft.kind}
            onChange={(kind) => setDraft((d) => withKind(d, kind))}
            options={[
              { value: 'interval', label: 'Every N minutes' },
              { value: 'days', label: 'Every N days' },
              { value: 'weekly', label: 'Daily or weekly' },
              { value: 'monthly', label: 'Monthly' },
              { value: 'once', label: 'Once' },
            ]}
          />
        </div>
        {draft.kind === 'interval' && (
          <SettingRow title="Minutes between runs" description="1 to 525,600 (a year)">
            <TextInput
              type="number"
              min={1}
              step="any"
              value={draft.everyMinutes}
              onChange={(e) => set({ everyMinutes: e.target.value })}
              data-testid="schedule-every"
            />
          </SettingRow>
        )}
        {draft.kind === 'days' && (
          <>
            <SettingRow title="Days between runs" description="1 to 365">
              <TextInput type="number" min={1} max={365} step={1} value={draft.everyDays} onChange={(e) => set({ everyDays: e.target.value })} data-testid="schedule-every-days" />
            </SettingRow>
            <SettingRow title="Time of day">
              <TextInput type="time" value={draft.at} onChange={(e) => set({ at: e.target.value })} data-testid="schedule-time" />
            </SettingRow>
          </>
        )}
        {draft.kind === 'once' && (
          <SettingRow title="Date and time">
            <TextInput type="datetime-local" value={draft.onceAt} onChange={(e) => set({ onceAt: e.target.value })} data-testid="schedule-once" />
          </SettingRow>
        )}
        {draft.kind === 'weekly' && (
          <>
            <SettingRow title="Time of day">
              <TextInput type="time" value={draft.at} onChange={(e) => set({ at: e.target.value })} data-testid="schedule-time" />
            </SettingRow>
            <div className="sched-days" role="group" aria-label="Weekdays" data-testid="schedule-days">
              {DAY_LABELS.map((d, i) => (
                <Checkbox
                  key={d}
                  label={d}
                  checked={draft.days[i] ?? false}
                  onChange={(on) => set({ days: draft.days.map((v, j) => (j === i ? on : v)) })}
                  data-testid={`schedule-day-${i}`}
                />
              ))}
            </div>
          </>
        )}
        {draft.kind === 'monthly' && (
          <>
            <SettingRow title="Time of day">
              <TextInput type="time" value={draft.at} onChange={(e) => set({ at: e.target.value })} data-testid="schedule-time" />
            </SettingRow>
            <label className="sched-field">
              <span>Days of the month</span>
              <TextInput value={draft.monthDays} onChange={(e) => set({ monthDays: e.target.value })} placeholder="1, 15" data-testid="schedule-month-days" />
              <span className="sched-fine">In a shorter month, days 29-31 run on its last day.</span>
            </label>
          </>
        )}
        {nextText && (
          <p className="sched-fine" data-testid="schedule-next-runs">
            {nextText}
          </p>
        )}
        <div className="sched-field" data-testid="schedule-ends">
          <span>Ends by itself (optional)</span>
          <p className="sched-fine">Whichever comes first.</p>
        </div>
        <SettingRow title="End time">
          <TextInput type="datetime-local" value={end.endAt} onChange={(e) => setEndField({ endAt: e.target.value })} data-testid="schedule-end-at" />
        </SettingRow>
        <SettingRow title="Most runs">
          <TextInput type="number" min={1} step={1} value={end.maxRuns} onChange={(e) => setEndField({ maxRuns: e.target.value })} data-testid="schedule-max-runs" />
        </SettingRow>
        <label className="sched-field">
          <span>Check program</span>
          <TextInput
            value={end.endScript}
            onChange={(e) => setEndField({ endScript: e.target.value })}
            placeholder="node is-done.js"
            maxLength={500}
            data-testid="schedule-end-script"
          />
          <span className="sched-fine">Helm runs it before and after each run. Exit code 0 ends the schedule.</span>
        </label>
        {!silent && (
          <label className="sched-field">
            <span>Finishes when (in words)</span>
            <TextInput
              value={end.endWords}
              onChange={(e) => setEndField({ endWords: e.target.value })}
              placeholder="All the tests pass"
              data-testid="schedule-end-words"
            />
            <span className="sched-fine">The chat that gets a run judges this when it is done.</span>
          </label>
        )}
        {error && (
          <p className="sched-error" role="alert" data-testid="schedule-error">
            {error}
          </p>
        )}
      </div>
      <div className="sched-form-foot">
        <Button variant="secondary" onClick={onClose} disabled={busy} data-testid="schedule-cancel-edit">
          Cancel
        </Button>
        <Button variant="primary" onClick={() => void save()} disabled={busy} data-testid="schedule-save">
          {start.schedule ? 'Save' : 'Create'}
        </Button>
      </div>
    </div>
  );
}
