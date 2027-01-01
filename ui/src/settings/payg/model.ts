// The pure parts of Settings → Pay as you go.

import type { PaidView } from '../../api/paid.ts';
import { usdText } from '../../usage/model.ts';

export const MAX_LIMIT_USD = 1000;

/** A limit as people write it: "$25", "$12.50". */
export function limitText(usd: number): string {
  return Number.isInteger(usd) ? `$${usd.toLocaleString('en-US')}` : usdText(usd);
}

/** The typed limit in US dollars, or null when it is not an amount from 0 to 1,000 ("$25", "12.50"). */
export function parseLimit(typed: string): number | null {
  const t = typed.trim().replace(/^\$\s*/, '');
  if (!/^\d+(?:\.\d{1,2})?$/.test(t)) return null;
  const n = Number(t);
  return n <= MAX_LIMIT_USD ? n : null;
}

/** "$3.20 of $25 spent this month", and what work still running has set aside. */
export function spentText(v: Pick<PaidView, 'spentUsd' | 'monthlyLimitUsd' | 'reservedUsd'>): string {
  const held = v.reservedUsd > 0 ? `, ${usdText(v.reservedUsd)} held for work still running` : '';
  return `${usdText(v.spentUsd)} of ${limitText(v.monthlyLimitUsd)} spent this month${held}`;
}

/** What one spend cost; one worked out from the list price says "about". */
export function spendPrice(s: Pick<PaidView['recent'][number], 'usd' | 'estimated'>): string {
  return `${s.estimated ? 'about ' : ''}${usdText(s.usd)}`;
}
