// Two PCs: two real debug apps on scratch profiles, paired as one person through a real hub. The
// "desk" PC runs the chats; the "laptop" is the one a person sits at. Everything a person would do
// across PCs is driven through the laptop's window, and judged on what either window then shows.
//
// Run: `npm run build:debug` at the root and `cargo build` in hub/, then
// `node --test e2e/w10-two-pcs.e2e.ts` in checks/ (or `npm run e2e -w checks`).
// HELM_E2E_HUB_EXE overrides the hub binary; HELM_E2E_SHOTS names a folder for a screenshot of
// each failed step.
//
// Both apps share one disk here, which two PCs do not: a step that reads a file proves the path
// through the other PC is taken only where the app routes by the chat's PC, not by the path.

import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { after, afterEach, before, describe, test } from "node:test";
import type { Page } from "playwright";
import { startFakeTelegram } from "../../fakes/telegram/server.ts";
import { api, dispose, FAKE_CLAUDE, launchApp, openChat, REPO, scratchDir, send, shot, tid, waitStatus, waitText, type App } from "./harness.ts";

const HUB_EXE =
  process.env.HELM_E2E_HUB_EXE ?? path.join(REPO, "hub", "target", "debug", process.platform === "win32" ? "helm-hub.exe" : "helm-hub");

type Json = Record<string, any>;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function until<T>(what: string, f: () => T | undefined | null | false | Promise<T | undefined | null | false>, ms = 20_000): Promise<T> {
  const end = Date.now() + ms;
  let last: unknown;
  for (;;) {
    try {
      const v = await f();
      if (v !== undefined && v !== null && v !== false) return v as T;
    } catch (e) {
      last = e;
    }
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}${last ? `: ${String((last as Error).message ?? last)}` : ""}`);
    await sleep(200);
  }
}

const freePort = () =>
  new Promise<number>((resolve) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const p = (s.address() as net.AddressInfo).port;
      s.close(() => resolve(p));
    });
  });

// ---- the scripted claude ------------------------------------------------------------------------

/**
 * One tool call a chat makes when its message carries `[call:<tag>]`. `result` is what the
 * transcript keeps as its answer, for a call whose answer the app reads there.
 */
type Call = { tag: string; id: number; name: string; args: Json; result?: Json };

/**
 * One script for every chat on a PC: `[hold]` starts a command that runs until the turn is stopped,
 * `[call:x]` calls a Helm tool, anything else is echoed.
 */
function writeScript(file: string, calls: Call[]): void {
  const echo: Json[] = [{ text: "Echo: {{p.message.content.0.text}}" }, { result: "done" }];
  let branch: Json[] = echo;
  for (const c of calls) {
    branch = [
      {
        if: { saved: "p", contains: `[call:${c.tag}]` },
        then: [
          // The tool call and its hook, as the real program sends them: Helm needs both to know
          // which chat is asking.
          { tool: { id: "tu_{{p.uuid}}", name: `mcp__helm__${c.name}`, input: c.args } },
          { mcp: { message: { jsonrpc: "2.0", id: c.id, method: "tools/call", params: { name: c.name, arguments: c.args } }, hook: { toolUseId: "tu_{{p.uuid}}" } }, timeoutMs: 45_000 },
          { toolResult: { id: "tu_{{p.uuid}}", text: c.result ? JSON.stringify(c.result) : "answered" } },
          { text: `called ${c.tag}` },
          { result: "done" },
        ],
        else: branch,
      },
    ];
  }
  const steps = [
    {
      repeat: [
        { await: { type: "user" }, as: "p", timeoutMs: 3_600_000 },
        { init: {} },
        {
          if: { saved: "p", contains: "[hold]" },
          then: [
            { tool: { id: "tu_{{p.uuid}}", name: "Bash", input: { command: "node hold.js" } } },
            { await: { type: "control_request", request: { subtype: "interrupt" } }, timeoutMs: 3_600_000 },
            { toolResult: { id: "tu_{{p.uuid}}", text: "stopped" } },
            { result: "", isError: true },
          ],
          else: branch,
        },
      ],
    },
  ];
  fs.writeFileSync(file, JSON.stringify({ description: "two PCs", autoBackground: true, steps }));
}

// ---- the two PCs -----------------------------------------------------------------------------

interface Pc {
  name: string;
  profile: string;
  script: string;
  app: App;
  page: Page;
}

/** What the scripted claude of one PC was sent. */
function received(pc: Pc): Json[] {
  const p = path.join(pc.profile, "fake-claude.log");
  if (!fs.existsSync(p)) return [];
  return fs
    .readFileSync(p, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l) as Json)
    .filter((e) => e.kind === "in")
    .map((e) => e.rec as Json);
}

/** The answer a chat on `pc` got for the tool call with this id. */
function toolAnswer(pc: Pc, id: number): Promise<{ text: string; isError: boolean }> {
  return until(
    `the answer to tool call ${id} on ${pc.name}`,
    () => {
      for (const r of received(pc)) {
        const m = r.response?.response?.mcp_response;
        if (r.type === "control_response" && m?.id === id) {
          return { text: String(m.result?.content?.[0]?.text ?? m.error?.message ?? ""), isError: Boolean(m.result?.isError || m.error) };
        }
      }
      return undefined;
    },
    60_000,
  );
}

const row = (chatId: string) => tid("chat-item", `[data-chat-id="${chatId}"]`);
const view = (chatId: string) => tid("chat-view", `[data-chat-id="${chatId}"]`);
const composerText = async (page: Page) => (await page.locator(tid("composer")).innerText()).trim();

/** Closes every open menu: one Escape closes only a submenu. */
async function closeMenus(page: Page): Promise<void> {
  for (let i = 0; i < 4 && (await page.locator('[role="menu"]').count()) > 0; i++) await page.keyboard.press("Escape");
}

/** Opens a chat's row menu and picks an item, through its submenu when one is named. */
async function chatMenu(page: Page, chatId: string, item: string, sub?: string): Promise<void> {
  await page.click(row(chatId), { button: "right" });
  const top = page.getByRole("menuitem", { name: item }).first();
  if (sub === undefined) return top.click();
  await top.hover();
  await page.locator('[role="menu"] [role^="menuitem"]', { hasText: sub }).last().click();
}

describe("two PCs, one person", { timeout: 11 * 60_000 }, () => {
  const work = scratchDir("helm-e2e-two-work-");
  let hub: ChildProcess | undefined;
  let hubLog = "";
  let desk: Pc;
  let laptop: Pc;
  let outside = "";
  let web: http.Server | undefined;
  /** Chats on the desk PC, and two that are the laptop's own. */
  const chats: Record<string, string> = {};
  let step = "";

  const launch = async (name: string, hubDb: string, address: string): Promise<Pc> => {
    const profile = scratchDir(`helm-e2e-two-${name.toLowerCase()}-`);
    const script = path.join(profile, "script.json");
    writeScript(script, []);
    const app = await launchApp(profile, {
      env: { HELM_TEST_CLAUDE: JSON.stringify({ command: process.execPath, args: [FAKE_CLAUDE, script] }) },
    });
    await api(app.page, "device_rename", { name });
    if (name === "Desk") await api(app.page, "profiles_create", { name: "Kit" });
    const out = execFileSync(HUB_EXE, ["pair", "--person", "Sam", "--machine", name], { env: { ...process.env, HUB_DB: hubDb }, encoding: "utf8" });
    const code = /[A-Z0-9]{4}-[A-Z0-9]{4}/.exec(out)![0];
    await api(app.page, "hub_pair", { address, code });
    return { name, profile, script, app, page: app.page };
  };

  /** A new chat on a PC, with its first message sent from that PC's own window. */
  const chatOn = async (pc: Pc, key: string, first: string): Promise<string> => {
    const made = (await api(pc.page, "chat_create", { cwd: work })) as { id: string };
    chats[key] = made.id;
    await pc.page.waitForSelector(row(made.id), { timeout: 15_000 });
    await openChat(pc.page, made.id);
    await send(pc.page, first);
    await waitText(pc.page, `Echo: ${first}`);
    await api(pc.page, "chat_rename", { chatId: made.id, title: key });
    return made.id;
  };

  /** Back on the laptop's own chat, with no menu or panel left open. */
  const home = async () => {
    await closeMenus(laptop.page);
    await openChat(laptop.page, chats.mine);
  };

  before(async () => {
    const port = await freePort();
    const db = path.join(scratchDir("helm-e2e-two-hub-"), "hub.db");
    hub = spawn(HUB_EXE, ["serve"], {
      env: { ...process.env, HUB_DB: db, HUB_BIND: `127.0.0.1:${port}`, HUB_TOKENS: "spare:e2e-two-pcs-relay-0123456789abcdef:relay" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    hub.stdout?.on("data", (d) => (hubLog = (hubLog + d).slice(-8000)));
    hub.stderr?.on("data", (d) => (hubLog = (hubLog + d).slice(-8000)));
    await until("the hub", () => fetch(`http://127.0.0.1:${port}/health`).then((r) => r.ok), 30_000);
    const address = `http://127.0.0.1:${port}`;
    desk = await launch("Desk", db, address);
    laptop = await launch("Laptop", db, address);
    fs.writeFileSync(path.join(work, "notes.md"), "# Desk notes\n\nThe marker is teal-heron.\n");
    outside = path.join(scratchDir("helm-e2e-two-outside-"), "report.md");
    fs.writeFileSync(outside, "# Elsewhere\n\nThe marker is amber-rail.\n");
    const board = path.join(path.dirname(outside), "board.html");
    fs.writeFileSync(board, "<h2>Board</h2><p id=built></p><script>document.getElementById('built').textContent = 'made-by-script';</script>");

    for (const [key, first] of [
      ["talk", "hello from the desk"],
      ["busy", "warm up the busy one"],
      ["gone", "a chat to archive by menu"],
      ["gone2", "a chat to archive by tool"],
      ["drag", "a chat to drag into a box"],
      ["mover", "a chat that moves"],
      ["unread", "a chat read later"],
      ["gather", "a chat that gathers"],
    ] as const) {
      await chatOn(desk, key, first);
    }
    await chatOn(laptop, "mine", "the laptop's own chat");
    for (const key of ["talk", "busy", "gone", "drag", "mover", "unread", "gather"]) {
      await laptop.page.waitForSelector(row(chats[key]), { timeout: 60_000 });
    }

    // The chats that call tools start after their scripts are written.
    writeScript(laptop.script, [
      { tag: "read", id: 101, name: "app_read_chat", args: { chatId: chats.talk } },
      { tag: "stop", id: 102, name: "app_stop_chat", args: { chatId: chats.busy } },
      { tag: "archive", id: 103, name: "app_chat", args: { action: "archive", chatId: chats.gone2 } },
      { tag: "send", id: 104, name: "app_send_message", args: { chatId: chats.talk, message: "the laptop says ochre-finch", mode: "steer", kind: "update" } },
    ]);
    await chatOn(laptop, "actor", "the laptop chat that acts");
    writeScript(desk.script, [
      { tag: "show", id: 201, name: "app_open_panel", args: { path: "notes.md" }, result: { opened: { kind: "file", path: path.join(work, "notes.md") } } },
      { tag: "outside", id: 204, name: "app_open_panel", args: { path: outside }, result: { opened: { kind: "file", path: outside } } },
      { tag: "page", id: 205, name: "app_open_panel", args: { path: path.join(path.dirname(outside), "board.html") }, result: { opened: { kind: "file", path: path.join(path.dirname(outside), "board.html") } } },
      { tag: "flag", id: 202, name: "app_attention", args: { action: "flag", question: "Which colour?", reason: "Cannot go on without it" } },
      { tag: "answer", id: 203, name: "app_send_message", args: { chatId: chats.mine, message: "the desk says umber-wren", mode: "steer", kind: "update" } },
    ]);
    await chatOn(desk, "doer", "the desk chat that acts");
    await laptop.page.waitForSelector(row(chats.doer), { timeout: 60_000 });
  });

  afterEach(async (t: any) => {
    const dir = process.env.HELM_E2E_SHOTS;
    if (dir && t.passed === false && laptop) {
      await shot(laptop.page, dir, `${step}-laptop`).catch(() => undefined);
      await shot(desk.page, dir, `${step}-desk`).catch(() => undefined);
    }
  });

  after(async () => {
    await dispose(laptop?.app);
    await dispose(desk?.app);
    web?.close();
    hub?.kill();
  });

  test("a chat another PC runs is read by a chat here before it was ever opened", async () => {
    step = "read";
    await home();
    await openChat(laptop.page, chats.actor);
    await send(laptop.page, "[call:read]");
    const got = await toolAnswer(laptop, 101);
    assert.equal(got.isError, false, got.text);
    assert.match(got.text, /hello from the desk/);
  });

  test("its transcript opens, and a message typed here runs there saying where it was typed", async () => {
    step = "type";
    await openChat(laptop.page, chats.talk);
    await waitText(laptop.page, "Echo: hello from the desk");
    await send(laptop.page, "typed on the laptop");
    await waitText(laptop.page, "Echo: ");
    await until("the desk's claude to get it", () => received(desk).some((r) => r.type === "user" && JSON.stringify(r).includes("typed on the laptop")));
    const rec = received(desk).find((r) => r.type === "user" && JSON.stringify(r).includes("typed on the laptop"))!;
    assert.match(JSON.stringify(rec), /\[Typed on Laptop\]/);
  });

  test("an unsent draft is still there after looking at another chat", async () => {
    step = "draft";
    await openChat(laptop.page, chats.talk);
    await laptop.page.click(tid("composer"));
    await laptop.page.keyboard.type("half a thought");
    await openChat(laptop.page, chats.mine);
    assert.equal(await composerText(laptop.page), "");
    await openChat(laptop.page, chats.talk);
    await until("the draft to come back", async () => (await composerText(laptop.page)) === "half a thought", 8000);
    await openChat(laptop.page, chats.mine);
    await openChat(laptop.page, chats.drag);
    await openChat(laptop.page, chats.talk);
    await until("the draft to come back a second time", async () => (await composerText(laptop.page)) === "half a thought", 8000);
    await laptop.page.click(tid("composer"));
    await laptop.page.keyboard.press("Control+A");
    await laptop.page.keyboard.press("Backspace");
  });

  test("an unread mark goes once the chat is opened here", async () => {
    step = "unread";
    await home();
    await openChat(desk.page, chats.talk);
    await openChat(desk.page, chats.unread);
    await send(desk.page, "something new to read");
    await waitText(desk.page, "Echo: something new to read");
    await openChat(desk.page, chats.talk);
    const unread = laptop.page.locator(`${row(chats.unread)} [data-testid="row-status"]`);
    const look = async () => (await unread.count()) === 0 ? "none" : await unread.first().evaluate((e) => (e as HTMLElement).outerHTML);
    const marked = await until("the row to be marked on the laptop", async () => {
      const h = await look();
      return h !== "none" && /unread|done/.test(h) && h;
    });
    await openChat(laptop.page, chats.unread);
    await sleep(1500);
    await openChat(laptop.page, chats.mine);
    await until(`the mark to clear (it was ${marked})`, async () => !/unread|done/.test(await look()), 10_000);
    await sleep(3000);
    assert.doesNotMatch(await look(), /unread|done/, "the mark came back");
  });

  test("a flag shows here while the list holds it, and goes once answered", async () => {
    step = "flag";
    await openChat(laptop.page, chats.doer);
    await send(laptop.page, "[call:flag]");
    const got = await toolAnswer(desk, 202);
    assert.equal(got.isError, false, got.text);
    await openChat(laptop.page, chats.mine);
    const flag = laptop.page.locator(`${row(chats.doer)} [data-testid="chat-flag"]`);
    await until("the flag on the laptop's row", async () => (await flag.count()) > 0);
    await laptop.page.click(tid("nav-attention"));
    await until("the laptop's Flagged list to hold it", async () => (await laptop.page.locator(tid("attention-card", `[data-chat-id="${chats.doer}"]`)).count()) > 0, 10_000);
    await openChat(laptop.page, chats.doer);
    await send(laptop.page, "teal");
    await until("the answer to run on the desk", () => received(desk).some((r) => r.type === "user" && JSON.stringify(r).includes("teal") && JSON.stringify(r).includes("Typed on")));
    await openChat(laptop.page, chats.mine);
    await until("the flag to go on the laptop", async () => (await flag.count()) === 0);
    await until("the flag to go on the desk", async () => (await desk.page.locator(`${row(chats.doer)} [data-testid="chat-flag"]`).count()) === 0);
    assert.equal(await laptop.page.locator(tid("attention-card", `[data-chat-id="${chats.doer}"]`)).count(), 0);
  });

  test("Gather only can be switched from here", async () => {
    step = "gather";
    await openChat(laptop.page, chats.gather);
    const sw = laptop.page.locator(tid("composer-gather"));
    await until("the switch", async () => (await sw.count()) > 0, 8000);
    await sw.click();
    await until("it to read on", async () => (await sw.getAttribute("aria-pressed")) === "true");
    await openChat(desk.page, chats.gather);
    await until("the desk to agree", async () => (await desk.page.locator(tid("composer-gather")).getAttribute("aria-pressed")) === "true");
    await sw.click();
    await until("it to read off", async () => (await sw.getAttribute("aria-pressed")) === "false");
  });

  test("a file the chat shows opens in the side panel here, and a page runs its scripts", async () => {
    step = "file";
    await openChat(laptop.page, chats.doer);
    await send(laptop.page, "[call:show]");
    const got = await toolAnswer(desk, 201);
    assert.equal(got.isError, false, got.text);
    await until("the file in the laptop's side panel", async () => (await laptop.page.locator(tid("side-panel")).innerText()).includes("teal-heron"), 20_000);
    assert.doesNotMatch(await laptop.page.locator(tid("side-panel")).innerText(), /could not|not be opened|does not exist/i);
    // A file outside the chat's folder, the case that was worked around by copying.
    await openChat(laptop.page, chats.doer);
    await send(laptop.page, "[call:outside]");
    const far = await toolAnswer(desk, 204);
    assert.equal(far.isError, false, far.text);
    await until("the outside file in the laptop's side panel", async () => (await laptop.page.locator(tid("side-panel")).innerText()).includes("amber-rail"), 20_000);
    // A page that builds itself with script is brought across and runs here, off the network.
    await openChat(laptop.page, chats.doer);
    await send(laptop.page, "[call:page]");
    const shown = await toolAnswer(desk, 205);
    assert.equal(shown.isError, false, shown.text);
    const built = laptop.page.frameLocator('iframe[title="board"]').locator("#built");
    await built.getByText("made-by-script").waitFor({ timeout: 30_000 });
    assert.equal(await laptop.page.locator(`${tid("page-frame-root")}:visible`).getAttribute("data-network"), "off");
    const dir = process.env.HELM_E2E_SHOTS;
    if (dir) await shot(laptop.page, dir, "page-from-the-other-pc");
  });

  test("stopping a chat another PC runs works from the tool and the button", async () => {
    step = "stop";
    const running = () => laptop.page.locator(`${row(chats.busy)}[data-status="running"]`).count();
    await openChat(laptop.page, chats.busy);
    await send(laptop.page, "[hold] one");
    await until("the chat to run", running);
    await openChat(laptop.page, chats.actor);
    await send(laptop.page, "[call:stop]");
    const got = await toolAnswer(laptop, 102);
    assert.equal(got.isError, false, got.text);
    await until("the chat to stop after the tool", async () => (await running()) === 0);
    await openChat(laptop.page, chats.busy);
    await send(laptop.page, "[hold] two");
    await until("the chat to run again", running);
    await laptop.page.click(tid("stop"));
    await until("the chat to stop after the button", async () => (await running()) === 0);
  });

  test("chats message each other across the two PCs, both ways", async () => {
    step = "send";
    await openChat(laptop.page, chats.actor);
    await send(laptop.page, "[call:send]");
    const out = await toolAnswer(laptop, 104);
    assert.equal(out.isError, false, out.text);
    await openChat(laptop.page, chats.talk);
    await waitText(laptop.page, "ochre-finch");
    await openChat(laptop.page, chats.doer);
    await send(laptop.page, "[call:answer]");
    const back = await toolAnswer(desk, 203);
    assert.equal(back.isError, false, back.text);
    await openChat(laptop.page, chats.mine);
    await waitText(laptop.page, "umber-wren");
    for (const [pc, words] of [[desk, "ochre-finch"], [laptop, "umber-wren"]] as const) {
      const got = await until(`${pc.name}'s claude to get it`, () => received(pc).find((r) => r.type === "user" && JSON.stringify(r).includes(words)));
      assert.doesNotMatch(JSON.stringify(got), /Typed on/, "a chat's message reads as typed by the person");
    }
  });

  test("a chat another PC runs is dragged into the box as a reference", async () => {
    step = "drag";
    await home();
    for (const [into, from] of [
      ["mine", "drag"],
      ["talk", "drag"],
      ["talk", "mine"],
    ] as const) {
      await openChat(laptop.page, chats[into]);
      await laptop.page.dragAndDrop(row(chats[from]), tid("composer"));
      const chip = laptop.page.locator(`${tid("composer-refs")} .composer-ref[data-kind="chat"]`);
      await until(`a chip for "${from}" in "${into}" (toasts: ${await laptop.page.locator(tid("toast")).allInnerTexts()})`, async () => (await chip.count()) > 0, 6000);
      await chip.first().locator("button").last().click();
      await until(`the chip for "${from}" in "${into}" to go`, async () => (await chip.count()) === 0);
    }
    await openChat(laptop.page, chats.mine);
    await laptop.page.click(tid("sidebar-view-activity"));
    try {
      await laptop.page.dragAndDrop(row(chats.drag), tid("composer"));
      await until("a chip from the Activity list", async () => (await laptop.page.locator(`${tid("composer-refs")} .composer-ref[data-kind="chat"]`).count()) > 0, 6000);
      await laptop.page.locator(`${tid("composer-refs")} .composer-ref[data-kind="chat"] button`).last().click();
    } finally {
      await laptop.page.click(tid("sidebar-view-projects"));
    }
  });

  test("a chat another PC runs is dragged in the sidebar without complaint", async () => {
    step = "reorder";
    await home();
    for (const onto of [chats.unread, chats.mine]) {
      await laptop.page.dragAndDrop(row(chats.gather), row(onto), { targetPosition: { x: 60, y: 4 } });
      await sleep(1500);
      assert.doesNotMatch((await laptop.page.locator(tid("toast")).allInnerTexts()).join(" "), /no longer exists|no chat|could not|cannot/i);
    }
  });

  test("a chat another PC runs is archived from here, by menu and by tool", async () => {
    step = "archive";
    await home();
    await chatMenu(laptop.page, chats.gone, "Archive chat");
    await until("the row to go on the laptop", async () => (await laptop.page.locator(row(chats.gone)).count()) === 0);
    await until("the row to go on the desk", async () => (await desk.page.locator(row(chats.gone)).count()) === 0);
    assert.doesNotMatch((await laptop.page.locator(tid("toast")).allInnerTexts()).join(" "), /no longer exists|no chat/i);
    await openChat(laptop.page, chats.actor);
    await send(laptop.page, "[call:archive]");
    const got = await toolAnswer(laptop, 103);
    assert.equal(got.isError, false, got.text);
    await until("the second row to go on the desk", async () => (await desk.page.locator(row(chats.gone2)).count()) === 0);
  });

  test("a chat another PC runs moves to another profile from its menu", async () => {
    step = "profile";
    await home();
    const offers = (name: string) =>
      until(
        `the menu to offer the profile ${name}`,
        async () => {
          await closeMenus(laptop.page);
          await laptop.page.click(row(chats.gather), { button: "right" });
          const item = laptop.page.getByRole("menuitem", { name: "Move to profile" });
          if ((await item.count()) === 0) return false;
          await item.hover();
          await sleep(400);
          return (await laptop.page.locator('[role="menu"] [role^="menuitem"]', { hasText: name }).count()) > 0;
        },
        20_000,
      );
    // One made while the two were already talking is offered too.
    await api(desk.page, "profiles_create", { name: "Wren" });
    await offers("Wren");
    await offers("Kit");
    const at = async () => JSON.stringify(await api(desk.page, "profiles_chat_ids", {}).catch(() => api(desk.page, "chat_get", { chatId: chats.gather })));
    const before = await at();
    await laptop.page.locator('[role="menu"] [role^="menuitem"]', { hasText: "Kit" }).last().click();
    await until("the chat's profile to change on the desk", async () => (await at()) !== before);
  });

  test("a port of the other PC is forwarded from the one button, whatever chat is open", async () => {
    step = "ports";
    await closeMenus(laptop.page);
    web = http.createServer((_q, s) => s.end("served by the desk: slate-ibis"));
    const port = await freePort();
    await new Promise<void>((r) => web!.listen(port, "127.0.0.1", r));
    await openChat(laptop.page, chats.talk);
    await laptop.page.click(tid("ports-button"));
    await laptop.page.fill(`${tid("remote-forward-port")} input, input${tid("remote-forward-port")}`, String(port));
    await laptop.page.click(tid("remote-forward-go"));
    const fwd = laptop.page.locator(tid("remote-forward", `[data-port="${port}"]`));
    await until("the forward to be listed", async () => (await fwd.count()) > 0);
    await laptop.page.keyboard.press("Escape");
    await openChat(laptop.page, chats.mine);
    await laptop.page.click(tid("ports-button"));
    assert.equal(await fwd.count(), 1, "the list changed with the chat");
    // Both ends are on this machine, so the laptop listens on another port than the desk's server.
    const listed = await fwd.innerText();
    const local = [...listed.matchAll(/(?:localhost|127\.0\.0\.1):(\d+)/g)].map((m) => Number(m[1])).find((p) => p !== port);
    if (local) assert.match(await (await fetch(`http://127.0.0.1:${local}/`)).text(), /slate-ibis/);
    console.log(`forward listed as: ${listed.replace(/\s+/g, " ")}`);
    await laptop.page.keyboard.press("Escape");
  });

  test("a project's default PC is where its new chats start", async () => {
    step = "default-pc";
    await home();
    const group = () => laptop.page.locator(tid("sidebar-group"), { hasText: path.basename(work) }).first().locator(".sb-name");
    await group().click({ button: "right" });
    await laptop.page.getByRole("menuitem", { name: "Default device" }).hover();
    await laptop.page.getByRole("menuitemradio", { name: "Desk" }).click();
    await sleep(500);
    await closeMenus(laptop.page);
    await group().click({ button: "right" });
    await laptop.page.getByRole("menuitem", { name: "New chat" }).click();
    await until("the new chat page to aim at the desk", async () => (await laptop.page.locator(tid("newchat-pc")).innerText()).includes("Desk"), 8000);
    await send(laptop.page, "started from the project");
    await until("the desk's claude to get it", () => received(desk).some((r) => r.type === "user" && JSON.stringify(r).includes("started from the project")));
  });

  // What a person has in front of them while a chat rolls over, on the PC that runs it and on one
  // watching: the view, the box and the panel carry on as the same things on screen, under the new
  // chat's id.
  test("a roll over carries on where the person is, on both PCs", async () => {
    step = "rollover";
    await home();
    await openChat(desk.page, chats.talk);
    // Started here, after the desk's script has its tool calls.
    const old = await chatOn(desk, "roller", "the first of the roller");
    for (const n of [1, 2, 3]) {
      const long = `long message ${n}\n${Array.from({ length: 40 }, (_, i) => `line ${n}.${i}`).join("\n")}`;
      await api(desk.page, "chat_send", { chatId: old, submissionId: randomUUID(), text: long, action: "default", draftRevision: 0 });
      await waitStatus(desk.page, "idle", 30_000);
    }
    await laptop.page.waitForSelector(row(old), { timeout: 60_000 });
    await openChat(laptop.page, old);
    await send(laptop.page, "[call:show]");
    await until("the file in the laptop's side panel", async () => (await laptop.page.locator(tid("side-panel")).innerText()).includes("teal-heron"), 20_000);
    await waitText(laptop.page, "called show");

    const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    const sides = [
      { pc: desk, words: "half a reply at the desk" },
      { pc: laptop, words: "half a reply on the laptop" },
    ];
    for (const { pc, words } of sides) {
      // Reading further up, with words and a picture in the box and the caret after them.
      await pc.page.locator(tid("transcript")).hover();
      await pc.page.mouse.wheel(0, -900);
      await pc.page.click(tid("composer"));
      await pc.page.evaluate((b64) => {
        const dt = new DataTransfer();
        dt.items.add(new File([Uint8Array.from(atob(b64), (c) => c.charCodeAt(0))], "pasted.png", { type: "image/png" }));
        document.activeElement!.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
      }, png);
      await pc.page.waitForSelector(tid("attachment-thumb"), { timeout: 15_000 });
      await pc.page.keyboard.type(words);
      await sleep(600);
    }
    const reading = (page: Page) =>
      page.evaluate(() => {
        const box = document.querySelector('[data-testid="transcript"]')!;
        const top = box.getBoundingClientRect().top;
        const first = [...box.querySelectorAll<HTMLElement>("[data-row-id]")].find((r) => r.getBoundingClientRect().bottom > top + 40)!;
        return { row: first.dataset.rowId, at: Math.round(first.getBoundingClientRect().top - top) };
      });
    const places = [];
    for (const { pc } of sides) {
      places.push(await reading(pc.page));
      await pc.page.evaluate(() => {
        const w = window as any;
        w.__kept = ["chat-view", "transcript", "composer"].map((id) => document.querySelector(`[data-testid="${id}"]`));
        w.__jolts = [];
        new MutationObserver(() => {
          for (const sel of ['[data-testid="archived-banner"]', ".chat-loading", '[data-testid="transcript"].transcript-empty']) {
            if (document.querySelector(sel)) w.__jolts.push(sel);
          }
          if (w.__panel && !w.__panel.isConnected) w.__jolts.push("the side panel closed");
        }).observe(document.body, { subtree: true, childList: true });
        w.__panel = document.querySelector('[data-testid="panel-tab-body"]');
      });
    }

    await api(desk.page, "chat_roll_over", { chatId: old });
    let next = "";
    for (const [i, { pc, words }] of sides.entries()) {
      next = await until(`${pc.name}'s window to go on to the new chat`, async () => {
        const id = await pc.page.locator(tid("chat-view")).getAttribute("data-chat-id");
        return id !== old && id;
      }, 90_000);
      // The new session's rows arrive below what is being read.
      await waitStatus(pc.page, "idle", 60_000);
      await sleep(3000);
      const seen = await pc.page.evaluate(() => {
        const w = window as any;
        return {
          same: (w.__kept as Element[]).map((e) => e.isConnected),
          jolts: [...new Set(w.__jolts as string[])],
          typing: document.activeElement?.getAttribute("data-testid"),
        };
      });
      assert.deepEqual(seen.same, [true, true, true], `${pc.name}: the view, transcript and box are the same ones`);
      assert.deepEqual(seen.jolts, [], `${pc.name}: nothing closed or blanked`);
      assert.equal(seen.typing, "composer", `${pc.name}: the caret is still in the box`);
      assert.equal(await composerText(pc.page), words, `${pc.name}: the typed words`);
      assert.equal(await pc.page.locator(tid("attachment-thumb")).count(), 1, `${pc.name}: the picture`);
      const now = await reading(pc.page);
      assert.equal(now.row, places[i]!.row, `${pc.name}: the message being read`);
      assert.ok(Math.abs(now.at - places[i]!.at) <= 3, `${pc.name}: it did not move (${places[i]!.at} to ${now.at})`);
    }
    assert.match(await laptop.page.locator(tid("side-panel")).innerText(), /teal-heron/);
    // Further down, the new session follows the old one.
    for (const { pc } of sides) {
      await pc.page.locator(tid("transcript")).hover();
      await pc.page.mouse.wheel(0, 100_000);
      await pc.page.locator(tid("session-divider")).waitFor({ timeout: 15_000 });
      await waitText(pc.page, "Echo: This chat continues");
    }

    // What was half done goes to the new chat, picture and all.
    await laptop.page.keyboard.type(" finished");
    await laptop.page.click(tid("send"));
    await until("the desk's claude to get the reply", () => received(desk).some((r) => r.type === "user" && JSON.stringify(r).includes("half a reply on the laptop finished")));
    await until("the box to empty", async () => (await composerText(laptop.page)) === "", 15_000);
    assert.equal(await laptop.page.locator(tid("attachment-thumb")).count(), 0);
    assert.ok(next);
  });

  test("a roll over that cannot finish says so and leaves the person where they were", async () => {
    step = "rollover-failed";
    await home();
    // A chat whose agent errors when asked to hand over.
    const script = fs.readFileSync(desk.script, "utf8");
    const failing = JSON.parse(script);
    const loop = failing.steps[0].repeat;
    loop[2] = { if: { saved: "p", contains: "rolled over" }, then: [{ result: "no hand-off", isError: true }], else: [loop[2]] };
    fs.writeFileSync(desk.script, JSON.stringify(failing));
    const chat = await chatOn(desk, "stays", "a chat that cannot roll over");
    fs.writeFileSync(desk.script, script);
    await laptop.page.waitForSelector(row(chat), { timeout: 60_000 });
    await openChat(laptop.page, chat);
    await waitText(laptop.page, "Echo: a chat that cannot roll over");
    await laptop.page.click(tid("composer"));
    await laptop.page.keyboard.type("still typing");
    await api(desk.page, "chat_roll_over", { chatId: chat });
    for (const pc of [desk, laptop]) {
      await until(`${pc.name} to be told`, async () => (await pc.page.locator(tid("toast-slot")).innerText()).includes("Roll over stopped"), 60_000);
    }
    assert.equal(await laptop.page.locator(tid("chat-view")).getAttribute("data-chat-id"), chat);
    assert.equal(await composerText(laptop.page), "still typing");
    await laptop.page.keyboard.press("Control+A");
    await laptop.page.keyboard.press("Backspace");
  });

  test("a chat moves to the other PC from its menu and carries on there", async () => {
    step = "move";
    await home();
    await chatMenu(laptop.page, chats.mover, "Move to another PC…");
    await laptop.page.locator(tid("move-chat-pc"), { hasText: "Laptop" }).first().click();
    await laptop.page.click(tid("move-chat-go"));
    await until("the move to finish", async () => (await laptop.page.locator(tid("move-chat-open")).count()) > 0, 60_000);
    console.log(`move: ${(await laptop.page.locator(tid("move-chat")).innerText()).replace(/\s+/g, " ")}`);
    await laptop.page.click(tid("move-chat-open"));
    await laptop.page.keyboard.press("Escape");
    const id = (await laptop.page.locator(tid("chat-view")).getAttribute("data-chat-id"))!;
    await waitText(laptop.page, "a chat that moves");
    await send(laptop.page, "now running on the laptop");
    await waitText(laptop.page, "Echo: ");
    await until("the laptop's claude to get it", () => received(laptop).some((r) => r.type === "user" && JSON.stringify(r).includes("now running on the laptop")));
    assert.ok(id);
  });
});

// Two people's PCs. A Telegram message for the one whose PC is off is answered by the other.
describe("a PC of the household takes a person's Telegram while theirs is off", { timeout: 8 * 60_000 }, () => {
  const ROBIN = 4242;
  let hub: ChildProcess | undefined;
  let tg: Awaited<ReturnType<typeof startFakeTelegram>> | undefined;
  const apps: App[] = [];
  let hubLog = "";

  after(async () => {
    for (const a of apps) await dispose(a);
    hub?.kill();
    await tg?.close();
  });

  test("their own PC answers first, then the other one", async () => {
    tg = await startFakeTelegram();
    const port = await freePort();
    const db = path.join(scratchDir("helm-e2e-two-hub-"), "hub.db");
    hub = spawn(HUB_EXE, ["serve"], {
      env: {
        ...process.env,
        HUB_DB: db,
        HUB_BIND: `127.0.0.1:${port}`,
        HUB_TOKENS: "spare:e2e-two-pcs-relay-0123456789abcdef:relay",
        HUB_TELEGRAM_BOT_TOKEN: tg.token,
        HUB_TELEGRAM_ALLOWED_USERS: `${ROBIN}:Robin`,
        HUB_TELEGRAM_API: tg.url,
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    hub.stderr?.on("data", (d) => (hubLog = (hubLog + d).slice(-8000)));
    await until("the hub", () => fetch(`http://127.0.0.1:${port}/health`).then((r) => r.ok), 30_000);
    const pc = async (person: string, machine: string) => {
      const profile = scratchDir(`helm-e2e-two-${machine.toLowerCase()}-`);
      const script = path.join(profile, "script.json");
      writeScript(script, []);
      const app = await launchApp(profile, { env: { HELM_TEST_CLAUDE: JSON.stringify({ command: process.execPath, args: [FAKE_CLAUDE, script] }) } });
      apps.push(app);
      await api(app.page, "device_rename", { name: machine });
      const out = execFileSync(HUB_EXE, ["pair", "--person", person, "--machine", machine], { env: { ...process.env, HUB_DB: db }, encoding: "utf8" });
      await api(app.page, "hub_pair", { address: `http://127.0.0.1:${port}`, code: /[A-Z0-9]{4}-[A-Z0-9]{4}/.exec(out)![0] });
      return { name: machine, profile, script, app, page: app.page } as Pc;
    };
    const desk = await pc("Sam", "Desk");
    const laptop = await pc("Robin", "Laptop");
    await sleep(5000);
    const said = (words: string) => tg!.sent.some((c) => (c.text ?? "").includes(words));
    const wrote = (on: Pc, words: string) => received(on).some((r) => r.type === "user" && JSON.stringify(r).includes(words));

    tg.message(ROBIN, "first marten");
    await until("an answer while their own PC is on", () => said("first marten"), 40_000);
    assert.ok(wrote(laptop, "first marten") && !wrote(desk, "first marten"), "their own PC did not take it");

    await dispose(laptop.app);
    await sleep(5000);
    const before = tg.sent.length;
    tg.message(ROBIN, "second marten");
    // The hub hands it over only once their PC has been gone for two minutes.
    const since = Date.now();
    await until("an answer with their PC off", () => wrote(desk, "second marten") && said("second marten"), 210_000).finally(() =>
      console.log(`stand-in after ${Math.round((Date.now() - since) / 1000)}s; the bot said: ${JSON.stringify(tg!.sent.slice(before).map((c) => c.text))}`),
    );
  });
});
