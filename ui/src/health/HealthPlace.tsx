// The Health place: one page that looks at the surfaces running in the background — the hub line
// and its channels, the local model servers, the tool servers, the schedules and this PC's
// background services — and says what is wrong and what to do. The rows are made on the PC
// (host/crates/health), where the honesty rules are tested, and drawn as they come: a snapshot,
// with the header's Re-check looking again.

import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { useShell } from '../shell/context.ts';
import { healthOps, type HealthRow, type HealthSnapshot } from '../api/health.ts';
import { scheduleOps } from '../schedules/api.ts';
import { approvalChat } from '../schedules/approval.ts';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/index.ts';
import { Button, GroupHead, Item, ItemList, LoadingItems, Tile, toast } from '../ui/index.ts';
import { IconAlert, IconBolt, IconHealth, IconLink, IconMail, IconMic, IconPaperPlane, IconRefresh, IconSchedules, IconServer, IconSettings, IconSpeaker, IconTerminal } from '../ui/icons.tsx';
import { panelStore } from '../panel/registry.ts';
import { ServicesEdit } from './LocalServices.tsx';
import './health.css';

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

const EVERY_MS = 15_000;

const timeText = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

/** The place: mounted only while it is the open place, so every open looks again. */
export function HealthPlace() {
  return usePlaceOpen('health') ? <OpenHealth /> : null;
}

function OpenHealth() {
  const shell = useShell();
  const [snapshot, setSnapshot] = useState<HealthSnapshot | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const looking = useRef(false);

  const load = useCallback(() => {
    if (looking.current) return;
    looking.current = true;
    setBusy(true);
    void (async () => {
      try {
        setSnapshot(await healthOps(shell.api).snapshot());
        setFailed(null);
      } catch (e) {
        setFailed(String((e as Error)?.message ?? e));
      } finally {
        looking.current = false;
        setBusy(false);
      }
    })();
  }, [shell.api]);

  // It looks again by itself only while it is on screen.
  useEffect(() => {
    void load();
    const timer = setInterval(() => {
      if (!document.hidden) void load();
    }, EVERY_MS);
    return () => clearInterval(timer);
  }, [load]);

  // To the Approve card; with none waiting, to the schedules, where saving the program approves it.
  const goApprove = async (rowId: string) => {
    const scheduleId = rowId.slice('sched-approval-'.length);
    const list = await scheduleOps(shell.api).list(false).catch(() => null);
    const schedule = list?.schedules.find((x) => x.id === scheduleId);
    const chat = schedule ? await approvalChat(shell.api, schedule).catch(() => null) : null;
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
          {failed
            ? `The look could not finish: ${failed}${snapshot ? ` This is from ${timeText(snapshot.checkedAt)}.` : ''}`
            : snapshot
            ? `Looked at ${timeText(snapshot.checkedAt)}`
            : 'Looking…'}
        </div>
        {!snapshot ? (
          !failed && <LoadingItems rows={4} />
        ) : (
          snapshot.groups.map((g) => (
            <div key={g.id} data-testid={`health-group-${g.id}`}>
              <GroupHead>{g.label}</GroupHead>
              {g.id === 'services' && g.rows.length === 0 ? (
                <p className="health-when">No services are listed yet.</p>
              ) : (
                <ItemList label={g.label}>
                  {g.rows.map((row) => (
                    <Item
                      key={row.id}
                      lead={<Tile icon={GLYPH[row.icon]} tone={row.tone} />}
                      title={row.title}
                      sub={row.sub}
                      off={row.off}
                      meta={<span data-tone={row.tone}>{row.meta}</span>}
                      onOpen={row.id.startsWith('sched-approval-') ? () => void goApprove(row.id) : undefined}
                      actions={
                        row.id.startsWith('sched-approval-')
                          ? [{ id: 'approve', icon: <IconTerminal size={14} />, label: 'Open the approval', onClick: () => void goApprove(row.id), testId: `health-row-${row.id}-approve` }]
                          : row.pane
                          ? [{ id: 'go', icon: <IconSettings size={14} />, label: 'Open its settings', onClick: () => goSettings(row.pane as string) }]
                          : []
                      }
                      testId={`health-row-${row.id}`}
                    />
                  ))}
                </ItemList>
              )}
              {g.id === 'services' && <ServicesEdit onSaved={load} />}
            </div>
          ))
        )}
      </div>
    </Place>
  );
}