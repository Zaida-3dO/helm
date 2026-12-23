// Settings → Image generation: one registerSettingsPane line, right after Local models.

import { createElement } from 'react';
import { registerSettingsPane } from '../registry.ts';
import { ImageGenPane } from './ImageGenPane.tsx';

registerSettingsPane({ id: 'imagegen', title: 'Image generation', order: 37, render: () => createElement(ImageGenPane) });
