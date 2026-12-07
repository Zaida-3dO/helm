// The right-click menu on a picture Helm shows: where its file is. "Show in File Explorer" opens
// Explorer with the file selected and "Open in Photos" hands it to the PC's default picture app.
// Both go through the host, which finds the file from what it stored about the picture (a shown
// picture's source file, or a copy of a picture the user sent), so no path crosses from here.
// A shown picture whose file is not known gets the same entries greyed out, with the reason.

import { useCallback, useMemo, useState, type MouseEvent, type ReactNode } from 'react';
import { panelOps, type ImageFileTarget } from '../api/panel.ts';
import { useShell } from '../shell/context.ts';
import { ContextMenu, toast, type MenuItem } from '../ui/index.ts';

/** A picture and whether its file can be found; `hasFile: false` greys the entries out. */
export type ImageFile = { target: ImageFileTarget; hasFile?: boolean };

/** The menu entries for one picture, `run` being what each does with the host. */
export function imageFileItems(file: ImageFile, run: (what: 'reveal' | 'open') => void): MenuItem[] {
  const disabled = file.hasFile === false;
  const items: MenuItem[] = [
    { id: 'reveal', label: 'Show in File Explorer', disabled, onSelect: () => run('reveal') },
    { id: 'open', label: 'Open in Photos', disabled, onSelect: () => run('open') },
  ];
  if (disabled) items.push({ id: 'no-file', label: 'This picture has no file on disk', disabled: true, separator: true });
  return items;
}

function words(e: unknown): string {
  return e instanceof Error ? e.message : typeof e === 'object' && e && 'message' in e ? String((e as { message: unknown }).message) : String(e);
}

/** `open(file)` answers the `onContextMenu` handler for a picture, or none for a picture without a file to offer. */
interface OpenMenu {
  (file: ImageFile): (e: MouseEvent) => void;
  (file: ImageFile | undefined): ((e: MouseEvent) => void) | undefined;
}

/**
 * The context menu for pictures. `open(file)` makes the handler for a picture's `onContextMenu`;
 * `menu` is the element to render once, outside any element that listens for keys (the menu
 * reads the arrow keys itself).
 */
export function useImageFileMenu(): { open: OpenMenu; menu: ReactNode } {
  const { api } = useShell();
  const ops = useMemo(() => panelOps(api), [api]);
  const [at, setAt] = useState<{ x: number; y: number; file: ImageFile } | null>(null);
  const open = useCallback(
    ((file: ImageFile | undefined) =>
      file
        ? (e: MouseEvent) => {
            e.preventDefault();
            e.stopPropagation();
            setAt({ x: e.clientX, y: e.clientY, file });
          }
        : undefined) as OpenMenu,
    [],
  );
  const run = (file: ImageFile) => (what: 'reveal' | 'open') => {
    (what === 'reveal' ? ops.imageFileReveal(file.target) : ops.imageFileOpen(file.target)).catch((e: unknown) => toast.show({ kind: 'error', text: words(e) }));
  };
  const menu = at ? <ContextMenu x={at.x} y={at.y} items={imageFileItems(at.file, run(at.file))} label="Picture" testId="image-file-menu" overDialog onClose={() => setAt(null)} /> : null;
  return { open, menu };
}
