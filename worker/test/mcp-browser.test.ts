// The built-in browser: what the worker does when the broker's answer says a person is needed.
// A needs_owner refusal or a sign-in request reaches the host (flag + Telegram ask), and the
// broker lease is renewed while that hold is open — until the person's "done" (or a release)
// finishes it.

import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { generatedName } from "../src/mcp/naming.ts";
import { OWNER_STEP_LINE, SIGN_IN_LINE, SignInWatch, approvalAskId, sentenceOf, siteToAsk } from "../src/mcp/browser.ts";
import { createMcpBridge } from "../src/mcp/index.ts";
import type { Json, ResolvedServer } from "../src/mcp/types.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const BROKER_FAKE = path.resolve(here, "../../fakes/broker-mcp/server.ts");

function broker(cfg: Json, extra: Partial<ResolvedServer> = {}): ResolvedServer {
  return {
    id: "browser",
    name: "My browser",
    preset: "browser_broker",
    transport: "stdio",
    command: process.execPath,
    args: [BROKER_FAKE, "--stdio", JSON.stringify(cfg)],
    allowPrivateHttp: false,
    ...extra,
  };
}

interface Ask {
  operation: string;
  args: Json;
}

function harness(cfg: Json, opts: { renewMs?: number; capMs?: number; watchMs?: number; idleMs?: number } = {}, preset: "keep" | "drop" = "keep") {
  const dir = fs.mkdtempSync(path.join(process.env.TEMP ?? "/tmp", "broker-hold-"));
  const statuses = path.join(dir, "statuses.txt");
  fs.writeFileSync(statuses, "");
  const asks: Ask[] = [];
  const bridge = createMcpBridge(() => {}, {
    cwd: dir,
    browser: { renewMs: opts.renewMs ?? 20, capMs: opts.capMs ?? 30_000, watchMs: opts.watchMs ?? 20, idleMs: opts.idleMs ?? 60_000 },
    hostRequest: async (operation, args) => {
      asks.push({ operation, args });
      return { ok: true };
    },
  });
  const server = broker({ ...cfg, statuses });
  if (preset === "drop") delete server.preset;
  bridge.configure({ revision: "r1", servers: [server] });
  const count = () => fs.readFileSync(statuses, "utf8").split("\n").filter((l) => l !== "").length;
  return { bridge, asks, dir, statuses, count };
}

test("a needs_owner refusal raises the flag and the Telegram ask, and renews until done", async () => {
  const h = harness({});
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://shop.example/groceries/" });
  const act = await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "click", target: "Basket" });
  assert.ok(act.isError, "the refusal is still an error for the agent");
  assert.deepEqual(
    h.asks.map((a) => a.operation).sort(),
    ["app_flag_attention", "app_telegram_ask"],
  );
  const flag = h.asks.find((a) => a.operation === "app_flag_attention")!.args;
  assert.match(String(flag.reason), /shop\.example/, "the site host names the ask");
  assert.match(String(flag.reason), /yours to do in your own browser/, "a plain line for the person, not the agent's refusal prose");
  assert.ok(!String(flag.reason).includes("needs_owner"), "the broker's data shape never rides along");
  assert.equal(flag.priority, "high");
  const tg = h.asks.find((a) => a.operation === "app_telegram_ask")!.args;
  assert.deepEqual(tg.options, ["Done", "Not yet"]);
  assert.ok(!String(tg.question).includes("{"), "the card text is plain, not JSON");

  // A repeat refusal while the hold is open is not a second ask.
  await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "click", target: "Basket" });
  assert.equal(h.asks.length, 2, "one flag and one Telegram ask per open hold");

  // While the hold is open the lease is renewed (browser_status is the renew verb).
  await new Promise((r) => setTimeout(r, 60));
  await h.bridge.call(generatedName("browser", "browser_status"), { lease_key: "L1" });
  assert.ok(h.count() >= 3, `expected renewals plus the agent's call, saw ${h.count()}`);

  // The person answered done: the hold ends, renewing stops.
  await h.bridge.call(generatedName("browser", "browser_sign_in"), { lease_key: "L1", action: "done" });
  const before = h.count();
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(h.count(), before, "no renewal after the done");
  h.bridge.close();
});

test("a sign-in request carries the broker's sentence, and only the browser preset reports", async () => {
  const h = harness({ act: "ok" });
  await h.bridge.tools({ server: "browser" });
  const r = await h.bridge.call(generatedName("browser", "browser_sign_in"), { lease_key: "L9", action: "request", what: "the shop" });
  assert.ok(!r.isError);
  assert.deepEqual(h.asks.map((a) => a.operation).sort(), ["app_flag_attention", "app_telegram_ask"]);
  const flag = h.asks.find((a) => a.operation === "app_flag_attention")!.args;
  assert.match(String(flag.reason), /the shop wants you to sign in/, "the relayed sentence, not the JSON shape");
  assert.ok(!String(flag.reason).includes("wait_seconds"));
  h.bridge.close();

  // The same tool names on a server that is not the browser preset: nothing is raised — a
  // configured server that merely names its tools like the broker cannot drive the phone path.
  const p = harness({}, {}, "drop");
  await p.bridge.tools({ server: "browser" });
  await p.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1" });
  await p.bridge.call(generatedName("browser", "browser_sign_in"), { lease_key: "L1", action: "request", what: "x" });
  assert.deepEqual(p.asks, []);
  p.bridge.close();
});

test("the card line is always a plain sentence for the person — raw data never", () => {
  // (the broker's answer text, the worker's fallback for that situation, the expected line)
  const rows: [string, string, string][] = [
    ['{"relay":"the shop wants you to sign in; do it in your browser, then say done"}', SIGN_IN_LINE, "the shop wants you to sign in; do it in your browser, then say done"],
    ['{"outcome":"accepted","value":{"wait_seconds":600,"relay":"the router page needs a sign-in"}}', SIGN_IN_LINE, "the router page needs a sign-in"],
    // An answer that only carries its own shape is never quoted at the person: their line.
    ['{"attached":{"needs_owner":true},"hint":"call browser_sign_in","wait_seconds":600}', OWNER_STEP_LINE, OWNER_STEP_LINE],
    ['[{"needs_owner":true}]', SIGN_IN_LINE, SIGN_IN_LINE],
    // Compact JSON wears no space after the colon: still data, wherever it sits.
    ['{"outcome":"accepted","message":"{\\"outcome\\":\\"accepted\\"}"}', SIGN_IN_LINE, SIGN_IN_LINE],
    ['see {"outcome":"accepted"} in the log', "fallback line", "fallback line"],
    // Prose relays, minus a refusal's mechanism tag.
    ["refused (attached.needs_owner): this step is the owner's to do in their own browser", "fallback line", "this step is the owner's to do in their own browser"],
  ];
  for (const [answer, fallback, want] of rows) {
    const out = sentenceOf(answer, fallback);
    assert.equal(out, want, answer.slice(0, 40));
    assert.ok(!out.includes("{") && !out.includes("}"), `no data shape reaches the card: ${out}`);
  }
  // A phone-sized cap either way.
  assert.equal(sentenceOf("x".repeat(500), SIGN_IN_LINE).length, 240);
});

test("a saved login: Helm alone holds the ticket, and a new site restarts nothing", async () => {
  const out = fs.mkdtempSync(path.join(process.env.TEMP ?? "/tmp", "broker-sign-ins-"));
  const signIns = path.join(out, "calls.txt");
  const dir = fs.mkdtempSync(path.join(process.env.TEMP ?? "/tmp", "broker-login-"));
  const statuses = path.join(dir, "statuses.txt");
  const ticket = "v1.bm9uY2U.dGhlLXNlYWxlZC1zaWduLWlu";
  const laptop = { uid: "d2", name: "the laptop" };
  const asks: Ask[] = [];
  const lines: string[] = [];
  const bridge = createMcpBridge((line) => lines.push(JSON.stringify(line)), {
    cwd: dir,
    browser: { ticketWaitMs: 50 },
    hostRequest: async (operation, args) => {
      asks.push({ operation, args });
      if (operation === "app_browser_far")
        return { ok: true, result: { pc: laptop, result: { content: [{ type: "text", text: JSON.stringify({ outcome: "accepted", value: { key: "FAR" } }) }] } } };
      if (operation !== "app_login_ticket") return { ok: true };
      if (args.login === "off") return { ok: false, error: "[Helm] The saved login for off is turned off." };
      if (args.login !== "silent") bridge.deliverLoginTicket({ ticketId: "t1", serverId: "browser", leaseKey: String(args.leaseKey), ticket });
      return { ok: true, result: { delivered: true, ticketId: "t1" } };
    },
  });
  const withSites = (sites: string) => ({ revision: sites, servers: [broker({ signIns, statuses }, { env: { BROKER_ATTACHED_ACT_SITES: sites } })] });
  bridge.configure(withSites("a.example"));
  await bridge.tools({ server: "browser" });
  const signIn = (login: string, extra: Json = {}) =>
    bridge.call(generatedName("browser", "browser_sign_in"), { lease_key: "L1", action: "saved_login", login, ...extra });

  const r = await signIn("shop.example", { login_ticket: "made-up", loginTicket: "made-up", pc: "here" });
  assert.ok(!r.isError);
  const sent = JSON.parse(fs.readFileSync(signIns, "utf8"));
  assert.equal(sent.login_ticket, ticket, "Helm's ticket, not the agent's");
  assert.ok(!("loginTicket" in sent) && !("pc" in sent));
  assert.deepEqual(asks, [
    { operation: "app_login_ticket", args: { serverId: "browser", leaseKey: "L1", login: "shop.example" } },
    { operation: "app_login_result", args: { ticketId: "t1", outcome: "signed_in" } },
  ]);
  assert.match(JSON.stringify(r.content), /signed_in/);

  // What Helm is told for each way the call can end; null: there was no sign-in to report.
  const answers: string[] = [JSON.stringify(r)];
  const rows: [string, string | null, RegExp][] = [
    ["check", "human_check", /human_check/],
    ["gate", "refused", /two password fields/],
    ["ticket", "refused", /not accepted/],
    ["lost", "unclear", /page closed/],
    ["broken", "unclear", /helper failed/],
    ["silent", "refused", /did not reach this chat/],
    ["off", null, /^\[\{"type":"text","text":"\[Helm\] The saved login for off is turned off/],
  ];
  for (const [login, outcome, says] of rows) {
    asks.length = 0;
    const got = await signIn(login).then(
      (v) => JSON.stringify(v.content),
      (err: Error) => err.message,
    );
    answers.push(got);
    assert.match(got, says, login);
    assert.deepEqual(asks.filter((a) => a.operation === "app_login_result").map((a) => a.args.outcome), outcome ? [outcome] : [], login);
  }
  const written = fs.readdirSync(dir, { recursive: true, encoding: "utf8" }).map((f) => path.join(dir, f));
  const seen = [...answers, ...lines, ...written.filter((f) => fs.statSync(f).isFile()).map((f) => fs.readFileSync(f, "utf8"))];
  assert.ok(!seen.some((text) => text.includes(ticket)), "the ticket is nowhere the chat can read");

  // Another PC, named or where the tab already is: Helm is not asked for a ticket.
  await bridge.call(generatedName("browser", "browser_claim"), { purpose: "look" });
  asks.length = 0;
  for (const extra of [{ pc: "another" }, { lease_key: "FAR" }]) {
    const away = await signIn("shop.example", extra);
    assert.ok(away.isError);
    assert.match(JSON.stringify(away.content), /pc \\"here\\"/);
  }
  assert.deepEqual(asks, []);

  // The same process answers after a site is added; taking one away starts a new one.
  const status = async () => JSON.stringify((await bridge.call(generatedName("browser", "browser_status"), { lease_key: "L1" })).content);
  assert.match(await status(), /statuses 1:/);
  bridge.configure(withSites("a.example,b.example"));
  assert.match(await status(), /statuses 2:/);
  bridge.configure(withSites("b.example"));
  await bridge.tools({ server: "browser" });
  assert.match(await status(), /statuses 1:/);

  // A site added and then removed is gone when the browser next starts.
  bridge.configure(withSites("b.example,c.example"));
  bridge.configure(withSites("b.example"));
  assert.match(await status(), /statuses 2:/, "the tools loaded before still work");
  await assert.rejects(bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "exit" }));
  const restarted = await status();
  assert.match(restarted, /statuses 1:/);
  assert.match(restarted, /sites=b\.example"/);

  // A browser tool that takes no ticket is asked nothing and still restarts for a new site.
  const older = { signIns, statuses, noTicket: true };
  const old = (sites: string) => ({ revision: `old-${sites}`, servers: [broker(older, { env: { BROKER_ATTACHED_ACT_SITES: sites } })] });
  bridge.configure(old("a.example"));
  await bridge.tools({ server: "browser" });
  asks.length = 0;
  const refused = await signIn("shop.example");
  assert.ok(refused.isError);
  assert.match(JSON.stringify(refused.content), /too old for saved logins/);
  assert.deepEqual(asks, []);
  assert.match(await status(), /statuses 1:/);
  bridge.configure(old("a.example,b.example"));
  await bridge.tools({ server: "browser" });
  assert.match(await status(), /statuses 1:/);
  bridge.close();
});

test("a release ends a hold, and a hold that outlasts the cap renews no more", async () => {
  const h = harness({}, { capMs: 30 });
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L2" });
  assert.equal(h.asks.length, 2, "one flag and one ask per hold");
  await new Promise((r) => setTimeout(r, 80));
  const atCap = h.count();
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(h.count(), atCap, "the cap stopped the renewals");

  // A second refusal starts a fresh hold; a release ends it without a Telegram round trip.
  await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L2" });
  await h.bridge.call(generatedName("browser", "browser_release"), { lease_key: "L2" });
  const before = h.count();
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(h.count(), before, "released: no more renewals");
  h.bridge.close();
});

// ── Approve cards over the fake broker's acting gate ────────────────────────────────────────
//
// The fake broker's `page` mode answers browser_act the way an attached browser decides it —
// the site list, the password fields, the consequence words, and the owner grant. These rows
// drive the bridge against it: which refusals ask for an Approve card, which stay refused, and
// that the broker (not the worker) is what rejects a grant that is replayed, forged, or signed
// for another lease or verb. The grant minted below copies the broker's own seven-field payload.

const GRANT_SECRET = "gate-secret";
const BSL = String.fromCharCode(92);
const NL = String.fromCharCode(10);
const gEsc = (s: string) => s.split(BSL).join(BSL + BSL).split("|").join(BSL + "|");
const gDigest = (v: string | undefined) => (!v ? "" : createHash("sha256").update(v, "utf8").digest("hex"));
/** The broker's grant form: seven escaped fields, `<issued>.<base64url tag>`. */
function grantFor(t: { leaseKey: string; ref: string; name: string; host: string; verb: string; value?: string }, issued = Math.floor(Date.now() / 1000)): string {
  const payload = [gEsc(t.leaseKey), gEsc(t.ref), gEsc(t.name), gEsc(t.host), String(issued), gEsc(t.verb), gEsc(gDigest(t.value))].join("|");
  return `${issued}.${createHmac("sha256", GRANT_SECRET).update(payload).digest().toString("base64url")}`;
}

function gateHarness(page: Json, extra: Json = {}) {
  const dir = fs.mkdtempSync(path.join(process.env.TEMP ?? "/tmp", "broker-gate-"));
  const acts = path.join(dir, "acts.txt");
  const statuses = path.join(dir, "statuses.txt");
  fs.writeFileSync(acts, "");
  fs.writeFileSync(statuses, "");
  const asks: Ask[] = [];
  let cards = 0;
  const bridge = createMcpBridge(() => {}, {
    cwd: dir,
    browser: { renewMs: 20, capMs: 30_000 },
    hostRequest: async (operation, args) => {
      asks.push({ operation, args });
      // The host's own refusal of a card it cannot show (code too long for one card, say).
      if (operation === "app_browser_step" && String(args.value ?? "").includes("refuse-card")) return { ok: false, error: "The code is too long to show whole on one card: ask for a shorter expression." };
      if (operation === "app_browser_step") return { ok: true, result: { requestId: `r${++cards}`, state: "pending", summary: "a step on your browser" } };
      return { ok: true };
    },
  });
  bridge.configure({ revision: "r1", servers: [broker({ page, acts, statuses, ...extra }, { env: { BROKER_OWNER_GRANT_SECRET: GRANT_SECRET } })] });
  const statusCalls = () => fs.readFileSync(statuses, "utf8").split(NL).filter((l) => l !== "").length;
  const rows = () => fs.readFileSync(acts, "utf8").split(NL).filter((l) => l !== "").map((l) => JSON.parse(l) as Json);
  return { bridge, asks, dir, rows, statusCalls };
}

async function until(fn: () => boolean, ms = 3_000): Promise<boolean> {
  const t0 = Date.now();
  while (!fn() && Date.now() - t0 < ms) await new Promise((r) => setTimeout(r, 20));
  return fn();
}

const SHOP_PAGE: Json = {
  host: "shop.example",
  actSites: ["shop.example"],
  controls: { e12: { role: "button", name: "Remove from basket" }, e13: { role: "textbox", name: "Quantity" } },
};

test("the acting gate decides: a card, a refusal, or a pass — a refused step never acts", async () => {
  const rows: { case: string; page: Json; act: Json; want: string; host?: string }[] = [
    { case: "a consequential click on a listed site", page: SHOP_PAGE, act: { action: "click", target: "e12" }, want: "card" },
    { case: "ticking a consequential box", page: { ...SHOP_PAGE, controls: { e12: { role: "checkbox", name: "Remove the warranty" } } }, act: { action: "check", target: "e12" }, want: "card" },
    { case: "a site off the act list", page: { ...SHOP_PAGE, actSites: ["other.example"] }, act: { action: "click", target: "e12" }, want: "refused" },
    { case: "typing into a password field", page: { ...SHOP_PAGE, controls: { pw: { role: "textbox", name: "Password", inputType: "password" } } }, act: { action: "type", target: "pw", value: "x" }, want: "refused" },
    { case: "a submit over a page holding a password stays with the person", page: { ...SHOP_PAGE, secretField: true, controls: { sub: { role: "button", name: "Continue", inputType: "submit" }, pw: { role: "textbox", name: "Password" } } }, act: { action: "click", target: "sub" }, want: "secret" },
    { case: "a checkout is always the person's own", page: { ...SHOP_PAGE, controls: { e12: { role: "button", name: "Checkout" } } }, act: { action: "click", target: "e12" }, want: "never" },
    { case: "a plain button on a checkout page is still the person's own", page: { ...SHOP_PAGE, path: "/checkout", controls: { e12: { role: "button", name: "Submit" } } }, act: { action: "click", target: "e12" }, want: "never" },
    { case: "an icon button whose text says place order", page: { ...SHOP_PAGE, controls: { e12: { role: "button", name: "Confirm", text: "Place order" } } }, act: { action: "click", target: "e12" }, want: "never" },
    // A grant an agent sends never reaches the broker: the worker takes it out before the call.
    { case: "an owner_grant from the agent is dropped", page: SHOP_PAGE, act: { action: "click", target: "e12", owner_grant: grantFor({ leaseKey: "L1", ref: "e12", name: "Remove from basket", host: "shop.example", verb: "click" }) }, want: "stripped" },
    { case: "the other spelling is dropped too", page: SHOP_PAGE, act: { action: "click", target: "e12", ownerGrant: grantFor({ leaseKey: "L1", ref: "e12", name: "Remove from basket", host: "shop.example", verb: "click" }) }, want: "stripped" },
    // The card names the page the broker says the tab is on, not the last navigate it saw.
    { case: "the card names the site the page moved to", page: { ...SHOP_PAGE, hostNow: "moved.example" }, act: { action: "click", target: "e12" }, want: "card", host: "moved.example" },
  ];
  for (const row of rows) {
    const h = gateHarness(row.page);
    await h.bridge.tools({ server: "browser" });
    await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
    const r = await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", ...row.act });
    const acted = () => h.rows().filter((x) => x.outcome === "acted").length;
    const card = h.asks.find((a) => a.operation === "app_browser_step");
    switch (row.want) {
      case "card": {
        assert.ok(card, `${row.case}: the refusal asked for an Approve card`);
        assert.equal(card!.args.verb, row.act.action, row.case);
        assert.equal(card!.args.ref, row.act.target, row.case);
        assert.equal(card!.args.host, row.host ?? "shop.example", row.case);
        assert.equal(acted(), 0, `${row.case}: nothing acts before an Approve`);
        // While a card waits, the agent's repeat never reaches the broker again.
        const before = h.rows().length;
        const again = await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", ...row.act });
        assert.ok(again.isError && h.rows().length === before, `${row.case}: a waiting card blocks the retry`);
        break;
      }
      case "refused": {
        assert.ok(r.isError, `${row.case}: the broker's refusal reaches the agent`);
        assert.equal(card, undefined, `${row.case}: no card for a step the broker refused outright`);
        assert.equal(acted(), 0, `${row.case}: nothing acts`);
        break;
      }
      case "secret": {
        assert.equal(card, undefined, `${row.case}: no card for a sign-in or secret step`);
        assert.ok(h.asks.some((a) => a.operation === "app_flag_attention"), `${row.case}: it goes back to the person at their browser`);
        assert.equal(acted(), 0, `${row.case}: nothing acts`);
        break;
      }
      case "never": {
        assert.ok(JSON.stringify(r.content).includes("always does themselves"), `${row.case}: refused for good`);
        assert.equal(card, undefined, `${row.case}: no card is ever asked for it`);
        assert.equal(acted(), 0, `${row.case}: nothing acts`);
        const before = h.rows().length;
        await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", ...row.act });
        assert.equal(h.rows().length, before, `${row.case}: the retry never reaches the broker again`);
        break;
      }
      case "stripped": {
        const seen = h.rows();
        assert.ok(seen.length >= 1, `${row.case}: the step itself still reaches the broker`);
        assert.ok(seen.every((x) => x.grant === false), `${row.case}: no grant the agent sent reaches the broker`);
        assert.equal(acted(), 0, `${row.case}: an agent's grant acts nothing`);
        break;
      }
    }
    h.bridge.close();
  }
});

test("refused-for-good is keyed to the page: a navigation or a release lets the ref be judged again", async () => {
  const h = gateHarness({ ...SHOP_PAGE, controls: { e12: { role: "button", name: "Remove from basket" }, e14: { role: "button", name: "Checkout" } } });
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
  const onE14 = () => h.rows().filter((x) => x.ref === "e14").length;
  const never = await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "click", target: "e14" });
  assert.ok(JSON.stringify(never.content).includes("always does themselves"), "the checkout is refused for good");
  const at = onE14();
  await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "click", target: "e14" });
  assert.equal(onE14(), at, "the retry stays blocked while the page holds");
  // References are renumbered by a navigation: whatever takes the ref must be judged afresh.
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
  await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "click", target: "e14" });
  assert.ok(onE14() > at, "after the navigation the broker sees the step again");
  h.bridge.close();
});

test("a call written with the broker's other spellings gets no card", async () => {
  const h = gateHarness(SHOP_PAGE);
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
  // The broker prefers `ref` over `target`: a card describing `target` could mislead the person.
  const r = await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "click", target: "e12", ref: "e13" });
  assert.equal(h.asks.find((a) => a.operation === "app_browser_step"), undefined, "no card for such a call");
  assert.ok(r.isError, "the broker's own refusal still reaches the agent");
  assert.equal(h.rows().filter((x) => x.outcome === "acted").length, 0, "nothing acts");
  h.bridge.close();
});

test("the broker accepts a grant once, for its own lease and verb only", async () => {
  const h = gateHarness(SHOP_PAGE);
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
  const act = { lease_key: "L1", action: "click", target: "e12" };
  assert.ok((await h.bridge.call(generatedName("browser", "browser_act"), act)).isError);
  const results = () => h.asks.filter((a) => a.operation === "app_browser_step_result");
  const actedCount = () => h.rows().filter((x) => x.outcome === "acted").length;

  // Approved: the retry carries the grant and the broker acts once.
  const good = grantFor({ leaseKey: "L1", ref: "e12", name: "Remove from basket", host: "shop.example", verb: "click" });
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r1", serverId: "browser", leaseKey: "L1", ref: "e12", grant: good }));
  assert.ok(await until(() => results().length === 1), "the retried step answered back");
  assert.equal(results()[0]!.args.ok, true);
  assert.ok(actedCount() === 1, "the approved step acted exactly once");
  assert.ok(!JSON.stringify(results()[0]!.args).includes(good.split(".")[1]!), "the grant is not in the answer");

  // The same grant answered to a second card: spent, and refused as replayed.
  await h.bridge.call(generatedName("browser", "browser_act"), act);
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r2", serverId: "browser", leaseKey: "L1", ref: "e12", grant: good }));
  assert.ok(await until(() => results().length === 2));
  assert.equal(results()[1]!.args.ok, false);
  assert.match(String(results()[1]!.args.text), /grant_invalid/, "the broker itself refused it");
  assert.match(String(results()[1]!.args.text), /replayed/);
  assert.equal(actedCount(), 1, "a replayed grant acts nothing");

  // A grant signed for another lease is forged for this one.
  await h.bridge.call(generatedName("browser", "browser_act"), act);
  const otherLease = grantFor({ leaseKey: "L9", ref: "e12", name: "Remove from basket", host: "shop.example", verb: "click" });
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r3", serverId: "browser", leaseKey: "L1", ref: "e12", grant: otherLease }));
  assert.ok(await until(() => results().length === 3));
  assert.equal(results()[2]!.args.ok, false);
  assert.match(String(results()[2]!.args.text), /forged/);

  // A grant signed for another verb and value is forged too.
  await h.bridge.call(generatedName("browser", "browser_act"), act);
  const otherVerb = grantFor({ leaseKey: "L1", ref: "e12", name: "Remove from basket", host: "shop.example", verb: "type", value: "2" });
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r4", serverId: "browser", leaseKey: "L1", ref: "e12", grant: otherVerb }));
  assert.ok(await until(() => results().length === 4));
  assert.equal(results()[3]!.args.ok, false);
  assert.match(String(results()[3]!.args.text), /forged/);
  assert.equal(actedCount(), 1, "nothing else acted on this lease");
  h.bridge.close();
});

// ── The broker's ask about a consequential step ────────────────────────────────────────────────
//
// With `approval` set the fake answers a consequential click, tick or key press as the broker's
// own ask: `attached.needs_approval` carrying "approval:<id>", the question for the person word
// for word, and the two ways to answer. The worker files it as an Approve card like any other
// step, and the person's yes goes back as the ask's own id — no grant is minted over it.

const ASK_PAGE: Json = {
  host: "shop.example",
  actSites: ["shop.example"],
  controls: {
    e12: { role: "button", name: "Remove from basket" },
    e20: { role: "button", name: "Send message" },
    e30: { role: "textbox", name: "Enter a prompt" },
  },
};

test("the broker's ask becomes an Approve card, and the person's yes performs the step", async () => {
  const h = gateHarness(ASK_PAGE, { approval: { id: "ab12cd34" } });
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://shop.example/" });
  const act = { lease_key: "L1", action: "click", target: "e12" };
  const r = await h.bridge.call(generatedName("browser", "browser_act"), act);
  assert.ok(r.isError);
  assert.ok(JSON.stringify(r.content).includes("End your turn"), "the agent ends its turn while the card waits");
  const card = h.asks.find((a) => a.operation === "app_browser_step");
  assert.ok(card, "the ask is filed as an Approve card");
  assert.equal(card!.args.approvalId, "ab12cd34");
  assert.equal(card!.args.verb, "click");
  assert.equal(card!.args.ref, "e12");
  assert.equal(card!.args.name, "Remove from basket");
  assert.equal(card!.args.money, false);
  assert.equal(card!.args.oneClick, false);
  assert.equal(h.rows().filter((x) => x.outcome === "acted").length, 0, "nothing acts before the person answers");
  // While the card waits, the agent's repeat never reaches the broker again.
  const before = h.rows().length;
  const again = await h.bridge.call(generatedName("browser", "browser_act"), act);
  assert.ok(again.isError && h.rows().length === before, "a waiting card blocks the retry");

  // The person's yes comes back as the ask's own id: the broker performs the step.
  const results = () => h.asks.filter((a) => a.operation === "app_browser_step_result");
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r1", serverId: "browser", leaseKey: "L1", ref: "e12", grant: "approval:ab12cd34" }));
  assert.ok(await until(() => results().length === 1), "the retried step answered back");
  assert.equal(results()[0]!.args.ok, true);
  assert.equal(h.rows().filter((x) => x.outcome === "acted").length, 1, "the approved step acted exactly once");
  h.bridge.close();
});

test("the broker's money markers ride to the card, and only its own id answers", async () => {
  const h = gateHarness(
    { ...ASK_PAGE, controls: { e12: { role: "button", name: "Send message" } } },
    { approval: { id: "cd45ef56", money: true, oneClick: true } },
  );
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://shop.example/" });
  const act = { lease_key: "L1", action: "click", target: "e12" };
  assert.ok((await h.bridge.call(generatedName("browser", "browser_act"), act)).isError);
  const card = h.asks.find((a) => a.operation === "app_browser_step");
  assert.ok(card);
  assert.equal(card!.args.approvalId, "cd45ef56");
  assert.equal(card!.args.money, true, "the card says the step may move money");
  assert.equal(card!.args.oneClick, true, "and that the approval is for this one click");

  const results = () => h.asks.filter((a) => a.operation === "app_browser_step_result");
  // A wrong id is not an answer: the broker refuses it, and nothing acts.
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r1", serverId: "browser", leaseKey: "L1", ref: "e12", grant: "approval:00000000" }));
  assert.ok(await until(() => results().length === 1));
  assert.equal(results()[0]!.args.ok, false);
  assert.match(String(results()[0]!.args.text), /No approval with that id/);
  // The person's no is recorded at the broker: the step was not done.
  assert.ok((await h.bridge.call(generatedName("browser", "browser_act"), act)).isError);
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r2", serverId: "browser", leaseKey: "L1", ref: "e12", grant: "decline:cd45ef56" }));
  assert.ok(await until(() => results().length === 2));
  assert.equal(results()[1]!.args.ok, false);
  assert.match(String(results()[1]!.args.text), /declined by the owner/);
  assert.equal(h.rows().filter((x) => x.outcome === "acted").length, 0, "neither answer acted");
  h.bridge.close();
});

test("a key press over a named control gets a card; over no control the step stays the person's", async () => {
  const page: Json = { ...ASK_PAGE, focused: "e30" };
  const h = gateHarness(page, { approval: { id: "1234abcd" } });
  await h.bridge.tools({ server: "browser" });
  await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://shop.example/" });
  const r = await h.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "press", target: "e20", value: "Enter" });
  assert.ok(r.isError);
  const card = h.asks.find((a) => a.operation === "app_browser_step");
  assert.ok(card, "the press is filed as an Approve card");
  assert.equal(card!.args.verb, "press");
  assert.equal(card!.args.value, "Enter");
  assert.equal(card!.args.ref, "e20");
  assert.equal(h.rows().filter((x) => x.outcome === "acted").length, 0);
  h.bridge.close();

  // No target: the broker's ask reaches the focused control, but no card can name it — the step
  // goes back to the person at their browser instead (flag + Telegram ask, lease renewed).
  const g = gateHarness(page, { approval: { id: "1234abcd" } });
  await g.bridge.tools({ server: "browser" });
  await g.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://shop.example/" });
  const r2 = await g.bridge.call(generatedName("browser", "browser_act"), { lease_key: "L1", action: "press", value: "Enter" });
  assert.ok(r2.isError);
  assert.equal(g.asks.find((a) => a.operation === "app_browser_step"), undefined, "no card for a step with no named control");
  assert.ok(g.asks.some((a) => a.operation === "app_flag_attention"));
  assert.ok(g.asks.some((a) => a.operation === "app_telegram_ask"));
  assert.equal(g.rows().filter((x) => x.outcome === "acted").length, 0);
  g.bridge.close();
});

test("the ask's id is read out of the refusal, and nothing else is", () => {
  assert.equal(approvalAskId(`repeat this same call with owner_grant set to "approval:ab12cd34" (good for 10 minutes).`), "ab12cd34");
  assert.equal(approvalAskId(`"approval:${"a".repeat(33)}"`), null, "longer than the broker's grammar");
  assert.equal(approvalAskId("approval:not-a-real-id"), null);
  assert.equal(approvalAskId("decline:ab12cd34"), null, "a decline is not an ask id");
  assert.equal(approvalAskId("This step is consequential, so the owner does it: call browser_sign_in."), null);
});

test("running code: the card carries the exact expression and the site, and the broker takes the grant once, for that text only", async () => {
  const code = "document.querySelector('#total').innerText";
  const evaluate = generatedName("browser", "browser_evaluate");
  const run = (h: ReturnType<typeof gateHarness>, args: Json = {}) => h.bridge.call(evaluate, { lease_key: "L1", expression: code, ...args });
  const open = async (page: Json) => {
    const h = gateHarness(page);
    await h.bridge.tools({ server: "browser" });
    await h.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
    return h;
  };
  const evals = (h: ReturnType<typeof gateHarness>) => h.rows().filter((x) => x.action === "evaluate");

  // A listed site: a card for the code, nothing runs, and a repeat of the same code is held.
  const h = await open(SHOP_PAGE);
  const first = await run(h);
  assert.ok(first.isError);
  const card = h.asks.find((a) => a.operation === "app_browser_step");
  assert.ok(card, "the refusal asked for an Approve card");
  assert.deepEqual(
    { verb: card!.args.verb, ref: card!.args.ref, name: card!.args.name, value: card!.args.value, host: card!.args.host },
    { verb: "evaluate", ref: "", name: "", value: code, host: "shop.example" },
  );
  assert.equal(evals(h).filter((x) => x.outcome === "acted").length, 0, "nothing runs before an Approve");
  // The real broker's status answer names no address, so the site comes from the navigation and
  // the card is asked for without a status call first.
  assert.equal(h.statusCalls(), 0, "no status call to find the site");
  const before = evals(h).length;
  assert.ok((await run(h)).isError && evals(h).length === before, "the same code is held while its card waits");
  // Other code is its own ask; and a grant the agent sends never reaches the broker.
  await run(h, { expression: "1+1", owner_grant: grantFor({ leaseKey: "L1", ref: "", name: "", host: "shop.example", verb: "evaluate", value: "1+1" }) });
  assert.ok(evals(h).every((x) => x.grant === false), "an agent's grant is dropped");
  assert.equal(h.asks.filter((a) => a.operation === "app_browser_step").length, 2, "other code asks again");

  // Approve: the retry carries the grant for exactly this text and runs once.
  const results = () => h.asks.filter((a) => a.operation === "app_browser_step_result");
  const good = grantFor({ leaseKey: "L1", ref: "", name: "", host: "shop.example", verb: "evaluate", value: code });
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r1", serverId: "browser", leaseKey: "L1", ref: "", grant: good }));
  assert.ok(await until(() => results().length === 1));
  assert.equal(results()[0]!.args.ok, true);
  assert.equal(evals(h).filter((x) => x.outcome === "acted" && x.expression === code).length, 1, "the approved code ran once");

  // The same grant again is replayed; a grant over other text is forged for this call.
  await run(h);
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r3", serverId: "browser", leaseKey: "L1", ref: "", grant: good }));
  assert.ok(await until(() => results().length === 2));
  assert.match(String(results()[1]!.args.text), /replayed/);
  await run(h);
  const other = grantFor({ leaseKey: "L1", ref: "", name: "", host: "shop.example", verb: "evaluate", value: code + " " });
  assert.ok(h.bridge.deliverOwnerGrant({ requestId: "r4", serverId: "browser", leaseKey: "L1", ref: "", grant: other }));
  assert.ok(await until(() => results().length === 3));
  assert.match(String(results()[2]!.args.text), /forged/);
  assert.equal(evals(h).filter((x) => x.outcome === "acted").length, 1, "nothing else ran");
  h.bridge.close();

  // A site off the list is refused outright: no card. Extra arguments get no card either.
  const off = await open({ ...SHOP_PAGE, actSites: ["other.example"] });
  assert.ok((await run(off)).isError);
  assert.equal(off.asks.find((a) => a.operation === "app_browser_step"), undefined);
  off.bridge.close();
  const odd = await open(SHOP_PAGE);
  await run(odd, { tab: "t2" });
  assert.equal(odd.asks.find((a) => a.operation === "app_browser_step"), undefined, "a call with other arguments gets no card");
  odd.bridge.close();

  // No card can be made: the agent is told why, and the owner is not asked to do anything at
  // their browser (no attention flag, no Telegram ask, no renewal of a hold).
  const noCard = async (page: Json, args: Json, navigate: boolean) => {
    const g = gateHarness(page);
    await g.bridge.tools({ server: "browser" });
    if (navigate) await g.bridge.call(generatedName("browser", "browser_navigate"), { lease_key: "L1", url: "https://anything/" });
    const r = await run(g, args);
    await new Promise((x) => setTimeout(x, 80));
    const out = { text: JSON.stringify(r.content), asked: g.asks.map((a) => a.operation), status: g.statusCalls(), evals: evals(g).length };
    g.bridge.close();
    return out;
  };
  const hostSaid = await noCard(SHOP_PAGE, { expression: "refuse-card" }, true);
  assert.match(hostSaid.text, /ask for a shorter expression/);
  assert.match(hostSaid.text, /Do not call browser_sign_in/);
  assert.deepEqual(hostSaid.asked, ["app_browser_step"], "no attention flag and no Telegram ask");
  assert.equal(hostSaid.status, 0, "no hold renews the lease");
  const noSite = await noCard(SHOP_PAGE, {}, false);
  assert.match(noSite.text, /browser_navigate/);
  assert.deepEqual(noSite.asked, [], "nothing is asked of the owner or the host");
});


test("a sign-in on the person's own browser is asked for, noticed from the tab's address, and finished", async () => {
  const login = "https://accounts.shop.example/login";
  const h = harness({ ownBrowser: "mine", statusUrls: [login, login, "https://shop.example/two-factor/verify", "https://shop.example/basket"] });
  h.bridge.configure({ revision: "r2", servers: [broker({ ownBrowser: "mine", statusUrls: [login, login, "https://shop.example/two-factor/verify", "https://shop.example/basket"] }, { env: { BROKER_ATTACHED_BROWSERS: "mine" } })] });
  await h.bridge.tools({ server: "browser" });
  const call = (tool: string, args: Json) => h.bridge.call(generatedName("browser", tool), args);
  await call("browser_claim", { session_id: "s", purpose: "Book it", browser: "mine" });
  await call("browser_navigate", { lease_key: "L1", url: login });
  const asked = await call("browser_sign_in", { lease_key: "L1", action: "request", what: "the shop" });
  assert.ok(!asked.isError);
  assert.match(String(asked.content[0]!.text), /app_offer_options.*Done and Not yet/s, "a Done button is the fallback");
  assert.match(String(h.asks.find((a) => a.operation === "app_flag_attention")!.args.reason), /Sign in to the shop in your browser/);
  assert.ok(await until(() => h.asks.some((a) => a.operation === "app_browser_signed_in")), "Helm wakes the chat");
  assert.deepEqual(h.asks.filter((a) => a.operation === "app_browser_signed_in").map((a) => a.args), [{ site: "shop.example" }]);
  const done = await call("browser_sign_in", { lease_key: "L1", action: "done" });
  assert.ok(!done.isError, "the broker, which took no part, is not asked");
  h.bridge.close();
});

test("the tab's address says when a person is through, and which site a refused click needs", () => {
  const from = "https://shop.example/start";
  const runs: [string, (string | undefined)[], boolean][] = [
    ["stays on the page", [from, from, `${from}?error=1`], false],
    ["still signing in", ["https://shop.example/sign-in/code", "https://shop.example/sign-in/code"], false],
    ["an accounts host", ["https://accounts.big.example/pick", "https://accounts.big.example/pick"], false],
    ["passes through", ["https://shop.example/a", "https://shop.example/b", "https://shop.example/c"], false],
    ["unreadable between", ["https://shop.example/home", undefined, "https://shop.example/home"], false],
    ["lands", ["https://shop.example/account", "https://shop.example/account?tab=2"], true],
  ];
  for (const [what, urls, through] of runs) {
    const w = new SignInWatch(from);
    assert.equal(urls.map((u) => w.sees(u)).some(Boolean), through, what);
  }
  const off = (s: string) => `refused (attached.act_site_off_list): ${s}`;
  for (const [text, want] of [
    [off('This site is not in BROKER_ATTACHED_ACT_SITES, so "click" is refused here.'), "shop.example"],
    [off("This control lives in a frame from a site that is not in BROKER_ATTACHED_ACT_SITES."), undefined],
    [off("This control lives in a frame from \"pay.frame.example\", inside the page on \"shop.example\". The frame's site is not in BROKER_ATTACHED_ACT_SITES."), "pay.frame.example"],
    ["refused (attached.no_evaluate): This site is not in BROKER_ATTACHED_ACT_SITES, so nothing is evaluated here.", "shop.example"],
    ["refused (attached.needs_owner): this step is the owner's", undefined],
  ] as const)
    assert.equal(siteToAsk(text, "shop.example"), want, text);
});

test("a click refused for its site shows the card, and tabs nobody waits on go back after the turn", async () => {
  const dir = fs.mkdtempSync(path.join(process.env.TEMP ?? "/tmp", "broker-tidy-"));
  const released = path.join(dir, "released.txt");
  fs.writeFileSync(released, "");
  const page = { host: "shop.example", actSites: [], controls: {} };
  const h = harness({ page, released }, { idleMs: 40 });
  await h.bridge.tools({ server: "browser" });
  const call = (tool: string, args: Json) => h.bridge.call(generatedName("browser", tool), args);
  h.bridge.turn(true);
  await call("browser_claim", { session_id: "s", purpose: "Book it" });
  await call("browser_navigate", { lease_key: "L1", url: "https://shop.example/aisles" });
  const act = await call("browser_act", { lease_key: "L1", action: "click", target: "e1" });
  assert.ok(act.isError);
  assert.match(String(act.content.at(-1)!.text), /card asking to let chats click on shop\.example/);
  assert.deepEqual(h.asks.filter((a) => a.operation !== "app_browser_far").map((a) => [a.operation, a.args.site]), [["app_allow_click_site", "shop.example"]]);
  await new Promise((r) => setTimeout(r, 120));
  assert.equal(fs.readFileSync(released, "utf8"), "", "nothing goes back while the turn runs");
  h.bridge.turn(false);
  assert.ok(await until(() => fs.readFileSync(released, "utf8") === "L1\n"), "the idle tab goes back");
  h.bridge.close();
});

// ── The browser on the PC the user is at ────────────────────────────────────────────────────
// The host decides which PC a call belongs on; the bridge routes it and keeps a tab where it was
// claimed. Each row is what the host answers for the claim.

const granted = (key: string) => ({ content: [{ type: "text", text: JSON.stringify({ outcome: "accepted", value: { key } }) }] });
const LAPTOP = { uid: "d2", name: "Laptop" };

test("a tab follows the PC it was claimed on, and a PC that cannot take it falls back only when nothing ran", async () => {
  const key = `lk_${"a".repeat(32)}`;
  const rows: { case: string; claim: Json; pc?: string; says: RegExp; error?: boolean; local: boolean }[] = [
    { case: "the user is at another PC", claim: { pc: LAPTOP, result: granted(key) }, says: /in the browser on Laptop, where the user last typed from/, local: false },
    { case: "the user is at this PC", claim: { local: true }, says: /granted/, local: true },
    { case: "the other PC cannot take it", claim: { pc: LAPTOP, unavailable: "It is off." }, says: /Laptop.*could not be used \(It is off\.\)/s, local: true },
    { case: "a named PC has no stand-in", claim: { pc: LAPTOP, unavailable: "It is off." }, pc: "Laptop", says: /could not be used: It is off/, error: true, local: false },
    { case: "a call that may have run is not repeated here", claim: { pc: LAPTOP, failed: "No answer." }, says: /may have run/, error: true, local: false },
  ];
  for (const row of rows) {
    const dir = fs.mkdtempSync(path.join(process.env.TEMP ?? "/tmp", "broker-far-"));
    const statuses = path.join(dir, "statuses.txt");
    fs.writeFileSync(statuses, "");
    const asks: Ask[] = [];
    const bridge = createMcpBridge(() => {}, {
      cwd: dir,
      browser: { renewMs: 60_000 },
      hostRequest: async (operation, args) => {
        asks.push({ operation, args });
        if (operation !== "app_browser_far") return { ok: true };
        if (args.tool === "browser_claim") return { ok: true, result: row.claim };
        if (args.tool === "browser_act") return { ok: true, result: { pc: LAPTOP, result: { content: [{ type: "text", text: "refused (attached.needs_owner): theirs" }], isError: true } } };
        return { ok: true, result: { pc: LAPTOP, result: { content: [{ type: "text", text: "done there" }] } } };
      },
    });
    bridge.configure({ revision: "r1", servers: [broker({ leaseKey: key, statuses })] });
    const listed = await bridge.tools({ server: "browser" });
    assert.match(JSON.stringify(listed), /or \\+"here\\+" for the PC this chat runs on/, "a claim can name the PC");
    const claim = await bridge.call(generatedName("browser", "browser_claim"), { purpose: "look", ...(row.pc ? { pc: row.pc } : {}) });
    const text = JSON.stringify(claim.content);
    assert.match(text, row.says, row.case);
    assert.equal(claim.isError === true, row.error === true, row.case);
    assert.equal(text.includes(key), !row.error, `${row.case}: a lease only when it worked`);
    if (row.local) assert.ok(!text.includes("in the browser on Laptop,"), row.case);

    if (row.case === "the user is at another PC") {
      const before = asks.length;
      const nav = await bridge.call(generatedName("browser", "browser_navigate"), { lease_key: key, url: "https://shop.example/" });
      assert.match(JSON.stringify(nav.content), /done there/);
      const act = await bridge.call(generatedName("browser", "browser_act"), { lease_key: key, action: "click", target: "e1" });
      assert.ok(act.isError);
      const after = asks.slice(before);
      assert.deepEqual(after.filter((a) => a.operation === "app_browser_far").map((a) => a.args.device), ["d2", "d2"]);
      assert.ok(!after.some((a) => a.operation === "app_browser_step"), "no card for a tab on another PC");
      await bridge.call(generatedName("browser", "browser_release"), { lease_key: key });
      const released = asks.length;
      await bridge.call(generatedName("browser", "browser_navigate"), { lease_key: key, url: "https://shop.example/" });
      assert.equal(asks.length, released, "a released tab is no longer followed");
    }
    bridge.close();
  }
});
