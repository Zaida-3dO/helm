// The clock for a list that changes with elapsed time and not with an event: a message that has
// waited long enough to offer Send again appears on the next tick, with nothing else happening.

import { useEffect, useState } from 'react';

/** The current time in ms, refreshed every `every` ms while `active` (and read once when it turns on). */
export function useNowTick(active: boolean, every = 5000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), every);
    return () => clearInterval(t);
  }, [active, every]);
  return now;
}
