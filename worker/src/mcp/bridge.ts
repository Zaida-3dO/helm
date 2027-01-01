// The worker's MCP bridge: holds the resolved server list from the host's
// `mcp_config` line, connects lazily per server, discovers and loads tools for the model, runs
// calls, and reports per-server status as `mcp_status` lines.
//
// - Limits and naming: at most 8 MCP requests run at once in a worker.
// - Redaction: every server's resolved secrets are scrubbed from names, descriptions, schemas,
//   results and errors before they leave the bridge.
// - A server configured both in Helm and in Claude Code (same normalised name or URL): Helm's
//   copy wins. Helm's client keeps serving it, and `shadowing` names it so the driver can refuse
//   calls to Claude Code's copy.
// - A config change replaces only the servers whose definition changed; their loaded tools are
//   dropped, so a child can call only tools that are discovered and still registered.

import fs from "node:fs";
import path from "node:path";
import {
  HOLD_CAP_MS,
  RENEW_EVERY_MS,
  SignInWatch,
  WATCH_EVERY_MS,
  acceptedValue,
  approvalAskId,
  controlFinder,
  holdEvent,
  holdFinished,
  isBrokerServer,
  leaseKeysOf,
  loginOutcome,
  oneControl,
  oneExpression,
  ownBrowserSignIn,
  readControl,
  siteToAsk,
  SITES_ENV,
  sitesOf,
  stepClass,
  urlNever,
  withoutGrant,
  withoutTicket,
  type HoldEvent,
} from "./browser.ts";
import { HttpTransport, type Resolver } from "./http.ts";
import { closest, generatedName, label, matches, terms, toolNameOk } from "./naming.ts";
import { formatResult } from "./output.ts";
import { Redactor } from "./redact.ts";
import { McpSession, type Transport } from "./session.ts";
import { StdioTransport } from "./stdio.ts";
import {
  LIMITS,
  McpError,
  type CallResult,
  type DiscoveryResult,
  type Json,
  type LoadedTool,
  type McpConfig,
  type McpLimits,
  type McpTool,
  type NativeServer,
  type ResolvedServer,
  type ServerState,
  type ServerStatus,
} from "./types.ts";

/** The host-side tool that fetches a current `Authorization` header for a browser-signed-in server.
 * Its answer says only that the header was sent: the header itself comes back on the worker's stdin
 * as an `mcp_oauth_header` line (see `deliverOauthHeader`), so it never sits in a file. */
const OAUTH_HEADER_OP = "app_mcp_oauth_header";
/** The host-side tools behind an Approve card for one browser step: file the card, and hand back
 * what the browser answered to the approved step. Neither is ever listed to the agent. */
const STEP_OP = "app_browser_step";
/** The host-side tool that runs a browser call on the PC the user is at (see `farCall`). */
const FAR_OP = "app_browser_far";
/** The host-side tools behind a saved login: ask for a sealed ticket, say how it ended. */
const TICKET_OP = "app_login_ticket";
const LOGIN_RESULT_OP = "app_login_result";
/** How long the ticket line may take to arrive after the host said it sent it. */
const TICKET_WAIT_MS = 10_000;
/** The calls that may start a tab somewhere: everything else follows the tab it names. */
const STARTS = new Set(["browser_claim", "browser_doctor", "browser_status"]);
const PC_ARGUMENT = {
  type: "string",
  description: 'Which PC\'s browser: a PC\'s name, or "here" for the PC this chat runs on. Default: the PC the user last typed to this chat from.',
};

/** Another PC a tab is on; `own` lists its server's own-browser names. */
interface Far {
  uid: string;
  name: string;
  own?: string;
}

/** What the host answers for a call meant for another PC. */
interface FarAnswer {
  local?: boolean;
  pc?: { uid: string; name: string };
  result?: Json;
  notes?: string[];
  ownBrowsers?: string;
  unavailable?: string;
  failed?: string;
}
const STEP_RESULT_OP = "app_browser_step_result";

/** The host-side tools that show the card adding one site to the click list, and that wake this
 * chat when the person is through a sign-in. The second is never listed to the agent. */
const SITE_OP = "app_allow_click_site";
const SIGNED_IN_OP = "app_browser_signed_in";

/** A tab nobody has used for this long after a turn ended is given back. */
const IDLE_TAB_MS = 2 * 60_000;

/** What the agent hears when it asks for a sign-in on the person's own browser. */
const OWN_SIGN_IN_ASKED =
  "The user has been asked to sign in on this tab, which stays open for them. Helm watches where the tab goes and wakes this chat when they are through. Now call app_offer_options with the question (which site to sign in to) and the options Done and Not yet, in case Helm cannot tell, then end your turn. When you are woken, call browser_sign_in with action \"done\" on this lease and carry on.";

/** What a browser step that is always the person's own gets instead of a card. */
const NEVER_STEP =
  "This step is one the user always does themselves: Helm never approves a checkout, an order, a payment, a transfer or closing an account on their behalf, so no card was shown. Leave the browser where it is and tell the user it is ready for them.";

function hostOf(url: unknown): string | undefined {
  try {
    return new URL(String(url)).hostname || undefined;
  } catch {
    return undefined;
  }
}

/** The text blocks of a result, joined. */
function textOf(r: { content: Json[] }): string {
  return r.content
    .filter((c) => c.type === "text")
    .map((c) => String(c.text ?? ""))
    .join(" ");
}

export interface BridgeOptions {
  /** The chat's folder: stdio servers start there. */
  cwd?: string;
  env?: NodeJS.ProcessEnv;
  limits?: Partial<McpLimits>;
  resolver?: Resolver;
  now?: () => number;
  /** Ask the host an op through the chat's request channel (the header ask above, and the
   * browser hold reports). */
  hostRequest?: (operation: string, args: Json, opts: { timeoutMs: number; mutating?: boolean; limitBytes?: number }) => Promise<{ ok: boolean; result?: unknown; error?: string }>;
  /** Override for the browser lease hold and the saved-login wait (tests use short timings). */
  browser?: { renewMs?: number; capMs?: number; watchMs?: number; idleMs?: number; ticketWaitMs?: number };
}

export interface McpBridge {
  configure(cfg: McpConfig): void;
  /** The servers the CLI reported loading natively at start-up. */
  noteNative(servers: NativeServer[]): void;
  /** The Helm server that Claude Code's own server `nativeName` duplicates, if any. Helm's copy
   * takes precedence, so calls to Claude Code's copy are refused. */
  shadowing(nativeName: string): { id: string; name: string } | undefined;
  status(): ServerStatus[];
  /** The host's `mcp_oauth_header` line: hands the fresh `Authorization` value to whoever asked for
   * it for `serverId`. False when nothing was waiting (the value is dropped). */
  deliverOauthHeader(serverId: string, header: string): boolean;
  /** The host's `mcp_owner_grant` line: the person approved a browser step, and this is the
   * one-time grant to retry it with. False when no such step waits here. */
  /** A turn began or ended. Browser tabs nobody waits on are given back a little after the end. */
  turn(open: boolean): void;
  deliverOwnerGrant(line: { requestId: string; serverId: string; leaseKey: string; ref: string; grant: string }): boolean;
  /** The host's `mcp_login_ticket` line: the sealed sign-in one saved-login step waits for.
   * False when nothing waits (the ticket is dropped). */
  deliverLoginTicket(line: { ticketId: string; serverId: string; leaseKey: string; ticket: string }): boolean;
  /** Ids `app_mcp_tools` may name: every enabled server. */
  serverIds(): string[];
  tools(args: { server: string; query?: string }): Promise<DiscoveryResult>;
  /** True when `name` is a discovered tool whose server is still configured unchanged. */
  isLoaded(name: string): boolean;
  call(name: string, args: Json, signal?: AbortSignal): Promise<CallResult>;
  close(): void;
}

/** Normalised server name: case, separators and punctuation folded. */
export function normName(n: string): string {
  return n.toLowerCase().replace(/[^a-z0-9]/g, "");
}

/** Normalised URL: lowercase origin plus path without a trailing slash; undefined if invalid. */
export function normUrl(u: string | undefined): string | undefined {
  if (!u) return undefined;
  try {
    const x = new URL(u);
    return `${x.protocol}//${x.host.toLowerCase()}${x.pathname.replace(/\/+$/, "")}`;
  } catch {
    return undefined;
  }
}

/** Native servers the CLI must not load: any named like Helm's own server. */
export function deniedNative(names: string[]): string[] {
  return names.filter((n) => normName(n) === "helm");
}

interface Entry {
  server: ResolvedServer;
  key: string;
  red: Redactor;
  session?: McpSession;
  connecting?: Promise<McpSession>;
  status: ServerStatus;
  /** The sites the running process started with: removing one of these needs a new process. */
  floor?: Set<string>;
  /** Whether its browser_sign_in takes a login ticket, from the last tool list read. */
  takesTicket?: boolean;
}

/** Two set-ups that differ at most in the list of sites. */
function sameBesidesSites(a: ResolvedServer, b: ResolvedServer): boolean {
  const bare = (s: ResolvedServer) => JSON.stringify({ ...s, env: { ...s.env, [SITES_ENV]: undefined } });
  return isBrokerServer(a) && isBrokerServer(b) && bare(a) === bare(b);
}

interface Loaded {
  serverId: string;
  key: string;
  tool: string;
  view: LoadedTool;
}

class Slots {
  private used = 0;
  private readonly queue: (() => void)[] = [];
  private readonly max: number;
  constructor(max: number) {
    this.max = max;
  }
  async run<T>(f: () => Promise<T>): Promise<T> {
    if (this.used >= this.max) await new Promise<void>((r) => this.queue.push(r));
    this.used++;
    try {
      return await f();
    } finally {
      this.used--;
      this.queue.shift()?.();
    }
  }
}

export function createMcpBridge(sink: (line: Json) => void, opts: BridgeOptions = {}): McpBridge {
  const limits: McpLimits = { ...LIMITS, ...(opts.limits ?? {}) };
  const now = opts.now ?? Date.now;
  const env = opts.env ?? process.env;
  const entries = new Map<string, Entry>();
  const loaded = new Map<string, Loaded>();
  const slots = new Slots(limits.maxConcurrent);
  let native: NativeServer[] = [];
  let closed = false;
  /** Header asks waiting for their `mcp_oauth_header` line, by server id. */
  const headerWaiters = new Map<string, ((header: string | undefined) => void)[]>();

  // ── The built-in browser: holding a lease while the person does their part ──────────
  // See `browser.ts`. A lease is renewed while its hold is open, and the chat's flag plus the
  // Telegram ask are raised through the host. Timings are overridable so the checks stay fast.
  const renewMs = opts.browser?.renewMs ?? RENEW_EVERY_MS;
  const capMs = opts.browser?.capMs ?? HOLD_CAP_MS;
  const watchMs = opts.browser?.watchMs ?? WATCH_EVERY_MS;
  const idleMs = opts.browser?.idleMs ?? IDLE_TAB_MS;
  const holds = new Map<string, ReturnType<typeof setInterval>>();
  /** Leases whose sign-in Helm asked for itself, on the person's own browser. */
  const ownSignIns = new Set<string>();
  const holdStartedAt = new Map<string, number>();
  /** When this chat's browser asks went out in the last hour: a chat that keeps retrying a gated
   * action must not use up the shared Telegram budget. */
  const askTimes: number[] = [];
  const ASKS_PER_HOUR = 6;
  /** The host of the last navigation for a lease, to name the site in the report. */
  const leaseHosts = new Map<string, string>();
  const holdKey = (serverId: string, leaseKey: string) => `${serverId}\u0000${leaseKey}`;
  const stopHold = (key: string) => {
    const t = holds.get(key);
    if (t !== undefined) clearInterval(t);
    holds.delete(key);
    holdStartedAt.delete(key);
  };
  const stopHoldsFor = (serverId: string) => {
    for (const k of [...holds.keys()]) if (k.startsWith(`${serverId}\u0000`)) stopHold(k);
  };

  // ── The browser on the PC the user is at ────────────────────────────────────────────
  /** Leases whose tab is on another PC: every call for one goes there. */
  const farLeases = new Map<string, { entry: Entry; leaseKey: string; far: Far }>();
  const farCall = async (tool: string, args: Json, where: { pc?: string; device?: string }): Promise<FarAnswer> => {
    if (!opts.hostRequest) return { local: true };
    const r = await opts
      .hostRequest(FAR_OP, { tool, arguments: args, ...where }, { timeoutMs: 135_000, mutating: true, limitBytes: 32 * 1024 })
      .catch((err: Error) => ({ ok: false, error: err.message, result: undefined }));
    return r.ok ? ((r.result as FarAnswer | undefined) ?? { local: true }) : { failed: r.error ?? "Helm could not send the call." };
  };
  /** A call of Helm's own on a lease, wherever its tab is; undefined when there is no way to it. */
  const onLease = (e: Entry, leaseKey: string, tool: string): Promise<Json> | undefined => {
    const f = farLeases.get(holdKey(e.server.id, leaseKey));
    if (f)
      return farCall(tool, { lease_key: leaseKey }, { device: f.far.uid }).then((r) => {
        if (!r.result) throw new Error("the other PC did not answer");
        return r.result;
      });
    const s = e.session;
    return s && !s.closed ? s.callTool(tool, { lease_key: leaseKey }) : undefined;
  };
  /** A server is going: give back the tabs it holds on other PCs, which nothing else would. */
  const dropFar = (entry?: Entry) => {
    for (const [k, f] of farLeases) {
      if (entry && f.entry !== entry) continue;
      void onLease(f.entry, f.leaseKey, "browser_release")?.catch(() => {});
      farLeases.delete(k);
    }
  };

  const startHold = (e: Entry, ev: HoldEvent) => {
    const key = holdKey(ev.serverId, ev.leaseKey);
    stopHold(key);
    holdStartedAt.set(key, now());
    // Only a sign-in has an end the tab's address shows. Any other step ends when they say so.
    let watch: SignInWatch | undefined;
    let through = ev.kind !== "sign_in";
    const t = setInterval(() => {
      if (now() - (holdStartedAt.get(key) ?? 0) > capMs) {
        stopHold(key);
        return;
      }
      // `browser_status` with the lease key is the broker's renew verb, and says where the tab is.
      // A failed renewal is left to the next tick: a dead lease stops needing one on its own.
      void onLease(e, ev.leaseKey, "browser_status")
        ?.then((raw) => {
          if (through || holds.get(key) !== t) return;
          const url = acceptedValue(textOf(formatResult(raw, e.red, limits)))?.url;
          if (typeof url !== "string") return;
          watch ??= new SignInWatch(leaseUrls.get(key) ?? url);
          if (!watch.sees(url)) return;
          through = true;
          signedIn(url);
        })
        .catch(() => {});
    }, through ? renewMs : watchMs);
    t.unref?.();
    holds.set(key, t);
  };

  /** The person is through a sign-in: the host wakes the chat with a note. */
  const signedIn = (url: string) => {
    let site = "";
    try {
      site = new URL(url).hostname;
    } catch {
      /* a watched address always parses */
    }
    void opts.hostRequest?.(SIGNED_IN_OP, { site }, { timeoutMs: 10_000, mutating: true }).catch(() => {});
  };

  /** Every lease this chat holds: its server, its browser and when it was last used. */
  const leases = new Map<string, { entry: Entry; leaseKey: string; browser: string; at: number }>();
  let turnOpen = false;
  let tidyTimer: ReturnType<typeof setTimeout> | undefined;
  /** After a turn: give back each tab that has been idle for a while and that nobody waits on. A
   * helper still using its tab keeps it, because each use counts. */
  const tidyLater = () => {
    clearTimeout(tidyTimer);
    if (turnOpen || leases.size === 0) return;
    tidyTimer = setTimeout(() => {
      for (const [key, l] of leases) {
        if (holds.has(key) || now() - l.at < idleMs) continue;
        leases.delete(key);
        void onLease(l.entry, l.leaseKey, "browser_release")?.catch(() => {});
        farLeases.delete(key);
      }
      tidyLater();
    }, idleMs);
    tidyTimer.unref?.();
  };

  /** The page each lease last arrived at (after redirects), the lease's purpose, and the steps
   * waiting on a card (by request id) or refused for good (by lease and reference). */
  const leaseUrls = new Map<string, string>();
  const leasePurposes = new Map<string, string>();
  interface Waiting {
    entry: Entry;
    tool: string;
    args: Json;
    leaseKey: string;
    /** The control's reference; empty for a step that runs an expression. */
    ref: string;
    /** What the agent's repeat of this step is matched on while the card waits. */
    guard: string;
    at: number;
  }
  const waitingSteps = new Map<string, Waiting>();
  const neverSteps = new Set<string>();
  const stepKey = (serverId: string, leaseKey: string, ref: string) => `${serverId}\u0000${leaseKey}\u0000${ref}`;
  /** An expression is matched on its exact text; the NUL keeps it apart from any plain reference. */
  const codeKey = (serverId: string, leaseKey: string, code: string) => stepKey(serverId, leaseKey, `evaluate\u0000${code}`);
  /** A refused-for-good entry belongs to the reference as it was numbered on the page then:
   * a navigation renumbers the references, and a released lease has no page at all. */
  const clearNever = (serverId: string, leaseKey: string) => {
    const p = `${serverId}\u0000${leaseKey}\u0000`;
    for (const k of [...neverSteps]) if (k.startsWith(p)) neverSteps.delete(k);
  };
  const waitingFor = (key: string) =>
    [...waitingSteps.values()].some((w) => w.guard === key && now() - w.at <= capMs);

  const reportHold = (ev: HoldEvent) => {
    if (!opts.hostRequest) return;
    const t = now();
    while (askTimes.length && t - askTimes[0]! > 3_600_000) askTimes.shift();
    if (askTimes.length >= ASKS_PER_HOUR) return;
    askTimes.push(t);
    const host = leaseHosts.get(holdKey(ev.serverId, ev.leaseKey));
    const where = host ? `${host}: ` : "";
    const question = ev.kind === "sign_in" ? "Your browser needs a sign-in" : "A browser step needs you";
    // The chat's attention item first: it lists the chat under "needs you" everywhere, the
    // phone included, whatever the Telegram ask below answers.
    void opts
      .hostRequest("app_flag_attention", { question, reason: `${where}${ev.sentence}`.slice(0, 240), priority: "high" }, { timeoutMs: 5_000, mutating: true })
      .catch(() => {});
    void opts
      .hostRequest("app_telegram_ask", { question: `${where}${ev.sentence}`.slice(0, 1000), options: ["Done", "Not yet"] }, { timeoutMs: 5_000, mutating: true })
      .catch(() => {});
  };

  const noteBrowserCall = (e: Entry, tool: string, args: Json, r: { content: Json[]; isError?: boolean }) => {
    const lease = typeof args.lease_key === "string" ? args.lease_key : "";
    if (!lease) return;
    const key = holdKey(e.server.id, lease);
    const held = leases.get(key);
    if (held) held.at = now();
    if (tool === "browser_navigate" && !r.isError && typeof args.url === "string") {
      // Where the tab arrived, after redirects, when the broker says; else where it was sent.
      const arrived = acceptedValue(textOf(r))?.url;
      const url = typeof arrived === "string" ? arrived : args.url;
      try {
        leaseHosts.set(key, new URL(url).host);
        leaseUrls.set(key, url);
      } catch {
        /* not a url worth naming */
      }
      clearNever(e.server.id, lease);
    }
    if ((tool === "browser_read" || tool === "browser_status") && !r.isError) {
      // The page's own answer keeps the lease's address current: a link click or a script
      // redirect moves the tab between navigations, and a card must name the site it is on.
      const u = acceptedValue(textOf(r))?.url;
      if (typeof u === "string") {
        try {
          leaseHosts.set(key, new URL(u).host);
          leaseUrls.set(key, u);
        } catch {
          /* not a url worth naming */
        }
      }
    }
    if (tool === "browser_release" && !r.isError) {
      leases.delete(key);
      leaseUrls.delete(key);
      leasePurposes.delete(key);
      clearNever(e.server.id, lease);
    }
    if (holdFinished(tool, args, r.isError)) {
      stopHold(key);
      leaseHosts.delete(key);
      return;
    }
    const ev = holdEvent(e.server.id, tool, args, r.isError, textOf(r));
    if (!ev) return;
    // One open ask per lease: a repeat refusal while the hold is open neither asks again nor
    // restarts the cap, which counts from the first event.
    if (holds.has(key)) return;
    startHold(e, ev);
    reportHold(ev);
  };

  /**
   * A needs_owner refusal of a step on one control, or a needs_approval ask about one: read what
   * the control is and ask the host for an Approve card. Answers the result to give the agent, or
   * undefined to leave the call to the owner-step hold above (no card could be shown, and the
   * person does it at their browser).
   */
  const askForCard = async (
    e: Entry,
    tool: string,
    args: Json,
    r: { content: Json[]; isError?: boolean },
  ): Promise<{ content: Json[]; isError?: boolean } | undefined> => {
    const refusal = textOf(r);
    // The broker's ask about a consequential step: the refusal carries the id the person's
    // answer goes back with, and the retry answers with `approval:<id>` instead of a minted grant.
    const isApprovalAsk = tool === "browser_act" && refusal.includes("attached.needs_approval");
    const approvalId = isApprovalAsk ? approvalAskId(refusal) : null;
    const code = tool === "browser_evaluate" ? oneExpression(args) : null;
    const step = tool === "browser_evaluate" ? null : oneControl(args);
    const lease = typeof args.lease_key === "string" ? args.lease_key : "";
    const s = e.session;
    if ((!step && code === null) || !lease || !s || s.closed || !opts.hostRequest) return undefined;
    const key = holdKey(e.server.id, lease);
    const note = (why: string) => ({ content: [...r.content, { type: "text", text: `[Helm] ${why}` }], isError: true });
    if (code !== null) return askForCodeCard(e, tool, args, lease, code, note);
    if (!step) return undefined;
    // An ask with no readable id has nothing the card could answer with: the hold below lets the
    // person do the step at their browser instead.
    if (isApprovalAsk && approvalId === null) return undefined;
    // What the page says the control is, read the way the broker reads it.
    let control: ReturnType<typeof readControl> = null;
    let pageUrl: string | undefined;
    try {
      const read = formatResult(await s.callTool("browser_read", { lease_key: lease, find: controlFinder(step.ref), inline: true, limit: 16_000 }), e.red, limits);
      const val = acceptedValue(textOf(read));
      const u = val?.url;
      if (typeof u === "string" && u) pageUrl = u;
      const inlined = val?.inlined;
      const text = Array.isArray(inlined) ? inlined.map((x) => String((x as Json)?.text ?? "")).join("\n") : "";
      control = readControl(text, step.ref);
    } catch {
      /* unread: no card */
    }
    // The site as the broker's own page answer last said it, falling back to where the lease
    // last navigated: a card must not name a tab the page has already left.
    const where = pageUrl ?? leaseUrls.get(key);
    let host = "";
    try {
      host = new URL(where ?? "").hostname;
    } catch {
      /* the page's site is unknown: no card */
    }
    if (!control || !host) return undefined;
    const cls = stepClass(control.name, control.role, step.value, control.pageSecret, control.text);
    // The page's own address judges too: a button that only says "Confirm" on a checkout page
    // is still a checkout step.
    if (cls === "never" || urlNever(where)) {
      neverSteps.add(stepKey(e.server.id, lease, step.ref));
      return note(NEVER_STEP);
    }
    if (cls === "secret") return undefined;
    // A picture of the control, when the broker can take one and says where it put it.
    let picture: string | undefined;
    try {
      const cap = formatResult(await s.callTool("browser_capture", { lease_key: lease, selector: `aria-ref=${step.ref}` }), e.red, limits);
      const p = (acceptedValue(textOf(cap))?.capture as Json | undefined)?.path;
      const root = e.server.env?.BROKER_ARTIFACTS_ROOT;
      const abs = typeof p === "string" ? (path.isAbsolute(p) ? p : root ? path.join(root, p) : "") : "";
      if (abs && fs.existsSync(abs)) picture = abs;
    } catch {
      /* no picture: the card says so */
    }
    const asked: Json = { serverId: e.server.id, leaseKey: lease, ref: step.ref, verb: step.verb, name: control.name, role: control.role, host, pageSecret: control.pageSecret };
    if (step.value !== undefined) asked.value = step.value;
    if (approvalId !== null) {
      // The answer the retry carries, and the broker's own assessment of the step, read from the
      // markers its refusal text is written with: a step that may move money is asked in
      // capital letters, and a one-click ask says so. The card shows both; the host relays the
      // id to the broker and mints nothing over it.
      asked.approvalId = approvalId;
      asked.money = refusal.includes("MAY MOVE MONEY");
      asked.oneClick = refusal.includes("approves this one click");
    }
    const purpose = leasePurposes.get(key);
    if (purpose) asked.purpose = purpose;
    if (picture) asked.picture = picture;
    const filed = await opts.hostRequest(STEP_OP, asked, { timeoutMs: 30_000, mutating: true }).catch((err: Error) => ({ ok: false, error: err.message, result: undefined }));
    const result = filed.ok ? (filed.result as Json | undefined) : undefined;
    // The host refused (it checks the same lists, and caps the cards a chat may have waiting):
    // the person does the step at their browser, as without cards.
    if (typeof result?.requestId !== "string") return undefined;
    waitingSteps.set(result.requestId, { entry: e, tool, args, leaseKey: lease, ref: step.ref, guard: stepKey(e.server.id, lease, step.ref), at: now() });
    return cardFiled(e, lease, result, note);
  };

  /** The lease is kept alive while the card waits; the card itself is the person's ask. Answers
   * the result to give the agent. */
  const cardFiled = (e: Entry, lease: string, result: Json, note: (why: string) => { content: Json[]; isError?: boolean }) => {
    startHold(e, { kind: "needs_owner", serverId: e.server.id, leaseKey: lease, sentence: "" });
    const summary = typeof result.summary === "string" ? ` (${result.summary})` : "";
    return note(
      `Helm showed the user an Approve card for this step${summary}. End your turn now: when they approve, Helm makes this one step itself and the browser's answer reaches you as a note. Do not retry it, and do not call browser_sign_in for it.`,
    );
  };

  /**
   * A needs_owner refusal of one expression: ask the host for an Approve card that shows the
   * whole expression and the page's site. No control is read and no picture is taken; the grant
   * is for these exact characters, so the retry sends the call the agent made, unchanged.
   */
  const askForCodeCard = async (
    e: Entry,
    tool: string,
    args: Json,
    lease: string,
    code: string,
    note: (why: string) => { content: Json[]; isError?: boolean },
  ): Promise<{ content: Json[]; isError?: boolean } | undefined> => {
    const s = e.session;
    if (!s || !opts.hostRequest) return undefined;
    const key = holdKey(e.server.id, lease);
    // The site the lease last arrived at: the broker answers a navigation with the address the
    // tab reached, and no other answer names the page. A tab that has since moved on gives a
    // stale site, and the broker then refuses the grant rather than run the code.
    let host = "";
    try {
      host = new URL(leaseUrls.get(key) ?? "").hostname;
    } catch {
      /* the page's site is unknown: no card */
    }
    // No card can be made, and the owner has nothing to do at their browser: say so to the agent.
    if (!host) return note("Helm does not know which site this tab is on, so it could not show the user an Approve card for this code. Navigate the tab with browser_navigate first, then run it again. Do not call browser_sign_in for it.");
    const asked: Json = { serverId: e.server.id, leaseKey: lease, ref: "", verb: "evaluate", name: "", host, value: code };
    const purpose = leasePurposes.get(key);
    if (purpose) asked.purpose = purpose;
    const filed = await opts.hostRequest(STEP_OP, asked, { timeoutMs: 30_000, mutating: true }).catch((err: Error) => ({ ok: false, error: err.message, result: undefined }));
    const result = filed.ok ? (filed.result as Json | undefined) : undefined;
    // The host refused (code it cannot show whole, a stored secret, too many cards waiting). The
    // owner cannot run code at their browser, so no hold and no ask: the agent gets the reason.
    if (typeof result?.requestId !== "string") {
      const why = typeof filed.error === "string" && filed.error ? ` ${filed.error.slice(0, 600)}` : "";
      return note(`Helm could not show the user an Approve card for this code.${why} Do not call browser_sign_in for it.`);
    }
    waitingSteps.set(result.requestId, { entry: e, tool, args, leaseKey: lease, ref: "", guard: codeKey(e.server.id, lease, code), at: now() });
    return cardFiled(e, lease, result, note);
  };

  /** Start waiting for the host's header line for `serverId` (register before asking, so a line
   * that beats the reply to the ask is not missed). */
  const expectHeader = (serverId: string, ms: number): { done: Promise<string | undefined>; cancel: () => void } => {
    let resolve!: (h: string | undefined) => void;
    const done = new Promise<string | undefined>((r) => (resolve = r));
    const list = headerWaiters.get(serverId) ?? [];
    list.push(resolve);
    headerWaiters.set(serverId, list);
    const cancel = () => {
      clearTimeout(timer);
      const now = headerWaiters.get(serverId)?.filter((w) => w !== resolve) ?? [];
      if (now.length) headerWaiters.set(serverId, now);
      else headerWaiters.delete(serverId);
      resolve(undefined);
    };
    const timer = setTimeout(cancel, ms);
    return { done, cancel };
  };

  const emit = (e: Entry, state: ServerState, extra: { error?: string; toolCount?: number } = {}) => {
    const st: ServerStatus = { serverId: e.server.id, state, at: now() };
    if (extra.error !== undefined) st.error = e.red.text(extra.error).slice(0, 2000);
    if (extra.toolCount !== undefined) st.toolCount = extra.toolCount;
    e.status = st;
    sink({ type: "mcp_status", ...st });
  };

  /** The Helm entry that a Claude Code server named `nativeName` duplicates: the same normalised
   * name as the entry's id or name, or a URL reported for that name. A Helm server the host could
   * not resolve never shadows, so Claude Code's copy stays usable. */
  const shadowed = (nativeName: string): Entry | undefined => {
    const n = normName(nativeName);
    if (!n) return undefined;
    const urls = new Set(native.filter((x) => normName(x.name) === n).map((x) => normUrl(x.url)).filter(Boolean));
    for (const e of entries.values()) {
      if (e.server.error) continue;
      const u = normUrl(e.server.url);
      if (normName(e.server.id) === n || normName(e.server.name) === n || (u !== undefined && urls.has(u))) return e;
    }
    return undefined;
  };

  const dropLoaded = (serverId: string) => {
    for (const [k, v] of loaded) if (v.serverId === serverId) loaded.delete(k);
  };

  const retire = (e: Entry) => {
    stopHoldsFor(e.server.id);
    for (const [k, l] of leases) if (l.entry === e) leases.delete(k);
    dropFar(e);
    e.session?.close("configuration changed");
    e.session = undefined;
    e.connecting = undefined;
    dropLoaded(e.server.id);
  };

  // ── Saved logins ────────────────────────────────────────────────────────────────────
  /** A saved-login step waiting for its ticket line, by server and lease. */
  const ticketWaiters = new Map<string, (line: { ticketId: string; ticket: string }) => void>();

  /** Ask the host for a sealed sign-in for this lease. A string is why there is none. */
  const loginTicket = async (e: Entry, leaseKey: string, login: string): Promise<{ ticketId: string; ticket: string } | string> => {
    if (!opts.hostRequest) return "Saved logins are not available here.";
    const key = holdKey(e.server.id, leaseKey);
    if (ticketWaiters.has(key)) return "A sign-in on this tab is already running.";
    let got: (line: { ticketId: string; ticket: string } | undefined) => void = () => {};
    const line = new Promise<{ ticketId: string; ticket: string } | undefined>((resolve) => {
      got = resolve;
    });
    // Waiting before asking: the line can arrive ahead of the answer.
    ticketWaiters.set(key, got);
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const r = await opts
        .hostRequest(TICKET_OP, { serverId: e.server.id, leaseKey, login }, { timeoutMs: 30_000, mutating: true })
        .catch((err: Error) => ({ ok: false, error: err.message, result: undefined }));
      // The host's own refusals already say who is speaking.
      if (!r.ok) return r.error?.replace(/^\[Helm\] /, "") ?? "Helm could not hand out the saved login.";
      const sent = r.result as { ticketId?: unknown } | undefined;
      const arrived = await Promise.race([line, new Promise<undefined>((resolve) => (timer = setTimeout(() => resolve(undefined), opts.browser?.ticketWaitMs ?? TICKET_WAIT_MS)))]);
      if (arrived && arrived.ticketId === sent?.ticketId) return arrived;
      if (typeof sent?.ticketId === "string") await reportLogin(sent.ticketId, "refused");
      return "The sign-in did not reach this chat, so nothing was tried. Ask again.";
    } finally {
      clearTimeout(timer);
      ticketWaiters.delete(key);
    }
  };

  const reportLogin = async (ticketId: string, outcome: string): Promise<void> => {
    await opts.hostRequest?.(LOGIN_RESULT_OP, { ticketId, outcome }, { timeoutMs: 10_000, mutating: true }).catch(() => {});
  };

  const transportFor = (s: ResolvedServer): Transport & { start?: () => void } => {
    if (s.transport === "stdio") {
      const red = entries.get(s.id)?.red;
      return new StdioTransport(s, { cwd: opts.cwd, env, maxRecordBytes: limits.maxRecordBytes, redact: red ? (x) => red.text(x) : undefined });
    }
    const e = entries.get(s.id);
    const oauthHeader =
      s.oauth && opts.hostRequest && e
        ? async (refused?: string): Promise<string | undefined> => {
            const waiting = expectHeader(s.id, 30_000);
            let header: string | undefined;
            try {
              const r = await opts.hostRequest!(OAUTH_HEADER_OP, refused ? { serverId: s.id, refused } : { serverId: s.id }, { timeoutMs: 30_000 });
              if (r.ok) header = await waiting.done;
            } finally {
              waiting.cancel();
            }
            if (typeof header !== "string" || header === "") return undefined;
            // The fresh token joins this server's redaction before anything can echo it.
            e.red.add(header);
            const bearer = /^Bearer\s+(.+)$/i.exec(header);
            if (bearer?.[1]) e.red.add(bearer[1]);
            return header;
          }
        : undefined;
    return new HttpTransport(s, { limits, resolver: opts.resolver, oauthHeader });
  };

  const connect = (e: Entry): Promise<McpSession> => {
    if (e.session && !e.session.closed) return Promise.resolve(e.session);
    if (e.connecting) return e.connecting;
    if (e.server.error) return Promise.reject(new McpError(e.server.error));
    emit(e, "connecting");
    const attempt = (async () => {
      e.floor = sitesOf(e.server.env);
      const t = transportFor(e.server);
      const session = new McpSession(t, limits, e.server.name);
      t.start?.();
      await session.initialize();
      return session;
    })();
    e.connecting = attempt;
    attempt.then(
      (session) => {
        if (e.connecting !== attempt) {
          session.close("configuration changed");
          return;
        }
        e.connecting = undefined;
        e.session = session;
        session.onEnd = (why) => {
          if (e.session !== session) return;
          e.session = undefined;
          if (why !== "closed" && why !== "configuration changed") emit(e, "failed", { error: why });
        };
        emit(e, "connected");
      },
      (err: unknown) => {
        if (e.connecting !== attempt) return;
        e.connecting = undefined;
        const signin = err instanceof McpError && err.signin && e.server.oauth;
        emit(e, signin ? "signin_required" : "failed", { error: (err as Error).message });
      },
    );
    return attempt;
  };

  const publicError = (e: Entry, err: unknown): McpError => {
    const m = err instanceof McpError ? err : new McpError(String((err as Error)?.message ?? err), { changed: "maybe" });
    return new McpError(e.red.text(m.message), { changed: m.changed, signin: m.signin });
  };

  /** A refused header on a browser-signed-in server is the user's to fix: say so once, and
   * drop the session so the next use reconnects and may ask the host again. */
  const noteSignin = (e: Entry, pe: McpError) => {
    if (pe.signin && e.server.oauth && e.status.state !== "signin_required") {
      e.session?.close();
      emit(e, "signin_required", { error: pe.message });
    }
  };

  const entryFor = (id: string): Entry => {
    const e = entries.get(id);
    if (!e) throw new McpError(`No enabled MCP server has the id ${id}.`);
    return e;
  };

  return {
    configure(cfg: McpConfig) {
      if (closed) return;
      const next = new Map<string, ResolvedServer>();
      // A host-served server (a Google accounts entry without a client of its own) is never a
      // process and never a failure: it gets no entry, no status row and no tools at all.
      for (const s of cfg.servers ?? [])
        if (s && typeof s.id === "string" && !s.hostServed) next.set(s.id, s);
      for (const [id, e] of entries) {
        if (!next.has(id)) {
          retire(e);
          entries.delete(id);
        }
      }
      if (cfg.native) native = cfg.native;
      for (const [id, s] of next) {
        const key = JSON.stringify(s);
        const old = entries.get(id);
        if (old && old.key === key) continue;
        // A site added to the browser's list, or one removed that was added since it started, is
        // read from the list's file while it runs: the server is not a changed one.
        // A browser helper too old for saved logins is also too old to read that file.
        if (old && old.takesTicket !== false && sameBesidesSites(old.server, s)) {
          const running = !!(old.session && !old.session.closed) || !!old.connecting;
          const now = sitesOf(s.env);
          if (!running || [...(old.floor ?? [])].every((site) => now.has(site))) {
            old.server = s;
            old.key = key;
            for (const l of loaded.values()) if (l.serverId === id) l.key = key;
            continue;
          }
        }
        if (old) retire(old);
        const e: Entry = {
          server: s,
          key,
          red: new Redactor(s.secrets ?? []),
          status: { serverId: id, state: "idle", at: now() },
        };
        entries.set(id, e);
        // A browser-signed-in server with no sign-in yet needs the user, not a failure report.
        if (s.error) emit(e, s.oauth ? "signin_required" : "failed", { error: s.error });
        else emit(e, "idle");
      }
    },

    noteNative(servers: NativeServer[]) {
      native = servers;
    },

    shadowing(nativeName: string) {
      const e = shadowed(nativeName);
      return e ? { id: e.server.id, name: e.server.name } : undefined;
    },

    status() {
      return [...entries.values()].map((e) => e.status);
    },

    deliverOauthHeader(serverId: string, header: string) {
      const list = headerWaiters.get(serverId);
      if (!list?.length) return false;
      headerWaiters.delete(serverId);
      for (const w of list) w(header);
      return true;
    },

    serverIds() {
      return [...entries.keys()];
    },

    deliverLoginTicket(line) {
      const key = holdKey(line.serverId, line.leaseKey);
      const waiter = ticketWaiters.get(key);
      if (!waiter) return false;
      ticketWaiters.delete(key);
      waiter({ ticketId: line.ticketId, ticket: line.ticket });
      return true;
    },

    async tools({ server, query }) {
      const e = entryFor(server);
      if (query !== undefined && query.length > 200) throw new McpError("The query is at most 200 characters.");
      return slots.run(async () => {
        let list: McpTool[];
        try {
          const session = await connect(e);
          list = await session.listTools();
        } catch (err) {
          const pe = publicError(e, err);
          noteSignin(e, pe);
          throw new McpError(pe.message);
        }
        emit(e, "connected", { toolCount: list.length });
        const signInTool = isBrokerServer(e.server) ? list.find((tool) => tool.name === "browser_sign_in") : undefined;
        if (signInTool) e.takesTicket = "login_ticket" in ((signInTool.inputSchema as { properties?: Json } | undefined)?.properties ?? {});
        const t = terms(query, e.server.id);
        // A tool whose name reveals a secret cannot be renamed safely, so it is not offered.
        const safe = list.filter((tool) => toolNameOk(tool.name) && !e.red.reveals(tool.name) && (e.server.readOnly !== true || tool.readOnly === true) && !e.server.withoutTools?.includes(tool.name));
        const fields = (tool: McpTool) => [tool.name, tool.description, tool.title, label(e.server.name, tool.name)];
        let hits = safe.filter((tool) => matches(t, fields(tool)));
        // Nothing has every word: offer the closest few rather than nothing.
        const near = hits.length === 0 ? closest(t, safe, (tool) => tool.name, fields, 3) : [];
        if (near.length > 0) hits = near;
        const out: LoadedTool[] = [];
        for (const tool of hits) {
          if (out.length >= limits.maxPerDiscovery) break;
          const name = generatedName(e.server.id, tool.name);
          const have = loaded.get(name);
          if (!have && loaded.size >= limits.maxLoaded) break;
          const view: LoadedTool = {
            name,
            label: e.red.text(label(e.server.name, tool.name)),
            description: e.red.text(
              `${tool.description ?? tool.title ?? ""}\n\nA cancelled or failed call does not prove a write did not happen.`.trim(),
            ),
            inputSchema: e.red.value(tool.inputSchema),
          };
          if (isBrokerServer(e.server) && tool.name === "browser_sign_in") {
            // Helm fills the ticket in: the agent is not offered the argument.
            const schema = view.inputSchema as { properties?: Json };
            if (schema.properties) view.inputSchema = { ...schema, properties: withoutTicket(schema.properties) } as typeof view.inputSchema;
          }
          if (isBrokerServer(e.server) && (tool.name === "browser_claim" || tool.name === "browser_doctor")) {
            const schema = view.inputSchema as { properties?: Json };
            view.inputSchema = { ...schema, properties: { ...schema.properties, pc: PC_ARGUMENT } } as typeof view.inputSchema;
          }
          loaded.set(name, { serverId: e.server.id, key: e.key, tool: tool.name, view });
          out.push(view);
        }
        const result: DiscoveryResult = { server: e.server.id, total: safe.length, matches: hits.length, loaded: out, more: hits.length > out.length };
        if (e.server.guidance) result.guidance = e.server.guidance;
        if (near.length > 0) result.partial = true;
        return result;
      });
    },

    isLoaded(name: string) {
      const l = loaded.get(name);
      const e = l && entries.get(l.serverId);
      return !!(l && e && e.key === l.key);
    },

    async call(name: string, args: Json, signal?: AbortSignal) {
      const l = loaded.get(name);
      if (!l) throw new McpError(`${name} has not been discovered: load it with app_mcp_tools first.`);
      const e = entries.get(l.serverId);
      if (!e || e.key !== l.key) {
        loaded.delete(name);
        throw new McpError(`${name} is no longer available because its server changed. Discover it again with app_mcp_tools.`);
      }
      const browser = isBrokerServer(e.server);
      const source = { kind: "mcp" as const, server: e.red.text(e.server.name), tool: e.red.text(l.tool) };
      // Only Helm's own retry may carry an owner grant, and only Helm a login ticket: whatever an
      // agent sends is dropped.
      const given = (browser ? withoutTicket(withoutGrant(args ?? {})) : (args ?? {})) as Json;
      // `pc` is Helm's own argument: the broker never sees it.
      const { pc: named, ...rest } = given;
      const sent = (browser ? rest : given) as Json;
      const pc = browser && typeof named === "string" && named.trim() ? named.trim() : undefined;
      if (browser && l.tool === "browser_act") {
        // A step already refused for good, or already waiting on a card, never reaches the
        // browser again from the agent.
        const step = oneControl(sent);
        const k = step ? stepKey(e.server.id, typeof sent.lease_key === "string" ? sent.lease_key : "", step.ref) : "";
        if (k && neverSteps.has(k)) return { content: [{ type: "text", text: `[Helm] ${NEVER_STEP}` }], isError: true, source };
        if (k && waitingFor(k))
          return {
            content: [{ type: "text", text: "[Helm] An Approve card for this step is already waiting for the user. End your turn; their answer reaches you as a note." }],
            isError: true,
            source,
          };
      }
      if (browser && l.tool === "browser_sign_in" && sent.action === "done") {
        const key = holdKey(e.server.id, String(sent.lease_key ?? ""));
        if (ownSignIns.delete(key)) {
          stopHold(key);
          return { content: [{ type: "text", text: "[Helm] Noted. Your tab is as they left it: read the page and carry on." }], source };
        }
      }
      if (browser && l.tool === "browser_evaluate") {
        // The same code, asked again while its card waits, never reaches the browser again.
        const code = oneExpression(sent);
        if (code !== null && waitingFor(codeKey(e.server.id, typeof sent.lease_key === "string" ? sent.lease_key : "", code)))
          return {
            content: [{ type: "text", text: "[Helm] An Approve card for this code is already waiting for the user. End your turn; their answer reaches you as a note." }],
            isError: true,
            source,
          };
      }
      const savedLogin = browser && l.tool === "browser_sign_in" && sent.action === "saved_login";
      const said = (text: string) => ({ content: [{ type: "text", text: `[Helm] ${e.red.text(text)}` }], isError: true, source });
      if (savedLogin) {
        if (e.takesTicket === false) return said("The browser tool on this PC is too old for saved logins; update it and chats can sign in with them for you.");
        const lease = typeof sent.lease_key === "string" ? sent.lease_key : "";
        if (!lease || typeof sent.login !== "string" || !sent.login.trim()) return said("Name the tab (lease_key) and the saved login (login, its label from app_logins list).");
        if (pc && pc.toLowerCase() !== "here") return said('A saved login is used only on this chat\'s own PC: claim a tab with pc "here" and sign in there.');
        if (farLeases.has(holdKey(e.server.id, lease))) return said('This tab is on another PC, and a saved login is used only on this chat\'s own: claim a tab with pc "here" and sign in there.');
      }
      return slots.run(async () => {
        let raw: Json | undefined;
        // Where the call runs: a tab stays on the PC it was claimed on; a new one goes to the PC
        // the user is at (the host knows which).
        let far: Far | undefined;
        const notes: string[] = [];
        const onTab = browser && typeof sent.lease_key === "string" ? farLeases.get(holdKey(e.server.id, sent.lease_key)) : undefined;
        if (onTab || (browser && typeof sent.lease_key !== "string" && STARTS.has(l.tool))) {
          const a = await farCall(l.tool, sent, onTab ? { device: onTab.far.uid } : pc ? { pc } : {});
          const where = a.pc?.name ?? "the other PC";
          const failed = (text: string) => ({ content: [{ type: "text", text: `[Helm] ${e.red.text(text)}` }], isError: true, source });
          if (a.pc && a.result) {
            raw = a.result;
            far = onTab?.far ?? { uid: a.pc.uid, name: a.pc.name, own: a.ownBrowsers };
            notes.push(...(a.notes ?? []));
          } else if (a.unavailable) {
            // Nothing ran there. A tab already there, or a PC asked for by name, has no stand-in.
            if (onTab || pc) return failed(`The browser on ${where} could not be used: ${a.unavailable} To use this PC's browser instead, claim a tab with pc "here".`);
            notes.push(`The browser on ${where}, where the user last typed from, could not be used (${a.unavailable}), so this used this PC's.`);
          } else if (a.failed) {
            return failed(`The browser on ${where} did not answer: ${a.failed} The call may have run there, so look before you repeat it.`);
          }
        }
        // The ticket goes on this one call and on nothing Helm keeps: `sent` never holds it.
        let login: { ticketId: string; ticket: string } | undefined;
        if (raw === undefined) {
          try {
            const session = await connect(e);
            let outgoing = sent;
            if (savedLogin) {
              const got = await loginTicket(e, String(sent.lease_key), String(sent.login));
              if (typeof got === "string") return said(got);
              login = got;
              // Scrubbed from anything the server says back.
              e.red.add(login.ticket);
              outgoing = { ...sent, login_ticket: login.ticket };
            }
            raw = await session.callTool(l.tool, outgoing, signal);
          } catch (err) {
            // Whether anything was typed is not known.
            if (login) await reportLogin(login.ticketId, "unclear");
            const pe = publicError(e, err);
            noteSignin(e, pe);
            throw pe;
          }
        }
        // The broker hands out its lease key on purpose: only that server's own accepted keys,
        // in the broker's minting shape, skip the shape rules (see `leaseKeysOf` and `Redactor.text`).
        let r: { content: Json[]; isError?: boolean } = formatResult(raw, e.red, limits, browser ? leaseKeysOf(raw) : []);
        // A refusal means the broker typed nothing.
        if (login) await reportLogin(login.ticketId, r.isError ? "refused" : loginOutcome(textOf(r)));
        if (browser) {
          if (l.tool === "browser_claim" && !r.isError && far) {
            const got = acceptedValue(textOf(r));
            if (typeof got?.key === "string") {
              farLeases.set(holdKey(e.server.id, got.key), { entry: e, leaseKey: got.key, far });
              notes.push(`This tab is in the browser on ${far.name}${pc ? "" : ", where the user last typed from"}. Files it saves are copied here. To use this chat's own PC instead, claim with pc "here".`);
            }
          }
          if (l.tool === "browser_claim" && !r.isError && typeof sent.purpose === "string") {
            const got = acceptedValue(textOf(r));
            if (typeof got?.key === "string") {
              const key = holdKey(e.server.id, got.key);
              leasePurposes.set(key, sent.purpose);
              leases.set(key, { entry: e, leaseKey: got.key, browser: String(got.browserId ?? sent.browser ?? ""), at: now() });
              tidyLater();
            }
          }
          const lease = typeof sent.lease_key === "string" ? holdKey(e.server.id, sent.lease_key) : "";
          const away = farLeases.get(lease)?.far;
          if (l.tool === "browser_sign_in" && ownBrowserSignIn(sent, r.isError, leases.get(lease)?.browser, away ? away.own : e.server.env?.BROKER_ATTACHED_BROWSERS)) {
            const what = typeof sent.what === "string" && sent.what.trim() ? sent.what.trim().slice(0, 200) : "the site";
            r = { content: [{ type: "text", text: `[Helm] ${OWN_SIGN_IN_ASKED}` }] };
            ownSignIns.add(lease);
            if (!holds.has(lease)) {
              const ev: HoldEvent = { kind: "sign_in", serverId: e.server.id, leaseKey: String(sent.lease_key), sentence: `Sign in to ${what} in your browser. The tab is open.` };
              startHold(e, ev);
              reportHold(ev);
            }
            return { content: r.content, source };
          }
          const site = r.isError ? siteToAsk(textOf(r), hostOf(l.tool === "browser_download" && textOf(r).includes("file is on a site") ? sent.url : leaseUrls.get(lease))) : undefined;
          if (site && away) {
            r = { content: [...r.content, { type: "text", text: `[Helm] This tab is in the browser on ${away.name}, and the sites chats may click on there are that PC's own. To go on, claim with pc "here" and work in this PC's browser, where app_mcp_servers allow_site can add ${site}.` }], isError: true };
          } else if (site) {
            const asked = await opts.hostRequest?.(SITE_OP, { site, reason: leasePurposes.get(lease) ?? "" }, { timeoutMs: 30_000, mutating: true }).catch(() => undefined);
            if (asked?.ok) r = { content: [...r.content, { type: "text", text: `[Helm] The user now sees a card asking to let chats click on ${site}. End your turn unless you can go on without it: their answer reaches you as a note. Do not ask them to change a setting.` }], isError: true };
          }
          const ev = holdEvent(e.server.id, l.tool, sent, r.isError, textOf(r));
          // No card for a tab on another PC: its key and its list are that PC's, and the user
          // is at that browser.
          const carded =
            !away && (ev?.kind === "needs_owner" || ev?.kind === "needs_approval")
              ? await askForCard(e, l.tool, sent, r)
              : undefined;
          if (carded) r = carded;
          else noteBrowserCall(e, l.tool, sent, r);
          if (l.tool === "browser_release" && !r.isError) farLeases.delete(lease);
        }
        if (notes.length > 0) r = { ...r, content: [...r.content, ...notes.map((n) => ({ type: "text", text: `[Helm] ${e.red.text(n)}` }))] };
        return { content: r.content, isError: r.isError || undefined, source };
      });
    },

    turn(open: boolean) {
      turnOpen = open;
      if (open) clearTimeout(tidyTimer);
      else tidyLater();
    },

    deliverOwnerGrant(line) {
      const w = waitingSteps.get(line.requestId);
      if (!w || w.entry.server.id !== line.serverId || w.leaseKey !== line.leaseKey || w.ref !== line.ref) return false;
      // One grant, one retry: the step stops waiting whatever happens next.
      waitingSteps.delete(line.requestId);
      const e = w.entry;
      const report = (ok: boolean, text: string) =>
        void opts
          .hostRequest?.(STEP_RESULT_OP, { requestId: line.requestId, ok, text: text.split(line.grant).join("[grant]").slice(0, 8000) }, { timeoutMs: 10_000 })
          .catch(() => {});
      void (async () => {
        stopHold(holdKey(e.server.id, w.leaseKey));
        if (now() - w.at > capMs || entries.get(e.server.id) !== e) {
          report(false, "The browser server changed, or the step waited too long; nothing was retried.");
          return;
        }
        try {
          const r = await slots.run(async () => formatResult(await (await connect(e)).callTool(w.tool, { ...w.args, owner_grant: line.grant }), e.red, limits));
          report(!r.isError, textOf(r));
        } catch (err) {
          report(false, publicError(e, err).message);
        }
      })();
      return true;
    },

    close() {
      closed = true;
      for (const e of entries.values()) retire(e);
      for (const k of [...holds.keys()]) stopHold(k);
      waitingSteps.clear();
      entries.clear();
      loaded.clear();
    },
  };
}
