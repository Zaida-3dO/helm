// Worker behaviour against the fake claude: acknowledgement and delivery of steers,
// the wait limit, shell commands moved to the background, withdraw / stop_tool / compact / abort,
// disallowed native tools, background tasks and stoppable calls.

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, test } from "node:test";
import type { Json } from "../../fakes/host/fake-host.ts";
import { DISALLOWED_TOOLS } from "../src/drivers/claude/args.ts";
import { WAIT_NOTE } from "../src/drivers/claude/longcmd.ts";
import { appendedPrompt, prompt, startWithFixture, uuid, waitReceived, type Started } from "./helpers.ts";

const ctl = (subtype: string) => (r: Json) => r.type === "control_request" && (r.request as Json)?.subtype === subtype;
const hookAnswers = (s: Started) =>
  s
    .received()
    .filter((r) => r.type === "control_response" && String((r.response as Json)?.request_id ?? "").startsWith("fake-hook-"))
    .map((r) => ((r.response as Json).response as Json) ?? {});

async function steerDuringTool(s: Started): Promise<string> {
  await s.host.waitForType("tool_execution_start", 5000, 0);
  const sid = uuid();
  const r = await prompt(s.host, "also check the README", { streamingBehavior: "steer" }, sid);
  assert.equal(r.success, true, String(r.error));
  return sid;
}

describe("asap steers", () => {
  test("a mid-turn steer is accepted at once and delivered only at the next tool boundary", async () => {
    // An agents file makes the start read the CLI's version first, by a name the ready reply also uses.
    const agentsFile = path.join(os.tmpdir(), `helm-agents-${uuid()}.json`);
    fs.writeFileSync(agentsFile, "{}");
    const s = startWithFixture("steer-read", { claude: { agentsFile } });
    try {
      const ready = await s.host.ready();
      const argv = (s.fakeStart()?.argv as string[] | undefined) ?? [];
      assert.equal(argv[argv.indexOf("--agents") + 1], agentsFile);
      assert.deepEqual((ready.data as Json).capabilities, { withdraw: true, deliverNow: true, stopTool: true, compact: true, stopSubagent: true });
      assert.equal((ready.data as Json).cliVersion, "0.0.0-fake");
      const first = uuid();
      await prompt(s.host, "list the files", {}, first);
      await s.host.waitFor((e) => e.type === "submission_delivered" && e.submissionId === first, 5000, 0);
      // The host moves only an accepted submission to delivered: the response must come first.
      const respAt = s.host.events.findIndex((e) => e.type === "response" && (e.data as Json | undefined)?.submissionId === first);
      const delAt = s.host.events.findIndex((e) => e.type === "submission_delivered" && e.submissionId === first);
      assert.ok(respAt !== -1 && respAt < delAt, `response (${respAt}) before submission_delivered (${delAt})`);
      const sid = await steerDuringTool(s);
      assert.equal(s.host.ofType("tool_execution_end").length, 0, "accepted before the tool boundary, not at it");
      const at = (pred: (e: Json) => boolean) => s.host.events.findIndex(pred);
      const delivered = await s.host.waitFor((e) => e.type === "submission_delivered" && e.submissionId === sid, 5000, 0);
      assert.ok(delivered);
      const toolEnd = at((e) => e.type === "tool_execution_end");
      const userRow = at((e) => e.type === "message_end" && (e.message as Json).id === sid);
      const deliveredAt = at((e) => e.type === "submission_delivered" && e.submissionId === sid);
      assert.ok(toolEnd !== -1 && toolEnd < userRow && userRow < deliveredAt, "read after the running tool returned");
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "complete");
      const reply = s.host
        .ofType("message_end")
        .map((e) => e.message as Json)
        .filter((m) => m.role === "assistant")
        .at(-1);
      assert.match(JSON.stringify(reply?.content), /Noted your message: also check the README/);
      assert.ok(at((e) => e.type === "agent_settled") > deliveredAt, "same turn");
      assert.equal(s.host.ofType("agent_start").length, 1, "one turn");
    } finally {
      fs.rmSync(agentsFile, { force: true });
      await s.done();
    }
  });
});

describe("wait limit", () => {
  test("deliver_now answers waiting before the call is eligible, then moves it to the background", async () => {
    const s = startWithFixture("wait-limit");
    try {
      await s.host.ready();
      await prompt(s.host, "start the server");
      await s.host.waitFor((e) => e.type === "tool_execution_update" && e.stoppable === true, 5000, 0);
      const sid = await steerDuringTool(s);
      const early = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 60_000 });
      const held = (early.data as Json).blockers as Json[];
      assert.deepEqual({ ...(early.data as Json), blockers: held.map((b) => [b.toolCallId, b.name, b.kind]) }, { result: "waiting", blockers: [["tu_1", "Bash", "shell"]] });
      assert.ok((held[0].runningMs as number) >= 0);
      assert.equal(s.received().some(ctl("background_tasks")), false, "nothing moved while not eligible");
      const r = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 0 });
      assert.deepEqual(r.data, { result: "unblocked", moved: ["tu_1"] });
      const bg = await waitReceived(s, ctl("background_tasks"));
      assert.equal((bg.request as Json).tool_use_id, "tu_1");
      await s.host.waitFor((e) => e.type === "submission_delivered" && e.submissionId === sid, 5000, 0);
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "complete", "the turn was not ended");
      const tasks = s.host.ofType("background_tasks")[0]?.tasks as Json[];
      assert.deepEqual(tasks.map((t) => [t.id, t.kind, t.command]), [["bt_1", "shell", "node server.js"]]);
      const after = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 0 });
      assert.deepEqual(after.data, { result: "stopped" }, "no turn running");
    } finally {
      await s.done();
    }
  });

  test("deliver_now answers a slow call to Helm's own server early and reports what still holds a steer", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "helm-dn-"));
    const SLOW = { name: "app_slow", description: "Slow.", inputSchema: { type: "object" }, requestLimitBytes: 8192, timeoutMs: 120_000, children: false, mutating: true };
    const s = startWithFixture("wait-limit-helm", { launch: { hostTools: [SLOW], chatToolsDirectory: dir } });
    try {
      await s.host.ready();
      await prompt(s.host, "run the slow tool");
      const req = await s.host.waitForType("chat_request", 10_000, 0);
      const sid = await steerDuringTool(s);
      const early = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 60_000 });
      const held = (early.data as Json).blockers as Json[];
      assert.deepEqual(held.map((b) => [b.toolCallId, b.name, b.kind]), [["tu_h", "mcp__helm__app_slow", "helm"]], "a young Helm call is named, not moved");
      const r = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 0 });
      assert.deepEqual(r.data, { result: "unblocked", moved: ["tu_h"] });
      assert.equal(s.received().some(ctl("background_tasks")), false, "the CLI is not asked to move a call Helm answers itself");
      await s.host.waitFor((e) => e.type === "submission_delivered" && e.submissionId === sid, 5000, 0);
      const answer = s.received().find((x) => x.type === "control_response" && (((x.response as Json).response as Json | undefined)?.mcp_response as Json | undefined)?.id === 7);
      const moved = ((((answer?.response as Json).response as Json).mcp_response as Json).result as Json).structuredContent as Json;
      assert.equal(moved.state, "background");
      assert.equal(moved.callId, "tu_h");
      assert.match(String(moved.message), /Do not call it again.*app_background_result.*may still change things/);
      // The real request is still open; the host answers it later and the user hears of it.
      assert.equal(s.host.ofType("chat_cancel").length, 0, "moving the call does not cancel it");
      fs.writeFileSync(path.join(dir, String(req.id), "response.json"), JSON.stringify({ id: req.id, ok: true, result: { done: 1 } }));
      const note = await s.host.waitFor((e) => e.type === "notice" && /app_slow finished in the background/.test(String(e.text)), 5000, 0);
      assert.match(String(note.text), /app_background_result/);
      await s.host.waitForType("agent_settled", 5000, 0);
    } finally {
      await s.done();
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  test("deliver_now: nothing_waiting for a steer already read; waiting while an approval is open", async () => {
    const s = startWithFixture("approval");
    try {
      await s.host.ready();
      const first = uuid();
      await prompt(s.host, "list files", {}, first);
      await s.host.waitForType("extension_ui_request", 5000, 0);
      const read = await s.host.request({ type: "deliver_now", submissionId: first, reason: "wait_limit", minRunMs: 0 });
      assert.deepEqual(read.data, { result: "nothing_waiting" });
      const sid = uuid();
      await prompt(s.host, "steer", { streamingBehavior: "steer" }, sid);
      const r = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 0 });
      assert.deepEqual(r.data, { result: "waiting", blockers: [{ kind: "user", runningMs: 0 }] }, "the open card is what it waits on");
      s.host.send({ type: "extension_ui_response", id: (s.host.ofType("extension_ui_request")[0].id as string), value: "Deny" });
      await s.host.waitForType("agent_settled", 5000, 0);
    } finally {
      await s.done();
    }
  });
});

describe("wait limit holds off while the user is being asked", () => {
  test("wait-limit-approval: an eligible foreground task is not moved while an approval is open", async () => {
    const s = startWithFixture("wait-limit-approval");
    try {
      await s.host.ready();
      await prompt(s.host, "start the server and write a file");
      await s.host.waitFor((e) => e.type === "tool_execution_update" && e.stoppable === true, 5000, 0);
      const ask = await s.host.waitForType("extension_ui_request", 5000, 0);
      const sid = uuid();
      await prompt(s.host, "steer", { streamingBehavior: "steer" }, sid);
      const r = await s.host.request({ type: "deliver_now", submissionId: sid, reason: "wait_limit", minRunMs: 0 });
      assert.deepEqual(r.data, { result: "waiting", blockers: [{ kind: "user", runningMs: 0 }] });
      assert.equal(s.received().some(ctl("background_tasks")), false, "nothing moved while the approval is open");
      s.host.send({ type: "extension_ui_response", id: ask.id as string, value: "Deny" });
      await s.host.waitForType("agent_settled", 5000, 0);
    } finally {
      await s.done();
    }
  });
});

describe("shell commands", () => {
  test("a kill by name is refused; a sub-agent that ends its turn on a moved command is held, then finishes with the outcome", async () => {
    const s = startWithFixture("moved-command");
    try {
      await s.host.ready();
      const init = s.received().find(ctl("initialize"))!;
      assert.deepEqual((init.request as Json).hooks, {
        PreToolUse: [
          { matcher: "Bash|PowerShell", hookCallbackIds: ["helm-kill-by-name"] },
          ...(process.platform === "win32" ? [{ matcher: "Bash|PowerShell|Grep|Glob", hookCallbackIds: ["helm-network-share"] }] : []),
          { matcher: "Write|Edit|MultiEdit|NotebookEdit", hookCallbackIds: ["helm-redacted-write"] },
        ],
        PostToolUse: [
          { matcher: "Bash|PowerShell", hookCallbackIds: ["helm-moved-command"] },
          { matcher: "Read|Bash|PowerShell|Grep", hookCallbackIds: ["helm-redact-output"] },
        ],
        SubagentStop: [{ hookCallbackIds: ["helm-helper-stop"], timeout: 10_800 }],
      });
      await prompt(s.host, "run the tests with a helper");
      const settled = await s.host.waitForType("agent_settled", 8000, 0);
      assert.equal(settled.outcome, "complete");
      const [kill, ...rest] = hookAnswers(s);
      const noted = { hookSpecificOutput: { hookEventName: "PostToolUse", additionalContext: WAIT_NOTE } };
      assert.equal((kill.hookSpecificOutput as Json).permissionDecision, "deny");
      assert.match(String((kill.hookSpecificOutput as Json).permissionDecisionReason), /ends every node process by name/);
      assert.deepEqual(rest, [
        {}, // its command is let through
        noted,
        { decision: "block", reason: 'Background command "npm test" completed (exit code 0). Carry on with its result, then give your final response in full.' },
        {}, // nothing left to wait for: its next end goes through
        noted,
        noted,
        // Of two commands that ended while the helper was still writing, it is told of the one no step has carried.
        { decision: "block", reason: "Lint bg_4 completed (exit code 0). Carry on with its result, then give your final response in full." },
        {},
      ]);
      assert.deepEqual(s.host.ofType("background_tasks").map((e) => (e.tasks as unknown[]).length), [1, 0, 1, 0, 1, 0]);
    } finally {
      await s.done();
    }
  });
});

describe("withdraw, stop_tool, compact and abort", () => {
  test("withdraw takes back an unread steer; a read one answers withdrawn:false", async () => {
    const s = startWithFixture("withdraw");
    try {
      await s.host.ready();
      await prompt(s.host, "list files");
      await s.host.waitForType("tool_execution_start", 5000, 0);
      const keep = uuid();
      const drop = uuid();
      await prompt(s.host, "keep", { streamingBehavior: "steer" }, keep);
      await prompt(s.host, "drop", { streamingBehavior: "steer" }, drop);
      const w = await s.host.request({ type: "withdraw", submissionId: drop });
      assert.deepEqual(w.data, { withdrawn: true });
      await s.host.waitForType("agent_settled", 5000, 0);
      const delivered = s.host.ofType("submission_delivered").map((e) => e.submissionId);
      assert.ok(delivered.includes(keep));
      assert.equal(delivered.includes(drop), false);
      const late = await s.host.request({ type: "withdraw", submissionId: keep });
      assert.deepEqual(late.data, { withdrawn: false });
    } finally {
      await s.done();
    }
  });

  test("stop_tool stops a stoppable foreground Bash call; a stale line is refused", async () => {
    const s = startWithFixture("stop-tool");
    try {
      await s.host.ready();
      await prompt(s.host, "wait");
      const start = await s.host.waitForType("tool_execution_start", 5000, 0);
      assert.equal(start.stoppable, false);
      await s.host.waitFor((e) => e.type === "tool_execution_update" && e.stoppable === true, 5000, 0);
      const stale = await s.host.request({ type: "stop_tool", toolCallId: "tu_1", sentAtMs: Date.now() - 6000 });
      assert.equal(stale.success, false);
      const unknown = await s.host.request({ type: "stop_tool", toolCallId: "nope", sentAtMs: Date.now() });
      assert.deepEqual(unknown.data, { stopped: false });
      const r = await s.host.request({ type: "stop_tool", toolCallId: "tu_1", sentAtMs: Date.now() });
      assert.deepEqual(r.data, { stopped: true });
      const st = await waitReceived(s, ctl("stop_task"));
      assert.equal((st.request as Json).task_id, "bt_1");
      const end = await s.host.waitForType("tool_execution_end", 5000, 0);
      assert.equal(end.isError, true);
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "complete", "the turn carries on");
    } finally {
      await s.done();
    }
  });

  test("abort backgrounds the foreground shell, interrupts with cancel_queued and reports the dropped steers", async () => {
    const s = startWithFixture("abort-cancel");
    try {
      await s.host.ready();
      await prompt(s.host, "wait a minute");
      await s.host.waitFor((e) => e.type === "tool_execution_update" && e.stoppable === true, 5000, 0);
      const steer = uuid();
      await prompt(s.host, "never mind", { streamingBehavior: "steer" }, steer);
      const r = await s.host.request({ type: "abort" });
      assert.equal(r.success, true);
      assert.deepEqual((r.data as Json).cancelledSubmissionIds, [steer]);
      const received = s.received();
      const bgAt = received.findIndex(ctl("background_tasks"));
      const intAt = received.findIndex(ctl("interrupt"));
      assert.ok(bgAt !== -1 && bgAt < intAt, "the shell is moved before the interrupt");
      assert.equal((received[intAt].request as Json).cancel_queued, true);
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.outcome, "stopped");
      assert.equal(s.host.ofType("submission_delivered").some((e) => e.submissionId === steer), false);
      // The host sends a dropped steer again under the same id: it must reach Claude again (under a
      // fresh uuid), not be answered from the old, already settled submission.
      const again = await prompt(s.host, "never mind", {}, steer);
      assert.equal(again.success, true);
      const resent = (await s.host.waitFor((e) => e.type === "submission_delivered" && e.submissionId === steer, 5000, 0)) as Json;
      assert.equal(resent.submissionId, steer);
      const written = s.received().filter((r) => r.type === "user" && (r.message as Json | undefined)?.role === "user" && r.uuid !== steer);
      assert.ok(written.length >= 1, "the re-sent message was written to Claude again");
    } finally {
      await s.done();
    }
  });

  test("a compaction the CLI starts on its own is reported as a start and an end", async () => {
    const s = startWithFixture("auto-compact");
    try {
      await s.host.ready();
      await prompt(s.host, "keep going", {}, uuid());
      const end = await s.host.waitForType("compaction_end", 5000, 0);
      assert.deepEqual([end.trigger, end.ok], ["auto", true]);
      assert.equal(s.host.ofType("compaction_start").length, 1);
      const startAt = s.host.events.findIndex((e) => e.type === "compaction_start");
      assert.ok(startAt !== -1 && startAt < s.host.events.findIndex((e) => e.type === "compaction_end"), "the start comes first");
      await s.host.waitForType("agent_settled", 5000, 0);
    } finally {
      await s.done();
    }
  });

  test("compact while idle sends /compact and reports start and end; refused while a turn runs", async () => {
    const s = startWithFixture("compact");
    try {
      await s.host.ready();
      const r = await s.host.request({ type: "compact" });
      assert.equal(r.success, true, String(r.error));
      assert.ok(s.host.ofType("compaction_start").length === 1);
      const end = await s.host.waitForType("compaction_end", 5000, 0);
      assert.deepEqual([end.trigger, end.ok], ["manual", true]);
      const sent = await waitReceived(s, (x) => x.type === "user");
      assert.match(JSON.stringify(sent), /\/compact/);
    } finally {
      await s.done();
    }
    const busy = startWithFixture("stop-tool");
    try {
      await busy.host.ready();
      await prompt(busy.host, "wait");
      await busy.host.waitForType("tool_execution_start", 5000, 0);
      const refused = await busy.host.request({ type: "compact" });
      assert.equal(refused.success, false);
      assert.match(String(refused.error), /while a turn is running/);
    } finally {
      await busy.done();
    }
  });

  test("send now: priority now during a turn is followed by a plain interrupt and the turn ends superseded", async () => {
    const s = startWithFixture("abort");
    try {
      await s.host.ready();
      await prompt(s.host, "work");
      await s.host.waitForType("message_update", 5000, 0);
      await prompt(s.host, "do this instead", { priority: "now" });
      const int = await waitReceived(s, ctl("interrupt"));
      assert.equal((int.request as Json).cancel_queued, undefined);
      const settled = await s.host.waitForType("agent_settled", 5000, 0);
      assert.equal(settled.superseded, true);
    } finally {
      await s.done();
    }
  });
});

describe("native tools", () => {
  test("the cron, wakeup and worktree tools are disallowed", async () => {
    const s = startWithFixture("streaming");
    try {
      await s.host.ready();
      const argv = s.fakeStart()?.argv as string[];
      const i = argv.indexOf("--disallowedTools");
      assert.ok(i !== -1);
      // So are the three large built-ins no chat uses.
      assert.deepEqual(argv[i + 1].split(","), [...DISALLOWED_TOOLS, "Workflow", "ReportFindings", "ListAgents"]);
      for (const t of ["CronCreate", "ScheduleWakeup", "EnterWorktree", "ExitWorktree"]) assert.ok(DISALLOWED_TOOLS.includes(t as never), t);
    } finally {
      await s.done();
    }
  });
});

describe("resume", () => {
  test("a launch with resumeSessionId passes --resume to claude", async () => {
    const s = startWithFixture("resume", { claude: { resumeSessionId: "fake-session" } });
    try {
      await s.host.ready();
      await prompt(s.host, "continue");
      await s.host.waitForType("agent_settled", 5000, 0);
      const text = JSON.stringify(s.host.ofType("message_end").map((e) => (e.message as Json).content));
      assert.match(text, /Continuing the resumed session/);
    } finally {
      await s.done();
    }
  });

  test("echo-loop: several turns in one worker", async () => {
    const s = startWithFixture("echo-loop");
    try {
      await s.host.ready();
      for (let i = 1; i <= 3; i++) {
        await prompt(s.host, `turn ${i}`);
        await s.host.waitFor(() => s.host.ofType("agent_settled").length === i, 5000, 0);
      }
      assert.match(JSON.stringify(s.host.ofType("message_end").map((e) => (e.message as Json).content)), /You said: turn 3/);
    } finally {
      await s.done();
    }
  });
});
