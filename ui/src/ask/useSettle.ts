// The guard on every button that answers. A click counts only when the button has stayed where it
// is for 400 ms (settle.ts), and only when a person made it: a scripted click answers nothing
// outside dev builds. Anything that can move the card starts the wait over.

import { useCallback, useEffect, useMemo, useRef, type MouseEvent, type RefObject } from 'react';
import { SettleGate, type Rect } from './settle.ts';

function rectOf(el: Element): Rect {
  const b = el.getBoundingClientRect();
  return { x: b.x, y: b.y, width: b.width, height: b.height };
}

export interface Settle {
  /** The card. `data-settled` says on it when its buttons count. */
  box: RefObject<HTMLDivElement | null>;
  /** Marks a button that answers. */
  slot: (id: string) => (el: HTMLElement | null) => void;
  /** Whether this click on the slot counts. */
  counts: (e: MouseEvent, id: string) => boolean;
}

/** `step` changes when the card's content does (another request, the next question). */
export function useSettle(step: string): Settle {
  const box = useRef<HTMLDivElement>(null);
  const slots = useRef(new Map<string, HTMLElement>());
  const refs = useRef(new Map<string, (el: HTMLElement | null) => void>());
  const gate = useRef(new SettleGate(performance.now()));

  useEffect(() => {
    const reset = () => gate.current.reset(performance.now());
    reset();
    let raf = 0;
    const tick = () => {
      const now = performance.now();
      const rects = new Map<string, Rect>();
      for (const [id, el] of slots.current) rects.set(id, rectOf(el));
      gate.current.frame(now, rects);
      const settled = rects.size > 0 && [...rects].every(([id, r]) => gate.current.canDecide(id, now, r));
      box.current?.setAttribute('data-settled', String(settled));
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    const onVisible = () => {
      if (document.visibilityState === 'visible') reset();
    };
    const el = box.current;
    const ro = new ResizeObserver(reset);
    if (el) ro.observe(el);
    window.addEventListener('resize', reset);
    document.addEventListener('visibilitychange', onVisible);
    el?.addEventListener('scroll', reset, true);
    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
      window.removeEventListener('resize', reset);
      document.removeEventListener('visibilitychange', onVisible);
      el?.removeEventListener('scroll', reset, true);
    };
  }, [step]);

  const slot = useCallback((id: string) => {
    let f = refs.current.get(id);
    if (!f) {
      f = (el) => void (el ? slots.current.set(id, el) : slots.current.delete(id));
      refs.current.set(id, f);
    }
    return f;
  }, []);
  const counts = useCallback((e: MouseEvent, id: string) => {
    if (!e.isTrusted && !import.meta.env.DEV) return false;
    const el = slots.current.get(id);
    return !!el && gate.current.canDecide(id, performance.now(), rectOf(el));
  }, []);
  return useMemo(() => ({ box, slot, counts }), [slot, counts]);
}
