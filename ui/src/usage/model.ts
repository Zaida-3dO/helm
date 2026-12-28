// What the top-bar meter and Settings → Usage show, as plain data. Kept free of
// React so the rules are tested under node:test.

import type { LocalTrack, UsageSnapshot, UsageWindow } from '../api/usage.ts';

export type BarId = 'five_hour' | 'weekly';

export interface BarModel {
  id: BarId;
  label: string;
  short: string;
  /** 0 to 100, or null when the binary gave a reset time and no number. */
  pct: number | null;
  /** "56%", or "—" when there is no number. */
  text: string;
  /** Greyed: the reading is older than 15 minutes, or its window has already reset. */
  stale: boolean;
  tooltip: string;
}

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

/** "in 2d 3h", "in 4h 5m", "in 12m", "now". */
export function relativeFuture(ms: number, now: number): string {
  const d = ms - now;
  if (d <= 0) return 'now';
  if (d >= DAY) return `in ${Math.floor(d / DAY)}d ${Math.floor((d % DAY) / HOUR)}h`;
  if (d >= HOUR) return `in ${Math.floor(d / HOUR)}h ${Math.floor((d % HOUR) / MIN)}m`;
  return `in ${Math.max(1, Math.round(d / MIN))}m`;
}

/** "just now", "5 min ago", "2 h ago", "3 d ago". */
export function asOf(ms: number, now: number): string {
  const d = Math.max(0, now - ms);
  if (d < MIN) return 'just now';
  if (d < HOUR) return `${Math.floor(d / MIN)} min ago`;
  if (d < DAY) return `${Math.floor(d / HOUR)} h ago`;
  return `${Math.floor(d / DAY)} d ago`;
}

function clock(ms: number): string {
  return new Date(ms).toLocaleString(undefined, { weekday: 'short', hour: '2-digit', minute: '2-digit' });
}

/** "56%", or an em dash for a window with no reading (not "?", which reads as an error). */
export function percentText(pct: number | null | undefined): string {
  if (pct === null || pct === undefined) return '—';
  return `${Math.round(pct)}%`;
}

/** True when the window's reset time has passed: its number belongs to a window that is over. */
export function expired(w: UsageWindow | { resetsAt?: number }, now: number): boolean {
  return typeof w.resetsAt === 'number' && w.resetsAt <= now;
}

/** What a window says when the binary gave a reset time but no number. */
export const UNKNOWN_WINDOW = 'Usage unknown for this window';

type Numbered = { pct?: number | null };

/** The window's number as shown: "56%", or "—" for none. */
export function windowText(w: Numbered): string {
  return percentText(w.pct);
}

/** The bar's colour step, as the top bar shows it: amber from 70, red from 90. */
export function level(pct: number | null): 'low' | 'mid' | 'high' | 'unknown' {
  if (pct === null) return 'unknown';
  return pct >= 90 ? 'high' : pct >= 70 ? 'mid' : 'low';
}

/** "Read 5 min ago", or the unknown line for a window with no number to date. */
export function readLine(w: Numbered & { at: number }, now: number): string {
  return typeof w.pct === 'number' ? `Read ${asOf(w.at, now)}` : UNKNOWN_WINDOW;
}

/** "Asked 5 min ago": when Helm last asked Claude Code for a reading, or null until it has.
 * The numbers on show can be older than the ask — a merge keeps a number at the time it was read. */
export function askedLine(snap: UsageSnapshot | null, now: number): string | null {
  const at = snap?.askedAt;
  return typeof at === 'number' ? `Asked ${asOf(at, now)}` : null;
}

export function resetLine(w: { resetsAt?: number }, now: number): string {
  if (typeof w.resetsAt !== 'number') return 'Reset time unknown';
  return expired(w, now) ? 'Window has reset' : `Resets ${clock(w.resetsAt)} (${relativeFuture(w.resetsAt, now)})`;
}

/** The two top-bar bars, or none when there is no reading. */
export function bars(snap: UsageSnapshot | null, now: number): BarModel[] {
  const r = snap?.reading;
  if (!r) return [];
  const asked = askedLine(snap, now);
  const one = (id: BarId, label: string, short: string, w: UsageWindow | undefined): BarModel[] => {
    if (!w) return [];
    const stale = r.stale || expired(w, now);
    const has = typeof w.pct === 'number';
    const used = has ? `${label}: ${windowText(w)} used` : `${label}: ${UNKNOWN_WINDOW.toLowerCase()}`;
    const tooltip = [used, resetLine(w, now), has ? readLine(w, now) : '', has ? (asked ?? '') : '', stale ? 'Out of date' : ''].filter(Boolean).join('\n');
    return [{ id, label, short, pct: w.pct ?? null, text: windowText(w), stale, tooltip }];
  };
  return [...one('five_hour', '5-hour window', '5h', r.fiveHour), ...one('weekly', 'Weekly window', 'Wk', r.weekly)];
}

/**
 * What to add under the bars when the last read did not go well but numbers are still held (no
 * figures this time, a timeout…): the host's reason, which carries the numbers' age. Null when
 * all is well.
 */
export function readNote(snap: UsageSnapshot | null): string | null {
  if (!snap?.reading) return null;
  const { state, reason } = snap.readiness;
  return state === 'ready' && reason !== 'Plan usage is up to date.' ? reason : null;
}

/** The line the meter shows instead of bars when there is no reading: the readiness reason. */
export function emptyTitle(snap: UsageSnapshot | null): string {
  return snap?.readiness.reason ?? 'Reading plan usage…';
}

// ---- The Cost dialog (a chat's, or a folder's or project's) ----

/** "1,234,567". */
export function tokensText(n: number): string {
  return Math.round(n).toLocaleString('en-US');
}

/** A token count in a few characters: "950", "12.3k", "1.2M". */
export function compactTokensText(n: number): string {
  if (n >= 1_000_000) return `${Math.round(n / 100_000) / 10}M`;
  if (n >= 1_000) return `${Math.round(n / 100) / 10}k`;
  return String(Math.round(n));
}

/** What chats on local models used, beside the Claude figures: "Local: 1.2M tokens, about $4.10 on Sonnet". */
export function localText(l: Pick<LocalTrack, 'totalTokens' | 'wouldCostUsd' | 'comparedName'>): string {
  return `Local: ${compactTokensText(l.totalTokens)} tokens, about ${usdText(l.wouldCostUsd)} on ${l.comparedName}`;
}

/** "$1.23", "$0.004" under a cent, "$0.00" for nothing. */
export function usdText(n: number): string {
  if (n > 0 && n < 0.01) return `$${n.toFixed(3)}`;
  return `$${n.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

/** A share in percent: "12%", "4.5%", "<0.1%" for a sliver, "0%" for none. */
export function shareText(pct: number): string {
  if (pct <= 0) return '0%';
  if (pct < 0.1) return '<0.1%';
  return pct < 10 ? `${pct.toFixed(1)}%` : `${Math.round(pct)}%`;
}
