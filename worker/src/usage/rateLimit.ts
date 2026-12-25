// The passive plan-usage reader: a `rate_limit_event` line from the claude binary becomes one
// `plan_usage` line to the host. Helm reads nothing but what the binary already printed in this
// chat: no token store, no endpoint.
//
// `unifiedWindows` holds the figures of both plan windows (`five_hour`, `seven_day`) as of Claude's
// last answer. `rateLimitType` names the window that limits the chat most, which can also be one
// model's own (`seven_day_opus`, `seven_day_sonnet`) or paid extra usage (`overage`), and `status`
// says whether the request went through. `utilization` is always a fraction, above 1 past the cap,
// and reset times are epoch seconds (host/crates/usage/NOTES.md).

export interface PlanUsageWindow {
  kind: string;
  /** Percent used, 0 to 100, or null when the event carried no number. */
  pct: number | null;
  /** Epoch milliseconds, or null. */
  resetsAt: number | null;
  /** Whether Claude took the request this event is about, or null when the event does not say. */
  answered: boolean | null;
}

export interface PlanUsageLine {
  type: "plan_usage";
  source: "rate_limit_event";
  windows: PlanUsageWindow[];
  at: number;
}

type Json = Record<string, unknown>;

const WINDOWS = new Set(["five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet"]);

function obj(v: unknown): Json {
  return v && typeof v === "object" && !Array.isArray(v) ? (v as Json) : {};
}

function figures(w: Json): Pick<PlanUsageWindow, "pct" | "resetsAt"> {
  const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null);
  const used = num(w.utilization);
  const resets = num(w.resetsAt);
  return {
    // Rounded to a tenth: 0.57 * 100 is 56.99999999999999.
    pct: used === null ? null : Math.min(100, Math.round(used * 1000) / 10),
    resetsAt: resets ? Math.round(resets * 1000) : null,
  };
}

/** The `plan_usage` line for one `rate_limit_event` record, or null when it says nothing usable. */
export function planUsageFromRateLimit(rec: Json, now: number): PlanUsageLine | null {
  const info = obj(rec.rate_limit_info ?? rec);
  // Over the window a request still goes through while extra usage the person pays for is allowed.
  // `isUsingOverage` does not say that: it stays true after extra usage has run out as well.
  const took = (status: unknown) => status === "allowed" || status === "allowed_warning";
  const answered = took(info.status) ? true : info.status === "rejected" ? took(info.overageStatus) : null;
  const limiting = typeof info.rateLimitType === "string" ? info.rateLimitType : "";
  const windows = new Map<string, PlanUsageWindow>();
  for (const [kind, w] of Object.entries(obj(info.unifiedWindows))) {
    if (!WINDOWS.has(kind)) continue;
    const own = figures(obj(w));
    // A refusal is about the limiting window only; the other one just has its figures here. When
    // paid extra usage is what ran out, the window that needed it is the one that is full.
    const full = limiting === "overage" && answered === false && (own.pct ?? 0) >= 100;
    windows.set(kind, { kind, ...own, answered: full ? false : answered || null });
  }
  if (WINDOWS.has(limiting)) {
    const own = figures(info);
    const both = windows.get(limiting);
    windows.set(limiting, { kind: limiting, pct: own.pct ?? both?.pct ?? null, resetsAt: own.resetsAt ?? both?.resetsAt ?? null, answered });
  }
  const said = [...windows.values()].filter((w) => w.pct !== null || w.resetsAt !== null || w.answered !== null);
  return said.length ? { type: "plan_usage", source: "rate_limit_event", windows: said, at: now } : null;
}
