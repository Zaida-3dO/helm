// What a picture chat's composer adds: a count of how many pictures each message makes, and the
// chip that says the next round starts from a picture ("Edit this" on a picture, or one attached).

import { useEffect, useMemo } from 'react';
import { pictureOps } from '../api/ops.ts';
import { useShell } from '../shell/context.ts';
import { ShownThumb } from '../transcript/GalleryCard.tsx';
import { Button } from '../ui/controls.tsx';
import { IconX } from '../ui/icons.tsx';
import { toast } from '../ui/index.ts';
import { pickReference, putPictureState, rereadPictureState, usePictureFailure, usePictureState, words } from './pictureState.ts';

/**
 * How many pictures each message makes: one pill with a step each way. A new chat that has not
 * started passes `chatId` null and sets the count its first message will use.
 */
export function PictureCount({ chatId }: { chatId: string | null }) {
  const { api } = useShell();
  const ops = useMemo(() => pictureOps(api), [api]);
  const state = usePictureState(chatId);
  const failure = usePictureFailure(chatId);
  useEffect(() => {
    if (chatId !== null) rereadPictureState(api, chatId);
  }, [api, chatId]);
  if (!state) {
    // Say why there is no count: the first sentence in the pill, all of it on hover.
    return failure ? (
      <span className="picture-count" title={failure} data-testid="picture-count-unavailable" style={{ padding: '3px 8px' }}>
        {failure.split('. ')[0]}
      </span>
    ) : null;
  }
  const key = chatId ?? '';
  const set = (count: number) => {
    if (count === state.count) return;
    putPictureState(key, { ...state, count });
    ops
      .setCount(chatId, count)
      .then((s) => putPictureState(key, { ...state, ...s }))
      .catch((e: unknown) => {
        // Read what the host holds rather than putting back the state this click started from,
        // which would undo a later click that went through.
        ops
          .state(chatId)
          .then((s) => putPictureState(key, s))
          .catch(() => putPictureState(key, state));
        toast.show({ kind: 'error', text: words(e) });
      });
  };
  const title = `Pictures per message: ${state.count}`;
  return (
    <span className="picture-count" role="group" aria-label="Pictures per message" title={title} data-testid="picture-count" data-count={state.count}>
      <Button variant="icon" className="picture-count-step" label="Fewer pictures" title="Fewer pictures per message" data-testid="picture-count-down" disabled={state.count <= state.min} onClick={() => set(state.count - 1)}>
        −
      </Button>
      <span className="picture-count-value" data-testid="picture-count-value" aria-live="polite">
        {state.count} {state.count === 1 ? 'picture' : 'pictures'}
      </span>
      <Button variant="icon" className="picture-count-step" label="More pictures" title="More pictures per message" data-testid="picture-count-up" disabled={state.count >= state.max} onClick={() => set(state.count + 1)}>
        +
      </Button>
    </span>
  );
}

/** "Starting from this picture", for a picture picked with "Edit this", with a button to let it go. */
export function PictureReference({ chatId }: { chatId: string }) {
  const { api } = useShell();
  const state = usePictureState(chatId);
  const ref = state?.reference;
  if (!ref) return null;
  return (
    <div className="picture-reference" data-testid="picture-reference">
      <ShownThumb chatId={chatId} galleryId={ref.galleryId} index={ref.index} label="The picture the next one starts from" className="picture-reference-thumb" />
      <span className="picture-reference-text">Starting from this picture</span>
      <button type="button" className="picture-reference-x" aria-label="Start from scratch instead" title="Start from scratch instead" data-testid="picture-reference-clear" onClick={() => void pickReference(api, chatId, ref.galleryId, null)}>
        <IconX size={11} strokeWidth={2.4} />
      </button>
    </div>
  );
}
