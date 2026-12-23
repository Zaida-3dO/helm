// A muted line at the foot of the model picker naming the image model chats make pictures with
// ("Pictures: Ming-Image 0.2"). An image model cannot answer a turn, so it is never a row of the
// model list; the line shows only while image generation is switched on, and a click opens
// Settings → Image generation.

import { useEffect, useState } from 'react';
import { useShell } from '../shell/context.ts';
import { picturesModelName, imageGenOps } from '../settings/imagegen/api.ts';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/SettingsDialog.tsx';

export function PicturesLine({ onOpen }: { onOpen: () => void }) {
  const shell = useShell();
  const [name, setName] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    imageGenOps(shell.api)
      .get()
      .then((v) => live && setName(picturesModelName(v.settings)))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [shell]);
  if (!name) return null;
  return (
    <div className="model-picker-note" data-testid="model-picker-pictures">
      <button
        type="button"
        className="model-picker-link model-picker-pictures"
        title="Chats make pictures with this image model. Open Settings → Image generation."
        onClick={() => {
          onOpen();
          requestPane('imagegen');
          shell.openDialog(SETTINGS_DIALOG);
        }}
      >
        Pictures: {name} ›
      </button>
    </div>
  );
}
