// Money questions from any chat: a small MCP server Helm carries itself, over the stdio
// transport, that reads a self-hosted finance tracker through its web API.
//
// It only ever sends GET requests, and only to the addresses in TOOLS, so nothing a chat asks
// can change a figure, import a statement or move money. The address comes from MONEY_URL and
// the access token from MONEY_TOKEN, both set on the server's row in Settings; the token goes
// to that address alone, never into an answer or an error.

import readline from "node:readline";
import { pathToFileURL } from "node:url";

type Json = Record<string, unknown>;

interface Tool {
  name: string;
  path: string;
  description: string;
  args: Record<string, string>;
  required?: string[];
}

const PERIOD = { start: "First day, YYYY-MM-DD.", end: "Last day, YYYY-MM-DD." };
const PROFILE = { profile_id: "One person's figures only: an id from money_people." };
const STEP = { granularity: "monthly, quarterly or yearly." };

export const TOOLS: readonly Tool[] = [
  {
    name: "money_accounts",
    path: "/api/transactions/accounts",
    description: "Every account with its balance and the date of that balance. Call it first: the dates say how far the figures go.",
    args: {},
  },
  { name: "money_people", path: "/api/profiles", description: "The people whose accounts are tracked.", args: {} },
  {
    name: "money_net_worth",
    path: "/api/holdings/summary",
    description: "Net worth on a day, with assets, debts and the split by account type and institution, in the preferred currency.",
    args: { as_of: "The day, YYYY-MM-DD (default today).", ...PROFILE },
  },
  {
    name: "money_net_worth_history",
    path: "/api/holdings/history",
    description: "Net worth over time.",
    args: { ...PERIOD, ...STEP, ...PROFILE },
    required: ["start", "end"],
  },
  {
    name: "money_cash_flow",
    path: "/api/holdings/cash-flow",
    description: "Income, spending and what was saved in each month, quarter or year.",
    args: { ...PERIOD, ...STEP, ...PROFILE },
    required: ["start", "end"],
  },
  {
    name: "money_by_category",
    path: "/api/transactions/by-category",
    description: "Totals for each category over a period, already converted to the preferred currency.",
    args: { ...PERIOD, direction: "outflow for spending or income; left out, the net of both.", accounts: "Account ids, comma separated.", categories: "Category ids, comma separated.", ...PROFILE },
    required: ["start", "end"],
  },
  {
    name: "money_transactions",
    path: "/api/transactions",
    description: "Single transactions, newest first, a page at a time. Amounts are in each account's own currency: never add two currencies up. For totals use money_by_category.",
    args: { ...PERIOD, search: "Words in the description, such as a shop's name.", accounts: "Account ids, comma separated.", categories: "Category ids, comma separated.", sort: "date, amount or category.", sort_dir: "asc or desc.", page: "Page number from 1.", limit: "Rows on a page (default 25, at most 200).", ...PROFILE },
  },
  { name: "money_categories", path: "/api/transactions/categories", description: "The categories and their ids.", args: {} },
  {
    name: "money_budget",
    path: "/api/budget/{month}",
    description: "A month's budget beside what was spent.",
    args: { month: "The month, YYYY-MM." },
    required: ["month"],
  },
];

/** Longer answers are cut here, with a line that says so. */
const MAX_ANSWER = 60_000;
const TIMEOUT_MS = 20_000;

export interface Config {
  url: string | undefined;
  token: string | undefined;
}

class Refusal extends Error {}

/** The address a call reads, or a refusal in words. */
export function addressOf(tool: Tool, args: Json, base: string | undefined): URL {
  if (!base) throw new Refusal("No address is set. In Settings, MCP, open this server and fill in MONEY_URL.");
  let root: URL;
  try {
    root = new URL(base);
  } catch {
    throw new Refusal("MONEY_URL is not a web address.");
  }
  for (const k of Object.keys(args)) if (!(k in tool.args)) throw new Refusal(`${tool.name} takes no ${k}. It takes: ${Object.keys(tool.args).join(", ") || "nothing"}.`);
  for (const k of tool.required ?? []) if (args[k] === undefined || args[k] === "") throw new Refusal(`${k} is required: ${tool.args[k]}`);
  const rest = { ...args };
  let at = tool.path;
  if (at.includes("{month}")) {
    if (!/^\d{4}-\d{2}$/.test(String(rest.month))) throw new Refusal("month is written YYYY-MM.");
    at = at.replace("{month}", String(rest.month));
    delete rest.month;
  }
  const url = new URL(root.pathname.replace(/\/+$/, "") + at, root);
  if ("granularity" in tool.args) rest.granularity ??= "monthly";
  if (rest.limit !== undefined) rest.limit = Math.min(200, Math.max(1, Number(rest.limit) || 25));
  for (const [k, v] of Object.entries(rest)) if (v !== undefined && v !== null && v !== "") url.searchParams.set(k, String(v));
  return url;
}

async function read(tool: Tool, args: Json, cfg: Config): Promise<string> {
  const url = addressOf(tool, args, cfg.url);
  let res: Response;
  try {
    res = await fetch(url, {
      method: "GET",
      redirect: "error",
      headers: { accept: "application/json", ...(cfg.token ? { authorization: `Bearer ${cfg.token}` } : {}) },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch {
    throw new Refusal("The finance tracker did not answer. It may be off, or its address may have changed.");
  }
  if (res.status === 401 || res.status === 403) throw new Refusal("The finance tracker refused the access token. A new one goes in MONEY_TOKEN on this server's row in Settings, MCP: app_mcp_servers can open that page for the user.");
  const text = await res.text();
  if (!res.ok) throw new Refusal(`The finance tracker answered with an error (${res.status}): ${text.slice(0, 300)}`);
  if (!(res.headers.get("content-type") ?? "").includes("json")) throw new Refusal("That address answered with a web page, not figures. Check MONEY_URL.");
  return text.length > MAX_ANSWER ? `${text.slice(0, MAX_ANSWER)}\n[Cut here: ask for a shorter period or fewer rows.]` : text;
}

/** The reply to one request, or undefined for a notification. */
export async function answer(msg: Json, cfg: Config): Promise<Json | undefined> {
  if (msg.id === undefined) return undefined;
  const ok = (result: Json) => ({ jsonrpc: "2.0", id: msg.id, result });
  const params = (msg.params ?? {}) as Json;
  switch (msg.method) {
    case "initialize":
      return ok({ protocolVersion: params.protocolVersion ?? "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "money", version: "1" } });
    case "ping":
      return ok({});
    case "tools/list":
      return ok({
        tools: TOOLS.map((t) => ({
          name: t.name,
          description: t.description,
          annotations: { readOnlyHint: true },
          inputSchema: {
            type: "object",
            properties: Object.fromEntries(Object.entries(t.args).map(([k, description]) => [k, { type: k === "page" || k === "limit" ? "integer" : "string", description }])),
            required: t.required ?? [],
            additionalProperties: false,
          },
        })),
      });
    case "tools/call": {
      const tool = TOOLS.find((t) => t.name === params.name);
      if (!tool) return { jsonrpc: "2.0", id: msg.id, error: { code: -32602, message: "There is no such tool." } };
      try {
        return ok({ content: [{ type: "text", text: await read(tool, (params.arguments ?? {}) as Json, cfg) }] });
      } catch (e) {
        const text = e instanceof Refusal ? e.message : "That could not be read.";
        return ok({ content: [{ type: "text", text }], isError: true });
      }
    }
    default:
      return { jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "Not supported." } };
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const cfg: Config = { url: process.env.MONEY_URL?.trim(), token: process.env.MONEY_TOKEN?.trim() };
  const send = (v: Json) => void process.stdout.write(`${JSON.stringify(v)}\n`);
  readline.createInterface({ input: process.stdin }).on("line", (line) => {
    if (!line.trim()) return;
    let msg: Json;
    try {
      msg = JSON.parse(line) as Json;
    } catch {
      return;
    }
    void answer(msg, cfg).then((r) => r && send(r));
  });
}
