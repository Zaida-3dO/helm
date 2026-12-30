// End-to-end worker tests: fake host <-> worker <-> fake claude, one fixture each.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, test } from "node:test";
import { startFakeLocalModel } from "../../fakes/local-model/server.ts";
import { isAlive } from "../src/process/kill.ts";
import { prompt, sleep, startWithFixture, uuid, waitReceived } from "./helpers.ts";

const isUser = (r: Record<string, unknown>) => r.type === "user";
const ctl = (subtype: string) => (r: Record<string, unknown>) =>
  r.type === "control_request" && (r.request as Record<string, unknown>)?.subtype === subtype;

describe("launch and handshake", () => {
  test("get_state answers once the CLI is initialised, with the model catalogue", async () => {
    const s = startWithFixture("streaming");
    try {
      const r = await s.host.ready();
      assert.equal(r.success, true);
      const data = r.data as Record<string, unknown>;
      assert.equal(data.harness, "claude");
      assert.equal(data.executableSource, "launch");
      assert.equal(data.effort, "xhigh");
      assert.deepEqual((data.models as { id: string }[]).map((m) => m.id), ["default", "haiku"]);
      assert.ok(s.received().some(ctl("initialize")), "initialize control request sent");
    } finally {
      await s.done();
    }
  });

  test("a prompt before get_state is refused and nothing reaches Claude", async () => {
    const s = startWithFixture("streaming");
    try {
      const r = await prompt(s.host, "too early");
      assert.equal(r.success, false);
      assert.match(String(r.error), /get_state/);
      await s.host.ready();
      assert.equal(s.received().filter(isUser).length, 0);
    } finally {
      await s.done();
    }
  });

  test("the fake claude sees the stream-json flags and the stripped environment", async () => {
    const s = startWithFixture("streaming", {
      env: { ANTHROPIC_API_KEY: "sk-test", CLAUDE_CODE_OAUTH_TOKEN: "tok", ANTHROPIC_BASE_URL: "http://x", ANTHROPIC_AUTH_TOKEN: "a", CLAUDECODE: "1" },
    });
    try {
      await s.host.ready();
      const start = s.fakeStart();
      const keys = (start?.envKeys as string[]).map((k) => k.toUpperCase());
      for (const k of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDECODE"]) {
        assert.equal(keys.includes(k), false, `${k} must not reach claude`);
      }
      assert.ok(keys.includes("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"));
      assert.ok(keys.includes("DISABLE_AUTOUPDATER"));
      const argv = start?.argv as string[];
      assert.ok(argv.includes("--replay-user-messages"));
      assert.ok(argv.includes("--include-partial-messages"));
    } finally {
      await s.done();
    }
  });

  test("a saved Claude token reaches claude as its sign-in only, never in the arguments, never for a local chat", async () => {
    const TOKEN = "sk-ant-oat01-fake-chat-token";
    const sha = createHash("sha256").update(TOKEN).digest("hex");
    const s = startWithFixture("streaming", { env: { HELM_CLAUDE_TOKEN: TOKEN, CLAUDE_CODE_OAUTH_TOKEN: "inherited" } });
    try {
      await s.host.ready();
      const start = s.fakeStart();
      assert.equal(start?.oauthSha, sha, "the handed-over token is the child's sign-in, not the inherited one");
      const keys = (start?.envKeys as string[]).map((k) => k.toUpperCase());
      assert.equal(keys.includes("HELM_CLAUDE_TOKEN"), false, "the hand-over name never reaches claude");
      assert.equal(JSON.stringify(start?.argv).includes(TOKEN), false, "never on the command line");
    } finally {
      await s.done();
    }
    // No hand-over: nothing is set, and the inherited sign-in is still stripped.
    const bare = startWithFixture("streaming", { env: { CLAUDE_CODE_OAUTH_TOKEN: "inherited" } });
    try {
      await bare.host.ready();
      assert.equal(bare.fakeStart()?.oauthSha, undefined);
    } finally {
      await bare.done();
    }
    // A local-model chat never carries it.
    const fake = await startFakeLocalModel({ key: "fake-local-key", reply: "x" });
    const local = startWithFixture("local-model", {
      claude: { model: "fake-flash", local: { baseUrl: fake.url, model: "fake-flash" } },
      env: { HELM_LOCAL_MODEL_KEY: "fake-local-key", HELM_CLAUDE_TOKEN: TOKEN },
    });
    try {
      await local.host.ready();
      const start = local.fakeStart();
      assert.equal(start?.oauthSha, undefined);
      assert.equal((start?.envKeys as string[]).map((k) => k.toUpperCase()).includes("HELM_CLAUDE_TOKEN"), false);
    } finally {
      await local.done();
      await fake.close();
    }
  });

  test("API-key mode passes the credential variables through", async () => {
    const s = startWithFixture("streaming", { claude: { apiKeyMode: true }, env: { ANTHROPIC_API_KEY: "sk-test", CLAUDECODE: "1" } });
    try {
      await s.host.ready();
      const keys = (s.fakeStart()?.envKeys as string[]).map((k) => k.toUpperCase());
      assert.ok(keys.includes("ANTHROPIC_API_KEY"));
      assert.ok(keys.includes("CLAUDECODE"));
    } finally {
      await s.done();
    }
  });

  test("a local-model launch gives Claude Code the local server, its key and models, a thinking budget, and nothing of the user's sign-in", async () => {
    const KEY = "fake-local-key";
    const fake = await startFakeLocalModel({ key: KEY, reply: "from the local model" });
    const s = startWithFixture("local-model", {
      claude: { model: "fake-flash", effort: "high", local: { baseUrl: fake.url, model: "fake-flash", contextTokens: 65536, maxOutputTokens: 8192, thinkingTokens: 1 } },
      env: {
        HELM_LOCAL_MODEL_KEY: KEY,
        ANTHROPIC_API_KEY: "sk-user",
        ANTHROPIC_AUTH_TOKEN: "user-token",
        ANTHROPIC_BASE_URL: "https://api.anthropic.com",
        CLAUDE_CODE_OAUTH_TOKEN: "oauth",
        CLAUDE_CODE_USE_BEDROCK: "1",
        NO_PROXY: "intranet",
      },
    });
    try {
      const ready = await s.host.ready();
      assert.equal(ready.success, true);
      assert.equal((ready.data as Record<string, unknown>).effort, "high", "a local chat still reports its effort: it sets the thinking budget");
      const start = s.fakeStart();
      const keys = (start?.envKeys as string[]).map((k) => k.toUpperCase());
      for (const k of ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "HELM_LOCAL_MODEL_KEY"]) assert.equal(keys.includes(k), false, `${k} must not reach claude`);
      assert.ok(keys.includes("ANTHROPIC_AUTH_TOKEN"), "the local key arrives as the auth token");
      assert.deepEqual(start?.env, {
        ANTHROPIC_BASE_URL: fake.url,
        ANTHROPIC_MODEL: "fake-flash",
        ANTHROPIC_SMALL_FAST_MODEL: "fake-flash",
        ANTHROPIC_DEFAULT_OPUS_MODEL: "fake-flash",
        ANTHROPIC_DEFAULT_SONNET_MODEL: "fake-flash",
        ANTHROPIC_DEFAULT_HAIKU_MODEL: "fake-flash",
        CLAUDE_CODE_SUBAGENT_MODEL: "fake-flash",
        CLAUDE_CODE_MAX_CONTEXT_TOKENS: "65536",
        CLAUDE_CODE_MAX_OUTPUT_TOKENS: "8192",
        MAX_THINKING_TOKENS: "8192",
        CLAUDE_CODE_USE_GATEWAY: "1",
        ENABLE_TOOL_SEARCH: "false",
        NO_PROXY: "intranet,127.0.0.1,localhost,::1",
        // A request outlasts a long wait for the graphics card.
        API_TIMEOUT_MS: "3600000",
        CLAUDE_STREAM_IDLE_TIMEOUT_MS: "1800000",
        CLAUDE_CODE_RETRY_WATCHDOG: "1",
      });
      const argv = start?.argv as string[];
      assert.equal(argv.includes("--effort"), false, "no effort flag for a local model");
      assert.equal(argv[argv.indexOf("--model") + 1], "fake-flash");
      assert.deepEqual(["WebSearch", "WebFetch"].map((t) => argv[argv.indexOf("--disallowedTools") + 1]!.split(",").includes(t)), [true, false]);
      assert.equal(JSON.parse(argv[argv.indexOf("--settings") + 1]!).skipWebFetchPreflight, true);

      // The fake claude calls the fake server the way Claude Code would: the request it logs shows
      // the key as a Bearer token (never an x-api-key), the local model, and the thinking budget.
      await prompt(s.host, "hi");
      await s.host.waitForType("agent_settled", 5000, 0);
      const said = s.host.ofType("message_end").map((e) => e.message as { role: string; content: { text?: string }[] }).find((m) => m.role === "assistant");
      assert.equal(said?.content.map((c) => c.text).join(""), "from the local model");
      const [call, ...more] = fake.messages();
      assert.equal(more.length, 0);
      assert.deepEqual([call!.authorization, call!.xApiKey, call!.status], [`Bearer ${KEY}`, undefined, 200]);
      assert.deepEqual([call!.body?.model, call!.body?.thinking], ["fake-flash", { type: "enabled", budget_tokens: 8192 }]);

      // A new effort is a new thinking budget, sent to the running process (low turns thinking off).
      const low = await s.host.request({ type: "set_thinking_level", level: "low" });
      assert.deepEqual(low.data, { effort: "low", applies: "next_step" });
      const sent = s.received().find(ctl("set_max_thinking_tokens"));
      assert.equal((sent?.request as Record<string, unknown>).max_thinking_tokens, 0);
      assert.equal(s.received().some(ctl("apply_flag_settings")), false);
    } finally {
      await s.done();
      await fake.close();
    }
  });

  test("a local-model launch to a host that is not on this machine is refused before claude starts", async () => {
    for (const baseUrl of ["http://192.168.1.20:40731", "https://127.0.0.1:40731", "http://127.0.0.1@example.com:40731", "not a url"]) {
      const s = startWithFixture("streaming", { claude: { local: { baseUrl, model: "m" } }, env: { HELM_LOCAL_MODEL_KEY: "fake-local-key" } });
      try {
        const r = await s.host.ready();
        assert.equal(r.success, false, baseUrl);
        assert.match(String(r.error), /this machine|valid URL/);
        assert.equal(s.fakeStart(), undefined, "nothing was spawned");
      } finally {
        await s.done();
      }
    }
  });

  test("a .cmd claude command is refused: get_state fails, nothing spawned", async () => {
    const s = startWithFixture("streaming", { claude: { command: "C:\\tools\\claude.cmd", commandArgs: [] } });
    try {
      const r = await s.host.ready();
      assert.equal(r.success, false);
      assert.match(String(r.error), /wrapper script/);
      assert.equal(s.fakeStart(), undefined);
    } finally {
      await s.done();
    }
  });

  test("a non-JSON command line fails the run", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      s.host.sendRaw("this is not json\n");
      const err = await s.host.waitForType("worker_error", 5000, 0);
      assert.match(String(err.error), /not a JSON object/);
      const exit = await s.host.exited;
      assert.equal(exit.code, 1);
    } finally {
      await s.done();
    }
  });

  test("an oversize command line fails the run as 'too long'", async () => {
    const s = startWithFixture("streaming", { limits: { maxRecordBytes: 4096 } });
    try {
      await s.host.ready();
      s.host.sendRaw(JSON.stringify({ type: "prompt", id: "x", submissionId: uuid(), text: "y".repeat(5000) }) + "\n");
      const err = await s.host.waitForType("worker_error", 5000, 0);
      assert.match(String(err.error), /too long/);
      assert.equal((await s.host.exited).code, 1);
    } finally {
      await s.done();
    }
  });

  test("stdin closing without a shutdown ends the worker with a trail line in the diagnostics folder", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "helm-gone-"));
    const s = startWithFixture("streaming", { env: { HELM_DATA_ROOT: dir } });
    try {
      await s.host.ready();
      s.host.closeStdin();
      assert.equal((await s.host.exited).code, 0);
      const line = fs.readFileSync(path.join(dir, "diagnostics", "host-gone.log"), "utf8");
      assert.match(line, /host went away/);
      assert.match(line, /chat /);
    } finally {
      await s.done();
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  test("unknown commands get exactly one failure response; commands such as compact wait for get_state", async () => {
    const s = startWithFixture("streaming");
    try {
      const early = await s.host.request({ type: "compact" });
      assert.match(String(early.error), /not ready/);
      await s.host.ready();
      const a = await s.host.request({ type: "frobnicate" });
      assert.equal(a.success, false);
      assert.match(String(a.error), /unknown command/);
    } finally {
      await s.done();
    }
  });
});

describe("turns and transcript events", () => {
  test("streaming: lifecycle, deltas, usage and a clean settle", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const sid = uuid();
      const r = await prompt(s.host, "hi", {}, sid);
      assert.equal(r.success, true);
      assert.deepEqual(r.data, { submissionId: sid, state: "accepted" });
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "complete");
      assert.equal(settled.sessionId, "fake-session");
      const types = s.host.events.map((e) => e.type);
      assert.ok(types.indexOf("agent_start") < types.indexOf("message_start"));
      const deltas = s.host.ofType("message_update").map((e) => (e.delta as { type: string; text: string }));
      assert.deepEqual(deltas, [
        { type: "thinking_delta", text: "Pondering" },
        { type: "text_delta", text: "Hello " },
        { type: "text_delta", text: "world" },
      ]);
      const ends = s.host.ofType("message_end").map((e) => e.message as Record<string, unknown>);
      const user = ends.find((m) => m.role === "user");
      assert.equal(user?.submissionId, sid);
      const asst = ends.filter((m) => m.role === "assistant");
      assert.equal(asst.length, 1, "the whole-message record does not duplicate the streamed one");
      assert.equal(asst[0].status, "complete");
      assert.deepEqual(asst[0].content, [{ type: "thinking", thinking: "Pondering" }, { type: "text", text: "Hello world" }]);
      // The reply's usage is the API's own (snake_case): input and cache from message_start, the
      // real output count from message_delta.
      assert.deepEqual(asst[0].usage, { input_tokens: 10, output_tokens: 5, cache_read_input_tokens: 2, cache_creation_input_tokens: 1 });
      const usage = s.host.ofType("usage")[0];
      assert.equal(usage.inputTokens, 10);
      assert.equal(usage.outputTokens, 5);
      assert.equal(usage.cacheReadTokens, 2);
      // The running totals the host measures each turn's share from (modelUsage, subagents included).
      assert.deepEqual(usage.running, { inputTokens: 30, outputTokens: 15, cacheReadTokens: 6, cacheWriteTokens: 3, costUsd: 0.001 });
      // The window Claude Code reports for the reply's model (its entry is keyed as asked: "[1m]").
      assert.equal(usage.contextWindow, 1_000_000);
      assert.equal(s.host.ofType("permission_mode")[0]?.mode, "default");
      assert.equal(s.host.ofType("native_session")[0]?.sessionId, "fake-session");
    } finally {
      await s.done();
    }
  });

  test("tool-call: start and end events, arguments from deltas, subagent traffic filtered", async () => {
    const s = startWithFixture("tool-call");
    try {
      await s.host.ready();
      await prompt(s.host, "read it");
      await s.host.waitForType("agent_settled", 5000, 0);
      const start = s.host.ofType("tool_execution_start")[0];
      assert.equal(start.toolCallId, "tu_1");
      assert.equal(start.toolName, "Read");
      assert.deepEqual(start.args, { file_path: "a.txt" });
      const end = s.host.ofType("tool_execution_end")[0];
      assert.equal(end.toolCallId, "tu_1");
      assert.equal(end.isError, false);
      assert.equal((end.result as { text: string }).text, "file contents");
      const toolMsg = s.host.ofType("message_end").map((e) => e.message as Record<string, unknown>).find((m) => m.id === "msg_t");
      assert.deepEqual(toolMsg?.content, [{ type: "toolCall", id: "tu_1", name: "Read", arguments: { file_path: "a.txt" } }]);
      const texts = JSON.stringify(s.host.events);
      assert.equal(texts.includes("subagent chatter"), false);
    } finally {
      await s.done();
    }
  });

  test("retry-recovered: a retry that later succeeds ends 'recovered'", async () => {
    const s = startWithFixture("retry-recovered");
    try {
      await s.host.ready();
      await prompt(s.host, "go");
      await s.host.waitForType("agent_settled", 5000, 0);
      const start = s.host.ofType("auto_retry_start");
      assert.equal(start.length, 1);
      assert.equal(start[0].attempt, 1);
      assert.equal(start[0].errorStatus, 529);
      assert.deepEqual(s.host.ofType("auto_retry_end").map((e) => e.state), ["recovered"]);
    } finally {
      await s.done();
    }
  });

  test("retry-failed: the first retry, told twice while it waits, is one 'retried'; the run ends 'failed' and settles in error", async () => {
    const s = startWithFixture("retry-failed");
    try {
      await s.host.ready();
      await prompt(s.host, "go");
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "error");
      assert.deepEqual(s.host.ofType("auto_retry_start").map((e) => e.attempt), [1, 2]);
      assert.deepEqual(s.host.ofType("auto_retry_end").map((e) => e.state), ["retried", "failed"]);
      const err = s.host.ofType("message_end").map((e) => e.message as Record<string, unknown>).find((m) => m.status === "error");
      assert.match(String(err?.errorMessage), /500/);
    } finally {
      await s.done();
    }
  });
});

describe("submissions", () => {
  test("dispatching the same submission id twice sends it once; both get the same answer", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const sid = uuid();
      const [a, b] = await Promise.all([prompt(s.host, "hi", {}, sid), prompt(s.host, "hi", {}, sid)]);
      assert.equal(a.success, true);
      assert.deepEqual(a.data, b.data);
      await s.host.waitForType("agent_settled", 5000, 0);
      const c = await prompt(s.host, "hi", {}, sid);
      assert.equal(c.success, true);
      await sleep(100);
      const users = s.received().filter(isUser);
      assert.equal(users.length, 1);
      assert.equal(users[0].uuid, sid, "the submission id is the Claude message UUID");
    } finally {
      await s.done();
    }
  });

  test("a context block rides as its own text block after the message", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const r = await prompt(s.host, "look", { context: "Looking at: src/a.rs" });
      assert.equal(r.success, true);
      const user = await waitReceived(s, isUser);
      const content = (user.message as { content: { type: string; text: string }[] }).content;
      assert.deepEqual(content, [
        { type: "text", text: "look" },
        { type: "text", text: "Looking at: src/a.rs" },
      ]);
    } finally {
      await s.done();
    }
  });

  test("text over 2 MB is refused; exactly 2 MB is not", async () => {
    const s = startWithFixture("no-ack", { limits: { promptAckMs: 200 } });
    try {
      await s.host.ready();
      const over = await prompt(s.host, "a".repeat(2 * 1024 * 1024 + 1));
      assert.equal(over.success, false);
      assert.match(String(over.error), /2 MB/);
      assert.equal(over.uncertain, undefined);
      const exact = await prompt(s.host, "a".repeat(2 * 1024 * 1024));
      assert.equal(exact.uncertain, true, "accepted for dispatch (then unacknowledged by this fixture)");
    } finally {
      await s.done();
    }
  });

  test("no-ack: no acknowledgement in time makes the prompt uncertain, and it is never resent", async () => {
    const s = startWithFixture("no-ack", { limits: { promptAckMs: 300 } });
    try {
      await s.host.ready();
      const sid = uuid();
      const r = await prompt(s.host, "hello?", {}, sid);
      assert.equal(r.success, false);
      assert.equal(r.uncertain, true);
      const again = await prompt(s.host, "hello?", {}, sid);
      assert.equal(again.uncertain, true);
      await sleep(400);
      assert.equal(s.received().filter(isUser).length, 1);
    } finally {
      await s.done();
    }
  });

  test("a submission id that is not a UUID is refused; a key-derived one is taken", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const r = await s.host.request({ type: "prompt", submissionId: "not-a-uuid", text: "x" });
      assert.equal(r.success, false);
      // The host turns its own message keys into submission ids this way (a hash shaped as a
      // UUID v5), so an id built that exact way must pass the worker's shape check.
      const b = createHash("sha256").update("helm-wait/w1").digest().subarray(0, 16);
      b[6] = (b[6] & 0x0f) | 0x50;
      b[8] = (b[8] & 0x3f) | 0x80;
      const hex = Buffer.from(b).toString("hex");
      const derived = `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
      const ok = await prompt(s.host, "hello?", {}, derived);
      assert.equal(ok.success, true, `the derived id ${derived} is taken`);
    } finally {
      await s.done();
    }
  });
});

describe("interactions", () => {
  async function approvalRun(choice: string) {
    const s = startWithFixture("approval");
    await s.host.ready();
    await prompt(s.host, "list files");
    const req = await s.host.waitFor((e) => e.type === "extension_ui_request" && e.method === "select", 5000, 0);
    s.host.send({ type: "extension_ui_response", id: req.id, value: choice });
    const answer = await waitReceived(s, (r) => r.type === "control_response");
    const settled = await s.host.waitForType("agent_settled", 5000, 0);
    return { s, req, answer: (answer.response as { response: Record<string, unknown> }).response, settled };
  }

  test("approval offers once, session, deny and stop, with context rows", async () => {
    const { s, req, answer, settled } = await approvalRun("Allow once");
    try {
      assert.equal(req.attention, "approval");
      assert.equal(req.title, "Allow Bash?");
      assert.deepEqual(req.options, ["Allow once", "Allow for this session", "Deny", "Stop turn"]);
      const ctx = req.context as { label: string; text: string }[];
      assert.deepEqual(ctx.find((r) => r.label === "Command")?.text, "ls -la");
      assert.equal(answer.behavior, "allow");
      assert.deepEqual(answer.updatedInput, { command: "ls -la", description: "List files" });
      assert.equal(answer.updatedPermissions, undefined);
      assert.equal(settled.outcome, "complete");
    } finally {
      await s.done();
    }
  });

  test("allow for this session narrows the CLI's suggestion to the session", async () => {
    const { s, answer } = await approvalRun("Allow for this session");
    try {
      assert.equal(answer.behavior, "allow");
      const perms = answer.updatedPermissions as Record<string, unknown>[];
      assert.equal(perms.length, 1);
      assert.equal(perms[0].destination, "session");
      assert.equal(perms[0].type, "addRules");
    } finally {
      await s.done();
    }
  });

  test("deny answers deny without interrupting", async () => {
    const { s, answer, settled } = await approvalRun("Deny");
    try {
      assert.equal(answer.behavior, "deny");
      assert.equal(answer.interrupt, undefined);
      assert.equal(settled.outcome, "complete");
    } finally {
      await s.done();
    }
  });

  test("stop turn denies with interrupt and the run settles as stopped", async () => {
    const { s, answer, settled } = await approvalRun("Stop turn");
    try {
      assert.equal(answer.behavior, "deny");
      assert.equal(answer.interrupt, true);
      assert.equal(settled.outcome, "stopped");
    } finally {
      await s.done();
    }
  });

  test("an answer that was not offered is a deny", async () => {
    const { s, answer } = await approvalRun("Yes please");
    try {
      assert.equal(answer.behavior, "deny");
    } finally {
      await s.done();
    }
  });

  test("approval-large: details over 64 KiB offer only deny or stop", async () => {
    const s = startWithFixture("approval-large");
    try {
      await s.host.ready();
      await prompt(s.host, "write it");
      const req = await s.host.waitForType("extension_ui_request", 5000, 0);
      assert.deepEqual(req.options, ["Deny", "Stop turn"]);
      assert.match(String(req.message), /64 KiB/);
      s.host.send({ type: "extension_ui_response", id: req.id, value: "Allow once" });
      const answer = await waitReceived(s, (r) => r.type === "control_response");
      assert.equal(((answer.response as Record<string, unknown>).response as Record<string, unknown>).behavior, "deny");
    } finally {
      await s.done();
    }
  });

  test("question: one step at a time, goto moves to any step, answers go back to Claude", async () => {
    const s = startWithFixture("question");
    try {
      await s.host.ready();
      await prompt(s.host, "ask me");
      const q1 = await s.host.waitForType("extension_ui_request", 5000, 0);
      assert.equal(q1.attention, "question");
      assert.equal(q1.title, "Which colour?");
      assert.deepEqual(q1.options, ["Red", "Blue"]);
      assert.equal(q1.step, 0);
      assert.equal(q1.steps, 2);
      assert.equal(q1.allowOther, true);
      assert.equal(q1.multiSelect, undefined);
      // Every question can be read before any is answered; words left unsent are kept, not sent.
      s.host.send({ type: "extension_ui_response", id: q1.id, goto: 1, value: "Gre" });
      const peek = await s.host.waitFor((e) => e.type === "extension_ui_request" && e.step === 1);
      assert.equal(peek.prefill, undefined);
      assert.equal(peek.multiSelect, true); // a question that takes several answers says so
      s.host.send({ type: "extension_ui_response", id: peek.id, value: "Small" });
      const again = await s.host.waitFor((e) => e.type === "extension_ui_request" && e.step === 0 && e.id !== q1.id);
      assert.equal(again.prefill, "Gre");
      s.host.send({ type: "extension_ui_response", id: again.id, goto: 1 });
      const q2 = await s.host.waitFor((e) => e.type === "extension_ui_request" && e.step === 1 && e.id !== peek.id);
      assert.equal(q2.title, "Which size?");
      assert.equal(q2.prefill, "Small");
      s.host.send({ type: "extension_ui_response", id: q2.id, goto: 0 });
      const back = await s.host.waitFor((e) => e.type === "extension_ui_request" && e.step === 0 && e.id !== q1.id && e.id !== again.id);
      assert.equal(back.prefill, "Gre");
      s.host.send({ type: "extension_ui_response", id: q2.id, value: "stale" }); // old id: ignored
      s.host.send({ type: "extension_ui_response", id: back.id, value: "Blue" });
      const answer = await waitReceived(s, (r) => r.type === "control_response");
      const resp = (answer.response as Record<string, unknown>).response as Record<string, unknown>;
      assert.equal(resp.behavior, "allow");
      assert.deepEqual((resp.updatedInput as Record<string, unknown>).answers, { "Which colour?": "Blue", "Which size?": "Small" });
      // The whole set goes to the transcript once, with every option and what was picked.
      const kept = await s.host.waitForType("question_record", 5000, 0);
      assert.equal(kept.dismissed, false);
      const questions = kept.questions as { question: string; answer?: string; options: { label: string; description?: string }[] }[];
      assert.deepEqual(questions.map((q) => [q.question, q.answer]), [["Which colour?", "Blue"], ["Which size?", "Small"]]);
      assert.deepEqual(questions[0].options, [{ label: "Red", description: "warm" }, { label: "Blue", description: "cool" }]);
    } finally {
      await s.done();
    }
  });

  test("question-too-many: more than 4 questions is denied without asking", async () => {
    const s = startWithFixture("question-too-many");
    try {
      await s.host.ready();
      await prompt(s.host, "ask me");
      const answer = await waitReceived(s, (r) => r.type === "control_response");
      const resp = (answer.response as Record<string, unknown>).response as Record<string, unknown>;
      assert.equal(resp.behavior, "deny");
      assert.match(String(resp.message), /4 questions/);
      await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(s.host.ofType("extension_ui_request").length, 0);
    } finally {
      await s.done();
    }
  });

  for (const [label, response, behavior] of [
    ["approve", { confirmed: true }, "allow"],
    ["keep planning", { value: "Keep planning" }, "deny"],
  ] as const) {
    test(`plan: ${label}`, async () => {
      const s = startWithFixture("plan");
      try {
        await s.host.ready();
        await prompt(s.host, "plan it");
        const req = await s.host.waitForType("extension_ui_request", 5000, 0);
        assert.equal(req.attention, "plan");
        assert.equal(req.method, "confirm");
        assert.deepEqual(req.options, ["Approve plan", "Keep planning"]);
        assert.equal((req.context as { markdown: boolean }[])[0].markdown, true);
        s.host.send({ type: "extension_ui_response", id: req.id, ...response });
        const answer = await waitReceived(s, (r) => r.type === "control_response");
        assert.equal(((answer.response as Record<string, unknown>).response as Record<string, unknown>).behavior, behavior);
      } finally {
        await s.done();
      }
    });
  }
});

describe("stop, crash and bad records", () => {
  test("abort: interrupt is sent, the error-labelled result settles as stopped", async () => {
    const s = startWithFixture("abort");
    try {
      await s.host.ready();
      await prompt(s.host, "work");
      await s.host.waitForType("message_update", 5000, 0);
      const r = await s.host.request({ type: "abort" });
      assert.equal(r.success, true);
      assert.ok(s.received().some(ctl("interrupt")));
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "stopped");
      const asst = s.host.ofType("message_end").map((e) => e.message as Record<string, unknown>).find((m) => m.role === "assistant");
      assert.equal(asst?.status, "interrupted");
    } finally {
      await s.done();
    }
  });

  test("a model picked while a stop settles and refused with the next message is reported with its error", async () => {
    const s = startWithFixture("abort");
    try {
      await s.host.ready();
      await prompt(s.host, "work");
      await s.host.waitForType("message_update", 5000, 0);
      const stop = s.host.request({ type: "abort" });
      const pick = await s.host.request({ type: "set_model", model: "claude-opus-5-5" });
      assert.equal(pick.success, true, "taken: it is sent with the next message");
      await stop;
      await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(s.received().some(ctl("set_model")), false);
      void prompt(s.host, "next").catch(() => {});
      const notice = await s.host.waitForType("notice", 5000, 0);
      assert.equal(notice.modelError, "Model 'claude-opus-5-5' not found");
      assert.match(String(notice.text), /^Could not switch to model claude-opus-5-5: /);
    } finally {
      await s.done();
    }
  });

  test("abort when idle answers without touching Claude", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const r = await s.host.request({ type: "abort" });
      assert.equal((r.data as Record<string, unknown>).state, "idle");
      assert.equal(s.received().some(ctl("interrupt")), false);
    } finally {
      await s.done();
    }
  });

  test("abort-hang: no settle after stop means the tree is killed and the run ends interrupted", async () => {
    const s = startWithFixture("abort-hang", { limits: { stopSettleMs: 500 } });
    try {
      await s.host.ready();
      await prompt(s.host, "work");
      await s.host.waitForType("message_start", 5000, 0);
      const fakePid = s.fakeStart()?.pid as number;
      assert.ok(isAlive(fakePid));
      await s.host.request({ type: "abort" });
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "interrupted");
      await s.host.waitForType("worker_error", 5000, 0);
      assert.equal((await s.host.exited).code, 1);
      await sleep(300);
      assert.equal(isAlive(fakePid), false, "claude process tree is gone");
    } finally {
      await s.done();
    }
  });

  test("crash: claude dying mid-turn interrupts the row and fails the worker", async () => {
    const s = startWithFixture("crash");
    try {
      await s.host.ready();
      await prompt(s.host, "work");
      const err = await s.host.waitForType("worker_error", 5000, 0);
      assert.match(String(err.error), /exited unexpectedly \(code 3\)/);
      const asst = s.host.ofType("message_end").map((e) => e.message as Record<string, unknown>).find((m) => m.role === "assistant");
      assert.equal(asst?.status, "interrupted");
      assert.deepEqual(asst?.content, [{ type: "text", text: "Half a thou" }]);
      assert.equal(s.host.ofType("agent_settled")[0]?.outcome, "interrupted");
      assert.equal((await s.host.exited).code, 1);
    } finally {
      await s.done();
    }
  });

  test("torn-line: a non-JSON line from claude fails the run", async () => {
    const s = startWithFixture("torn-line");
    try {
      await s.host.ready();
      await prompt(s.host, "go");
      const err = await s.host.waitForType("worker_error", 5000, 0);
      assert.match(String(err.error), /bad record: record is not a JSON object/);
      assert.equal((await s.host.exited).code, 1);
    } finally {
      await s.done();
    }
  });

  test("truncated: claude ending mid-line is reported as truncated", async () => {
    const s = startWithFixture("truncated");
    try {
      await s.host.ready();
      await prompt(s.host, "go");
      const err = await s.host.waitForType("worker_error", 5000, 0);
      assert.match(String(err.error), /truncated/);
    } finally {
      await s.done();
    }
  });

  test("oversize: a record from claude over the limit fails the run as too long", async () => {
    const s = startWithFixture("oversize", { limits: { maxRecordBytes: 4096 } });
    try {
      await s.host.ready();
      await prompt(s.host, "go");
      const err = await s.host.waitForType("worker_error", 5000, 0);
      assert.match(String(err.error), /too long/);
      assert.equal((await s.host.exited).code, 1);
    } finally {
      await s.done();
    }
  });

  test("shutdown ends claude and the worker cleanly", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const fakePid = s.fakeStart()?.pid as number;
      s.host.send({ type: "shutdown" });
      const exit = await s.host.exited;
      assert.equal(exit.code, 0);
      await sleep(200);
      assert.equal(isAlive(fakePid), false);
    } finally {
      await s.done();
    }
  });
});

describe("model and effort", () => {
  test("idle changes are sent to Claude and acknowledged", async () => {
    const s = startWithFixture("streaming", { claude: { model: "claude-haiku-4-5", effort: "high" } });
    try {
      await s.host.ready();
      const t0 = Date.now();
      const m = await s.host.request({ type: "set_model", model: "sonnet" });
      const e = await s.host.request({ type: "set_thinking_level", level: "max" });
      assert.ok(Date.now() - t0 < 10_000);
      assert.deepEqual([m.data, e.data], [{ model: "sonnet", applies: "next_step" }, { effort: "max", applies: "next_step" }]);
      const sm = s.received().find(ctl("set_model"));
      assert.equal((sm?.request as Record<string, unknown>).model, "sonnet");
      // Leaving an older Haiku, which takes no effort, the chat's own effort goes along with the new model.
      assert.deepEqual(
        s.received().filter(ctl("apply_flag_settings")).map((r) => (r.request as Record<string, unknown>).settings),
        [{ effortLevel: "high" }, { effortLevel: "max" }],
      );
    } finally {
      await s.done();
    }
  });

  test("a refused model fails the turn, and the message goes again under a fresh id", async () => {
    const s = startWithFixture("refused-model", { claude: { model: "claude-opus-5-5" } });
    const refusal = /^There's an issue with the selected model \(claude-opus-5-5\)/;
    try {
      await s.host.ready();
      const sid = uuid();
      assert.equal((await prompt(s.host, "hello", {}, sid)).success, true);
      const failed = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(failed.outcome, "error");
      assert.match(String(failed.error), refusal);
      const row = s.host.ofType("message_end").map((e) => e.message as Record<string, unknown>).find((m) => m.role === "assistant");
      assert.equal(row?.status, "error");
      assert.match(String(row?.errorMessage), refusal);

      const same = await s.host.request({ type: "set_model", model: "claude-opus-5-5" });
      assert.deepEqual([same.success, same.error], [false, "Model 'claude-opus-5-5' not found"]);
      assert.equal((await s.host.request({ type: "set_model", model: "opus" })).success, true);

      // Without the mark a message id is written once, whatever became of it.
      assert.equal((await prompt(s.host, "hello", {}, sid)).success, true);
      assert.equal(s.received().filter(isUser).length, 1);
      const from = s.host.events.length;
      assert.equal((await prompt(s.host, "hello", { again: true }, sid)).success, true);
      const done = await s.host.waitForType("agent_settled", 5000, from);
      assert.equal(done.outcome, "complete");
      const sent = s.received().filter(isUser).map((r) => r.uuid);
      assert.equal(sent.length, 2);
      assert.equal(sent[0], sid);
      assert.notEqual(sent[1], sid, "Claude Code skips an id it has read");
      const read = s.host.events.slice(from).find((e) => e.type === "submission_delivered");
      assert.equal(read?.submissionId, sid, "the host still hears of its own id");
    } finally {
      await s.done();
    }
  });

  test("an unknown effort is refused", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const r = await s.host.request({ type: "set_thinking_level", level: "ultra" });
      assert.equal(r.success, false);
    } finally {
      await s.done();
    }
  });

  test("two-turns: changes during a turn reach Claude at once, for its next step", async () => {
    const s = startWithFixture("two-turns");
    try {
      await s.host.ready();
      await prompt(s.host, "first");
      await s.host.waitForType("message_start", 5000, 0);
      const m = await s.host.request({ type: "set_model", model: "opus" });
      const e = await s.host.request({ type: "set_thinking_level", level: "low" });
      assert.deepEqual(m.data, { model: "opus", applies: "next_step" });
      assert.deepEqual(e.data, { effort: "low", applies: "next_step" });
      const midTurn = s.received();
      assert.equal(midTurn.filter(isUser).length, 1, "both were sent inside the first turn");
      assert.equal((midTurn.find(ctl("set_model"))?.request as Record<string, unknown>).model, "opus");
      assert.deepEqual((midTurn.find(ctl("apply_flag_settings"))?.request as Record<string, unknown>).settings, { effortLevel: "low" });
      await s.host.waitForType("agent_settled", 5000, 0);
      const r2 = await prompt(s.host, "second");
      assert.equal(r2.success, true);
      assert.equal(s.received().filter(ctl("set_model")).length, 1, "nothing is sent a second time before the next prompt");
      const second = await s.host.waitFor((e) => e.type === "agent_settled", 5000, s.host.events.indexOf(s.host.ofType("agent_settled")[0]) + 1);
      assert.equal(second.outcome, "complete");
    } finally {
      await s.done();
    }
  });
});

test("every fake claude fixture is used by a worker test or a fake test", async () => {
  const fs = await import("node:fs");
  const path = await import("node:path");
  const { FIXTURES } = await import("./helpers.ts");
  const { fileURLToPath } = await import("node:url");
  // Helpers (titles, triage...) drive the fake claude too, so their tests count as users.
  const helpers = path.resolve(FIXTURES, "../../../helpers");
  const helperTests = fs
    .readdirSync(helpers)
    .map((n: string) => path.join(helpers, n, "test"))
    .filter((d: string) => fs.existsSync(d));
  // The e2e folder's checks and picture runs drive the fake through the real app.
  const e2e = path.resolve(FIXTURES, "../../../checks/e2e");
  const dirs = [path.dirname(fileURLToPath(import.meta.url)), path.resolve(FIXTURES, "../../test"), ...helperTests];
  const src = dirs
    .flatMap((d) => fs.readdirSync(d).filter((n: string) => n.endsWith(".test.ts")).map((n: string) => fs.readFileSync(path.join(d, n), "utf8")))
    .concat(fs.readdirSync(e2e).filter((n: string) => n.endsWith(".ts")).map((n: string) => fs.readFileSync(path.join(e2e, n), "utf8")))
    .join("\n");
  for (const f of fs.readdirSync(FIXTURES).filter((n: string) => n.endsWith(".json"))) {
    const name = path.basename(f, ".json");
    const used = src.includes(`startWithFixture("${name}"`) || src.includes(`new Fake("${name}"`) || src.includes(`fixtures/${name}.json`);
    assert.ok(used, `fixture ${name} has no test`);
  }
});
