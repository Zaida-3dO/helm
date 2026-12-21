// Settings → Spanish: two tabs, Settings and Progress. The settings dialog opens a pane by its id
// only, so the pane opens on the tab it showed last (or the one `requestSpanishTab` asked for).

import { useState } from 'react';
import { PillTabs } from '../../ui/index.ts';
import { ProgressTab } from './ProgressTab.tsx';
import { SettingsTab } from './SettingsTab.tsx';
import { requestSpanishTab, wantedSpanishTab, type SpanishTab } from './model.ts';
import './spanish-settings.css';

export function SpanishPane() {
  const [tab, setTabState] = useState<SpanishTab>(wantedSpanishTab);
  const setTab = (t: SpanishTab) => {
    requestSpanishTab(t);
    setTabState(t);
  };
  return (
    <div className="es-pane" data-testid="settings-spanish" data-tab={tab}>
      <PillTabs<SpanishTab>
        label="Spanish"
        value={tab}
        onChange={setTab}
        testId="es-pane-tabs"
        tabs={[
          { id: 'settings', label: 'Settings' },
          { id: 'progress', label: 'Progress' },
        ]}
      />
      {tab === 'settings' ? <SettingsTab onOpenProgress={() => setTab('progress')} /> : <ProgressTab />}
    </div>
  );
}
