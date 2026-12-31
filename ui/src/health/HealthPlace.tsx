// The Health place: one page that looks at the surfaces running in the background — the hub line
// and its channels, the local model servers, the tool servers and the schedules — and says what is
// wrong and what to do. It is a snapshot: every read is its own, a source that could not be
// reached says so in its own row, and the header's Re-check looks again. The rows' words live in
// health.ts, where the honesty rules are tested.

import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { useShell } from '../shell/context.ts';
import { hubOps, type HubConnection, type SpeakerSettings, type TelegramSettings, type VoiceSettings } from '../api/hub.ts';
import { mcpOps } from '../api/mcp.ts';
import type { McpPreset, McpServer, ServerStatus } from '../api/generated/mcp/index.ts';
import type { ServerView } from '../api/generated/localmodels/index.ts';
import { scheduleOps } from '../schedules/api.ts';
import type { Run, Schedule } from '../api/generated/schedules/index.ts';
import { localModelsOps } from '../settings/localmodels/api.ts';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/index.ts';
import { Button, GroupHead, Item, ItemList, LoadingItems, Tile, toast } from '../ui/index.ts';
import type { Tone } from '../ui/index.ts';
import { IconAlert, IconBolt, IconHealth, IconLink, IconMail, IconMic, IconPaperPlane, IconRefresh, IconSchedules, IconServer, IconSettings, IconSpeaker, IconTerminal } from '../ui/icons.tsx';
import { approvalChat } from '../schedules/approval.ts';
import { panelStore } from '../panel/registry.ts';
import { LocalServices } from './LocalServices.tsx';
import { hubRows, modelRows, scheduleRows, toolRows, type HealthRow, type Look } from './health.ts';
import './health.css';

/** One source's fetch, kept whole: its value, or why it could not be had. */
const look = <T,>(p: Promise<T>): Promise<Look<T>> =>
  p.then((value) => ({ value })).catch((e: unknown) => ({ why: String((e as Error)?.message ?? e) }));

interface Looks {
  connection: Look<HubConnection>;
  telegram: Look<TelegramSettings>;
  voice: Look<VoiceSettings>;
  speaker: Look<SpeakerSettings>;
  models: Look<ServerView[]>;
  servers: Look<McpServer[]>;
  statuses: Look<ServerStatus[]>;
  presets: Look<McpPreset[]>;
  schedules: Look<Schedule[]>;
  runs: Look<Run[]>;
  now: number;
}

const GLYPH: Record<HealthRow['icon'], ReactNode> = {
  link: <IconLink size={15} />,
  plane: <IconPaperPlane size={15} />,
  mic: <IconMic size={15} />,
  speaker: <IconSpeaker size={15} />,
  server: <IconServer size={15} />,
  bolt: <IconBolt size={15} />,
  mail: <IconMail size={15} />,
  clock: <IconSchedules size={15} />,
  alert: <IconAlert size={15} />,
};

const timeText = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

/** The place: mounted only while it is the open place, so every open looks again. */
export function HealthPlace() {
  return usePlaceOpen('health') ? <OpenHealth /> : null;
}

function OpenHealth() {
  const shell = useShell();
  const hub = useMemo(() => hubOps(shell.api), [shell.api]);
  const mcp = useMemo(() => mcpOps(shell.api), [shell.api]);
  const sched = useMemo(() => scheduleOps(shell.api), [shell.api]);
  const local = useMemo(() => localModelsOps(shell.api), [shell.api]);
  const [looks, setLooks] = useState<Looks | null>(null);
  const [busy, setBusy] = useState(false);
  const [checkedAt, setCheckedAt] = useState<number | null>(null);

  const load = useCallback(() => {
    setBusy(true);
    void (async () => {
      try {
        const [connection, telegram, voice, speaker, models, servers, statuses, presets, schedules] =
          await Promise.all([
            look(hub.connection()),
            look(hub.telegram()),
            look(hub.voice()),
            look(hub.speaker()),
            look(local.state()).then((l) => ({ value: l.value?.servers, why: l.why })),
            look(mcp.get()).then((l) => ({ value: l.value?.servers, why: l.why })),
            look(mcp.status()),
            look(mcp.presets()),
            look(sched.list(false)).then((l) => ({ value: l.value?.schedules, why: l.why })),
          ]);
        // The runs of the active schedules: what failed, or what the person has to answer.
        let runs: Look<Run[]> = { value: [] };
        if (schedules.value) {
          const actives = schedules.value.filter((s) => s.state === 'active');
          const got = await Promise.all(
            actives.map((s) => look(sched.runs(s.id)).then((l) => ({ value: l.value?.runs, why: l.why }))),
          );
          const values = got.flatMap((g) => g.value ?? []);
          const why = got.map((g) => g.why).find((w) => w);
          runs = { value: values, why: values.length ? undefined : why };
        }
        const at = Date.now();
        setLooks({ connection, telegram, voice, speaker, models, servers, statuses, presets, schedules, runs, now: at });
        setCheckedAt(at);
      } finally {
        setBusy(false);
      }
    })();
  }, [hub, mcp, sched, local]);

  useEffect(() => {
    void load();
  }, [load]);

  // To the Approve card; with none waiting, to the schedules, where saving the program approves it.
  const goApprove = async (s: Schedule) => {
    const chat = await approvalChat(shell.api, s).catch(() => null);
    if (chat) shell.chooseChat(chat);
    else {
      toast.show({ kind: 'info', text: 'No approval card is waiting. Type the program in the schedule to approve it.' });
      panelStore.openPlace('schedules');
    }
  };

  const goSettings = (pane: string) => {
    requestPane(pane);
    shell.openDialog(SETTINGS_DIALOG);
  };

  const groups = looks
    ? [
        { id: 'hub', label: 'The hub', rows: hubRows(looks.connection, looks.telegram, looks.voice, looks.speaker) },
        { id: 'models', label: 'Local models', rows: modelRows(looks.models) },
        { id: 'tools', label: 'Tool servers', rows: toolRows(looks.servers, looks.statuses, looks.presets) },
        { id: 'schedules', label: 'Schedules', rows: scheduleRows(looks.schedules, looks.runs, looks.now) },
      ]
    : [];

  return (
    <Place
      id="health"
      icon={<IconHealth size={15} />}
      actions={
        <Button variant="icon" label="Re-check" disabled={busy} data-testid="health-refresh" onClick={() => void load()}>
          <IconRefresh size={14} />
        </Button>
      }
    >
      <div className="health" data-testid="health-place">
        <div className="health-when" data-testid="health-checked">
          {checkedAt ? `Looked at ${timeText(checkedAt)}` : 'Looking…'}
        </div>
        <LocalServices looked={checkedAt} />
        {!looks ? (
          <LoadingItems rows={4} />
        ) : (
          groups.map((g) => (
            <div key={g.id} data-testid={`health-group-${g.id}`}>
              <GroupHead>{g.label}</GroupHead>
              <ItemList label={g.label}>
                {g.rows.map((row) => (
                  <Item
                    key={row.id}
                    lead={<Tile icon={GLYPH[row.icon]} tone={row.tone as Tone} />}
                    title={row.title}
                    sub={row.sub}
                    off={row.off}
                    meta={<span data-tone={row.tone}>{row.meta}</span>}
                    onOpen={row.approve ? () => void goApprove(row.approve as Schedule) : undefined}
                    actions={
                      row.approve
                        ? [{ id: 'approve', icon: <IconTerminal size={14} />, label: 'Open the approval', onClick: () => void goApprove(row.approve as Schedule), testId: `health-row-${row.id}-approve` }]
                        : row.pane
                        ? [{ id: 'go', icon: <IconSettings size={14} />, label: 'Open its settings', onClick: () => goSettings(row.pane as string) }]
                        : []
                    }
                    testId={`health-row-${row.id}`}
                  />
                ))}
              </ItemList>
            </div>
          ))
        )}
      </div>
    </Place>
  );
}