// Settings → Data: where Helm keeps its data, a backup of it, the nightly one, and restoring one.
// A backup is a plain folder under Documents or the folder chosen here (a consistent copy of the
// database plus the chat logs, artifacts and attachments; no sign-ins or keys ever go in). A restore
// replaces the chats, the settings and the approvals, so it asks first, says what it replaces, and
// only takes effect at the next start.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { backupOps, RESTORE_CONFIRM, type BackupEntry, type BackupList } from '../../api/backup.ts';
import { useShell } from '../../shell/context.ts';
import { pickFolder } from '../../newchat/api.ts';
import { Button, ConfirmDialog, SettingRow, Switch, type ConfirmSpec } from '../../ui/index.ts';
import './data.css';

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

function size(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

export function DataPane() {
  const shell = useShell();
  const ops = useMemo(() => backupOps(shell.api), [shell.api]);
  const [list, setList] = useState<BackupList | null>(null);
  const [profileDir, setProfileDir] = useState('');
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<ConfirmSpec | null>(null);

  const load = useCallback(
    () =>
      ops
        .list()
        .then(setList)
        .catch((e: unknown) => setError(errorText(e))),
    [ops],
  );

  // A chat can change either setting too.
  useEffect(
    () =>
      shell.bus.on('preferences', (e) => {
        const changed = (e.changed ?? {}) as Record<string, unknown>;
        if ('backupNightly' in changed || 'backupFolder' in changed) void load();
      }),
    [shell, load],
  );

  const save = async (key: 'backupNightly' | 'backupFolder', value: boolean | string) => {
    setError(null);
    try {
      await shell.api('preference', { key, value });
      await load();
    } catch (e) {
      setError(errorText(e));
    }
  };

  const choose = async () => {
    try {
      const path = await pickFolder(shell.api, { title: 'Folder for Helm backups' });
      if (path) await save('backupFolder', path);
    } catch (e) {
      setError(errorText(e));
    }
  };

  useEffect(() => {
    void load();
    shell
      .api<{ profileDir?: unknown }>('app_info')
      .then((i) => setProfileDir(typeof i.profileDir === 'string' ? i.profileDir : ''))
      .catch(() => undefined);
  }, [shell, load]);

  const backUp = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const made = await ops.create();
      setNote(`Backed up to ${made.archiveDir}`);
      await load();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const askRestore = (b: BackupEntry) =>
    setConfirm({
      title: 'Restore this backup?',
      body: `This replaces all of your chats, settings and approvals with the ones in ${b.name}. Nothing changes until you restart Helm; then your current chats and settings (the database, chat logs, images and the rest) are kept in a "before-restore" folder inside Helm's data folder. Sign-ins and keys are not part of a backup and are not touched. To go ahead, press "${RESTORE_CONFIRM}".`,
      confirm: RESTORE_CONFIRM,
      danger: true,
      onConfirm: async () => {
        setError(null);
        setNote(null);
        try {
          await ops.restore(b.path, RESTORE_CONFIRM);
          setNote('Restore staged. Restart Helm to apply it.');
          await load();
        } catch (e) {
          setError(errorText(e));
        }
      },
    });

  return (
    <div className="data-pane" data-testid="settings-data">
      <SettingRow testId="data-profile" title="Where your data is" description="Chats, settings, logs and attachments live in this folder on this computer.">
        <span className="data-path" data-testid="data-profile-path">
          {profileDir || 'Unknown'}
        </span>
      </SettingRow>
      <SettingRow
        testId="data-backup"
        title="Back up"
        description={`Writes a plain folder under ${list?.defaultDir ?? 'Documents'} that you can open and copy. It is a consistent copy even while Helm is running.`}
      >
        <Button variant="primary" data-testid="data-backup-button" disabled={busy} onClick={() => void backUp()}>
          Make a backup
        </Button>
      </SettingRow>
      {list?.nightly && (
        <>
          <SettingRow
            testId="data-nightly"
            title="Back up every night"
            description={`Copies your chats, settings and schedules once a night, or at the next start if the computer was off, and keeps the last ${list.nightly.keep} copies. ${
              list.nightly.lastAt ? `Last copy: ${new Date(list.nightly.lastAt).toLocaleString()}.` : 'No nightly copy yet.'
            }`}
          >
            <Switch
              checked={list.nightly.enabled}
              onChange={(on) => void save('backupNightly', on)}
              label="Back up every night"
              testId="data-nightly-switch"
            />
          </SettingRow>
          <SettingRow
            testId="data-folder"
            title="Where backups go"
            description={`${list.nightly.folder ?? 'No folder chosen.'} A copy on the same disk does not survive the disk failing: choose a folder on another drive or a network share.`}
          >
            <Button variant="secondary" data-testid="data-folder-choose" onClick={() => void choose()}>
              Choose folder…
            </Button>
            <Button variant="secondary" data-testid="data-folder-default" onClick={() => void save('backupFolder', '')}>
              Use the default
            </Button>
          </SettingRow>
          {list.nightly.enabled && list.nightly.sameDrive && (
            <div className="data-pending" role="status" data-testid="data-same-drive">
              These backups are on the same drive as Helm's data, so they are lost with it if the drive fails.
            </div>
          )}
          {list.nightly.enabled && list.nightly.error && (
            <div className="ui-field-error" role="alert" data-testid="data-nightly-error">
              The last nightly copy failed: {list.nightly.error}
            </div>
          )}
        </>
      )}
      {list?.pending && (
        <div className="data-pending" role="status" data-testid="data-restore-pending">
          A restore from {list.pending} is waiting. Restart Helm to apply it.
        </div>
      )}
      <SettingRow testId="data-backups" title="Backups found" description={list && list.backups.length === 0 ? 'None yet.' : undefined}>
        <span />
      </SettingRow>
      {list?.backups.map((b) => (
        <div className="data-row" key={b.path} data-testid="data-backup-row" data-path={b.path}>
          <div className="data-row-text">
            <div className="data-row-name">{new Date(b.createdAt).toLocaleString()}</div>
            <div className="data-row-meta">
              {size(b.dbBytes)} database, {b.entries} folders and files · {b.path}
            </div>
          </div>
          <Button variant="secondary" data-testid="data-restore-button" disabled={busy || !!list.pending} onClick={() => askRestore(b)}>
            Restore…
          </Button>
        </div>
      ))}
      {note && (
        <div className="setting-desc" role="status" data-testid="data-note">
          {note}
        </div>
      )}
      {error && (
        <div className="ui-field-error" role="alert" data-testid="data-error">
          {error}
        </div>
      )}
      {confirm && <ConfirmDialog spec={confirm} onClose={() => setConfirm(null)} />}
    </div>
  );
}
