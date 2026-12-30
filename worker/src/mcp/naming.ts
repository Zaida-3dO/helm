// Generated names and discovery search for MCP tools.
//
// A discovered tool is called by `mcp_<serverId>_<sanitised name, ≤ 20>_<12 hex of the name's
// SHA-256>`, labelled "<server name> · <tool name>". Search folds case, dashes, underscores and
// whitespace; a tool matches when one of its name, description or presented name contains every
// term; a leading presented `mcp_<server>_` in a term is ignored; a query of separators only
// matches nothing.

import { createHash } from "node:crypto";

/** The longest tool name, in bytes, accepted from an MCP server or asked for by a caller. */
export const MAX_TOOL_NAME_BYTES = 256;

/** True for a tool name that is present and within the cap (counted in UTF-8 bytes). */
export function toolNameOk(name: unknown): name is string {
  return typeof name === "string" && name !== "" && Buffer.byteLength(name, "utf8") <= MAX_TOOL_NAME_BYTES;
}

export function generatedName(serverId: string, tool: string): string {
  if (Buffer.byteLength(tool, "utf8") > MAX_TOOL_NAME_BYTES) throw new RangeError(`A tool name is at most ${MAX_TOOL_NAME_BYTES} bytes.`);
  const hash = createHash("sha256").update(tool).digest("hex").slice(0, 12);
  const clean = tool
    .toLowerCase()
    .replace(/[^a-z0-9_]+/g, "_")
    .replace(/_+/g, "_")
    .replace(/^_|_$/g, "")
    .slice(0, 20)
    .replace(/_$/, "");
  return `mcp_${serverId}_${clean || "tool"}_${hash}`;
}

export function label(serverName: string, tool: string): string {
  return `${serverName} · ${tool}`;
}

const fold = (s: string) => s.toLowerCase().replace(/[-_\s]+/g, "");

/** The search terms, or `null` for "match everything", or `[]` for "match nothing". */
export function terms(query: string | undefined, serverId: string): string[] | null {
  if (query === undefined || query.trim() === "") return null;
  const prefix = `mcp_${serverId}_`;
  const out = query
    .split(/\s+/)
    .map((t) => (t.toLowerCase().startsWith(prefix) ? t.slice(prefix.length) : t))
    .map(fold)
    .filter((t) => t !== "");
  return out;
}

const FILLER = new Set(["a", "an", "and", "for", "in", "my", "of", "on", "or", "the", "to", "with"]);

/**
 * For a search where nothing has every word: the things named outright and those with at least half
 * of the words, best first. A long query, or a list of names, still finds what it is after.
 */
export function closest<T>(t: string[] | null, items: T[], name: (x: T) => string, fields: (x: T) => (string | undefined)[], max: number): T[] {
  const words = (t ?? []).filter((w) => !FILLER.has(w));
  if (words.length < 2) return [];
  const scored = items.map((item) => {
    const own = fold(name(item));
    const all = [own, ...fields(item).map((f) => fold(f ?? ""))];
    const has = (w: string) => all.some((f) => f.includes(w) || (w.length > 3 && w.endsWith("s") && f.includes(w.slice(0, -1))));
    const found = words.filter(has);
    const named = words.some((w) => own === w || own === `app${w}`);
    const inName = found.filter((w) => own.includes(w)).length;
    return { item, keep: named || found.length * 2 >= words.length, score: (named ? 1000 : 0) + found.length * 10 + inName };
  });
  return scored
    .filter((s) => s.keep)
    .sort((a, b) => b.score - a.score)
    .slice(0, max)
    .map((s) => s.item);
}

export function matches(t: string[] | null, fields: (string | undefined)[]): boolean {
  if (t === null) return true;
  if (t.length === 0) return false;
  return fields.some((f) => {
    if (!f) return false;
    const ff = fold(f);
    return t.every((term) => ff.includes(term));
  });
}
