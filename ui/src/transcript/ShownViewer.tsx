// The full-size viewer over a gallery's pictures, with the thumbnail standing in while the picture
// loads. It steps through the gallery by button, arrow key or swipe (ImageViewer).

import { useMemo } from 'react';
import { ImageViewer } from './ImageViewer.tsx';
import { peekShownThumb, useShownImage } from './shownImages.ts';

export interface ShownPicture {
  name: string;
  /** Its place in the stored set, when not every item there has a picture. */
  index?: number;
  width?: number;
  height?: number;
  /** Whether the file the picture came from is known (see the right-click menu). */
  hasFile?: boolean;
}

export function ShownViewer({
  chatId,
  galleryId,
  pictures,
  index,
  onIndex,
  onClose,
  remote = false,
}: {
  chatId: string;
  galleryId: string;
  pictures: ShownPicture[];
  index: number;
  onIndex: (i: number) => void;
  onClose: () => void;
  /** The chat runs on another PC: its files are there, so the menu offers only Copy image. */
  remote?: boolean;
}) {
  const at = pictures[index]?.index ?? index;
  const full = useShownImage(chatId, galleryId, at, false);
  const thumb = peekShownThumb(chatId, galleryId, at);
  const images = useMemo(() => pictures.map((p, i) => ({ key: `${galleryId}/${i}`, name: p.name, width: p.width, height: p.height, file: { target: { chatId, galleryId, index: p.index ?? i }, hasFile: p.hasFile, copyOnly: remote } })), [chatId, galleryId, pictures, remote]);
  return (
    <ImageViewer
      images={images}
      index={index}
      onIndex={onIndex}
      onClose={onClose}
      src={full.state === 'ready' ? full.url : thumb}
      state={full.state === 'ready' ? 'ready' : full.state === 'failed' && !thumb ? 'failed' : 'loading'}
      testId="shown-image-viewer"
      imageTestId="shown-image-full"
    />
  );
}
