// A password manager's share link, caught in the composer before the draft, the suggestions or a
// saved file see it: whoever holds such a link holds the password. The host matches the same
// links (host/crates/core/src/share_link.rs); both are checked against loginLink.examples.json.

/** What stands where a link was. */
export const PLACEHOLDER = '[login link kept by Helm]';

/** A line break inside a link, as a wrapped one has, with the spaces around it. */
const GAP = String.raw`(?:[ \t]*[\r\n][ \t\r\n]*)?`;
const each = (chars: string) => [...chars].map((c) => (/[.]/.test(c) ? `\\${c}` : c)).join(GAP);
// Without its scheme, the host must not be the tail of another name or address.
const START = `(?:${each('https://')}${GAP}|(?<![a-z0-9./-]))`;
const LINK = new RegExp(
  `${START}${each('share.dashlane.com/')}((?:${GAP}[0-9a-f-]){36})${GAP}(?:#|%${GAP}2${GAP}3)((?:${GAP}[0-9a-f]){128})`,
  'gi',
);

/** `text` with each link replaced by the placeholder, and the links; null when it holds none. */
export function redactLinks(text: string): { text: string; links: string[] } | null {
  const links: string[] = [];
  const out = text.replace(LINK, (_, id: string, key: string) => {
    links.push(`https://share.dashlane.com/${id.replace(/\s/g, '')}#${key.replace(/\s/g, '')}`);
    return PLACEHOLDER;
  });
  return links.length ? { text: out, links } : null;
}

/** The links a paste holds, in its words or behind them in its HTML. */
export function pasteLinks(plain: string, html: string): { text: string; links: string[] } | null {
  const words = redactLinks(plain);
  const behind = redactLinks(html)?.links ?? [];
  const links = [...new Set([...(words?.links ?? []), ...behind])];
  if (!links.length) return null;
  // A link only in the HTML sat behind a label: the label stays, and the chip says it was kept.
  return { text: words?.text ?? `${plain} ${PLACEHOLDER}`, links };
}
