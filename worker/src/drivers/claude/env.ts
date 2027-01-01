// The claude child's environment. Credentials and nesting markers are stripped unless
// API-key mode is on. Non-essential traffic and auto-update are switched off.
//
// One exception: a chat on a local model server (`claude.local`). It gets that server's address as
// the base URL and the server's own key as the auth token, and never the user's sign-in or an
// Anthropic key.
//
// The other exception: a long-lived Claude token the person saved in Helm. The host hands it over
// in `HELM_CLAUDE_TOKEN`; it is read once, removed from this process, and set on the claude child
// as `CLAUDE_CODE_OAUTH_TOKEN` only (never on a command line, never for a local chat, never for an
// API-key launch). A child that holds it never has to refresh a sign-in of its own.

import { DEFAULT_EFFORT, isEffort, LOCAL_THINKING_TOKENS, type LocalLaunch } from "../../protocol/types.ts";

export const STRIPPED_UNLESS_API_KEY_MODE = [
  "ANTHROPIC_API_KEY",
  "ANTHROPIC_AUTH_TOKEN",
  "ANTHROPIC_BASE_URL",
  "CLAUDE_CODE_OAUTH_TOKEN",
  "CLAUDECODE",
] as const;

/** Where the host hands the worker a local server's key. The worker reads it once (`takeLocalKey`),
 * removes it from its own environment, and never passes it on under this name. */
export const LOCAL_KEY_VAR = "HELM_LOCAL_MODEL_KEY";

/** Where the host hands the worker or helper the saved Claude token. Read once (`takeClaudeToken`),
 * removed from the process environment, and never passed on under this name. */
export const CLAUDE_TOKEN_VAR = "HELM_CLAUDE_TOKEN";

/** Always removed: variables that would make the child look like part of another agent's session,
 * Helm's own Node compile cache (set for the worker and helpers only), and the two hand-over names. */
export const ALWAYS_STRIPPED = ["CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SSE_PORT", "NODE_COMPILE_CACHE", LOCAL_KEY_VAR, CLAUDE_TOKEN_VAR] as const;

/** Removed from a local chat on top of the credential variables: another provider, or headers that
 * could carry a credential to the local server. */
const STRIPPED_FOR_LOCAL = ["ANTHROPIC_CUSTOM_HEADERS"];
const STRIPPED_PREFIX_FOR_LOCAL = ["CLAUDE_CODE_USE_"];

/** Sent when the server needs no key: Claude Code must always have a token of its own to use, or it
 * would fall back to the user's sign-in. */
const LOCAL_KEY_PLACEHOLDER = "local";

export const FORCED: Readonly<Record<string, string>> = {
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  DISABLE_AUTOUPDATER: "1",
};

/** Claude Code opens the files and folders a prompt names with `@path` itself, whatever tools are
 * off, and puts their content in front of the model. A lean chat hears people who are not its
 * owner, so for it that is switched off. */
const NO_ATTACHMENTS = { CLAUDE_CODE_DISABLE_ATTACHMENTS: "1" };

/**
 * Reads the local server key the host passed in `env` and removes it there, so nothing the worker
 * starts later (claude, MCP servers, hooks) can see it. Undefined when the launch brought none.
 */
export function takeLocalKey(env: Record<string, string | undefined>): string | undefined {
  let key: string | undefined;
  // Windows env names are case-insensitive: compare upper-cased.
  for (const k of Object.keys(env)) {
    if (k.toUpperCase() !== LOCAL_KEY_VAR) continue;
    key = env[k];
    delete env[k];
  }
  return key === undefined || key === "" ? undefined : key;
}

/**
 * Reads the saved Claude token the host passed in `env` and removes it there, so nothing the worker
 * starts later (MCP servers, hooks) can see it under that name. Undefined when the launch brought none.
 */
export function takeClaudeToken(env: Record<string, string | undefined>): string | undefined {
  let token: string | undefined;
  // Windows env names are case-insensitive: compare upper-cased.
  for (const k of Object.keys(env)) {
    if (k.toUpperCase() !== CLAUDE_TOKEN_VAR) continue;
    token = env[k];
    delete env[k];
  }
  return token === undefined || token.trim() === "" ? undefined : token.trim();
}

/**
 * The base URL a local chat may use: plain http to this machine. Returns it without a trailing
 * slash. Anything else throws, so a launch can never send the local key (or a prompt) to another host.
 */
export function assertLoopbackHttp(baseUrl: string): string {
  let u: URL;
  try {
    u = new URL(baseUrl);
  } catch {
    throw new Error("the local model server's address is not a valid URL");
  }
  const loopback = u.hostname === "127.0.0.1" || u.hostname === "localhost" || u.hostname === "[::1]";
  if (u.protocol !== "http:" || !loopback || u.username !== "" || u.password !== "") {
    throw new Error("a local model server must be on this machine and use plain http (127.0.0.1, localhost or ::1)");
  }
  return u.origin + (u.pathname === "/" ? "" : u.pathname.replace(/\/+$/, ""));
}

/** The thinking budget for a local chat: the effort's, or the launch's own figure when it has no effort. */
export function localThinkingTokens(local: Pick<LocalLaunch, "thinkingTokens">, effort: string | undefined): number {
  if (isEffort(effort)) return LOCAL_THINKING_TOKENS[effort];
  if (typeof local.thinkingTokens === "number" && local.thinkingTokens >= 0) return Math.floor(local.thinkingTokens);
  return LOCAL_THINKING_TOKENS[DEFAULT_EFFORT];
}

/**
 * The JSON for `CLAUDE_CODE_EXTRA_BODY` on a local chat: tool names the local server is told
 * about for parsing only, so a reply that writes a call for a tool outside the chat's short list
 * can still be understood rather than printed. It is additive: a server that does not know the
 * field ignores it. Never set for a Claude chat.
 */
export function localExtraBody(names: string[]): string {
  return JSON.stringify({ parse_only_tool_names: names });
}

export function buildClaudeEnv(
  base: Record<string, string | undefined>,
  opts: { apiKeyMode?: boolean; chatId?: string; local?: LocalLaunch; localKey?: string; claudeToken?: string; effort?: string; localExtraBody?: string; lean?: boolean },
): Record<string, string> {
  const local = opts.local;
  const strip = new Set<string>(ALWAYS_STRIPPED.map((k) => k.toUpperCase()));
  // A local chat never carries Anthropic credentials, whatever API-key mode says.
  if (!opts.apiKeyMode || local) for (const k of STRIPPED_UNLESS_API_KEY_MODE) strip.add(k);
  if (local) for (const k of STRIPPED_FOR_LOCAL) strip.add(k);
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(base)) {
    if (v === undefined) continue;
    // Windows env names are case-insensitive: compare upper-cased.
    const upper = k.toUpperCase();
    if (strip.has(upper)) continue;
    if (local && STRIPPED_PREFIX_FOR_LOCAL.some((p) => upper.startsWith(p))) continue;
    out[k] = v;
  }
  for (const [k, v] of Object.entries(FORCED)) out[k] = v;
  if (opts.lean) Object.assign(out, NO_ATTACHMENTS);
  if (opts.chatId) out.HELM_CHAT_ID = opts.chatId;
  if (local) applyLocal(out, local, opts.localKey, opts.effort, opts.localExtraBody);
  // The saved token is set after the stripping above, and only where it is the sign-in to use: not
  // for a local chat, and not when API-key mode has chosen a key.
  else if (opts.claudeToken && !opts.apiKeyMode) out.CLAUDE_CODE_OAUTH_TOKEN = opts.claudeToken;
  return out;
}

/** The other ways Claude Code can be pointed at a provider; a local chat has none of them on. */
const OTHER_PROVIDERS = [
  "CLAUDE_CODE_USE_BEDROCK",
  "CLAUDE_CODE_USE_VERTEX",
  "CLAUDE_CODE_USE_FOUNDRY",
  "CLAUDE_CODE_USE_MANTLE",
  "CLAUDE_CODE_USE_ANTHROPIC_AWS",
  "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
] as const;

/**
 * What decides where a local chat's requests go and which model they name, without the key. It is
 * set in the process environment and also pinned in the launch's `--settings`, because Claude Code
 * applies the `env` block of a user or project settings file on top of the process environment: a
 * file there could otherwise send the chat (and its key) elsewhere, or switch another provider on.
 * The token is never in it: a settings argument is on the command line.
 */
export function localPinnedEnv(local: LocalLaunch): Record<string, string> {
  const model = typeof local.model === "string" ? local.model.trim() : "";
  if (!model) throw new Error("a local chat needs the server's model name");
  return {
    ANTHROPIC_BASE_URL: assertLoopbackHttp(local.baseUrl),
    CLAUDE_CODE_USE_GATEWAY: "1",
    // Every model slot is the local model, so the small-model jobs and sub-agents stay on it too
    // (a sub-agent model the user set for Claude would be a name the local server does not have).
    ANTHROPIC_MODEL: model,
    ANTHROPIC_SMALL_FAST_MODEL: model,
    ANTHROPIC_DEFAULT_OPUS_MODEL: model,
    ANTHROPIC_DEFAULT_SONNET_MODEL: model,
    ANTHROPIC_DEFAULT_HAIKU_MODEL: model,
    CLAUDE_CODE_SUBAGENT_MODEL: model,
    ...Object.fromEntries(OTHER_PROVIDERS.map((k) => [k, "0"])),
    ...(local.paid === true ? PAID_WAITS : CARD_WAITS),
  };
}

/** A request can wait a long time for the graphics card, so a chat standing in line, or a sub-agent
 * of it, must outlast three limits of Claude Code's: ten minutes for a whole request (an hour here),
 * five minutes without a word from the server (30, the most it allows), and ten tries at a server
 * that is busy or away (now hundreds, over many hours). */
const CARD_WAITS = {
  API_TIMEOUT_MS: "3600000",
  CLAUDE_STREAM_IDLE_TIMEOUT_MS: "1800000",
  CLAUDE_CODE_RETRY_WATCHDOG: "1",
} as const;

/** Each try at a paid model may cost money, so there are few of them. */
const PAID_WAITS = { CLAUDE_CODE_MAX_RETRIES: "3" } as const;

/** Refusals that say the prompt outgrew the model's window (the server's own wording, matched loosely).
 * The renderer matches the same phrasings to pick which banner an interrupted chat shows; keep the two
 * lists in step (ui/src/transcript/rowMeta.ts). */
const TOO_LONG_PHRASES = [/prompt is too long/i, /context length exceeded/i, /maximum context length/i, /too many tokens/i];

/** True when the upstream error text is a too-long refusal rather than another fault. */
export function isContextRefusal(error: string): boolean {
  return TOO_LONG_PHRASES.some((re) => re.test(error));
}

/**
 * When a turn died on a too-long refusal and the chat's window is known, the sentence that names
 * the window and points at the way out, so the interrupted banner is not a bare dead end that
 * "Continue" re-fails. Null when the error is not that refusal or the window was never learned.
 */
export function contextRefusalNote(error: string, contextTokens: number | undefined): string | null {
  if (!contextTokens || !isContextRefusal(error)) return null;
  return ` — the model's window is ${Math.floor(contextTokens).toLocaleString("en-US")} tokens. Roll over to a fresh chat to continue the work.`;
}

function applyLocal(out: Record<string, string>, local: LocalLaunch, key: string | undefined, effort: string | undefined, extraBody: string | undefined): void {
  // The process environment carries the address and models; the switches for other providers are
  // simply absent there (the user's own are stripped above) and only pinned off in the settings.
  for (const [k, v] of Object.entries(localPinnedEnv(local))) if (!(OTHER_PROVIDERS as readonly string[]).includes(k)) out[k] = v;
  out.ANTHROPIC_AUTH_TOKEN = key || LOCAL_KEY_PLACEHOLDER;
  if (typeof local.contextTokens === "number" && local.contextTokens > 0) out.CLAUDE_CODE_MAX_CONTEXT_TOKENS = String(Math.floor(local.contextTokens));
  if (typeof local.maxOutputTokens === "number" && local.maxOutputTokens > 0) out.CLAUDE_CODE_MAX_OUTPUT_TOKENS = String(Math.floor(local.maxOutputTokens));
  out.MAX_THINKING_TOKENS = String(localThinkingTokens(local, effort));
  // Gateway mode (CLAUDE_CODE_USE_GATEWAY, set above): Claude Code treats the base URL as a
  // third-party gateway. Without it the requests carry Anthropic-only fields a local server may not
  // know (adaptive thinking with an effort, context management, ten beta flags) and the thinking
  // budget is never sent; with it the request is a plain Messages call with
  // `thinking: {type: "enabled", budget_tokens}`.
  // Claude Code defers some of its own tools (WebFetch among them) behind a search tool whose
  // results a local server cannot expand; with it off, every tool is offered up front.
  out.ENABLE_TOOL_SEARCH = "false";
  // The parse-only tool names (see `localExtraBody`), merged into every request body by Claude
  // Code. The local server ignores the field until it learns it; the chat loses nothing either way.
  if (extraBody) out.CLAUDE_CODE_EXTRA_BODY = extraBody;
  // A proxy variable in the user's environment must not carry loopback traffic (and the key) to a proxy.
  const loopback = ["127.0.0.1", "localhost", "::1"];
  const existing = Object.keys(out).find((k) => k.toUpperCase() === "NO_PROXY");
  const name = existing ?? "NO_PROXY";
  const have = (out[name] ?? "").split(",").map((s) => s.trim()).filter(Boolean);
  out[name] = [...have, ...loopback.filter((h) => !have.includes(h))].join(",");
}
