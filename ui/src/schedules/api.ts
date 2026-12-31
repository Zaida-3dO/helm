// Typed wrappers over the schedules ops (host/crates/schedules/src/ops.rs). Every call still goes
// through api(op, args).

import type { Api } from '../api/client.ts';
import type { Destination, ModelChoice, Reminder, ReminderList, Reopened, RunList, Schedule, ScheduleKind, ScheduleList, Timing } from '../api/generated/schedules/index.ts';

export type { Definition, Destination, ModelChoice, Reminder, ReminderList, Reopened, Run, RunList, RunStatus, Schedule, ScheduleKind, ScheduleList, ScheduleState, Template, Timing } from '../api/generated/schedules/index.ts';

export interface CreateArgs {
  requestId: string;
  title: string;
  message: string;
  /** What the schedule does and why, in one or two sentences. The form requires it for a new one. */
  description?: string;
  timing: Timing;
  kind?: ScheduleKind;
  destination?: Destination;
  /** The chat a prompt goes to, or a reminder opens; empty for a new-chat destination. */
  chatId?: string;
  /** The folder project a new-chat destination starts its chats in. */
  projectId?: string;
  /** The board a new-chat destination shows its chats on; absent: the one over the folder. */
  boardId?: string;
  /** The models a new-chat destination opens on, first choice first. */
  models?: ModelChoice[];
  /** Its new chats start muted. */
  muted?: boolean;
  /** The program of a `script` schedule. */
  script?: string;
  template?: string;
  /** How it ends by itself: an end time (Unix ms), a most number of runs, a check program, a condition in words. */
  endAt?: number;
  maxRuns?: number;
  endScript?: string;
  endWords?: string;
}

export interface UpdateArgs {
  scheduleId: string;
  revision: number;
  title?: string;
  message?: string;
  /** A value sets it; an empty one takes it away; absent leaves it. */
  description?: string;
  timing?: Timing;
  kind?: ScheduleKind;
  destination?: Destination;
  chatId?: string;
  projectId?: string;
  /** null goes back to the board over the folder. */
  boardId?: string | null;
  /** The whole list; an empty one goes back to the models listed for schedules in Settings. */
  models?: ModelChoice[];
  /** Its new chats start muted. */
  muted?: boolean;
  paused?: boolean;
  /** For each: a value sets it, null removes it, absent leaves it. */
  endAt?: number | null;
  maxRuns?: number | null;
  endScript?: string | null;
  endWords?: string | null;
  script?: string | null;
}

export function scheduleOps(api: Api) {
  return {
    list: (includeInactive = false) => api<ScheduleList>('schedule_list', { includeInactive }),
    runs: (scheduleId: string) => api<RunList>('schedule_runs', { scheduleId }),
    create: (a: CreateArgs) => api<Schedule>('schedule_create', a),
    update: (a: UpdateArgs) => api<Schedule>('schedule_update', a),
    cancel: (scheduleId: string, revision: number) => api<Schedule>('schedule_cancel', { scheduleId, revision }),
    /** Switch a finished schedule back on (Undo of an ending). */
    reopen: (scheduleId: string, revision: number) => api<Reopened>('schedule_reopen', { scheduleId, revision }),
    reminders: () => api<ReminderList>('reminder_list', {}),
    /** One reminder, or every pending one when no id is given. */
    dismiss: (reminderId?: string) => api<{ dismissed: number }>('reminder_dismiss', reminderId ? { reminderId } : {}),
  };
}

export type ScheduleOps = ReturnType<typeof scheduleOps>;
