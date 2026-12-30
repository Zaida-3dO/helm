// Settings → General: the compact sidebar and which sidebar entries show, whether chats may change
// every setting, and where updates come from. How Helm looks, moves and sounds lives in the
// Appearance pane. Each control saves at once through the generic `preference` op and applies at once.

import { useEffect, useMemo, useState } from 'react';
import { useShell } from '../shell/context.ts';
import { SettingRow, toast, Switch, Tooltip} from '../ui/index.ts';
import { registerSettingsPane } from './registry.ts';
import { ChangedByChats } from './changed/ChangedByChats.tsx';
import { parseNameList, SIDEBAR_ENTRIES } from './applied.ts';
import { UpdateSourceRow } from '../updates/UpdateSourceRow.tsx';
import { hubOps, type LauncherState } from '../api/hub.ts';
import { IconInfo } from '../ui/icons.tsx';

function GeneralPane() {
  const shell = useShell();
  const ops = useMemo(() => hubOps(shell.api), [shell.api]);
  const [compact, setCompact] = useState(false);
  const [allSettings, setAllSettings] = useState(false);
  const [hiddenItems, setHiddenItems] = useState<string[]>([]);
  // The helper's own state: opening Helm at sign-in is the helper's doing, so the switch shows on
  // only while the helper is on and set to, and cannot be turned on while the helper is off.
  const [launcher, setLauncher] = useState<LauncherState | null>(null);
  useEffect(() => {
    shell
      .api<unknown>('preference_get', { key: 'agentSettingsAll' })
      .then((v) => setAllSettings(v === true))
      .catch(() => undefined);
    shell
      .api<unknown>('preference_get', { key: 'hiddenSidebarItems' })
      .then((v) => setHiddenItems(parseNameList(v)))
      .catch(() => undefined);
    shell
      .api<unknown>('preference_get', { key: 'compactSidebar' })
      .then((v) => setCompact(v === true))
      .catch(() => undefined);
    ops
      .launcher()
      .then((v: LauncherState) => setLauncher(v))
      .catch(() => undefined);
  }, [shell, ops]);
  const save = (key: string, value: unknown, undo: () => void) =>
    shell.api('preference', { key, value }).catch((e: unknown) => {
      undo();
      toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
    });
  // Apply at once through the same event the host sends after a save; undo on a failed save.
  const apply = (key: string, value: unknown) => shell.bus.dispatch({ kind: 'preferences', changed: { [key]: value } });
  return (
    <div>
      <SettingRow title="Compact sidebar" description="Tighter rows in the sidebar.">
        <Switch
          checked={compact}
          onChange={(on) => {
            setCompact(on);
            void save('compactSidebar', on, () => setCompact(!on));
          }}
          label="Compact sidebar"
        />
      </SettingRow>
      {SIDEBAR_ENTRIES.map((e) => (
        <SettingRow key={e.id} title={`Show ${e.title} in the sidebar`} description={e.description} testId={`setting-sidebar-${e.id}`}>
          <Switch
            checked={!hiddenItems.includes(e.id)}
            onChange={(show) => {
              const before = hiddenItems;
              const next = show ? before.filter((x) => x !== e.id) : [...before, e.id];
              setHiddenItems(next);
              apply('hiddenSidebarItems', next);
              void save('hiddenSidebarItems', next, () => {
                setHiddenItems(before);
                apply('hiddenSidebarItems', before);
              });
            }}
            label={`Show ${e.title} in the sidebar`}
          />
        </SettingRow>
      ))}
      <SettingRow
        title={<>Chats can change all settings <Tooltip text="This switch also lets them use the tools that act on your repositories without asking. A chat can ask you to turn it on with one Approve card."><IconInfo size={13} /></Tooltip></>}
        description="Chats change almost every setting themselves and you can undo each change below."
        testId="setting-agent-all"
      >
        <Switch
          checked={allSettings}
          onChange={(on) => {
            setAllSettings(on);
            shell.api('settings_all_set', { enabled: on }).catch((e: unknown) => {
              setAllSettings(!on);
              toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
            });
          }}
          label="Chats can change all settings"
        />
      </SettingRow>
      <SettingRow
        title="Start Helm when I sign in"
        description={`A small always-on helper starts Helm hidden in the tray at sign-in and brings it back if it stops by itself. It starts in your own account, after you sign in; turning this off leaves the helper to the hub alone.${launcher && !launcher.enabled ? ' The helper is off (it runs while this PC is paired with a hub), so this does nothing for now.' : ''}`}
        testId="setting-start-at-sign-in"
      >
        <Switch
          checked={launcher !== null && launcher.enabled && launcher.startAtSignIn}
          disabled={launcher === null || !launcher.enabled}
          onChange={(on) => {
            const before = launcher;
            setLauncher(before && { ...before, startAtSignIn: on });
            ops
              .saveLauncherSignIn(on)
              .then((v) => setLauncher(v))
              .catch((e: unknown) => {
                setLauncher(before);
                toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
              });
          }}
          label="Start Helm when I sign in"
        />
      </SettingRow>
      <UpdateSourceRow />
      <ChangedByChats />
    </div>
  );
}

registerSettingsPane({ id: 'general', title: 'General', order: 0, render: () => <GeneralPane /> });
