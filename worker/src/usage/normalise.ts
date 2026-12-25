// Turns the binary's `get_usage` answer into Helm's reading, for a chat's worker and for the
// usage helper. Only the fields
// named here are read; anything else in the answer is ignored.

export interface PlanWindow {
  /** Percent used, 0 to 100 (fractions allowed); null when the binary gave no number. */
  pct: number | null;
  /** Epoch milliseconds; null when unknown. */
  resetsAt: number | null;
}

export interface ModelWindow extends PlanWindow {
  model: string;
}

export interface ControlReading {
  plan: string | null;
  fiveHour: PlanWindow | null;
  weekly: PlanWindow | null;
  perModel: ModelWindow[];
}

type Json = Record<string, unknown>;

function obj(v: unknown): Json {
  return v && typeof v === "object" && !Array.isArray(v) ? (v as Json) : {};
}

function num(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

/** An ISO string, or epoch seconds or milliseconds, as epoch milliseconds. */
export function toMillis(v: unknown): number | null {
  if (typeof v === "string") {
    const t = Date.parse(v);
    return Number.isNaN(t) ? null : t;
  }
  const n = num(v);
  if (n === null) return null;
  return n < 1e11 ? Math.round(n * 1000) : Math.round(n);
}

function window(v: unknown): PlanWindow | null {
  const w = obj(v);
  const pct = num(w.utilization);
  const resetsAt = toMillis(w.resets_at);
  if (pct === null && resetsAt === null) return null;
  return { pct, resetsAt };
}

/** What a `get_usage` answer came to: figures, no plan limits at all, or limits with no figures this time. */
export type Normalised = { kind: "reading"; reading: ControlReading } | { kind: "no_limits" } | { kind: "no_figures" };

/**
 * The reading for a `get_usage` response body. `no_limits` means the sign-in really has none (the
 * binary says so, or names no plan); `no_figures` means it has limits but gave no windows this time,
 * which a caller treats as a hiccup and keeps the numbers it already holds.
 */
export function normaliseControl(raw: unknown): Normalised {
  const r = obj(raw);
  const rl = obj(r.rate_limits);
  if (r.rate_limits_available === false) return { kind: "no_limits" };
  const perModel: ModelWindow[] = [];
  const scoped = Array.isArray(rl.model_scoped) ? rl.model_scoped : [];
  for (const m of scoped) {
    const mo = obj(m);
    const w = window(mo);
    if (w && typeof mo.display_name === "string") perModel.push({ model: mo.display_name, ...w });
  }
  for (const [key, name] of [
    ["seven_day_opus", "Opus"],
    ["seven_day_sonnet", "Sonnet"],
  ] as const) {
    const w = window(rl[key]);
    if (w && !perModel.some((x) => x.model === name)) perModel.push({ model: name, ...w });
  }
  const reading: ControlReading = {
    plan: typeof r.subscription_type === "string" ? r.subscription_type : null,
    fiveHour: window(rl.five_hour),
    weekly: window(rl.seven_day),
    perModel,
  };
  if (reading.fiveHour || reading.weekly || perModel.length > 0) return { kind: "reading", reading };
  return r.rate_limits_available === true || reading.plan !== null ? { kind: "no_figures" } : { kind: "no_limits" };
}

/** What a usage read answers the host with. */
export type UsageAnswer =
  | { ok: true; reading: ControlReading; version: string | null }
  | { ok: false; reason: "no_limits" | "no_figures"; message: string; version: string | null };

/** A `get_usage` response body as the answer to the host. */
export function usageAnswer(raw: unknown, version: string | null): UsageAnswer {
  const n = normaliseControl(raw);
  if (n.kind === "reading") return { ok: true, reading: n.reading, version };
  const message =
    n.kind === "no_limits" ? "The binary reports no plan limits for this sign-in." : "The binary returned no usage figures this time.";
  return { ok: false, reason: n.kind, message, version };
}
