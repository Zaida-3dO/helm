// The right-click menu on a picture Helm shows. "Copy image" puts the picture on the clipboard (the
// bytes Helm stored, so it works whether or not the original file is still there). "Show in File
// Explorer" opens Explorer with the file selected and "Open in Photos" hands it to the PC's default
// picture app. Those two go through the host, which finds the file from what it stored about the
// picture (a shown picture's source file, or a copy of a picture the user sent), so no path crosses
// from here. A shown picture whose file is not known gets them greyed out, with the reason.

import { useCallback, useMemo, useState, type MouseEvent, type ReactNode } from 'react';
import type { Api } from '../api/client.ts';
import { cardOps } from '../api/ops.ts';
import { panelOps, type ImageFileTarget } from '../api/panel.ts';
import { useShell } from '../shell/context.ts';
import { ContextMenu, toast, type MenuItem } from '../ui/index.ts';
import { bytesFromBase64 } from './messageImages.ts';

/**
 * A picture and whether its file can be found; `hasFile: false` greys the entries out. A picture
 * of another PC's chat has no file on this PC: `copyOnly` offers just "Copy image", which needs
 * only the stored bytes.
 */
export type ImageFile = { target: ImageFileTarget; hasFile?: boolean; copyOnly?: boolean };

/** The menu entries for one picture, `run` being what each does with the host. */
export function imageFileItems(file: ImageFile, run: (what: 'copy' | 'reveal' | 'open') => void): MenuItem[] {
  const disabled = file.hasFile === false;
  if (file.copyOnly) return [{ id: 'copy', label: 'Copy image', onSelect: () => run('copy') }];
  const items: MenuItem[] = [
    { id: 'copy', label: 'Copy image', onSelect: () => run('copy') },
    { id: 'reveal', label: 'Show in File Explorer', disabled, onSelect: () => run('reveal') },
    { id: 'open', label: 'Open in Photos', disabled, onSelect: () => run('open') },
  ];
  if (disabled) items.push({ id: 'no-file', label: 'This picture has no file on disk', disabled: true, separator: true });
  return items;
}

/** The picture as PNG, the one picture type the clipboard takes everywhere. */
async function asPng(mime: string, bytes: Uint8Array<ArrayBuffer>): Promise<Blob> {
  const blob = new Blob([bytes], { type: mime });
  if (mime === 'image/png') return blob;
  const bitmap = await createImageBitmap(blob);
  const canvas = document.createElement('canvas');
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  canvas.getContext('2d')?.drawImage(bitmap, 0, 0);
  bitmap.close();
  return new Promise((done, fail) => canvas.toBlob((b) => (b ? done(b) : fail(new Error('This picture could not be copied.'))), 'image/png'));
}

/**
 * Put the picture on the clipboard. The clipboard item is handed over as a promise so the write
 * still counts as the click that asked for it while the bytes are being read.
 */
export async function copyImage(api: Api, target: ImageFileTarget): Promise<void> {
  const png = (async () => {
    const got = 'galleryId' in target ? await cardOps(api).image(target.chatId, target.galleryId, target.index) : await api<{ mime: string; bytes: string }>('attachment_get', { chatId: target.chatId, attachmentId: target.attachmentId });
    return asPng(got.mime, bytesFromBase64(got.bytes));
  })();
  await navigator.clipboard.write([new ClipboardItem({ 'image/png': png })]);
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
  const run = (file: ImageFile) => (what: 'copy' | 'reveal' | 'open') => {
    const done = what === 'copy' ? copyImage(api, file.target).then(() => toast.show({ kind: 'info', text: 'Picture copied.' })) : what === 'reveal' ? ops.imageFileReveal(file.target) : ops.imageFileOpen(file.target);
    done.catch((e: unknown) => toast.show({ kind: 'error', text: words(e) }));
  };
  const menu = at ? <ContextMenu x={at.x} y={at.y} items={imageFileItems(at.file, run(at.file))} label="Picture" testId="image-file-menu" overDialog onClose={() => setAt(null)} /> : null;
  return { open, menu };
}
