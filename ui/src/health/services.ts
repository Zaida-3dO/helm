// The cards of this PC's background services: what the host's look says, in words. No React here.

/** One entry of the list (`localServices`). */
export interface Service {
  name: string;
  health?: string;
  port?: number;
  process?: string;
  task?: string;
}

/** What one look found about one service. */
export interface ServiceLook {
  name: string;
  up?: boolean;
  detail?: string;
  pid?: number;
  ramBytes?: number;
  cpuPercent?: number;
  gpuBytes?: number;
  task?: { state: string; lastResult: number; lastRunMs?: number };
}

export interface ServicesStatus {
  services: Service[];
  looks: ServiceLook[];
  problem?: string | null;
}

export interface ServiceCard {
  name: string;
  state: string;
  tone: 'ok' | 'danger' | 'warn' | 'plain';
  lines: string[];
}

/** Task Scheduler's own codes that are not failures: running now, and never run. */
const TASK_RUNNING = 0x41301;
const TASK_NEVER_RUN = 0x41303;

const size = (bytes: number) => (bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(1)} GB` : `${Math.round(bytes / 1024 ** 2)} MB`);

const when = (ms: number) => new Date(ms).toLocaleString([], { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });

export function serviceCard(s: Service, look: ServiceLook | undefined): ServiceCard {
  if (!look) return { name: s.name, state: 'Could not look', tone: 'warn', lines: [] };
  const lines: string[] = [];
  const job = look.task;
  let state = look.up === true ? 'Up' : look.up === false ? 'Down' : 'Unknown';
  let tone: ServiceCard['tone'] = look.up === true ? 'ok' : look.up === false ? 'danger' : 'plain';
  if (job) {
    const failed = job.lastRunMs !== undefined && ![0, TASK_RUNNING, TASK_NEVER_RUN].includes(job.lastResult);
    const run = job.lastRunMs === undefined ? 'Has not run yet' : `Last ran ${when(job.lastRunMs)}: ${failed ? `failed (code ${job.lastResult})` : job.lastResult === TASK_RUNNING ? 'running now' : 'went well'}`;
    lines.push(run);
    if (look.up === undefined) {
      state = job.state === 'Running' ? 'Running' : job.state === 'Disabled' ? 'Switched off' : failed ? 'Failed' : 'Waiting';
      tone = job.state === 'Disabled' ? 'plain' : failed ? 'danger' : 'ok';
    }
  }
  const use = [
    look.ramBytes === undefined ? '' : `RAM ${size(look.ramBytes)}`,
    look.cpuPercent === undefined ? '' : `CPU ${look.cpuPercent}%`,
    look.gpuBytes === undefined ? '' : `GPU memory ${size(look.gpuBytes)}`,
  ].filter(Boolean);
  if (use.length > 0) lines.push(use.join(' · '));
  if (look.detail) lines.push(look.detail.charAt(0).toUpperCase() + look.detail.slice(1));
  return { name: s.name, state, tone, lines };
}
