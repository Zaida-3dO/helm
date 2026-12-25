// The schedule editor dialog: name, chat, message and when. Used for a new schedule, for editing one
// and for tweaking a ready-made one before it is turned on. Only the kit's controls.

import { useMemo, useState } from 'react';
import type { ChatRecord } from '../../api/generated/ChatRecord.ts';
import type { Destination, ModelChoice, Schedule, ScheduleKind, Timing } from '../../schedules/api.ts';
import {
  DAY_LABELS,
  defaultDraft,
  draftToEnd,
  draftToTiming,
  endToDraft,
  newChatPaceProblem,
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
import { Button, Checkbox, Dialog, Picker, Segmented, SettingRow, TextArea, TextInput } from '../../ui/index.ts';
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
  kind: ScheduleKind;
  destination: Destination;
  /** The chat to send into or open; empty for a new-chat destination or a reminder with none. */
  chatId: string;
  /** The project a new-chat destination uses; empty otherwise. */
  projectId: string;
  /** The models new chats open on, first choice first; empty for any other destination. */
  models: ModelChoice[];
  /** The program a `script` schedule runs; null for the other kinds. */
  script: string | null;
  timing: Timing;
  /** True when the timing differs from what the schedule had (an update then re-times it). */
  timingChanged: boolean;
  /** How it ends by itself; each field is null when it does not. */
  end: EndFields;
}

export function ScheduleEditor({
  start,
  chats,
  projects,
  now,
  onSave,
  onClose,
}: {
  start: EditorStart;
  chats: ChatRecord[];
  projects: ProjectChoice[];
  now: number;
  onSave: (patch: SavePatch) => Promise<void>;
  onClose: () => void;
}) {
  const [title, setTitle] = useState(start.title);
  const [message, setMessage] = useState(start.message);
  const [chatId, setChatId] = useState<string | null>(start.chatId);
  const [kind, setKind] = useState<ScheduleKind>(start.kind ?? 'prompt');
  const [destination, setDestination] = useState<Destination>(start.destination ?? 'chat');
  const [projectId, setProjectId] = useState<string | null>(start.projectId ?? projects[0]?.id ?? null);
  const [draft, setDraft] = useState<Draft>(() => (start.timing ? timingToDraft(start.timing, now) : defaultDraft(now)));
  const [end, setEnd] = useState<EndDraft>(() => endToDraft(start.schedule?.definition ?? null));
  const [models, setModels] = useState<ModelChoice[]>(start.schedule?.definition.models ?? []);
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
        kind,
        destination: reminder ? 'chat' : destination,
        chatId: newChat ? '' : (chatId ?? ''),
        projectId: newChat ? (projectId ?? '') : '',
        models: newChat ? models : [],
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

  return (
    <Dialog
      title={start.schedule ? 'Edit schedule' : 'New schedule'}
      onClose={onClose}
      busy={busy}
      padded
      testId="schedule-editor"
      intro={
        reminder
          ? 'Shows you a note at the chosen time. It only runs while Helm is open and your computer is awake; reminders missed meanwhile show once.'
          : program
            ? 'Runs a program at the chosen time, and uses a model only when the program finds something to do. It only runs while Helm is open and your computer is awake; runs missed meanwhile are made once.'
            : 'Sends a saved message into a chat. It only runs while Helm is open and your computer is awake; runs missed meanwhile are sent once.'
      }
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={busy} data-testid="schedule-cancel-edit">
            Cancel
          </Button>
          <Button variant="primary" onClick={() => void save()} disabled={busy} data-testid="schedule-save">
            {start.schedule ? 'Save' : 'Create'}
          </Button>
        </>
      }
    >
      <div className="sched-form">
        <label className="sched-field">
          <span>Name</span>
          <TextInput value={title} onChange={(e) => setTitle(e.target.value)} maxLength={160} data-testid="schedule-title" />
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
              It runs in the folder of the chat or project below, for 10 minutes at most. How it ends decides what happens: exit code 0, nothing; 10, the message is sent with what the program printed; anything else, the program is broken and the message is sent saying so.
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
        {newChat && !program && (
          <p className="sched-fine" data-testid="schedule-newchat-note">
            Starts a fresh chat in the folder on every run, so it can repeat at most once an hour.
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
        {newChat && <ModelList value={models} onChange={setModels} />}
        <label className="sched-field">
          <span>{reminder ? 'Note' : program ? 'Message (optional)' : 'Message'}</span>
          <TextArea value={message} onChange={(e) => setMessage(e.target.value)} rows={5} data-testid="schedule-message" />
          {program && <span className="sched-fine">Without one, no chat is started: the program does the whole job, and you get a note if it breaks.</span>}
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
          <SettingRow title="Minutes between runs" description="From 1 up to 525,600 (a year).">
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
            <SettingRow title="Days between runs" description="From 1 up to 365. It starts at the next time of day below.">
              <TextInput type="number" min={1} max={365} step={1} value={draft.everyDays} onChange={(e) => set({ everyDays: e.target.value })} data-testid="schedule-every-days" />
            </SettingRow>
            <SettingRow title="Time of day" description="Your local time. It stays the same when the clocks change.">
              <TextInput type="time" value={draft.at} onChange={(e) => set({ at: e.target.value })} data-testid="schedule-time" />
            </SettingRow>
          </>
        )}
        {draft.kind === 'once' && (
          <SettingRow title="Date and time" description="Your local time.">
            <TextInput type="datetime-local" value={draft.onceAt} onChange={(e) => set({ onceAt: e.target.value })} data-testid="schedule-once" />
          </SettingRow>
        )}
        {draft.kind === 'weekly' && (
          <>
            <SettingRow title="Time of day" description="Your local time.">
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
            <SettingRow title="Time of day" description="Your local time.">
              <TextInput type="time" value={draft.at} onChange={(e) => set({ at: e.target.value })} data-testid="schedule-time" />
            </SettingRow>
            <label className="sched-field">
              <span>Days of the month</span>
              <TextInput value={draft.monthDays} onChange={(e) => set({ monthDays: e.target.value })} placeholder="1, 15" data-testid="schedule-month-days" />
              <span className="sched-fine">In a shorter month, days 29-31 run on its last day.</span>
            </label>
          </>
        )}
        <div className="sched-field" data-testid="schedule-ends">
          <span>Ends by itself (optional)</span>
          <p className="sched-fine">The schedule finishes, with a notice you can undo, when the first of these happens.</p>
        </div>
        <SettingRow title="End time" description="Runs due after this do not happen. Your local time.">
          <TextInput type="datetime-local" value={end.endAt} onChange={(e) => setEndField({ endAt: e.target.value })} data-testid="schedule-end-at" />
        </SettingRow>
        <SettingRow title="Most runs" description="Finishes after this many runs have started.">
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
          <span className="sched-fine">A program Helm runs before each run and after it, in the folder of the chat or project the schedule belongs to (your home folder when it has none). When it exits with 0 the schedule finishes.</span>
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
            <span className="sched-fine">The chat that gets each run decides at the end of its turn whether this is true, and finishes the schedule if it is.</span>
          </label>
        )}
        {error && (
          <p className="sched-error" role="alert" data-testid="schedule-error">
            {error}
          </p>
        )}
      </div>
    </Dialog>
  );
}
