// The Library's pictures: previews for the grid and the drawer are kept after their tile scrolls
// away, and the full picture is fetched only for the one in the viewer. Both come from the host
// as bytes (the copy on this computer, fetched from the hub when it is not here yet).

import { useMemo } from 'react';
import { useShell } from '../shell/context.ts';
import { UrlCache } from '../transcript/messageImages.ts';
import { revokeUrl, useBlobUrl, type Loaded } from '../transcript/useBlobUrl.ts';
import { libraryOps } from './api.ts';

const previewUrls = new UrlCache(160, revokeUrl);
const imageUrls = new UrlCache(8, revokeUrl);

/** The key of an item's preview: it changes when a preview arrives after the item did. */
function previewKey(id: string, preview: boolean | undefined): string {
  return `${id}${preview === undefined ? '' : preview ? '/p' : '/n'}`;
}

/** The cached preview's URL, if it was fetched already (the viewer shows it while the picture loads). */
export function peekLibraryPreview(id: string, preview?: boolean): string | null {
  return previewUrls.peek(previewKey(id, preview)) ?? null;
}

/** An item's small preview picture. */
export function useLibraryPreview(id: string, preview?: boolean): Loaded {
  const { api } = useShell();
  const ops = useMemo(() => libraryOps(api), [api]);
  return useBlobUrl(previewKey(id, preview), previewUrls, () => ops.preview(id));
}

/** An item's full picture (the readable copy, or the original when the window can show it). */
export function useLibraryImage(id: string): Loaded {
  const { api } = useShell();
  const ops = useMemo(() => libraryOps(api), [api]);
  return useBlobUrl(id, imageUrls, () => ops.image(id));
}
