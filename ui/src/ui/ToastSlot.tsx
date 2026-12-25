// The notices on screen: top right of the main area, below the top bar.

import { useEffect, useRef, useSyncExternalStore, type ReactNode } from 'react';
import { SettingsText } from '../settings/SettingsText.tsx';
import { Button } from './controls.tsx';
import { IconArchive, IconCheck, IconSliders } from './icons.tsx';
import { Toast } from './misc.tsx';
import { toast, type LiveToast } from './toasts.ts';

function glyph(t: LiveToast): ReactNode {
  if (t.icon === 'archive') return <IconArchive size={16} />;
  if (t.icon === 'settings') return <IconSliders size={16} />;
  return t.tone === 'ok' || t.kind === 'restored' ? <IconCheck size={16} /> : undefined;
}

export function ToastSlotView() {
  const { shown, more } = useSyncExternalStore(toast.subscribe, toast.view);
  const slot = useRef<HTMLDivElement>(null);
  // A notice that goes takes the keyboard's focus with it without a word, so whether the notices are
  // still held is looked at again each time they change.
  useEffect(() => {
    if (!slot.current?.matches(':hover, :focus-within')) toast.hold(false);
  }, [shown]);
  if (shown.length === 0) return null;
  const close = (t: LiveToast, then?: () => void) => () => {
    toast.dismiss(t.id);
    then?.();
  };
  return (
    <div ref={slot} className="ui-toast-slot" data-testid="toast-slot" aria-live="polite" onPointerEnter={() => toast.hold(true)} onPointerLeave={() => toast.hold(false)} onFocus={() => toast.hold(true)} onBlur={() => toast.hold(false)}>
      {shown.map((t) => (
        <Toast
          key={t.id}
          kind={t.kind}
          testId="notice"
          tone={t.kind === 'error' ? 'danger' : (t.tone ?? (t.kind === 'restored' ? 'ok' : 'plain'))}
          icon={glyph(t)}
          detail={t.detail}
          onOpen={t.open && close(t, t.open)}
          action={t.action && { label: t.action.label, hint: t.action.hint, onClick: close(t, t.action.run) }}
          onDismiss={close(t)}
        >
          {t.open ? t.text : <SettingsText text={t.text} />}
        </Toast>
      ))}
      {more > 0 && (
        <div className="ui-toast-rest">
          and {more} more
          <Button variant="text" onClick={() => toast.dismissAll()}>
            Close all
          </Button>
        </div>
      )}
    </div>
  );
}
