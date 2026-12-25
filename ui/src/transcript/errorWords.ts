// What a failed turn's error row says. Helm's own errors are sentences and stand as they are; an
// error code or a server's raw answer becomes a sentence, with the original in the tooltip.

const KNOWN: [RegExp, string][] = [
  [/overloaded|\b529\b|\b503\b/i, 'is busy right now'],
  [/rate.?limit|usage limit|\b429\b/i, 'has reached its limit'],
  [/prompt is too long|context length|too many tokens/i, 'cannot hold a chat this long'],
  [/ECONN|ENOTFOUND|ETIMEDOUT|fetch failed|network|connection (error|reset|refused|closed)|socket/i, 'could not be reached'],
  [/\b5\d\d\b|internal server error/i, 'had a problem on its side'],
];

/** Codes, raw answers and program output: nothing a person can read. */
const RAW = /API Error|[{}]|\b[a-z]+_[a-z_]+\b|\b[45]\d\d\b|exit(ed)? (code|with)|\bat \S+:\d+|E[A-Z]{5,}|0x[0-9a-f]+/;
const MAX_WORDS = 200;

/** The row's sentence, and the raw text for its tooltip when the sentence stands in for it. */
export function errorWords(message: string | null | undefined, who: string): { text: string; raw?: string } {
  const raw = (message ?? '').trim();
  if (!raw) return { text: `${who} stopped with an error` };
  if (!RAW.test(raw) && raw.length <= MAX_WORDS) return { text: raw };
  const known = KNOWN.find(([re]) => re.test(raw));
  return { text: `${who} ${known ? known[1] : 'stopped with an error'}`, raw };
}
