// Driver-level coverage for abort not reporting a steer the CLI already read as dropped.

import assert from "node:assert/strict";
import { describe, test } from "node:test";
import type { Json } from "../../fakes/host/fake-host.ts";
import { prompt, startWithFixture, uuid } from "./helpers.ts";

describe("abort reports only steers the CLI really dropped", () => {
  test("a steer already read is not in cancelledSubmissionIds even if the CLI lists it", async () => {
    const s = startWithFixture("leaf-abort-delivered");
    try {
      await s.host.ready();
      await prompt(s.host, "work");
      await s.host.waitForType("tool_execution_start", 5000, 0);
      const steer = uuid();
      await prompt(s.host, "also this", { streamingBehavior: "steer" }, steer);
      await s.host.waitFor((e) => e.type === "submission_delivered" && e.submissionId === steer, 5000, 0);
      const r = await s.host.request({ type: "abort" });
      assert.equal(r.success, true, String(r.error));
      assert.deepEqual((r.data as Json).cancelledSubmissionIds, []);
      await s.host.waitForType("agent_settled", 5000, 0);
    } finally {
      await s.done();
    }
  });
});
