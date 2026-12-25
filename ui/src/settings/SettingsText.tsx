import { useSyncExternalStore } from 'react';
import { handleLink } from '../panel/links.ts';
import { settingsPanes, subscribeSettingsPanes } from './registry.ts';
import { settingsParts } from './settingsText.ts';

/** A line of Helm's own words, with each Settings page it names as a link to that page. */
export function SettingsText({ text }: { text: string }) {
  const panes = useSyncExternalStore(subscribeSettingsPanes, settingsPanes);
  const open = (pane: string) => () => void handleLink({ kind: 'helm', href: `helm://settings/${pane}` }, { chatId: null });
  return (
    <span>
      {settingsParts(text, panes).map((p, i) =>
        p.pane ? (
          <button key={i} type="button" className="text-link" data-tone="second" data-testid="settings-link" data-page={p.pane} onClick={open(p.pane)}>
            {p.text}
          </button>
        ) : (
          p.text
        ),
      )}
    </span>
  );
}
