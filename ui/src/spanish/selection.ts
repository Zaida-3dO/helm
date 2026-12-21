// What the Translate button in the selected-text toolbar asks for. The direction follows where the
// selection is: inside a message shown in Spanish it goes to English, anywhere else into Spanish.

/** The most characters the host translates in one selection. */
export const SPAN_MAX_CHARS = 2_000;

export type SpanRequest = { ok: true; to: 'en' | 'es'; text: string } | { ok: false; error: string };

export function spanRequest(selected: string, inSpanishBody: boolean): SpanRequest {
  const text = selected.replace(/\s+/g, ' ').trim();
  if (!text) return { ok: false, error: 'Select some text to translate.' };
  if (text.length > SPAN_MAX_CHARS) return { ok: false, error: `Select at most ${SPAN_MAX_CHARS.toLocaleString('en-US')} characters at a time.` };
  return { ok: true, to: inSpanishBody ? 'en' : 'es', text };
}

/** Whether a node of the page sits inside a message body shown in Spanish. */
export function inSpanishBody(node: Node | null): boolean {
  const el = node instanceof Element ? node : (node?.parentElement ?? null);
  return readsAsSpanish(el);
}

/**
 * Whether an element shows Spanish: inside a Spanish body, but not inside the English it
 * carries along (the "Detalles (en inglés)" fold, marked `data-es-original`), which translates
 * into Spanish like any other English on the page.
 */
export function readsAsSpanish(el: Pick<Element, 'closest'> | null): boolean {
  if (!el || el.closest('[data-es-original]')) return false;
  return !!el.closest('[data-es-body]');
}
