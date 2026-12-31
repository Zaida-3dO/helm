// Helm's own browser: what the worker does when the broker's answer says a person is needed.
//
// The broker runs the user's own browser. Some steps stay the person's — a sign-in, or a
// consequential step on their attached browser, which comes back as `attached.needs_owner`. When
// that happens the chat's worker:
// - files the chat's attention item (a plain human sentence, and the site's host when it saw
//   the navigation) so the chat lists under "needs you" on the PC and over the device link, and
// - asks with "Done" / "Not yet": the host puts that ask only where the person is — Telegram
//   when they last showed up there or are away from the PC; nowhere extra while they sit at it.
//   The tap comes back to the chat as a note; the agent then calls `browser_sign_in` with
//   action "done" for the same lease and carries on.
// - keeps the broker lease alive in the meantime: `browser_status` with the lease key is the
//   renew verb, and a person away from the PC should not lose their tab to a lapse. The hold
//   ends when that lease is marked done or released, when the cap passes, or when the worker
//   exits; the cap sits above the broker's longest sign-in wait, so a real wait is always held.
// - watches the tab during a sign-in, with no model: when its address leaves the sign-in pages
//   and stays off them, the host tells the chat the person is through (see `SignInWatch`).
// - gives back, when a turn ends, every tab nobody is waiting on, so a chat that forgot to
//   release leaves nothing open in the person's browser.
//
// The rules engage only for Helm's own broker: a server created from the browser preset, or
// one carrying the broker's own id (see `isBrokerServer`). A configured server whose tools
// merely share the broker's names never drives Helm's phone path.

import { readFileSync } from "node:fs";
import type { Json } from "./types.ts";

/** The preset id of the built-in browser server (the host's presets.rs keeps the same string). */
export const BROKER_PRESET = "browser_broker";

/**
 * Whether a resolved server is Helm's own broker: created from the browser preset, or a
 * hand-saved stdio entry that carries the broker's own id with no preset filled in (the host
 * fills it in when it reads the stored config; this is the second net for an older line). A
 * server that merely names its tools like the broker keeps another id and never drives the
 * phone path or the lease-key keeping.
 */
export function isBrokerServer(s: { id: string; preset?: string; transport: string }): boolean {
  return s.preset === BROKER_PRESET || (!s.preset && s.id === BROKER_PRESET && s.transport === "stdio");
}

/** The broker's lease-key shape: the broker mints 32 random bytes in base64url (43 characters);
 * the range leaves a little room for a broker that changes its minting. */
const LEASE_KEY = /^[A-Za-z0-9_-]{32,128}$/;

/**
 * The lease keys an accepted broker answer hands out (`value.key`): from the structured content
 * and from every text block that parses as one. A caller may keep these from shape redaction —
 * they are handles the server hands out on purpose, not credentials. Never throws; no repeats.
 */
export function leaseKeysOf(raw: Json): string[] {
  const found: string[] = [];
  const note = (j: unknown): void => {
    if (!j || typeof j !== "object") return;
    const v = (j as Record<string, unknown>).value;
    if ((j as Record<string, unknown>).outcome !== "accepted" || !v || typeof v !== "object") return;
    const k = (v as Record<string, unknown>).key;
    if (typeof k === "string" && LEASE_KEY.test(k) && !found.includes(k)) found.push(k);
  };
  note(raw.structuredContent);
  const blocks = Array.isArray(raw.content) ? raw.content : [];
  for (const b of blocks) {
    if (!b || typeof b !== "object" || b.type !== "text" || typeof b.text !== "string") continue;
    try {
      note(JSON.parse(b.text));
    } catch {
      /* not JSON: nothing to keep */
    }
  }
  return found;
}

/** The broker caps a sign-in wait (default 600 s, maximum 900 s); hold a little past that. */
export const HOLD_CAP_MS = 15 * 60_000;
/** Lease lives 600 s without a call by default; renewing twice inside that is enough. */
export const RENEW_EVERY_MS = 45_000;

export interface HoldEvent {
  kind: "needs_owner" | "needs_approval" | "sign_in";
  serverId: string;
  leaseKey: string;
  /** The broker's own words for the person, already redacted by the bridge. */
  sentence: string;
}

/** What the person is told when a broker answer carries no sentence to relay. A card must read
 * as plain text with buttons: raw JSON never reaches it, whatever the server answered. */
export const OWNER_STEP_LINE = "This step is yours to do in your own browser — say when it is done.";
export const SIGN_IN_LINE = "Your browser needs a sign-in — do it there, then say done.";

/** Whether a line is data wearing prose's clothes: braces, brackets or a quoted key before a
 * colon — compact JSON writes `"key":value` with no space at all. */
function looksLikeData(s: string): boolean {
  return s.includes("{") || s.includes("[") || /"\s*:/.test(s);
}

/** The human sentence a broker answer carries: `relay`, `sentence` or `message` at the top level
 * or one level down (`value`, `result`, `data`). An answer that only carries its own shape —
 * or whose relayed field is itself JSON text — yields nothing here, so the caller's plain line
 * is used instead. */
function relayedSentence(text: string): string {
  let j: unknown;
  try {
    j = JSON.parse(text.trim());
  } catch {
    return "";
  }
  if (!j || typeof j !== "object" || Array.isArray(j)) return "";
  const o = j as Record<string, unknown>;
  for (const box of [o, o.value, o.result, o.data]) {
    if (!box || typeof box !== "object") continue;
    for (const k of ["relay", "sentence", "message"]) {
      const v = (box as Record<string, unknown>)[k];
      if (typeof v === "string" && v.trim() && !looksLikeData(v)) {
        return v.replace(/\s+/g, " ").trim().slice(0, 240);
      }
    }
  }
  return "";
}

/** One trimmed plain line for the person's card, never a data shape. */
export function sentenceOf(text: string, fallback: string): string {
  const relayed = relayedSentence(text);
  if (relayed) return relayed;
  // Prose stays prose (minus a refusal's mechanism tag); anything that is still shaped like
  // JSON — anywhere in the line, spaced or compact — falls back to the worker's own line
  // rather than quoting the server.
  const s = text.trim().replace(/^refused\s*\([^)]*\):\s*/i, "");
  if (!s || looksLikeData(s)) return fallback;
  return s.replace(/\s+/g, " ").slice(0, 240);
}

/**
 * The ask id an `attached.needs_approval` refusal carries: the person's yes
 * goes back to the broker as `owner_grant` "approval:<id>", and only Helm's own retry may send
 * one — an `owner_grant` an agent sends is dropped before the call goes out. The id is 8 to 32
 * hex characters, exactly the broker's grammar; anything else is not an ask id.
 */
export function approvalAskId(text: string): string | null {
  const m = /\bapproval:([0-9a-f]{8,32})\b/i.exec(text);
  return m === null ? null : m[1]!.toLowerCase();
}

/**
 * The call that means a person is needed, or null. `lease_key` is required: an owner ask always
 * belongs to a lease, and one without it cannot be held or finished.
 */
export function holdEvent(
  serverId: string,
  tool: string,
  args: Record<string, unknown>,
  isError: boolean | undefined,
  text: string,
): HoldEvent | null {
  const lease = typeof args.lease_key === "string" ? args.lease_key : "";
  if (!lease) return null;
  if ((tool === "browser_act" || tool === "browser_evaluate") && isError && text.includes("needs_owner")) {
    // The refusal prose is written for the agent; the card is read by a person, so only a
    // sentence the broker offers for them relays — otherwise the worker's own line.
    return { kind: "needs_owner", serverId, leaseKey: lease, sentence: relayedSentence(text) || OWNER_STEP_LINE };
  }
  if (tool === "browser_act" && isError && text.includes("attached.needs_approval")) {
    // The broker asked the person about a consequential step instead of refusing it outright. The
    // card path answers the ask from the refusal's own id; a step no card can name (a key press
    // over no named control, a host refusal) falls through to this hold, where the person does the
    // step at their browser and says done.
    return { kind: "needs_approval", serverId, leaseKey: lease, sentence: relayedSentence(text) || OWNER_STEP_LINE };
  }
  if (tool === "browser_sign_in" && args.action === "request" && !isError) {
    return { kind: "sign_in", serverId, leaseKey: lease, sentence: sentenceOf(text, SIGN_IN_LINE) };
  }
  return null;
}

/** A sign-in the broker cannot take part in because the tab is in the person's own browser, which
 * it never hands over. It need not: the tab is already in front of them, so Helm asks and waits
 * by itself. `own` lists the server's own-browser names. */
export function ownBrowserSignIn(args: Record<string, unknown>, isError: boolean | undefined, browser: string | undefined, own: string | undefined): boolean {
  if (!isError || args.action !== "request" || typeof args.lease_key !== "string" || !browser) return false;
  return (own ?? "").split(",").some((n) => n.trim() === browser);
}

// "account" counts in a host name only: an accounts host signs people in, while a page called
// /account is usually where they land afterwards.
const SIGN_IN_WORDS = new Set(
  "login logon signin signon auth authn authenticate authentication authorize authorise oauth oauth2 openid sso saml saml2 idp mfa 2fa otp totp challenge verify verification password passwd passcode passkey webauthn credential credentials".split(" "),
);

/** Whether an address looks like part of signing in: a word of its host or path says so. */
export function looksLikeSignIn(url: string): boolean {
  try {
    const u = new URL(url);
    if (/(^|\.)(accounts?|identity|id)\./.test(u.hostname)) return true;
    const parts = `${u.hostname}/${u.pathname}`.toLowerCase().split(/[^a-z0-9]+/);
    return parts.some((w, i) => SIGN_IN_WORDS.has(w) || ((w === "sign" || w === "log") && ["in", "on"].includes(parts[i + 1] ?? "")));
  } catch {
    return true;
  }
}

/** How often the tab's address is read while a sign-in is waited for. */
export const WATCH_EVERY_MS = 5_000;

/**
 * Notices, from the tab's address alone, that a person has finished signing in: the tab left the
 * page the sign-in was asked on, the new address does not look like signing in, and it is the
 * same on two readings, so a page passed through on the way does not count.
 */
export class SignInWatch {
  private last = "";
  private readonly from: string;
  constructor(startedAt: string) {
    this.from = SignInWatch.place(startedAt);
  }
  private static place(url: string): string {
    try {
      const u = new URL(url);
      return `${u.origin}${u.pathname}`;
    } catch {
      return "";
    }
  }
  /** One reading. True when the person is through. */
  sees(url: string | undefined): boolean {
    const now = url ? SignInWatch.place(url) : "";
    if (!now || !this.from || !/^https?:/.test(now) || now === this.from || looksLikeSignIn(now)) {
      this.last = "";
      return false;
    }
    if (this.last === now) return true;
    this.last = now;
    return false;
  }
}

/** The site a click or a download was refused for because it is not on the person's list, when the
 * refusal is that one: the host its sentence names, else the page's own. */
export function siteToAsk(text: string, pageHost: string | undefined): string | undefined {
  if (!text.includes("BROKER_ATTACHED_ACT_SITES")) return undefined;
  if (!/attached\.(act_site_off_list|read_only|no_evaluate)/.test(text)) return undefined;
  const named = /(?:frame from|file is on|This site \() ?"([a-z0-9.-]+\.[a-z0-9-]+)"/i.exec(text)?.[1];
  // A frame or a file from an unnamed other site: the page's own host would be the wrong ask.
  if (!named && /frame from|file is on/.test(text)) return undefined;
  return (named ?? pageHost)?.toLowerCase();
}

/** The calls that end a lease's hold: the person answered, or the lease is gone either way. */
export function holdFinished(tool: string, args: Record<string, unknown>, isError: boolean | undefined): boolean {
  if (isError) return false;
  if (tool === "browser_release") return true;
  return tool === "browser_sign_in" && args.action === "done";
}

// ── Approving one step from a card ─────────────────────────────────────────────────────────────
//
// A needs_owner refusal of a step on one named control (press, tick, choose, type) can be
// approved by the person from wherever they are. So can a needs_owner refusal of one expression
// run in the page: its card shows the whole expression and the site, and no control is read. The
// worker reads what the control is and asks the host to show an Approve card; on Approve the host sends back a one-time grant on this
// worker's stdin, and the worker retries that exact step with it. The grant never reaches the
// agent: an `owner_grant` an agent sends is removed before the call goes out, and the answer to
// the retried step is handed to the host, which tells the agent as the card's outcome. Steps that
// are always the person's own (checkout, order, pay, transfer, closing an account) and sign-ins or
// secret fields are refused before any card exists; the host checks the same lists again.
//
// An `attached.needs_approval` refusal — the broker's ask about a consequential click, tick or
// key press — takes the same card path, with one difference in what the retry carries: the answer
// is the ask's own `approval:<id>` token from the refusal, which the broker matches to the exact
// step, instead of a minted grant. The id never reaches the agent either: the card and the retry
// are the worker's and the host's, and an agent's `owner_grant` is dropped as always.

interface WordClass {
  words: string[];
  pairs: [string, string][];
}

const WORDS = JSON.parse(readFileSync(new URL("./owner-step-words.json", import.meta.url), "utf8")) as { never: WordClass; secret: WordClass };

/** The broker verbs that act on one named control: the only ones a grant can answer for. */
export const STEP_VERBS = ["click", "check", "select", "type", "fill", "press"];

// Zero-width joins and spaces, the bidi controls and the soft hyphen: invisible to a reader.
const INVISIBLE = new RegExp(`[${[[0xad], [0x200b, 0x200f], [0x202a, 0x202e], [0x2060], [0xfeff]].map((r) => r.map((c) => String.fromCharCode(c)).join("-")).join("")}]`, "g");

/** Lower-case word tokens, folded the way the broker folds a control's name. */
export function tokens(s: string | undefined): string[] {
  if (!s) return [];
  const runs = s.replace(INVISIBLE, "").match(/[\p{L}\p{N}\p{M}]+/gu) ?? [];
  return runs.map((r) => r.normalize("NFKD").replace(/\p{Mn}/gu, "").toLowerCase()).filter((r) => r !== "");
}

function hits(c: WordClass, seen: Set<string>): boolean {
  return c.words.some((w) => seen.has(w)) || c.pairs.some(([a, b]) => seen.has(a) && seen.has(b));
}

export type StepClass = "never" | "secret" | "ask";

/** Where a step stands before any card: always the person's own, a sign-in or secret, or askable.
 * `text` is what the control shows when that differs from its accessible name, if the broker
 * reports it. */
export function stepClass(name: string, role: string, value: string | undefined, pageSecret: boolean, text?: string): StepClass {
  const seen = new Set([...tokens(name), ...tokens(role), ...tokens(text)]);
  if (hits(WORDS.never, seen)) return "never";
  if (hits(WORDS.secret, seen) || (value ?? "").includes("{{secret:") || pageSecret) return "secret";
  return "ask";
}

/** True when the page's own address says the step is the person's own — a checkout, a payment
 * or an order page. A false positive only refuses, which is the safe direction. */
export function urlNever(url: string | undefined): boolean {
  if (!url) return false;
  try {
    return hits(WORDS.never, new Set(tokens(new URL(url).pathname)));
  } catch {
    return false;
  }
}

/** A broker reference: letters, digits, `_` and `-`. */
export function plainRef(ref: unknown): ref is string {
  return typeof ref === "string" && /^[A-Za-z0-9_-]{1,32}$/.test(ref);
}

/** The control the call names, when it is one a card can approve: a verb on one reference. */
export function oneControl(args: Record<string, unknown>): { verb: string; ref: string; value?: string } | null {
  if (args.request !== undefined) return null;
  // The broker also reads these spellings, and prefers `ref` over `target`. A call that carries
  // one of them might act on a control the card never saw, so it gets no card.
  if (["ref", "key", "targetRef", "target_ref"].some((k) => args[k] !== undefined)) return null;
  const verb = typeof args.action === "string" ? args.action : "";
  if (!STEP_VERBS.includes(verb) || !plainRef(args.target)) return null;
  const value = typeof args.value === "string" ? args.value : undefined;
  return value === undefined ? { verb, ref: args.target } : { verb, ref: args.target, value };
}

/** The expression a `browser_evaluate` call runs, when it is one a card can approve: the exact
 * text, and nothing else on the call that the broker might read differently. */
export function oneExpression(args: Record<string, unknown>): string | null {
  if (Object.keys(args).some((k) => k !== "lease_key" && k !== "expression")) return null;
  return typeof args.expression === "string" && args.expression.trim() !== "" ? args.expression : null;
}

/** The finder for one read that returns the control's own line and every text box on the page. */
export function controlFinder(ref: string): string {
  return `/\\[ref=${ref}\\]|textbox/`;
}

/** One snapshot line: `- role "name" [ref=e12] …`. The bracketed attributes after the name are
 * read as `key=value` pairs, quoted or bare; `text` is the text the control shows when it
 * differs from its accessible name, on brokers that report it. */
function lineParts(line: string): { role: string; name: string; text?: string } | null {
  const m = /^\s*-?\s*([A-Za-z][\w-]*)(?:\s+"((?:[^"\\]|\\.)*)")?/.exec(line);
  if (!m) return null;
  let name = m[2] ?? "";
  try {
    name = JSON.parse(`"${name}"`) as string;
  } catch {
    /* kept as written */
  }
  let text: string | undefined;
  for (const a of line.matchAll(/\[([A-Za-z][\w-]*)=([^\]]*)\]/g)) {
    if (a[1] === "text") {
      let v = a[2]!.trim();
      try {
        v = JSON.parse(v.startsWith('"') ? v : `"${v}"`) as string;
      } catch {
        /* kept as written */
      }
      text = v;
    }
  }
  return { role: m[1]!.toLowerCase(), name, ...(text !== undefined ? { text } : {}) };
}

/** What the snapshot says about `ref`, and whether the page shows a sign-in or secret field. */
export function readControl(snapshot: string, ref: string): { role: string; name: string; text?: string; pageSecret: boolean } | null {
  const lines = snapshot.split("\n");
  const own = lines.find((l) => l.includes(`[ref=${ref}]`));
  const parts = own ? lineParts(own) : null;
  if (!parts || !parts.name.trim()) return null;
  const pageSecret = lines.some((l) => {
    const p = lineParts(l);
    return !!p && p.role === "textbox" && hits(WORDS.secret, new Set(tokens(p.name)));
  });
  return { ...parts, pageSecret };
}

/** The broker's accepted answers are JSON text: `{outcome, value}`. */
export function acceptedValue(text: string): Record<string, unknown> | null {
  try {
    const j = JSON.parse(text) as Record<string, unknown>;
    return j.outcome === "accepted" && j.value && typeof j.value === "object" ? (j.value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

// ── Signing in with a saved login ──────────────────────────────────────────────────────────────
//
// `browser_sign_in` with action "saved_login" is finished by Helm: the worker asks the host for a
// sealed one-time ticket, which arrives on its stdin, adds it to that one call and tells the host
// how it went. The agent never holds it: a `login_ticket` it sends is dropped.

/** The variable that lists the sites chats may click on: the one set-up change a running browser
 * takes without starting again, since Helm also writes the list to a file the browser re-reads. */
export const SITES_ENV = "BROKER_ATTACHED_ACT_SITES";

export function sitesOf(env: Record<string, string> | undefined): Set<string> {
  return new Set((env?.[SITES_ENV] ?? "").split(",").map((s) => s.trim().toLowerCase()).filter((s) => s !== ""));
}

/** What the sign-in came to, from the broker's accepted answer. An answer that says the page was
 * not driven and names the rule that stopped it is a refusal: nothing was sent to the site. Without
 * a rule it is not known how far the step got. */
export function loginOutcome(text: string): string {
  const v = acceptedValue(text);
  if (v?.pageDriven === false && typeof v.notDrivenReason === "string" && /^[a-z_]+\.[a-z_]+: /.test(v.notDrivenReason)) return "refused";
  const o = v?.outcome;
  return typeof o === "string" && ["signed_in", "wrong_password", "code_needed", "human_check"].includes(o) ? o : "unclear";
}

/** The arguments with any login ticket removed: only Helm adds one. */
export function withoutTicket(args: Record<string, unknown>): Record<string, unknown> {
  const { login_ticket: _a, loginTicket: _b, ...rest } = args;
  return rest;
}

/** The arguments with any owner grant removed: only Helm's own retry may carry one. */
export function withoutGrant(args: Record<string, unknown>): Record<string, unknown> {
  const { owner_grant: _a, ownerGrant: _b, ...rest } = args;
  return rest;
}
