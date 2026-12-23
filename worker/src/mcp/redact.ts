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
 *  - a run that is not glued to its keyword is caught per line: a run of 32 or more characters of
 *    letters, digits, "-" and "_" that holds at least one letter and one digit is redacted when a
 *    credential keyword (token, key, secret, authorization, bearer, and credential-style names
 *    such as access_token) sits at a word boundary earlier on the same line. The same exclusions
 *    hold (a paging word's "token" is not a keyword, "monkey" does not hand its "key" on), the
 *    run's character set holds neither kind of slash, so a path survives it, and a lone commit id
 *    stays readable because no keyword names it and a single-kind run is no secret.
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

// The keyword of the per-line rule: the same word-boundary and paging exclusions as above, over
// the credential keywords a reply or a tool output tends to name in words ("the token for the
// job is ...").
const LATE_KEYWORD = new RegExp(
  NOT_PAGING +
    String.raw`(?:(?:access|refresh|client|session|x-api|api)[-_])?(?:token|key|secret|authorization|bearer)` +
    String.raw`(?![A-Za-z0-9_-])`,
  "i",
);
// A secret-shaped run: base64url letters, digits, "-" and "_". Neither kind of slash is in the
// set, so a path never matches; the callback below also asks for a letter and a digit, so a long
// single-kind word (or a bare commit id of one kind) is left alone.
const LATE_RUN = /[A-Za-z0-9_-]{32,}/g;

/** Redacts a secret-shaped run that sits after a credential keyword earlier on the same line. */
function redactLateRuns(text: string): string {
  return text
    .split("\n")
    .map((line) => {
      const keyword = LATE_KEYWORD.exec(line);
      if (!keyword) return line;
      const after = keyword.index + keyword[0].length;
      return (
        line.slice(0, after) +
        line
          .slice(after)
          .replace(LATE_RUN, (run) => (/[A-Za-z]/.test(run) && /[0-9]/.test(run) ? REDACTED : run))
      );
    })
    .join("\n");
}

/** Redacts secret-looking runs by shape (see the rule above). */
export function redactShapes(text: string): string {
  return redactLateRuns(
    text
      .replace(KEYWORD_RUN, (_m, auth: string, credBearer: string, cred: string) => {
        const name = auth ?? credBearer ?? cred ?? "";
        return `${name}${REDACTED}`;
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
