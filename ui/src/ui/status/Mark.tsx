// A row's marks: each in a place of its own, 20 px square, 4 px apart. The status stands in the right
// one; a flag stands left of it, and in the right one when it is alone.

import type { HTMLAttributes, ReactNode } from 'react';

/** What a flag says: this one asks the user something, or it may be stuck. */
export const FLAG_TONE = { asks: 'accent', stuck: 'warn' } as const;

export function Mark({ label, tone, children, ...rest }: { label: string; tone?: 'accent' | 'warn' | 'danger'; children: ReactNode } & Omit<HTMLAttributes<HTMLSpanElement>, 'role' | 'title'>) {
  return (
    <span className="ui-mark" role="img" aria-label={label} title={label} data-tone={tone} {...rest}>
      {children}
    </span>
  );
}

export function Marks({ children }: { children: ReactNode }) {
  return <span className="ui-marks">{children}</span>;
}
