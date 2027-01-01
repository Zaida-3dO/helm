// Settings → Pay as you go: one registerSettingsPane line, right after Image generation.

import { createElement } from 'react';
import { registerSettingsPane } from '../registry.ts';
import { PayAsYouGoPane } from './PayAsYouGoPane.tsx';

registerSettingsPane({ id: 'payg', title: 'Pay as you go', order: 38, render: () => createElement(PayAsYouGoPane) });
