/** How near the end of the transcript still counts as being at it, in pixels. */
const END_SLACK = 24;

/**
 * The message the reader is on, for coming back to it: the one a jump would have put where it is, a
 * third of the way down. Null at the end of the chat (`complete`: its newest rows are loaded).
 * `landed`, the message a jump brought them to, stands until they scroll.
 */
export function readingRow(box: HTMLElement | null, complete: boolean, landed: number | null): string | null {
  const el = box?.querySelector<HTMLElement>('[data-testid="transcript"]');
  if (landed !== null && el?.dataset.held) return String(landed);
  if (!el || (complete && el.scrollHeight - el.scrollTop - el.clientHeight < END_SLACK)) return null;
  const line = el.getBoundingClientRect().top + el.clientHeight / 3 + 1;
  let at: string | null = null;
  for (const row of el.querySelectorAll<HTMLElement>('[data-row-id]')) {
    if (at !== null && row.getBoundingClientRect().top > line) break;
    at = row.dataset.rowId ?? at;
  }
  return at;
}
