// UI registrations for AFK: the Settings → AFK pane, the AFK pill in the composer toolbar,
// and the presence reporter that App mounts once.

import { createElement } from 'react';
import { registerComposerAccessory } from '../composer/slots.ts';
import { registerSettingsPane } from '../settings/registry.ts';
import { AfkPane } from './AfkPane.tsx';
import { AfkPill } from './AfkPill.tsx';

export { AfkPresence } from './AfkPresence.tsx';

registerSettingsPane({ id: 'afk', title: 'AFK', order: 60, render: () => createElement(AfkPane) });
registerComposerAccessory({ id: 'afk-pill', placement: 'toolbar', render: () => createElement(AfkPill) });
