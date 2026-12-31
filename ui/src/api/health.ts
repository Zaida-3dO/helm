// The Health snapshot: the rows of the Health place, made on the PC (host/crates/health) — what
// each surface says about itself, in plain words. The phone's app_health tool answers the same
// rows, with a reason that did not come from Helm replaced by a fixed sentence.

import type { Api } from './client.ts';

export type HealthIcon = 'link' | 'plane' | 'mic' | 'speaker' | 'server' | 'bolt' | 'mail' | 'clock' | 'alert';

/** The row's state word carries its colour; the four the host sends. */
export type HealthTone = 'ok' | 'danger' | 'warn' | 'plain';

export interface HealthRow {
  id: string;
  /** What the icon is: the page maps it to a glyph. */
  icon: HealthIcon;
  title: string;
  sub?: string;
  /** The state word at the right end. */
  meta: string;
  tone: HealthTone;
  /** Switched off or on hold: greyed, still readable. */
  off?: boolean;
  /** The Settings pane that fixes or checks it, when there is one. */
  pane?: string;
}

export interface HealthGroup {
  id: string;
  label: string;
  rows: HealthRow[];
}

export interface HealthSnapshot {
  /** Unix milliseconds, so the page writes them in its own clock. */
  checkedAt: number;
  /** The background services are the first group. */
  groups: HealthGroup[];
}

export function healthOps(api: Api) {
  return {
    snapshot: () => api<HealthSnapshot>('health_get', {}),
  };
}