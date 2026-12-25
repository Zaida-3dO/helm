// What a failed turn's error row says. Helm's own errors are sentences and stand as they are; an
// error code or a server's raw answer becomes a sentence, with the original kept to look at.

const KNOWN: [RegExp, string][] = [
  [/overloaded/i, 'is busy right now'],
  [/rate.?limit|usage limit/i, 'has reached its limit'],
  [/prompt is too long|context length|too many tokens/i, 'cannot hold a chat this long'],
  [/ECONN|ENOTFOUND|ETIMEDOUT|fetch failed|network|connection (error|reset|refused|closed)|socket/i, 'could not be reached'],
  [/internal server error/i, 'had a problem on its side'],
];

/** The answer's status number, only where the text says it is one: any other number is part of a sentence. */
const STATUS = /\b(?:API Error|status(?: code)?|HTTP)\W{0,3}([45]\d\d)\b/i;
const byStatus = (n: number) => (n === 529 || n === 503 ? 'is busy right now' : n === 429 ? 'has reached its limit' : n >= 500 ? 'had a problem on its side' : null);

/** Codes, raw answers and program output: nothing a person can read. */
const RAW = [
  /^API Error\b/i,
  STATUS,
  /^\s*\{|\{\s*"/,
  /^[a-z]+(?:_[a-z]+)+$/,
  /\bexit(?:ed)? (?:code|with)\b/i,
  /\bat \S+\.\w+:\d+/,
  /\bE(?:CONN[A-Z]+|HOSTUNREACH|NOTFOUND|TIMEDOUT|AI_AGAIN|NOENT|PERM|ACCES|BUSY|PIPE|EXIST|MFILE|NOSPC)\b/,
  /\b0x[0-9a-f]{4,}\b/i,
];
/** Longer than this it is program output, whatever it is made of. */
const MAX_WORDS = 400;

/** The row's sentence, and the raw text behind it when the sentence stands in for it. */
export function errorWords(message: string | null | undefined, who: string): { text: string; raw?: string } {
  const raw = (message ?? '').trim();
  if (!raw) return { text: `${who} stopped with an error` };
  if (raw.length <= MAX_WORDS && !RAW.some((re) => re.test(raw))) return { text: raw };
  const status = STATUS.exec(raw)?.[1];
  const known = (status && byStatus(Number(status))) || KNOWN.find(([re]) => re.test(raw))?.[1];
  return { text: `${who} ${known || 'stopped with an error'}`, raw };
}
