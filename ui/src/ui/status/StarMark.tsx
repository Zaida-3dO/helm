// The completion star: a result nobody has opened yet. Eight points, flat, in the second colour, so it
// reads at the size of a row's mark.

import { polygonPath, starPoints } from './geometry.ts';

export interface StarMarkProps {
  /** Box size in px. */
  size?: number;
  label?: string;
}

/** Long tips on the axes, shorter on the diagonals. */
const STAR_D = polygonPath(starPoints(12, 12, 8, [11.5, 7.5], 4));

export function StarMark({ size = 18, label }: StarMarkProps) {
  return (
    <svg className="ui-star" viewBox="0 0 24 24" width={size} height={size} focusable="false" role={label ? 'img' : undefined} aria-label={label} aria-hidden={label ? undefined : true}>
      <path d={STAR_D} />
    </svg>
  );
}
