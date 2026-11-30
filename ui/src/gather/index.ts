// Registrations for gather only: the composer toolbar's Gather only switch.

import { createElement } from 'react';
import { registerComposerAccessory } from '../composer/slots.ts';
import { GatherSwitch } from './GatherSwitch.tsx';

registerComposerAccessory({
  id: 'gather-switch',
  placement: 'toolbar',
  render: (ctx) => createElement(GatherSwitch, { ctx }),
});
