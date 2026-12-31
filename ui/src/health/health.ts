// The Health place's rows: what each surface says about itself, in plain words — what is wrong and
// what to do, never a status code. No React in this file, so the honesty rules are unit-tested:
// a server nobody has asked reads "not checked yet", never "up"; a hub that is not set up is never
// a green light; a channel row says what this PC does, not that the far end is alive.

import type { HubConnection, SpeakerSettings, TelegramSettings, VoiceSettings } from '../api/hub.ts';
import type { McpPreset, McpServer, ServerStatus } from '../api/generated/mcp/index.ts';
import type { ServerView } from '../api/generated/localmodels/index.ts';
import type { Run, Schedule } from '../api/generated/schedules/index.ts';
import { isGoogleServer } from '../settings/mcp/google.ts';
import { serverReadiness } from '../settings/mcp/readiness.ts';
import { dateTimeText, needsApproval, relativeFuture, runText, troubledRun } from '../schedules/model.ts';
import type { Tone } from '../ui/index.ts';

/** One source's fetch: its value, or why it could not be had. */
export interface Look<T> {
  value?: T;
  why?: string;
}

export interface HealthRow {
  id: string;
  /** What the icon is: the pane maps it to a glyph. */
  icon: 'link' | 'plane' | 'mic' | 'speaker' | 'server' | 'bolt' | 'mail' | 'clock' | 'alert';
  title: string;
  sub?: string;
  /** The state word at the right end. */
  meta: string;
  tone: Tone;
  /** Switched off or on hold: greyed, still readable. */
  off?: boolean;
  /** The Settings pane that fixes or checks it, when there is one. */
  pane?: string;
  /** A schedule whose program waits for approval: the row leads to the card. */
  approve?: Schedule;
}

const couldNotLook = (id: string, icon: HealthRow['icon'], title: string, why: string | undefined): HealthRow => ({
  id,
  icon,
  title,
  meta: 'Could not look',
  tone: 'warn',
  sub: why,
});

const KIND: Record<ServerView['kind'], string> = { strata: 'Strata', ollama: 'Ollama', llamacpp: 'llama.cpp' };

/** The hub and its three channels. The line carries the colours; the channels say what this PC does. */
export function hubRows(
  connection: Look<HubConnection>,
  telegram: Look<TelegramSettings>,
  voice: Look<VoiceSettings>,
  speaker: Look<SpeakerSettings>,
): HealthRow[] {
  const line = connection.value ? lineRow(connection.value) : couldNotLook('hub-line', 'link', 'Hub line', connection.why);
  const online = connection.value?.state === 'online';
  const notUp = online ? '' : ' The hub line is not up.';
  return [
    line,
    telegram.value ? telegramRow(telegram.value, notUp) : couldNotLook('telegram', 'plane', 'Telegram', telegram.why),
    voice.value ? voiceRow(voice.value, notUp) : couldNotLook('voice', 'mic', 'Voice', voice.why),
    speaker.value ? speakerRow(speaker.value, notUp) : couldNotLook('speaker', 'speaker', 'Speakers', speaker.why),
  ];
}

function lineRow(c: HubConnection): HealthRow {
  const who = c.personName || c.machineName
    ? `Paired as ${c.personName || 'this person'}${c.machineName ? ` on ${c.machineName}` : ''}.`
    : undefined;
  switch (c.state) {
    case 'online':
      return { id: 'hub-line', icon: 'link', title: 'Hub line', meta: 'Connected', tone: 'ok', sub: who };
    case 'connecting':
      return { id: 'hub-line', icon: 'link', title: 'Hub line', meta: 'Connecting…', tone: 'plain' };
    case 'offline':
      return {
        id: 'hub-line', icon: 'link', title: 'Hub line', meta: 'Can’t reach the hub', tone: 'danger',
        sub: c.lineRefusal || c.configProblem || 'The last attempt to reach the hub failed.', pane: 'hub',
      };
    default:
      return {
        id: 'hub-line', icon: 'link', title: 'Hub line', meta: 'Not connected', tone: 'plain',
        sub: 'Set up the hub line to pair this PC with the household server.', pane: 'hub',
      };
  }
}

function telegramRow(t: TelegramSettings, notUp: string): HealthRow {
  if (t.takeTelegram === false) {
    return { id: 'telegram', icon: 'plane', title: 'Telegram', meta: 'Off here', tone: 'plain', off: true, sub: 'This PC does not take Telegram messages.', pane: 'hub' };
  }
  const sub = t.chat
    ? `Its chat: ${t.chat.title}.${notUp}`
    : t.takeTelegram === null
      ? `No choice saved; the home PC takes it by default.${notUp}`
      : `Waits for messages from the phone.${notUp}`;
  return { id: 'telegram', icon: 'plane', title: 'Telegram', meta: t.takeTelegram === null ? 'By default' : 'On', tone: 'plain', sub, pane: 'hub' };
}

function voiceRow(v: VoiceSettings, notUp: string): HealthRow {
  if (!v.takeVoice) {
    return { id: 'voice', icon: 'mic', title: 'Voice', meta: 'Off here', tone: 'plain', off: true, sub: 'This PC does not take voice messages.', pane: 'hub' };
  }
  const sub = v.chat ? `Its chat: ${v.chat.title}.${notUp}` : `Waits for voice messages from the phone.${notUp}`;
  return { id: 'voice', icon: 'mic', title: 'Voice', meta: 'On', tone: 'plain', sub, pane: 'hub' };
}

function speakerRow(s: SpeakerSettings, notUp: string): HealthRow {
  if (!s.takeSpeaker) {
    return { id: 'speaker', icon: 'speaker', title: 'Speakers', meta: 'Off here', tone: 'plain', off: true, sub: 'This PC does not take room speakers.', pane: 'hub' };
  }
  const talk = s.talks[0];
  const sub = talk
    ? `A talk is open${talk.room ? ` in ${talk.room}` : ''}.${notUp}`
    : `Listens for room speakers.${notUp}`;
  return { id: 'speaker', icon: 'speaker', title: 'Speakers', meta: 'On', tone: 'plain', sub, pane: 'hub' };
}

/** One row per configured server. Reachability is only ever what the last check said: Helm never
 *  asks at start-up, so an unchecked server says so and points at the test. */
export function modelRows(models: Look<ServerView[]>): HealthRow[] {
  if (!models.value) return [couldNotLook('models', 'server', 'Local models', models.why)];
  if (!models.value.length) {
    return [{
      id: 'models-none', icon: 'server', title: 'Local models', meta: 'None set up', tone: 'plain',
      sub: 'Add a server in Settings → Local models to run models on this PC.', pane: 'localmodels',
    }];
  }
  return models.value.map(modelRow);
}

function modelRow(s: ServerView): HealthRow {
  const base = { id: `model-${s.id}`, icon: 'server' as const, title: s.name };
  const what = `${KIND[s.kind]} server`;
  if (!s.enabled) {
    return { ...base, meta: 'Off', tone: 'plain', off: true, sub: `${what}, turned off.`, pane: 'localmodels' };
  }
  if (s.reachable === true) return { ...base, meta: 'Up', tone: 'ok', sub: what };
  if (s.reachable === false) {
    return { ...base, meta: 'Did not answer', tone: 'warn', sub: s.note || `${what} did not answer the last time Helm asked.`, pane: 'localmodels' };
  }
  return { ...base, meta: 'Not checked yet', tone: 'plain', sub: `${what}; Helm has not asked it since it started. Test it in Settings.`, pane: 'localmodels' };
}

/** The tool servers as the MCP pane reads them, plus the Google row when no Google server exists. */
export function toolRows(servers: Look<McpServer[]>, statuses: Look<ServerStatus[]>, presets: Look<McpPreset[]>): HealthRow[] {
  if (!servers.value) return [couldNotLook('tools', 'bolt', 'Tool servers', servers.why)];
  const byId = new Map((statuses.value ?? []).map((s) => [s.serverId, s]));
  const rows = servers.value.map((s) => toolRow(s, byId.get(s.id), presets.value ?? []));
  if (!servers.value.some(isGoogleServer)) {
    rows.push({
      id: 'google', icon: 'mail', title: 'Google (Gmail)', meta: 'Not set up', tone: 'plain',
      sub: 'Chats cannot read mail until a Google server is added in Settings → MCP.', pane: 'mcp',
    });
  }
  return rows;
}

function toolRow(s: McpServer, status: ServerStatus | undefined, presets: McpPreset[]): HealthRow {
  const r = serverReadiness(s, status, presets);
  const ready = r.state === 'ready';
  const off = r.state === 'off';
  return {
    id: `tool-${s.id}`,
    icon: 'bolt',
    title: s.name,
    meta: ready ? 'Ready' : off ? 'Off' : 'Needs you',
    tone: ready ? 'ok' : off ? 'plain' : 'warn',
    off,
    sub: r.reason,
    pane: 'mcp',
  };
}

/** The schedules: what failed or needs the person first, then the summary. */
export function scheduleRows(schedules: Look<Schedule[]>, runs: Look<Run[]>, now: number): HealthRow[] {
  if (!schedules.value) return [couldNotLook('schedules', 'clock', 'Schedules', schedules.why)];
  const active = schedules.value.filter((s) => s.state === 'active');
  const rows: HealthRow[] = [];

  const bad = active
    .flatMap((s) => {
      const r = troubledRun(s.definition.timing, (runs.value ?? []).filter((x) => x.scheduleId === s.id));
      return r ? [{ s, r }] : [];
    })
    .sort((a, b) => b.r.startedAt - a.r.startedAt);
  for (const { s, r } of bad) {
    rows.push({
      id: `sched-run-${r.scheduleId}-${r.scheduledAt}`,
      icon: 'alert',
      title: s.definition.title,
      meta: runText(r, s.definition),
      tone: r.status === 'failed' ? 'danger' : 'warn',
      sub: [r.error, dateTimeText(r.startedAt)].filter(Boolean).join(' · '),
      pane: 'schedules',
    });
  }

  for (const s of active) {
    if (needsApproval(s)) {
      rows.push({
        id: `sched-approval-${s.id}`,
        icon: 'alert',
        title: s.definition.title,
        meta: 'Needs you',
        tone: 'warn',
        sub: 'Its program needs your approval before it can run.',
        approve: s,
      });
    }
  }

  const next = active
    .filter((s) => s.nextRunAt !== null)
    .sort((a, b) => (a.nextRunAt as number) - (b.nextRunAt as number))[0];
  rows.push({
    id: 'sched-summary',
    icon: 'clock',
    title: 'Schedules',
    meta: active.length ? `${active.length} on` : 'None on',
    tone: 'plain',
    sub: active.length
      ? `${next ? `Next: ${next.definition.title} ${relativeFuture(next.nextRunAt as number, now)}.` : 'Nothing waiting to run.'}${runs.value ? '' : ' Recent runs could not be read.'}`
      : 'Turn one on in the Schedules view.',
    pane: 'schedules',
  });
  return rows;
}