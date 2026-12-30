// Redaction of resolved secrets. Every header and env value the host resolved for a
// server joins that server's set; anything a server sends back (tool names, descriptions,
// schemas, results, errors) passes through here before it reaches the model or the UI.
// A caller may keep a handle a server hands out on purpose (a browser lease key), so it
// passes the shape rules intact — but never a credential Helm resolved: exact secrets are
// always replaced first, and a kept string equal to one is not kept.

export const REDACTED = "[redacted]";

/** Secrets shorter than this are not redacted: replacing "a" everywhere would wreck output. */
const MIN_SECRET = 4;

/*
 * Shape-based redaction, for secrets Helm never resolved (a token a tool prints from its own
 * config, say). The rule is deliberately narrow, so ordinary output survives:
 *  - a long run (32 or more characters of base64, base64url or hex) is redacted only when it sits
 *    right after a keyword: token, key, secret, password, authorization, bearer, api_key or apikey
 *    (any case), separated by ":", "=" or a space, with optional quotes. A bare 40- or 64-character
 *    hex run is never touched on its own, so git commit ids and file hashes stay readable.
 *  - well-known prefixed tokens are redacted wherever they appear: sk-..., ghp_/gho_/ghu_/ghs_/ghr_
 *    and github_pat_..., xoxa-/xoxb-/xoxp-..., AKIA... and JWTs (eyJ... with two dots).
 *  - a run that is not glued to its keyword is caught when it follows soon after: the first run of
 *    32 or more characters of letters, digits, "-" and "_" (at least one letter and one digit)
 *    within a short distance after a credential keyword (token, key, secret, authorization, bearer,
 *    and credential-style names such as access_token) at a word boundary, in the same clause: a
 *    quote that ends a JSON string, a comma, a brace, a bracket, a semicolon or the end of a
 *    sentence closes it. Only that one run is taken, and never a canonical UUID, a bare 40- or
 *    64-character hex run (a commit id, a file hash) or a run right after "/" or "\" (a path
 *    segment): ids a tool hands out for the next call stay usable. The same exclusions as above
 *    hold (a paging word's "token" is not a keyword, "monkey" does not hand its "key" on). A bare
 *    40- or 64-character hex run is taken here only when the words before it state it as the value
 *    (they end in ":", "=", "is" or "was").
 *  - a run alone on its line is redacted when the line before it (blank lines aside) holds such a
 *    keyword, a bare hex run included: a secret printed under its label. A lone commit id with no
 *    keyword above it stays.
 */
/*
 * The keyword only counts as a name of its own or as the end of a credential-style name
 * (access_token, refresh_token, client_secret, api_key, x-api-key): the whole name starts at a
 * word boundary, so "monkey" no longer hands its "key" to the next run. Paging and cursor words
 * (pageToken, page_token, sync token, continuation token...) are not credentials, so a name
 * after page/next/sync/continuation/cursor is left alone. A run may hold "/" only after
 * authorization or bearer (where URLs and opaque strings legitimately carry one); after any
 * other keyword a "key src/some/long/path" is a path, not a secret.
 */
const NAME_TAIL = String.raw`(?:(?:access|refresh|client|session|x-api|api)[-_])?`;
const AUTH_KW = String.raw`(?:authorization|bearer)`;
const OTHER_KW = String.raw`(?:passwd|password|api[-_]?key|apikey|secret|token|key)`;
const NOT_PAGING = String.raw`(?<![-\w])(?<!page )(?<!next )(?<!sync )(?<!continuation )(?<!cursor )`;
const KEYWORD_RUN = new RegExp(
  // authorization/bearer: the value may hold "/" (opaque strings do); after any other keyword
  // it may not, unless the value is introduced by "bearer". Each branch captures the keyword
  // name and separator; the run after it is replaced.
  NOT_PAGING +
    "(" +
    NAME_TAIL +
    AUTH_KW +
    String.raw`["']?(?:\s*[:=]\s*|\s+)["']?(?:bearer\s+)?)[A-Za-z0-9+/=-]{32,}` +
    "|" +
    NOT_PAGING +
    "(" +
    NAME_TAIL +
    OTHER_KW +
    String.raw`["']?(?:\s*[:=]\s*|\s+)["']?bearer\s+)[A-Za-z0-9+/=-]{32,}` +
    "|" +
    NOT_PAGING +
    "(" +
    NAME_TAIL +
    OTHER_KW +
    String.raw`["']?(?:\s*[:=]\s*|\s+)["']?)[A-Za-z0-9+_-]{32,}`,
  "gi",
);
const PREFIXED = new RegExp(
  String.raw`\b(?:` +
    [
    String.raw`sk-[A-Za-z0-9_-]{20,}`,
    String.raw`gh[pousr]_[A-Za-z0-9]{30,}`,
    String.raw`github_pat_[A-Za-z0-9_]{30,}`,
    String.raw`xox[abp]-[A-Za-z0-9-]{10,}`,
    String.raw`AKIA[0-9A-Z]{16}`,
    String.raw`eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]*`,
    ].join("|") +
    ")",
  "g",
);

// The keyword of the late rule: the same word-boundary and paging exclusions as above, over the
// credential keywords a reply or a tool output tends to name in words ("the token for the job is
// ...").
const LATE_KEYWORD = new RegExp(
  NOT_PAGING +
    String.raw`(?:(?:access|refresh|client|session|x-api|api)[-_])?(?:token|key|secret|authorization|bearer)` +
    String.raw`(?![A-Za-z0-9_-])`,
  "gi",
);
// A secret-shaped run: base64 and base64url letters, digits, "+", "-", "_" and padding. Neither
// kind of slash is in the set.
const LATE_RUN = /[A-Za-z0-9_+-]{32,}={0,2}/;
// The words that state what follows as the value.
const STATES = /(?:[:=]|\b(?:is|was))\s*["'`]?$/i;
// A line that is one run and nothing else, bar indentation, a list or quote mark and quotes.
const ALONE = /^(\s*(?:[-*>]\s+)?["'`]?)([A-Za-z0-9+/_-]{32,}={0,2})(["'`]?\s*)$/;
// How far after its keyword a run may start and still be the keyword's value.
const LATE_REACH = 40;
// What closes the keyword's clause: the end of a JSON string (a quote before ":", ",", "}" or
// "]"), a comma, a semicolon, a brace or bracket, or a full stop that ends a sentence.
const CLAUSE_END = /"\s*[:,}\]]|[,;{}[\]]|\.(?:\s|$)/;
// Ids that are handed out to be used again, never secrets by shape alone.
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const BARE_HEX = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i;

const mixed = (value: string): boolean => /[A-Za-z]/.test(value) && /[0-9]/.test(value);

/** The line with its run redacted, when it is only a run and may be a secret. */
function redactAlone(line: string): string {
  const [, lead, value, tail] = ALONE.exec(line) ?? [];
  if (value === undefined || !mixed(value) || UUID.test(value)) return line;
  // A slash makes it a path, unless the run also carries what only base64 does.
  if (value.startsWith("/") || (value.includes("/") && !/[+=]/.test(value))) return line;
  return `${lead}${REDACTED}${tail}`;
}

/** Redacts the one secret-shaped run that follows a credential keyword in its clause, or that stands alone under one. */
function redactLateRuns(text: string): string {
  let above = "";
  return text
    .split("\n")
    .map((original) => {
      LATE_KEYWORD.lastIndex = 0;
      const labelled = LATE_KEYWORD.test(above);
      if (original.trim() !== "") above = original;
      const line = labelled ? redactAlone(original) : original;
      let out = "";
      let from = 0;
      LATE_KEYWORD.lastIndex = 0;
      for (let k = LATE_KEYWORD.exec(line); k; k = LATE_KEYWORD.exec(line)) {
        const after = k.index + k[0].length;
        if (after < from) continue;
        let clause = line.slice(after);
        const close = CLAUSE_END.exec(clause);
        if (close) clause = clause.slice(0, close.index);
        const run = LATE_RUN.exec(clause);
        if (!run || run.index > LATE_REACH) continue;
        const value = run[0];
        const before = run.index > 0 ? clause[run.index - 1] : "";
        if (!mixed(value) || before === "/" || before === "\\" || UUID.test(value)) continue;
        if (BARE_HEX.test(value) && !STATES.test(clause.slice(0, run.index))) continue;
        const at = after + run.index;
        out += line.slice(from, at) + REDACTED;
        from = at + value.length;
        LATE_KEYWORD.lastIndex = from;
      }
      return out + line.slice(from);
    })
    .join("\n");
}

/**
 * Redacts secret-looking runs by shape (see the rule above). `mixedOnly`, for output that is often
 * source code, leaves a run glued to its keyword alone unless it holds both letters and digits, so
 * a long identifier stays readable.
 */
export function redactShapes(text: string, { mixedOnly = false }: { mixedOnly?: boolean } = {}): string {
  return redactLateRuns(
    text
      .replace(KEYWORD_RUN, (m, auth: string, credBearer: string, cred: string) => {
        const name = auth ?? credBearer ?? cred ?? "";
        return mixedOnly && !mixed(m.slice(name.length)) ? m : `${name}${REDACTED}`;
      })
      .replace(PREFIXED, REDACTED),
  );
}

export class Redactor {
  private secrets: string[];
  private readonly set = new Set<string>();

  constructor(secrets: Iterable<string>) {
    for (const s of secrets) this.collect(s);
    this.sort();
  }

  private collect(s: string): void {
    if (typeof s !== "string" || s.length < MIN_SECRET) return;
    this.set.add(s);
    // A secret may come back JSON- or URL-encoded inside text.
    const json = JSON.stringify(s).slice(1, -1);
    if (json !== s) this.set.add(json);
    const url = encodeURIComponent(s);
    if (url !== s) this.set.add(url);
  }

  private sort(): void {
    // Longest first, so a secret that contains another is replaced whole.
    this.secrets = [...this.set].sort((a, b) => b.length - a.length);
  }

  /** Adds a secret learned while running (a refreshed token), rebuilding the set. */
  add(secret: string): void {
    if (this.set.has(secret)) return;
    this.collect(secret);
    this.sort();
  }

  get empty(): boolean {
    return this.secrets.length === 0;
  }

  /** True when `text` contains any secret. */
  reveals(text: string): boolean {
    return this.secrets.some((s) => text.includes(s));
  }

  /**
   * The text with every resolved secret replaced and every secret-shaped run redacted.
   * `keep` is for handles the server hands out on purpose (a browser lease key): each kept
   * string of at least 32 characters skips the shape rules only. It never skips the exact
   * secret pass above, and a kept string that equals a resolved secret is not kept at all.
   */
  text(text: string, keep: readonly string[] = []): string {
    let out = text;
    for (const s of this.secrets) if (out.includes(s)) out = out.split(s).join(REDACTED);
    if (keep.length === 0) return redactShapes(out);
    // Placeholder each kept run, run the shape rules over the rest, then put them back.
    // Longest first, so one kept string cannot split another.
    const marks: { at: string; value: string }[] = [];
    for (const i of [...keep.keys()].sort((a, b) => keep[b]!.length - keep[a]!.length)) {
      const k = keep[i]!;
      if (k.length < 32 || this.reveals(k) || this.secrets.some((s) => s.includes(k)) || !out.includes(k)) continue;
      // NUL-bounded markers: no ordinary server output contains them.
      const at = `\u0000K${i}\u0000`;
      out = out.split(k).join(at);
      marks.push({ at, value: k });
    }
    out = redactShapes(out);
    for (const m of marks) out = out.split(m.at).join(m.value);
    return out;
  }

  /**
   * Deep copy with every string redacted. Object keys that would reveal a secret are dropped
   * (a schema key is structure, so it cannot be rewritten into something meaningful).
   */
  value<T>(v: T): T {
    return this.walk(v, 0) as T;
  }

  private walk(v: unknown, depth: number): unknown {
    if (depth > 64) return null;
    if (typeof v === "string") return this.text(v);
    if (Array.isArray(v)) return v.map((x) => this.walk(x, depth + 1));
    if (v && typeof v === "object") {
      const out: Record<string, unknown> = {};
      for (const [k, x] of Object.entries(v as Record<string, unknown>)) {
        if (this.reveals(k)) continue;
        out[k] = this.walk(x, depth + 1);
      }
      return out;
    }
    return v;
  }
}
