// The finance tracker's server: it reads, it never writes, and the token goes nowhere else.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import http from "node:http";
import type { AddressInfo } from "node:net";
import path from "node:path";
import readline from "node:readline";
import { test } from "node:test";
import { answer, TOOLS } from "../src/mcp/servers/money.ts";

const TOKEN = "t0ken-of-the-test";

test("money questions are read-only calls to the tracker, with the token kept out of every answer", async () => {
  const seen: string[] = [];
  const srv = http.createServer((q, s) => {
    seen.push(`${q.method} ${q.url}`);
    if (q.headers.authorization !== `Bearer ${TOKEN}`) return void s.writeHead(401).end("no");
    if (q.url!.startsWith("/f/api/profiles")) return void s.writeHead(200, { "content-type": "text/html" }).end("<html>");
    s.writeHead(200, { "content-type": "application/json" }).end(q.url!.includes("search=long") ? `"${"x".repeat(80_000)}"` : '{"net_worth":"12.50"}');
  });
  await new Promise<void>((r) => srv.listen(0, "127.0.0.1", r));
  const url = `http://127.0.0.1:${(srv.address() as AddressInfo).port}/f/`;
  try {
    const call = async (name: string, args: object = {}, cfg = { url, token: TOKEN } as { url: string | undefined; token: string }) => {
      const r = (await answer({ id: 1, method: "tools/call", params: { name, arguments: args } }, cfg)) as { result: { content: { text: string }[]; isError?: boolean } };
      const text = r.result.content[0]!.text;
      assert.ok(!text.includes(TOKEN));
      return { text, bad: r.result.isError === true };
    };
    assert.deepEqual(await call("money_net_worth", { as_of: "2030-01-31" }), { text: '{"net_worth":"12.50"}', bad: false });
    await call("money_cash_flow", { start: "2030-01-01", end: "2030-03-31" });
    await call("money_budget", { month: "2030-01" });
    assert.match((await call("money_transactions", { search: "long", limit: 5_000 })).text, /Cut here/);
    const before = seen.length;
    for (const [name, args, cfg, why] of [
      ["money_cash_flow", {}, undefined, /start is required/],
      ["money_budget", { month: "../accounts" }, undefined, /YYYY-MM/],
      ["money_accounts", { delete: true }, undefined, /takes no delete/],
      ["money_accounts", {}, { url: undefined, token: TOKEN }, /No address/],
    ] as const) {
      const r = await call(name, args, cfg);
      assert.ok(r.bad && why.test(r.text), r.text);
    }
    assert.equal(seen.length, before, "a refused call sends nothing");
    assert.match((await call("money_people")).text, /web page/);
    assert.match((await call("money_accounts", {}, { url, token: "old" })).text, /refused the access token/);
    assert.deepEqual(seen.slice(0, 4), [
      "GET /f/api/holdings/summary?as_of=2030-01-31",
      "GET /f/api/holdings/cash-flow?start=2030-01-01&end=2030-03-31&granularity=monthly",
      "GET /f/api/budget/2030-01",
      "GET /f/api/transactions?search=long&limit=200",
    ]);
    assert.ok(seen.every((s) => s.startsWith("GET ")));

    // As Helm starts it: one line in, one line out.
    const child = spawn(process.execPath, [path.resolve(import.meta.dirname, "../src/mcp/servers/money.ts")], { env: { ...process.env, MONEY_URL: url, MONEY_TOKEN: TOKEN }, stdio: ["pipe", "pipe", "ignore"] });
    try {
      const line = new Promise<string>((r) => readline.createInterface({ input: child.stdout }).once("line", r));
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 7, method: "tools/list" })}\n`);
      const r = JSON.parse(await line) as { id: number; result: { tools: { name: string }[] } };
      assert.equal(r.id, 7);
      assert.equal(r.result.tools.length, TOOLS.length);
    } finally {
      child.kill();
    }
  } finally {
    srv.close();
  }
});
