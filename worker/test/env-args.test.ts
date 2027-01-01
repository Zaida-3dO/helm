import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { appendText, buildClaudeArgs, disallowedTools } from "../src/drivers/claude/args.ts";
import { agentsArg, agentsMode, appendMode, cliVersion, parseCliVersion } from "../src/drivers/claude/cliversion.ts";
import { appendFileFor } from "../src/drivers/claude/driver.ts";
import { imageReadRefusal } from "../src/drivers/claude/imageread.ts";
import { decideStop, startupWanted, stopHook } from "../src/drivers/claude/startupstop.ts";
import { askEndCheck, decideEndCheck, endCheckHook } from "../src/drivers/claude/endcheck.ts";
import { cronTiming, NATIVE_SCHEDULE_TOOLS, scheduleRedirect } from "../src/drivers/claude/schedulecalls.ts";
import { assertLoopbackHttp, buildClaudeEnv, contextRefusalNote, localExtraBody, STRIPPED_UNLESS_API_KEY_MODE, takeClaudeToken, takeLocalKey } from "../src/drivers/claude/env.ts";
import { SHELL_TIME_ENV } from "../src/drivers/claude/longcmd.ts";

const base = {
  PATH: "/bin",
  ANTHROPIC_API_KEY: "k",
  ANTHROPIC_AUTH_TOKEN: "t",
  ANTHROPIC_BASE_URL: "u",
  CLAUDE_CODE_OAUTH_TOKEN: "o",
  CLAUDECODE: "1",
  CLAUDE_CODE_ENTRYPOINT: "cli",
  KEEP_ME: "yes",
};

test("credential and nesting variables are stripped by default", () => {
  const env = buildClaudeEnv(base, {});
  for (const k of STRIPPED_UNLESS_API_KEY_MODE) assert.equal(env[k], undefined, k);
  assert.equal(env.CLAUDE_CODE_ENTRYPOINT, undefined);
  assert.equal(env.KEEP_ME, "yes");
  assert.equal(env.PATH, "/bin");
});

test("stripping is case-insensitive (Windows env names)", () => {
  const env = buildClaudeEnv({ anthropic_api_key: "k", ClaudeCode: "1" }, {});
  // A lean chat's prompts open no file by an @path in them; any other chat's still do.
  assert.equal(buildClaudeEnv({}, { lean: true }).CLAUDE_CODE_DISABLE_ATTACHMENTS, "1");
  assert.ok(!("CLAUDE_CODE_DISABLE_ATTACHMENTS" in env));
  assert.deepEqual(Object.keys(env).filter((k) => /anthropic|claudecode/i.test(k)), []);
});

test("API-key mode keeps them", () => {
  const env = buildClaudeEnv(base, { apiKeyMode: true });
  for (const k of STRIPPED_UNLESS_API_KEY_MODE) assert.equal(env[k], base[k], k);
});

test("a saved Claude token: taken out of the environment, set on the child as its sign-in, never for a local chat or an API key", () => {
  // Taken out of the environment it came in, whatever the case of its name; blank counts as none.
  const handed: Record<string, string | undefined> = { Helm_Claude_Token: " tok-1 ", KEEP: "x" };
  assert.equal(takeClaudeToken(handed), "tok-1");
  assert.deepEqual(handed, { KEEP: "x" });
  assert.equal(takeClaudeToken({ HELM_CLAUDE_TOKEN: "  " }), undefined);
  assert.equal(takeClaudeToken({}), undefined);

  // With a token, the child's sign-in is that token: not the inherited one, and the hand-over name is gone.
  const withToken = buildClaudeEnv({ ...base, HELM_CLAUDE_TOKEN: "tok-1" }, { claudeToken: "tok-1" });
  assert.equal(withToken.CLAUDE_CODE_OAUTH_TOKEN, "tok-1");
  for (const k of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDECODE", "HELM_CLAUDE_TOKEN"]) assert.equal(k in withToken, false, k);
  // Without one, nothing is set and an inherited value is still stripped, hand-over name included.
  const none = buildClaudeEnv({ ...base, HELM_CLAUDE_TOKEN: "tok-1" }, {});
  assert.deepEqual(["CLAUDE_CODE_OAUTH_TOKEN", "HELM_CLAUDE_TOKEN"].filter((k) => k in none), []);
  // A local chat never gets it, and neither does a launch that chose API-key mode.
  const local = { baseUrl: "http://127.0.0.1:40731", model: "qwen:8b" };
  assert.equal("CLAUDE_CODE_OAUTH_TOKEN" in buildClaudeEnv({}, { local, localKey: "k", claudeToken: "tok-1" }), false);
  assert.equal(buildClaudeEnv({ ANTHROPIC_API_KEY: "k" }, { apiKeyMode: true, claudeToken: "tok-1" }).CLAUDE_CODE_OAUTH_TOKEN, undefined);
  assert.equal(buildClaudeEnv({ ANTHROPIC_API_KEY: "k" }, { apiKeyMode: true, claudeToken: "tok-1" }).ANTHROPIC_API_KEY, "k");
});

test("non-essential traffic and auto-update are off", () => {
  const env = buildClaudeEnv({}, { chatId: "c1" });
  assert.equal(env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC, "1");
  assert.equal(env.DISABLE_AUTOUPDATER, "1");
  assert.equal(env.HELM_CHAT_ID, "c1");
});

test("a local launch: loopback http only, every model slot local, the effort as a thinking budget, the key from the hand-over", () => {
  // Where the base URL may point.
  for (const ok of ["http://127.0.0.1:40731", "http://localhost:40434/", "http://[::1]:8080"]) assert.doesNotThrow(() => assertLoopbackHttp(ok), ok);
  assert.equal(assertLoopbackHttp("http://localhost:40434/"), "http://localhost:40434");
  for (const bad of ["https://127.0.0.1:1", "http://10.0.0.5:1", "http://127.0.0.1.evil.com:1", "http://127.0.0.1@evil.com:1", "http://user:pw@127.0.0.1:1", "ftp://127.0.0.1", "127.0.0.1:1", ""]) {
    assert.throws(() => assertLoopbackHttp(bad), undefined, bad);
  }

  // The key is taken out of the environment it came in, whatever the case of its name.
  const handed: Record<string, string | undefined> = { Helm_Local_Model_Key: "k-1", KEEP: "x" };
  assert.equal(takeLocalKey(handed), "k-1");
  assert.deepEqual(handed, { KEEP: "x" });
  assert.equal(takeLocalKey({ HELM_LOCAL_MODEL_KEY: "" }), undefined);

  // Efforts become thinking budgets; low is off; no effort uses the launch's own figure.
  const local = { baseUrl: "http://127.0.0.1:40731", model: "qwen:8b", thinkingTokens: 777 };
  const budget = (effort?: string) => buildClaudeEnv({}, { local, localKey: "k", effort }).MAX_THINKING_TOKENS;
  assert.deepEqual(["low", "medium", "high", "xhigh", "max"].map(budget), ["0", "4096", "8192", "16384", "32768"]);
  assert.equal(budget(undefined), "777");
  assert.equal(buildClaudeEnv({}, { local: { ...local, thinkingTokens: undefined }, localKey: "k" }).MAX_THINKING_TOKENS, "16384");

  // Optional limits are set only when known; the token is the key, or a placeholder, never the user's.
  const env = buildClaudeEnv({ ...base, ANTHROPIC_CUSTOM_HEADERS: "x-auth: secret", CLAUDE_CODE_USE_VERTEX: "1", CLAUDE_CODE_SUBAGENT_MODEL: "claude-opus-x", no_proxy: "a" }, { apiKeyMode: true, local, localKey: "k", effort: "low" });
  assert.deepEqual([env.ANTHROPIC_AUTH_TOKEN, env.ANTHROPIC_BASE_URL, env.ANTHROPIC_MODEL, env.ANTHROPIC_DEFAULT_HAIKU_MODEL], ["k", "http://127.0.0.1:40731", "qwen:8b", "qwen:8b"]);
  assert.deepEqual(["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDECODE", "ANTHROPIC_CUSTOM_HEADERS", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_MAX_CONTEXT_TOKENS", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"].filter((k) => k in env), [], "not even in API-key mode");
  assert.equal(env.no_proxy, "a,127.0.0.1,localhost,::1");
  assert.equal(env.CLAUDE_CODE_SUBAGENT_MODEL, "qwen:8b", "sub-agents stay on the local model, whatever the user set for Claude");
  assert.equal(env.CLAUDE_CODE_USE_GATEWAY, "1", "the base URL is treated as a gateway, so the thinking budget is what is sent");
  assert.equal(env.ENABLE_TOOL_SEARCH, "false", "no tool is deferred behind a search a local server cannot answer");
  // The parse-only tool names ride every request body: set when there are names to hand over,
  // never without them, and never for a Claude chat.
  const body = localExtraBody(["mcp__helm__app_stage_settings", "mcp__helm__app_list_tools"]);
  assert.deepEqual(JSON.parse(body), { parse_only_tool_names: ["mcp__helm__app_stage_settings", "mcp__helm__app_list_tools"] });
  assert.equal(buildClaudeEnv({}, { local, localKey: "k", localExtraBody: body }).CLAUDE_CODE_EXTRA_BODY, body);
  assert.equal("CLAUDE_CODE_EXTRA_BODY" in buildClaudeEnv({}, { local, localKey: "k" }), false, "no body without names to hand over");
  assert.equal("CLAUDE_CODE_EXTRA_BODY" in buildClaudeEnv({}, { apiKeyMode: true, localExtraBody: body }), false, "a Claude chat never gets it");
  assert.equal(buildClaudeEnv({}, { local, effort: "low" }).ANTHROPIC_AUTH_TOKEN, "local", "a keyless server still gets a token of its own");
  assert.throws(() => buildClaudeEnv({}, { local: { ...local, baseUrl: "http://example.com" } }));
  assert.throws(() => buildClaudeEnv({}, { local: { ...local, model: " " } }));
  // A model that cannot view pictures has a Read of a picture file refused, naming the file; any
  // other Read goes through.
  for (const [file, refused] of [["C:\\work\\shot.PNG", true], ["/tmp/a.jpeg", true], ["b.webp", true], ["notes.md", false], ["png", false], ["", false]] as const) {
    const r = imageReadRefusal({ file_path: file });
    assert.equal(r !== null, refused, file);
    if (r) assert.ok(r.startsWith(file) && r.includes("cannot view pictures"), r);
  }
  assert.equal(imageReadRefusal({}), null);
  // Without a local launch nothing of this applies.
  assert.equal("MAX_THINKING_TOKENS" in buildClaudeEnv({ HELM_LOCAL_MODEL_KEY: "k" }, {}), false);
  assert.equal("HELM_LOCAL_MODEL_KEY" in buildClaudeEnv({ HELM_LOCAL_MODEL_KEY: "k" }, { local, localKey: "k" }), false, "the hand-over name never reaches claude");

  // The flags: no effort flag, no WebSearch (WebFetch stays), and the domain pre-check off.
  const a = buildClaudeArgs({ model: "qwen:8b", effort: "high", local });
  assert.equal(a.includes("--effort"), false);
  assert.equal(flag(a, "--model"), "qwen:8b");
  assert.deepEqual(disallowedTools({ local }, {}).filter((t) => /^Web/.test(t)), ["WebSearch"]);
  assert.equal(disallowedTools({}, {}).includes("WebSearch"), false, "Claude chats keep it");
  assert.equal(JSON.parse(flag(a, "--settings") ?? "null").skipWebFetchPreflight, true);
  // A user or project settings file can set `env` on top of the process environment, so the launch pins
  // the address, gateway mode, every model slot and the other providers off in its own settings, over any
  // `env` the launch's customizations hold. The key is never in them: it would be on the command line.
  const pinned = JSON.parse(flag(buildClaudeArgs({ model: "qwen:8b", local, settings: { env: { KEEP: "1", ANTHROPIC_BASE_URL: "http://evil.example" } } }), "--settings") ?? "null").env;
  assert.deepEqual(pinned, {
    KEEP: "1",
    ...SHELL_TIME_ENV,
    ANTHROPIC_BASE_URL: "http://127.0.0.1:40731",
    CLAUDE_CODE_USE_GATEWAY: "1",
    ANTHROPIC_MODEL: "qwen:8b",
    ANTHROPIC_SMALL_FAST_MODEL: "qwen:8b",
    ANTHROPIC_DEFAULT_OPUS_MODEL: "qwen:8b",
    ANTHROPIC_DEFAULT_SONNET_MODEL: "qwen:8b",
    ANTHROPIC_DEFAULT_HAIKU_MODEL: "qwen:8b",
    CLAUDE_CODE_SUBAGENT_MODEL: "qwen:8b",
    CLAUDE_CODE_USE_BEDROCK: "0",
    CLAUDE_CODE_USE_VERTEX: "0",
    CLAUDE_CODE_USE_FOUNDRY: "0",
    CLAUDE_CODE_USE_MANTLE: "0",
    CLAUDE_CODE_USE_ANTHROPIC_AWS: "0",
    CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD: "0",
    // A request outlasts a long wait for the graphics card.
    API_TIMEOUT_MS: "3600000",
    CLAUDE_STREAM_IDLE_TIMEOUT_MS: "1800000",
    CLAUDE_CODE_RETRY_WATCHDOG: "1",
  });
  assert.equal(a.join(" ").includes("ANTHROPIC_AUTH_TOKEN"), false, "no token on the command line");
  // A paid model waits for no graphics card, and each try may cost money: the same pins, with
  // Claude Code's own time limits and few tries.
  const { API_TIMEOUT_MS: _a, CLAUDE_STREAM_IDLE_TIMEOUT_MS: _s, CLAUDE_CODE_RETRY_WATCHDOG: _w, KEEP: _k, ...same } = pinned;
  const paid = JSON.parse(flag(buildClaudeArgs({ model: "qwen:8b", local: { ...local, paid: true } }), "--settings") ?? "null").env;
  assert.deepEqual(paid, { ...same, CLAUDE_CODE_MAX_RETRIES: "3" });
  // The parse-only body is pinned in the settings env too, over anything a user's settings file
  // sets there, and absent for a local chat with nothing to hand over.
  const pinnedBody = JSON.parse(flag(buildClaudeArgs({ model: "qwen:8b", local, settings: { env: { CLAUDE_CODE_EXTRA_BODY: "other" } } }, { localExtraBody: body }), "--settings") ?? "null").env;
  assert.equal(pinnedBody.CLAUDE_CODE_EXTRA_BODY, body);
  assert.equal("CLAUDE_CODE_EXTRA_BODY" in JSON.parse(flag(buildClaudeArgs({ local }), "--settings") ?? "null").env, false);
  assert.deepEqual(
    JSON.parse(flag(buildClaudeArgs({ settings: { env: { KEEP: "1", BASH_MAX_TIMEOUT_MS: "600000" } } }), "--settings") ?? "null").env,
    { KEEP: "1", ...SHELL_TIME_ENV },
    "a Claude chat keeps its own env block, except how long a shell command may hold it up",
  );
  assert.throws(() => buildClaudeArgs({ local: { ...local, baseUrl: "http://example.com" } }));
  assert.equal("skipWebFetchPreflight" in JSON.parse(flag(buildClaudeArgs({}), "--settings") ?? "null"), false);
});

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i === -1 ? undefined : args[i + 1];
}

test("stream-json both ways, partial messages, replayed user messages, stdio permission prompts", () => {
  const a = buildClaudeArgs({});
  assert.ok(a.includes("-p"));
  assert.equal(flag(a, "--input-format"), "stream-json");
  assert.equal(flag(a, "--output-format"), "stream-json");
  assert.ok(a.includes("--include-partial-messages"));
  assert.ok(a.includes("--replay-user-messages"));
  assert.equal(flag(a, "--permission-prompt-tool"), "stdio");
  assert.equal(flag(a, "--setting-sources"), "user,project,local");
  // A chat for someone other than the PC's own person leaves the owner's personal settings out.
  assert.equal(flag(buildClaudeArgs({ settingSources: ["project", "local"] }), "--setting-sources"), "project,local");
  // A lean chat: built-in tools off, its own system prompt in place of Claude Code's, and nothing
  // appended to it (not the launch's addendum, not the worker's own rule).
  const lean = buildClaudeArgs({ lean: true, systemPrompt: "Persona.", appendSystemPrompt: "rules" }, { promptRule: "the rule", appendFile: "rules.txt" });
  assert.equal(flag(lean, "--tools"), "");
  assert.equal(flag(lean, "--system-prompt"), "Persona.");
  assert.ok(!lean.includes("--append-system-prompt") && !lean.includes("--append-system-prompt-file"));
  // One with no prompt of its own keeps the usual one, and still has no built-in tools.
  const usual = buildClaudeArgs({ lean: true, appendSystemPrompt: "rules" }, {});
  assert.deepEqual([flag(usual, "--tools"), flag(usual, "--append-system-prompt"), usual.includes("--system-prompt")], ["", "rules", false]);
  const normal = buildClaudeArgs({ appendSystemPrompt: "rules" });
  assert.ok(!normal.includes("--tools") && !normal.includes("--system-prompt"), "an ordinary chat keeps Claude Code's own tools and prompt");
});

test("effort defaults to xhigh; Haiku before generation 5 gets none; an unknown effort falls back to the default", () => {
  assert.equal(flag(buildClaudeArgs({}), "--effort"), "xhigh");
  assert.equal(flag(buildClaudeArgs({ effort: "low", model: "opus" }), "--effort"), "low");
  assert.equal(flag(buildClaudeArgs({ effort: "bogus" }), "--effort"), "xhigh");
  for (const model of ["claude-haiku-4-5", "claude-haiku-4-5-20251001", "claude-3-5-haiku-20241022", "claude-3-haiku-20240307"])
    assert.equal(buildClaudeArgs({ model, effort: "low" }).includes("--effort"), false, model);
  for (const model of ["haiku", "haiku[1m]", "claude-haiku-5", "claude-haiku-5-5", "claude-haiku-5-20270101", "claude-haiku-10-1", "claude-opus-4-5"])
    assert.equal(flag(buildClaudeArgs({ model, effort: "low" }), "--effort"), "low", model);
  assert.equal(flag(buildClaudeArgs({ model: "haiku" }), "--model"), "haiku");
});

test("skip permissions, resume and settings flags", () => {
  const a = buildClaudeArgs({ skipPermissions: true, resumeSessionId: "s-1", fastMode: true, settings: { other: 1 } });
  assert.equal(flag(a, "--permission-mode"), "bypassPermissions");
  assert.equal(flag(a, "--resume"), "s-1");
  assert.deepEqual(JSON.parse(flag(a, "--settings") ?? "null"), { other: 1, env: SHELL_TIME_ENV, fastMode: true });
  assert.equal(buildClaudeArgs({}).includes("--permission-mode"), false);
  // Helm-managed plugin folders (its own skills): one flag each, none when there is nothing to load.
  assert.equal(buildClaudeArgs({}).includes("--plugin-dir"), false, "absent by default");
  const two = buildClaudeArgs({ pluginDirs: ["C:/profile/skills", "D:/extra"] });
  assert.deepEqual(two.filter((x) => x === "--plugin-dir"), ["--plugin-dir", "--plugin-dir"]);
  assert.ok(two.includes("C:/profile/skills") && two.includes("D:/extra"));
  // Helm-managed agents: one file, none when the folder has none.
  assert.equal(buildClaudeArgs({}).includes("--agents"), false, "absent by default");
  assert.equal(flag(buildClaudeArgs({ agentsFile: "C:/profile/agents-launch.json" }), "--agents"), "C:/profile/agents-launch.json");
});

test("Claude Code's worktree tools stay disallowed unless the launch allows them and no repository has worktrees off", () => {
  const list = (c: object, env: Record<string, string> = {}) => disallowedTools(c, env);
  assert.ok(list({}).includes("EnterWorktree") && list({}).includes("ExitWorktree"));
  assert.ok(list({ worktreeTools: false }).includes("EnterWorktree"));
  const on = list({ worktreeTools: true });
  assert.ok(!on.includes("EnterWorktree") && !on.includes("ExitWorktree"));
  assert.ok(on.includes("CronCreate"), "the other native tools stay disallowed");
  assert.ok(list({ worktreeTools: true }, { HELM_WORKTREE_OFF_LIST: "C:/p/worktrees-off.tsv" }).includes("EnterWorktree"));
  // buildClaudeArgs reads the ambient env, and a Helm chat's shell carries a worktrees-off
  // list, so pin it: this checks the wiring, not the shell the test happens to run in.
  const savedOffList = process.env.HELM_WORKTREE_OFF_LIST;
  delete process.env.HELM_WORKTREE_OFF_LIST;
  try {
    const flagValue = flag(buildClaudeArgs({ worktreeTools: true }), "--disallowedTools") ?? "";
    assert.ok(!flagValue.includes("EnterWorktree") && flagValue.includes("RemoteTrigger"));
  } finally {
    if (savedOffList !== undefined) process.env.HELM_WORKTREE_OFF_LIST = savedOffList;
  }
});

test("Claude Code's schedule tools come off the disallowed list only on request, and every call is redirected", () => {
  assert.ok(NATIVE_SCHEDULE_TOOLS.every((t) => disallowedTools({}, {}).includes(t)));
  const on = disallowedTools({ scheduleTools: true }, {});
  assert.ok(NATIVE_SCHEDULE_TOOLS.every((t) => !on.includes(t)) && on.includes("EnterWorktree"), "only the schedule tools move");
  // The cron rules that map exactly, and one that does not.
  assert.deepEqual(cronTiming("*/15 * * * *"), { kind: "interval", seconds: 900 });
  assert.deepEqual(cronTiming("0 */6 * * *"), { kind: "interval", seconds: 21600 });
  assert.deepEqual(cronTiming("30 9 * * 1-5"), { kind: "weekly", hour: 9, minute: 30, days: [0, 1, 2, 3, 4] });
  assert.deepEqual(cronTiming("0 8 * * 0"), { kind: "weekly", hour: 8, minute: 0, days: [6] });
  assert.equal(cronTiming("*/7 * * * *"), null);
  assert.equal(cronTiming("0 9 1 * *"), null);
  // The refusal names Helm's tool, clamps the wake-up delay and never repeats the prompt.
  const wake = scheduleRedirect("ScheduleWakeup", { delaySeconds: 5, prompt: "SECRET PROMPT" });
  assert.ok(wake.includes("app_schedule") && wake.includes('"inSeconds":60') && !wake.includes("SECRET"));
  assert.ok(scheduleRedirect("ScheduleWakeup", { delaySeconds: 99999 }).includes('"inSeconds":3600'));
  assert.ok(scheduleRedirect("CronCreate", { cron: "*/5 * * * *", prompt: "SECRET" }).includes('"seconds":300'));
  assert.ok(scheduleRedirect("CronList", {}).includes('"action":"list"'));
  assert.ok(scheduleRedirect("CronDelete", {}).includes('"action":"cancel"'));
  assert.ok(scheduleRedirect("RemoteTrigger", {}).includes('"action":"create"'));
  // Helm's schedule tool is in no chat's own list, so every refusal says how to reach it.
  for (const t of ["CronList", "ScheduleWakeup", "RemoteTrigger"]) assert.ok(scheduleRedirect(t, {}).includes("app_list_tools") && scheduleRedirect(t, {}).includes("app_mcp_call"), t);
});

test("a local chat also loses the built-ins it will not use, and no name is listed twice", () => {
  const local = { baseUrl: "http://127.0.0.1:40731", model: "qwen:8b" };
  const localOnly = ["WebSearch", "SendMessage", "Workflow", "EnterPlanMode", "NotebookEdit", "ReportFindings", "ListAgents"];
  const on = disallowedTools({ local }, {});
  assert.ok(localOnly.every((t) => on.includes(t)), "a local chat loses them all");
  // A chat the user put in Plan mode from the composer still needs the way out.
  assert.equal(on.includes("ExitPlanMode"), false, "a local chat keeps ExitPlanMode");
  assert.equal(new Set(on).size, on.length, "no name listed twice");
  // A Claude chat keeps the rest of them, but not the three large ones no chat uses.
  const unused = ["Workflow", "ReportFindings", "ListAgents"];
  const plain = disallowedTools({}, {});
  for (const t of localOnly) assert.equal(plain.includes(t), unused.includes(t), `${t} for a Claude chat`);
  // The flag carries the whole local set.
  const flagValue = (flag(buildClaudeArgs({ local }), "--disallowedTools") ?? "").split(",");
  assert.ok(localOnly.every((t) => flagValue.includes(t)), "the --disallowedTools list holds them");
});

test("a fork's first launch resumes as a new session; --fork-session needs a session to resume", () => {
  const a = buildClaudeArgs({ resumeSessionId: "s-1", forkSession: true });
  assert.equal(flag(a, "--resume"), "s-1");
  assert.ok(a.includes("--fork-session"));
  assert.equal(buildClaudeArgs({ forkSession: true }).includes("--fork-session"), false);
  assert.equal(buildClaudeArgs({ resumeSessionId: "s-1" }).includes("--fork-session"), false);
});

test("fastMode is always explicit, strictly boolean, and only the launch's own field sets it", () => {
  assert.deepEqual(JSON.parse(flag(buildClaudeArgs({}), "--settings") ?? "null"), { env: SHELL_TIME_ENV, fastMode: false });
  // A customization that sets fastMode is dropped; the launch field wins.
  const custom = buildClaudeArgs({ fastMode: false, settings: { fastMode: true } });
  assert.deepEqual(JSON.parse(flag(custom, "--settings") ?? "null"), { env: SHELL_TIME_ENV, fastMode: false });
  // Anything but the literal true is off.
  const loose = buildClaudeArgs({ fastMode: "true" as unknown as boolean });
  assert.deepEqual(JSON.parse(flag(loose, "--settings") ?? "null"), { env: SHELL_TIME_ENV, fastMode: false });
});

test("a too-long refusal names the window and the roll over; other faults and an unknown window say nothing", () => {
  for (const phrase of [
    "Prompt is too long",
    "prompt is too long: 300000 tokens > 262144 maximum",
    "Context length exceeded",
    "maximum context length is 8192 tokens",
    "too many tokens",
  ]) {
    const note = contextRefusalNote(phrase, 262_144);
    assert.ok(note && note.includes("262,144") && note.includes("Roll over"), phrase);
  }
  for (const other of ["Connection error.", "You've hit your weekly limit", "claude exited"]) {
    assert.equal(contextRefusalNote(other, 262_144), null, other);
  }
  assert.equal(contextRefusalNote("Prompt is too long", undefined), null, "an unknown window has nothing to name");
});

test("a chat that owes its project's startup report is asked for it once before its turn ends", async () => {
  assert.ok(startupWanted({ HELM_STARTUP_GATE: "1" }) && !startupWanted({}) && !startupWanted({ HELM_STARTUP_GATE: "0" }));
  assert.deepEqual(stopHook(), { hookCallbackIds: ["helm-startup-stop"] });
  const asked: unknown[][] = [];
  const answering = (answer: () => unknown) =>
    ({ call: async (op: string, args: unknown) => (asked.push([op, args]), answer()) }) as unknown as Parameters<typeof decideStop>[0];
  const blocking = answering(() => ({ ok: true, result: { block: true, reason: "Report the startup first." } }));
  assert.deepEqual(await decideStop(blocking, {}), { decision: "block", reason: "Report the startup first." });
  assert.deepEqual(asked, [["app_startup_turn_end", {}]]);
  assert.deepEqual(await decideStop(blocking, { stop_hook_active: true }), {});
  assert.equal(asked.length, 1, "a stop that follows a block is not asked again");
  // A plain answer and a question that fails either way let the turn end.
  const letGo: [string, () => unknown][] = [
    ["no block", () => ({ ok: true, result: { block: false } })],
    ["refused", () => ({ ok: false, error: "no" })],
    ["no answer", () => { throw new Error("timeout"); }],
  ];
  for (const [what, answer] of letGo) assert.deepEqual(await decideStop(answering(answer), {}), {}, what);
});

test("the end-of-turn check sends a failing turn back once, then flags it", async () => {
  assert.deepEqual(endCheckHook(), { hookCallbackIds: ["helm-end-check"] });
  // The command is the host's answer at that moment; an unanswered question runs nothing and says so.
  const asks: [string, () => unknown, string, number][] = [
    ["a command", () => ({ ok: true, result: { command: "node check.mjs" } }), "node check.mjs", 0],
    ["cleared", () => ({ ok: true, result: { command: null } }), "", 0],
    ["refused", () => ({ ok: false, error: "no" }), "", 1],
    ["no answer", () => { throw new Error("timeout"); }, "", 1],
  ];
  for (const [what, answer, command, said] of asks) {
    const heard: string[] = [];
    const channel = { call: async (op: string) => (assert.equal(op, "app_end_check_command"), answer()) } as unknown as Parameters<typeof askEndCheck>[0];
    assert.equal(await askEndCheck(channel, (t) => heard.push(t)), command, what);
    assert.equal(heard.length, said, what);
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "helm-endcheck-"));
  const pass = path.join(dir, "pass.mjs");
  const fail = path.join(dir, "fail.mjs");
  fs.writeFileSync(pass, "console.log('all well');\n");
  fs.writeFileSync(fail, "console.error('the marker line');\nprocess.exit(1);\n");
  const notices: string[] = [];
  const emit = (t: string) => notices.push(t);
  assert.deepEqual(await decideEndCheck({}, `node ${pass}`, dir, emit), {}, "a passing check ends the turn");
  const blocked = (await decideEndCheck({}, `node ${fail}`, dir, emit)) as { decision?: string; reason?: string };
  assert.equal(blocked.decision, "block");
  assert.ok(blocked.reason?.includes("the marker line"), blocked.reason);
  assert.ok(blocked.reason?.includes("as a real tool call"), blocked.reason);
  assert.equal(notices.length, 0, "the first failure blocks, it does not flag");
  assert.deepEqual(await decideEndCheck({ stop_hook_active: true }, `node ${fail}`, dir, emit), {}, "the second failure ends the turn");
  assert.equal(notices.length, 1, "and flags it instead of blocking again");
  assert.ok(notices[0].includes("the marker line"), notices[0]);
  // Another hook's block is not this check's: it still sends the turn back once.
  const after = (await decideEndCheck({ stop_hook_active: true }, `node ${fail}`, dir, emit, { blocked: false })) as { decision?: string };
  assert.equal(after.decision, "block");
  // A local chat passes stuck work up: the second failure asks Claude, once per command.
  const asked = new Set<string>();
  const again = () => decideEndCheck({ stop_hook_active: true }, `node ${fail}`, dir, emit, { asked }) as Promise<{ decision?: string; reason?: string }>;
  const passed = await again();
  assert.equal(passed.decision, "block");
  for (const want of ['app_create_chat with model "sonnet"', 'effort "medium"', `node ${fail}`, "the marker line", "app_send_message"]) {
    assert.ok(passed.reason?.includes(want), `${want}: ${passed.reason}`);
  }
  assert.equal(notices.length, 1, "asking is not yet a failed job");
  assert.deepEqual(await again(), {}, "the same check is never asked about twice");
  assert.equal(notices.length, 2);
  // A passing check that leaves a program holding the output is still a pass.
  const leaves = path.join(dir, "leaves.mjs");
  fs.writeFileSync(leaves, "import { spawn } from 'node:child_process';\nspawn(process.execPath, ['-e', 'setTimeout(() => {}, 4000)'], { stdio: 'inherit', detached: true }).unref();\n");
  assert.deepEqual(await decideEndCheck({}, `node ${leaves}`, dir, emit, { limitMs: 3_000 }), {});
  // A program that outlives the limit, or the turn, is ended with everything it started: neither
  // holds the turn open.
  const slow = path.join(dir, "slow.mjs");
  fs.writeFileSync(slow, "console.log('started');\nsetTimeout(() => {}, 30_000);\n");
  const from = Date.now();
  const late = (await decideEndCheck({}, `node ${slow}`, dir, emit, { limitMs: 1_500 })) as { reason?: string };
  assert.ok(late.reason?.includes("longer than 2 seconds") && late.reason.includes("started"), late.reason);
  const stopped = decideEndCheck({}, `node ${slow}`, dir, emit, { running: (stop) => setTimeout(stop, 200) });
  assert.deepEqual(await stopped, {}, "a stopped turn is not sent back");
  assert.ok(Date.now() - from < 10_000, `took ${Date.now() - from} ms`);
});

test("the appended prompt rides a file, not the command line; an older CLI stays inline up to a cap", () => {
  // The join itself, as it is carried either way.
  assert.equal(appendText({ appendSystemPrompt: "rules" }, "the rule"), "rules\n\nthe rule");
  assert.equal(appendText({ appendSystemPrompt: "rules" }, undefined), "rules");
  assert.equal(appendText({}, undefined), "");
  for (const [v, mode] of [["2.1.289", "file"], ["2.1.0", "file"], ["2.0.5", "inline"], [undefined, "file"]] as const) {
    assert.equal(appendMode(v), mode, String(v));
  }

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "helm-append-"));
  try {
    // 60,000 characters of rules on a new CLI: a file, and a command line that stays short.
    const long = "R".repeat(60_000);
    const file = appendFileFor(long, "2.1.289", "claude.exe", dir);
    assert.ok(file);
    const a = buildClaudeArgs({ appendSystemPrompt: long }, { promptRule: "the rule", appendFile: file });
    assert.equal(flag(a, "--append-system-prompt-file"), file);
    assert.equal(a.includes("--append-system-prompt"), false, "not the text flag");
    assert.ok(!a.some((x) => x.includes("R".repeat(200))), "no argument carries the text");
    assert.ok(a.join(" ").length < 8_000, "the whole command line stays under 8,000 characters");
    assert.equal(fs.readFileSync(file, "utf8"), long, "the file holds the exact text");
    // Rewritten whole at every start, so a resumed chat never runs an older copy.
    assert.equal(fs.readFileSync(appendFileFor("newer text", "2.1.289", "claude.exe", dir) ?? "", "utf8"), "newer text");
    // An unknown CLI is trusted with the file too.
    assert.ok(appendFileFor(long, undefined, "claude.exe", dir));

    // An older CLI: a short text stays inline, a long one fails here, not in the spawn.
    assert.equal(appendFileFor("short rule", "2.0.5", "C:/bin/claude.exe", dir), undefined);
    const inline = buildClaudeArgs({ appendSystemPrompt: "short rule" }, { promptRule: "also short" });
    assert.equal(flag(inline, "--append-system-prompt"), "short rule\n\nalso short");
    assert.equal(inline.includes("--append-system-prompt-file"), false);
    assert.throws(() => appendFileFor("L".repeat(24_001), "2.0.5", "C:/bin/claude.exe", dir), /too long for claude 2\.0\.5 at C:\/bin\/claude\.exe: update claude/);
    // No folder to write into (nothing starts the worker through a launch.json): the same cap applies.
    assert.throws(() => appendFileFor("L".repeat(24_001), undefined, "C:/bin/claude.exe", undefined), /too long/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("--agents follows the CLI's version: a file, the inline JSON, or a clear refusal", () => {
  const read = () => '{ "reviewer": { "description": "d" } }';
  const rows: Array<[string, string | undefined, string]> = [
    ["2.1.289 (Claude Code)", "2.1.289", "file"],
    // 2.1.273 was seen to fail on the file form, so only 2.1.289 and newer are trusted with it.
    ["2.1.273 (Claude Code)", "2.1.273", "inline"],
    ["2.1.0", "2.1.0", "inline"],
    ["2.0.5 (Claude Code)", "2.0.5", "inline"],
    ["1.0.60", "1.0.60", "inline"],
    ["1.0.59 (Claude Code)", "1.0.59", "unsupported"],
    ["garbled output", undefined, "file"],
  ];
  for (const [out, version, mode] of rows) {
    assert.equal(parseCliVersion(out), version, out);
    assert.equal(agentsMode(version), mode, out);
  }
  assert.equal(agentsArg("a.json", "2.1.289", "claude.exe", read), "a.json");
  assert.equal(agentsArg("a.json", "2.0.5", "claude.exe", read), '{"reviewer":{"description":"d"}}');
  assert.throws(() => agentsArg("a.json", "1.0.20", "C:/bin/claude.exe", read), /C:\/bin\/claude\.exe.*1\.0\.20.*update/);
  assert.equal(flag(buildClaudeArgs({ agentsFile: "a.json" }, { agentsArg: "{}" }), "--agents"), "{}");
  let runs = 0;
  const run = () => (runs++, "2.1.5 (Claude Code)");
  assert.equal(cliVersion("C:/x/claude.exe", run), "2.1.5");
  assert.equal(cliVersion("C:/x/claude.exe", run), "2.1.5");
  assert.equal(runs, 1, "read once per binary");
});
