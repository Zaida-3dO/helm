// Settings → Runtime: whether Helm keeps Claude Code up to date by itself, the last check and its
// result, and Update now. The host announces every change as `claude_update`.

import { useEffect, useRef, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { Button, SettingRow, toast, Switch} from '../../ui/index.ts';
import { claudeUpdateRow, type ClaudeUpdateStatus } from './model.ts';

const message = (e: unknown) => (e instanceof Error ? e.message : String((e as { message?: unknown })?.message ?? e));

export function ClaudeUpdateRow({ onUpdated }: { onUpdated: () => void }) {
  const shell = useShell();
  const [status, setStatus] = useState<ClaudeUpdateStatus | null>(null);
  const updating = useRef(false);

  useEffect(() => {
    let live = true;
    const load = () =>
      void shell
        .api<ClaudeUpdateStatus>('claude_update_status', {})
        .then((s) => {
          if (!live) return;
          setStatus(s);
          // The version card above is read again once an update has ended.
          if (updating.current && s.doing !== 'updating') onUpdated();
          updating.current = s.doing === 'updating';
        })
        .catch(() => undefined);
    load();
    const off = shell.bus.on('claude_update', load);
    return () => {
      live = false;
      off();
    };
  }, [shell, onUpdated]);

  const run = (op: string, args: Record<string, unknown>) =>
    void shell
      .api<ClaudeUpdateStatus>(op, args)
      .then(setStatus)
      .catch((e: unknown) => toast.show({ kind: 'error', text: message(e) }));

  const row = claudeUpdateRow(status, Date.now());
  const blocked = !status || status.unavailable !== null;
  return (
    <SettingRow
      title="Keep Claude Code up to date"
      testId="claude-update-row"
      description={
        <span className="rt-update" data-testid="claude-update" data-state={row.state}>
          <span className={row.state === 'failed' ? 'rt-problem' : undefined} data-testid="claude-update-line">
            {row.line}
          </span>
          {row.extra && <span data-testid="claude-update-extra">{row.extra}</span>}
        </span>
      }
    >
      <Button
        variant="secondary"
        busy={row.state === 'updating'}
        disabled={blocked || row.state === 'updating'}
        onClick={() => run('claude_update_now', row.state === 'waiting' ? { cancel: true } : {})}
        data-testid="claude-update-now"
      >
        {row.button}
      </Button>
      <Switch
        checked={status?.enabled ?? true}
        disabled={blocked}
        onChange={(on) => run('claude_update_set', { enabled: on })}
        
        aria-label="Keep Claude Code up to date"
        label="Keep Claude Code up to date" testId="claude-update-auto" />
    </SettingRow>
  );
}
