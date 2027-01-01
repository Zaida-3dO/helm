// Opt-in smoke test against the real claude executable. Skipped unless HELM_LIVE_CLAUDE=1.
// The first test spends a little of the signed-in plan's usage (a haiku step and a sonnet step),
// so run it once per change, never in a loop. The others spend nothing: the real binary talks to
// the fake local model server, with a scratch config folder and every outside connection refused.
// Neutral temp working folder; user settings (and so the user's hooks) are not loaded; CLAUDECODE
// and credential variables are stripped by the worker.

import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { FakeHost, type Json } from "../../../fakes/host/fake-host.ts";
import { startFakeLocalModel } from "../../../fakes/local-model/server.ts";
import { WORKER } from "../helpers.ts";

const live = process.env.HELM_LIVE_CLAUDE === "1";

function startReal(claude: Record<string, unknown>, env: Record<string, string | undefined> = { ...process.env, CLAUDECODE: "1" }) {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), "helm-live-"));
  const host = new FakeHost({
    launcher: WORKER,
    launch: { chatId: randomUUID(), harness: "claude", cwd, claude: { settingSources: ["project", "local"], ...claude } },
    env, // CLAUDECODE must be stripped before claude sees it
  });
  return {
    host,
    cwd,
    done: async () => {
      await host.dispose();
      fs.rmSync(cwd, { recursive: true, force: true });
    },
  };
}

const KEY = "fake-test-key";

/** An environment for a real CLI that reaches the fake server only: every other connection is refused. */
async function offline() {
  const sink = net.createServer((s) => s.destroy());
  await new Promise<void>((r) => sink.listen(0, "127.0.0.1", () => r()));
  const proxy = `http://127.0.0.1:${(sink.address() as net.AddressInfo).port}`;
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "helm-live-cfg-"));
  const env: Record<string, string | undefined> = { ...process.env };
  for (const k of Object.keys(env)) if (/^(ANTHROPIC_|CLAUDE_CODE_OAUTH_TOKEN$|HELM_)/i.test(k)) delete env[k];
  Object.assign(env, { CLAUDE_CONFIG_DIR: scratch, HTTPS_PROXY: proxy, HTTP_PROXY: proxy, NO_PROXY: "127.0.0.1,localhost", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" });
  const close = () => {
    sink.close();
    fs.rmSync(scratch, { recursive: true, force: true });
  };
  return { env, scratch, close };
}

const assistants = (host: FakeHost) =>
  host
    .ofType("message_end")
    .map((e) => e.message as { role: string; model?: string; content: { type: string; text?: string }[] })
    .filter((m) => m.role === "assistant");

test("live: a haiku turn end to end, moved to sonnet while its tool call runs", { skip: !live, timeout: 240_000 }, async () => {
  const { host, done } = startReal({ model: "haiku", skipPermissions: true });
  try {
    const ready = await host.ready(60_000);
    assert.equal(ready.success, true, String(ready.error));
    const data = ready.data as Record<string, unknown>;
    process.stderr.write(`live: executable ${String(data.executable)} (${String(data.executableSource)}), ${(data.models as unknown[]).length} models\n`);
    const r = await host.request({ type: "prompt", submissionId: randomUUID(), text: "Use the Bash tool to run `sleep 6`. When it has finished, reply with exactly one word: pong" }, 60_000);
    assert.equal(r.success, true, `prompt: ${JSON.stringify(r)}`);
    await host.waitFor((e) => e.type === "tool_execution_start", 120_000, 0);
    const m = await host.request({ type: "set_model", model: "sonnet" }, 10_000);
    assert.deepEqual(m.data, { model: "sonnet", applies: "next_step" }, JSON.stringify(m));
    assert.equal(host.ofType("tool_execution_end").length, 0, "the change was made while the call still ran");
    const settled = await host.waitFor((e) => e.type === "agent_settled", 120_000, 0);
    assert.equal(settled.outcome, "complete", JSON.stringify(settled));
    const said = assistants(host);
    const text = said.flatMap((a) => a.content.filter((b) => b.type === "text").map((b) => b.text ?? "")).join("");
    process.stderr.write(`live: reply ${JSON.stringify(text)}; models ${JSON.stringify(said.map((a) => a.model))}\n`);
    assert.match(text, /pong/i);
    assert.match(String(said[0]?.model), /haiku/, "the step before the call ran on haiku");
    assert.match(String(said.at(-1)?.model), /sonnet/, "the step after the call ran on sonnet, in the same turn");
    assert.ok(host.ofType("message_update").length > 0, "partial messages streamed");
    assert.equal(host.ofType("usage").length, 1);
    const window = host.ofType("usage")[0]?.contextWindow;
    process.stderr.write(`live: reported context window ${String(window)}\n`);
    assert.ok(Number(window) > 0, "the window Claude Code reports for the model the turn ended on");
    assert.ok(host.ofType("native_session").length >= 1);
    assert.deepEqual(host.violations, []);
  } finally {
    await done();
  }
});

test("live: model and effort changes made during a tool call reach the real CLI's next request (nothing spent)", { skip: !live, timeout: 240_000 }, async () => {
  const models = ["claude-haiku-4-5", "claude-opus-4-5", "fake-flash"].map((name) => ({ name, loaded: true }));
  // The turn's first request runs one slow command; the request carrying its result answers.
  const fake = await startFakeLocalModel({
    key: KEY,
    models,
    reply: (body) => {
      const msgs = (body.messages as Json[] | undefined) ?? [];
      const last = msgs.at(-1)?.content;
      if (Array.isArray(last) && last.some((b) => (b as Json).type === "tool_result")) return { text: "done" };
      const tools = ((body.tools as Json[] | undefined) ?? []).map((t) => t.name);
      return tools.includes("Bash") ? { toolUse: { name: "Bash", input: { command: "sleep 6", description: "Wait six seconds" } } } : { text: "ok" };
    },
  });
  const { env, close } = await offline();
  /** One turn; `changes` are sent once the command runs. The main requests (the ones offering tools) come back. */
  const turn = async (claude: Json, extra: Record<string, string>, changes: Json[], again = false) => {
    const from = fake.messages().length;
    const { host, done } = startReal({ skipPermissions: true, ...claude }, { ...env, ...extra });
    try {
      assert.equal((await host.ready(60_000)).success, true);
      assert.equal((await host.request({ type: "prompt", submissionId: randomUUID(), text: "Run the wait." }, 60_000)).success, true);
      await host.waitFor((e) => e.type === "tool_execution_start", 60_000, 0);
      for (const c of changes) assert.equal((await host.request(c, 10_000)).success, true, JSON.stringify(c));
      assert.equal(host.ofType("tool_execution_end").length, 0, "the changes were made while the call still ran");
      await host.waitFor((e) => e.type === "agent_settled", 60_000, 0);
      if (again) {
        const n = host.events.length;
        assert.equal((await host.request({ type: "prompt", submissionId: randomUUID(), text: "Again." }, 60_000)).success, true);
        await host.waitFor((e) => e.type === "agent_settled", 60_000, n);
      }
      assert.deepEqual(host.violations, []);
    } finally {
      await done();
    }
    return fake
      .messages()
      .slice(from)
      .map((m) => m.body ?? {})
      .filter((b) => Array.isArray(b.tools) && b.tools.length > 0);
  };
  try {
    // A Claude chat (an API key here, so the fake can stand in): the request after the call names
    // the new model and carries the new effort.
    const claude = await turn({ model: "claude-haiku-4-5", effort: "high", apiKeyMode: true }, { ANTHROPIC_API_KEY: KEY, ANTHROPIC_BASE_URL: fake.url }, [
      { type: "set_model", model: "claude-opus-4-5" },
      { type: "set_thinking_level", level: "low" },
    ]);
    assert.deepEqual(claude.map((b) => b.model), ["claude-haiku-4-5", "claude-opus-4-5"]);
    assert.deepEqual(claude[1]?.output_config, { effort: "low" });
    // A local chat's effort is its thinking budget: acknowledged at once, but Claude Code keeps the
    // turn's budget to its end and the next turn takes the new one. So the host carries a running
    // local turn over into a new one for it (see the host's model switch).
    const local = await turn({ model: "fake-flash", effort: "high", local: { baseUrl: fake.url, model: "fake-flash" } }, { HELM_LOCAL_MODEL_KEY: KEY }, [{ type: "set_thinking_level", level: "max" }], true);
    assert.deepEqual(
      local.map((b) => (b.thinking as Json | undefined)?.budget_tokens),
      [8192, 8192, 31999, 31999],
    );
  } finally {
    await fake.close();
    close();
  }
});

test("live: a command over ten seconds is moved to the background, and whoever ran it gets its outcome (nothing spent)", { skip: !live, timeout: 240_000 }, async () => {
  // What a request adds since the step before it: a tool's result and a hook's note can be two messages.
  const added = (body: Json) => {
    const msgs = (body.messages as Json[] | undefined) ?? [];
    return JSON.stringify(msgs.slice(msgs.findLastIndex((m) => m.role === "assistant") + 1));
  };
  const step = (body: Json) => ((body.messages as Json[] | undefined) ?? []).filter((m) => m.role === "assistant").length;
  const job = (body: Json) => /HELPER JOB (\w+)/.exec(JSON.stringify((body.messages as Json[] | undefined)?.[0] ?? ""))?.[1];
  const command = (text: string) => ({ toolUse: { name: "Bash", input: { command: `sleep 14; echo ${text}`, timeout: 600_000, description: "A slow command" } } });
  const helper = (name: string) => ({ toolUse: { name: "Agent", input: { description: name, prompt: `HELPER JOB ${name}`, subagent_type: "general-purpose", run_in_background: false } } });
  // The chat starts three helpers it waits for, one after the other, then runs a slow command itself
  // and ends its turn. Every end of a turn on a moved command is followed by a step that has the
  // outcome, also when the command ended while the last words were being written, and unless an
  // earlier step had it.
  const jobs: Record<string, (string | Json)[]> = {
    waits: [command("HELPER-OUTPUT"), "I will wait.", "WAITS REPORT"],
    slowly: [command("HELPER-OUTPUT"), { text: "I will wait.", delayMs: 8_000 }, "SLOWLY REPORT"],
    works: [command("HELPER-OUTPUT"), { toolUse: { name: "Bash", input: { command: "echo quick", description: "A quick command" } }, delayMs: 8_000 }, "WORKS REPORT"],
  };
  const chat = [helper("waits"), helper("slowly"), helper("works"), command("OWN-OUTPUT"), "I will wait too.", "All done."];
  const fake = await startFakeLocalModel({
    key: KEY,
    models: [{ name: "fake-flash", loaded: true }],
    reply: (body) => (job(body) ? jobs[job(body)!]! : chat)[step(body)] ?? "extra",
  });
  const { env, scratch, close } = await offline();
  // A user's own limits do not bring long waits back.
  fs.writeFileSync(path.join(scratch, "settings.json"), JSON.stringify({ env: { BASH_DEFAULT_TIMEOUT_MS: "600000", BASH_MAX_TIMEOUT_MS: "600000" } }));
  const { host, done } = startReal({ skipPermissions: true, settingSources: ["user"], model: "fake-flash", local: { baseUrl: fake.url, model: "fake-flash" } }, { ...env, HELM_LOCAL_MODEL_KEY: KEY });
  try {
    assert.equal((await host.ready(60_000)).success, true);
    assert.equal((await host.request({ type: "prompt", submissionId: randomUUID(), text: "Go." }, 60_000)).success, true);
    await host.waitFor(() => assistants(host).some((m) => m.content.some((c) => c.text === "All done.")), 150_000, 0);
    const asked = fake.messages().map((m) => m.body ?? {}).filter((b) => Array.isArray(b.tools) && b.tools.length > 0);
    const of = (name?: string) => asked.filter((b) => job(b) === name).map(added);
    const [waits, slowly, works, own] = [of("waits"), of("slowly"), of("works"), of()];
    for (const moved of [waits[1], slowly[1], works[1], own[4]]) assert.match(moved ?? "", /moved to the background[^]*do not start a second copy/);
    assert.match(waits[1] ?? "", /Helm: to wait for this command, end your turn/);
    for (const told of [waits[2], slowly[2]]) assert.match(told ?? "", /completed[^]*Carry on with its result/);
    assert.match(works[2] ?? "", /quick[^]*completed/, "a step taken after the end has the outcome from Claude Code");
    assert.doesNotMatch(works[2] ?? "", /Carry on with its result/);
    for (const [i, report] of ["WAITS REPORT", "SLOWLY REPORT", "WORKS REPORT"].entries()) assert.match(own[i + 1] ?? "", new RegExp(report));
    assert.match(own[5] ?? "", /completed/);
    assert.deepEqual([waits.length, slowly.length, works.length, own.length], [3, 3, 3, 6]);
    assert.deepEqual(host.violations, []);
  } finally {
    await done();
    await fake.close();
    close();
  }
});

test("live: a secret Read or a command prints never reaches the model (nothing spent)", { skip: !live, timeout: 120_000 }, async () => {
  const hex = "9f".repeat(20) + "a1b2";
  const step = (body: Json) => ((body.messages as Json[] | undefined) ?? []).filter((m) => m.role === "assistant").length;
  let file = "";
  const fake = await startFakeLocalModel({
    key: KEY,
    models: [{ name: "fake-flash", loaded: true }],
    reply: (body) => {
      const calls = [
        { toolUse: { name: "Read", input: { file_path: file } } },
        { toolUse: { name: "Bash", input: { command: "cat creds.txt", description: "Print the file" } } },
        { toolUse: { name: "Grep", input: { pattern: "token", path: ".", output_mode: "content" } } },
        { toolUse: { name: "Bash", input: { command: "cat creds.txt; exit 3", description: "Print and fail" } } },
      ];
      const tools = ((body.tools as Json[] | undefined) ?? []).map((t) => t.name);
      return tools.includes("Read") ? (calls[step(body)] ?? { text: "done" }) : { text: "ok" };
    },
  });
  const { env, close } = await offline();
  const { host, cwd, done } = startReal({ skipPermissions: true, model: "fake-flash", local: { baseUrl: fake.url, model: "fake-flash" } }, { ...env, HELM_LOCAL_MODEL_KEY: KEY });
  try {
    assert.equal((await host.ready(60_000)).success, true);
    file = path.join(cwd, "creds.txt");
    fs.writeFileSync(file, `name = demo\ntoken = ${hex}\n`);
    assert.equal((await host.request({ type: "prompt", submissionId: randomUUID(), text: "Look at the file." }, 60_000)).success, true);
    await host.waitFor((e) => e.type === "agent_settled", 60_000, 0);
    const last = fake.messages().map((m) => m.body ?? {}).filter((b) => Array.isArray(b.tools) && b.tools.length > 0).at(-1);
    const results = ((last?.messages as Json[] | undefined) ?? []).flatMap((m) => (Array.isArray(m.content) ? (m.content as Json[]) : [])).filter((b) => b.type === "tool_result");
    for (const [i, b] of results.entries()) process.stderr.write(`live: result ${i}: ${JSON.stringify(b.content).slice(0, 300)}\n`);
    assert.equal(results.length, 4);
    for (const i of [0, 1, 2]) assert.ok(!JSON.stringify(results[i]).includes(hex), `result ${i} hides the secret`);
    const shown = JSON.stringify(host.ofType("tool_execution_end"));
    assert.ok(!shown.includes(hex), "the chat's own cards hide it, on a failed command too");
  } finally {
    await done();
    await fake.close();
    close();
  }
});

test("live: a path written in a prompt opens the file in an ordinary chat and not in a lean one (nothing spent)", { skip: !live, timeout: 120_000 }, async () => {
  for (const lean of [false, true]) {
    const fake = await startFakeLocalModel({ key: KEY, models: [{ name: "fake-flash", loaded: true }], reply: () => ({ text: "ok" }) });
    const { env, close } = await offline();
    const { host, cwd, done } = startReal(
      { model: "fake-flash", local: { baseUrl: fake.url, model: "fake-flash" }, ...(lean ? { lean: true, systemPrompt: "Be brief." } : {}) },
      { ...env, HELM_LOCAL_MODEL_KEY: KEY },
    );
    try {
      assert.equal((await host.ready(60_000)).success, true);
      const file = path.join(cwd, "note.txt");
      fs.writeFileSync(file, "pelican seventy-seven\n");
      const text = `What is in @${file.replaceAll("\\", "/")} ?`;
      assert.equal((await host.request({ type: "prompt", submissionId: randomUUID(), text }, 60_000)).success, true);
      await host.waitFor((e) => e.type === "agent_settled", 60_000, 0);
      const sent = JSON.stringify(fake.messages().map((m) => m.body ?? {}));
      assert.ok(sent.includes("What is in @"), "the prompt reached the model");
      assert.equal(sent.includes("pelican seventy-seven"), !lean, lean ? "the file did not" : "and the file with it: without that this test proves nothing");
    } finally {
      await done();
      await fake.close();
      close();
    }
  }
});
