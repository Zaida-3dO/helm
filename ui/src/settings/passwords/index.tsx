// Settings → Passwords: one registerSettingsPane line.

import { createElement } from 'react';
import { registerSettingsPane } from '../registry.ts';
import { PasswordsPane } from './PasswordsPane.tsx';

registerSettingsPane({ id: 'passwords', title: 'Passwords', order: 53, render: () => createElement(PasswordsPane) });
