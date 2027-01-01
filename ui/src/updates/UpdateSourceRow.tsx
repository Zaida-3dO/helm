// Settings → General: the folder Helm looks in for a newer setup file. Nothing is downloaded;
// point it at the folder where the installer build writes `Helm_<version>_x64-setup.exe`. Below
// it, whether Helm installs a newer one by itself, and the standing permission that lets chats
// install an update without asking each time.

import { useEffect, useState } from 'react';
import { updateOps, type UpdateStatus } from '../api/updates.ts';
import { useShell } from '../shell/context.ts';
import { Button, Checkbox, SettingRow, toast } from '../ui/index.ts';
import { changesUpdateFolder } from './model.ts';
import './updates.css';

const AUTOMATIC_PREF = 'updateAutomatically';
const UNATTENDED_PREF = 'updateWithoutAsking';

/** A yes/no preference: read once, and again when an approved change from a chat lands. */
function useSwitch(key: string, initial: boolean): [boolean, (on: boolean) => void] {
  const shell = useShell();
  const [on, setOn] = useState(initial);
  useEffect(() => {
    let live = true;
    const read = (v: unknown) => live && setOn(typeof v === 'boolean' ? v : initial);
    shell
      .api<unknown>('preference_get', { key })
      .then(read)
      .catch(() => undefined);
    const off = shell.bus.on('preferences', (e) => {
      const changed = (e.changed ?? {}) as Record<string, unknown>;
      if (key in changed) read(changed[key]);
    });
    return () => {
      live = false;
      off();
    };
  }, [shell, key, initial]);
  const save = (next: boolean) => {
    setOn(next);
    shell.api('preference', { key, value: next }).catch((e: unknown) => {
      setOn(!next);
      toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
    });
  };
  return [on, save];
}

function describe(s: UpdateStatus | null): string {
  if (!s || !s.source) return 'Helm looks in this folder every 10 minutes for a setup file newer than this version. Nothing is downloaded.';
  const ready = s.available && `Version ${s.available.version} is ready: restart from the top bar.`;
  // Both can be true: a setup that was left alone, and an older one that is good.
  if (ready || s.error) return [ready, s.error].filter(Boolean).join(' ');
  return `No setup file newer than ${s.current} in this folder.`;
}

export function UpdateSourceRow() {
  const shell = useShell();
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [automatic, setAutomatic] = useSwitch(AUTOMATIC_PREF, true);
  const [unattended, setUnattended] = useSwitch(UNATTENDED_PREF, false);
  // Read again whenever the status changes or the folder preference is changed from elsewhere
  // (an approved settings change from a chat).
  useEffect(() => {
    const read = () =>
      updateOps(shell.api)
        .status()
        .then(setStatus)
        .catch(() => undefined);
    void read();
    const offUpdate = shell.bus.on('update', () => void read());
    const offPrefs = shell.bus.on('preferences', (e) => {
      if (changesUpdateFolder(e)) void read();
    });
    return () => {
      offUpdate();
      offPrefs();
    };
  }, [shell]);
  const apply = (run: Promise<UpdateStatus | null>) => {
    setBusy(true);
    run
      .then((s) => s && setStatus(s))
      .catch((e: unknown) => toast.show({ kind: 'error', text: String((e as Error).message ?? e) }))
      .finally(() => setBusy(false));
  };
  const ops = updateOps(shell.api);
  const choose = () => apply(ops.pickFolder().then(({ path }) => (path ? ops.setSource(path) : null)));
  return (
    <>
      <SettingRow title="Update folder" description={describe(status)} testId="setting-update-folder">
        {status?.source && (
          <span className="update-source-path" title={status.source} data-testid="update-folder-path">
            {status.source}
          </span>
        )}
        <Button variant="secondary" onClick={choose} disabled={busy} data-testid="update-folder-choose">
          {status?.source ? 'Change…' : 'Choose…'}
        </Button>
        {status?.source && (
          <>
            <Button variant="secondary" onClick={() => apply(ops.check())} disabled={busy} data-testid="update-folder-check">
              Check now
            </Button>
            <Button variant="secondary" onClick={() => apply(ops.setSource(null))} disabled={busy} data-testid="update-folder-clear">
              Clear
            </Button>
          </>
        )}
      </SettingRow>
      <SettingRow
        title="Install updates automatically"
        description="When Helm opens, or after 30 quiet minutes with no chat working and nobody at the computer, it restarts into a newer setup from this folder."
        testId="setting-update-automatically"
      >
        <Checkbox checked={automatic} onChange={setAutomatic} />
      </SettingRow>
      <SettingRow
        title="Chats may install updates without asking"
        description="A chat can quit Helm and run the newer setup from this folder on its own; Helm comes back by itself and the chats carry on. A chat can ask you to turn this on with one Approve card."
        testId="setting-update-unattended"
      >
        <Checkbox checked={unattended} onChange={setUnattended} />
      </SettingRow>
    </>
  );
}
