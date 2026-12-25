// Notices name the page that fixes them ("Settings → MCP"). This finds those names, so the reader
// can press them.

export interface TextPart {
  text: string;
  /** The Settings page this part names. */
  pane?: string;
}

const START = /Settings (?:→|>) (?:Chat & agents (?:→|>) )?/g;

export function settingsParts(text: string, panes: readonly { id: string; title: string }[]): TextPart[] {
  const longestFirst = [...panes].sort((a, b) => b.title.length - a.title.length);
  const parts: TextPart[] = [];
  let from = 0;
  for (const m of text.matchAll(START)) {
    const rest = text.slice(m.index + m[0].length);
    const pane = longestFirst.find((p) => rest.startsWith(p.title) && !/^[\p{L}\p{N}]/u.test(rest.slice(p.title.length)));
    if (!pane) continue;
    if (m.index > from) parts.push({ text: text.slice(from, m.index) });
    from = m.index + m[0].length + pane.title.length;
    parts.push({ text: text.slice(m.index, from), pane: pane.id });
  }
  if (from < text.length) parts.push({ text: text.slice(from) });
  return parts;
}
