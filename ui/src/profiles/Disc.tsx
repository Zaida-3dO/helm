// A profile's disc: its colour with its initial.

import { initialOf } from './model.ts';

/** The profile's disc: its colour with its initial. `second` draws the choose-a-profile screen's
 *  avatar in the app's second colour at the dialog's corner, not the profile's own. */
export function ProfileDisc({ name, colour, size = 18, second }: { name: string; colour: string; size?: number; second?: boolean }) {
  return (
    <span
      className={`pf-disc${second ? ' second' : ''}`}
      aria-hidden="true"
      style={{ ...(second ? {} : { background: colour }), width: size, height: size, fontSize: Math.round(size * 0.55) }}
    >
      {initialOf(name)}
    </span>
  );
}
