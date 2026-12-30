// A local model can write its tool call into the reply as text: `<tool_call>…</tool_call>` or
// `<function=…>…</function>`. Nothing ran, so the reader gets one plain line in place of the markup.

const BLOCK = /<tool_call>[\s\S]*?<\/tool_call>|<function=[\s\S]*?<\/function>|<\/?tool_call>/g;

/**
 * The words of a reply apart from a call written out at its start or its end; `call` is empty when
 * there is none. A reply with a code fence is explaining the format and is left as written.
 */
export function splitLeakedCall(text: string): { said: string; call: string } {
  const whole = { said: text, call: '' };
  if (!text.includes('<tool_call>') && !text.includes('<function=')) return whole;
  const t = text.trim();
  if (t.includes('```')) return whole;
  if (t.startsWith('<tool_call>') || t.startsWith('<function=')) return { said: '', call: t };
  if (!t.endsWith('</tool_call>') && !t.endsWith('</function>')) return whole;
  // The first opener from which nothing but calls is left.
  for (const m of t.matchAll(/<tool_call>|<function=/g)) {
    const tail = t.slice(m.index);
    if ((tail.includes('<function=') || tail.includes('"name"')) && !tail.replace(BLOCK, '').trim()) return { said: t.slice(0, m.index).trimEnd(), call: tail };
  }
  return whole;
}
