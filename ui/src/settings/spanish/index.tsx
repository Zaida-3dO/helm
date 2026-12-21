// Settings → Spanish: one registerSettingsPane line.

import { createElement } from 'react';
import { registerSettingsPane } from '../registry.ts';
import { SpanishPane } from './SpanishPane.tsx';

registerSettingsPane({ id: 'spanish', title: 'Spanish', order: 66, render: () => createElement(SpanishPane) });
