// Telegram into chats end to end. The real debug app keeps its line to a
// real helm-hub (built from hub/), whose bot talks to the fake Telegram API:
//
// - T1  the first message starts "Telegram <bot> <date>"; the turn's answer comes back as a NEW
//       message (not silent, so the phone notifies) and no status message is left behind;
// - T2  the next message attaches to the same chat; no second Telegram chat appears;
// - T3  while a turn runs, ONE status message is edited in place and names the running tool; a
//       message sent meanwhile steers in without aborting the turn; /stop stops it, and the
//       status goes once the final note arrives;
// - T4  Settings → Hub shows the line connected and the Telegram chat; "Start a new chat" drops
//       the tag, so the next message, posted by a forwarder to the hub's inbound endpoint (a bot
//       shared with another service), starts a new chat, and its bubble shows the Telegram badge
//       without the note for the agent;
// - T5  while the user is away, a chat that finishes a reply sends one "While you're away" line
//       to the phone (Helm speaking first), and nothing is sent once they are back; message
//       screening is switched off here, so this is the direct path as it has always been;
// - T6  a voice note is transcribed by the speech-to-text server and reaches the chat as
//       "[Voice note] ..." (quoted replies are pinned in the hub's own tests);
// - T7  with Approve from Telegram on, the Telegram chat's permission prompts arrive as buttons:
//       one tap allows, one denies, and each answer leaves a line in the chat (screening off
//       here too, so the buttons go out direct);
// - T8  with screening on, that away alert first lands in the person's Telegram chat as a batch
//       to decide; the fake claude answers it without deciding anything, so when the row's wait
//       runs out the phone gets the alert unfiltered;
// - T9  a Telegram group the hub lists and Helm has set up in mention mode, posted through the
//       forwarder: a message that does not mention the bot opens no chat, a bot's message is
//       ignored by the hub, a mention opens the group's own chat with the earlier message in its
//       context block, a second mention lands in the same chat, and nothing is ever said in the
//       group unless the chat calls the group tools.
//
// Origin `telegram` and "never consent" are pinned in Rust (helm-relay sink tests) through the
// real send path. Run: `npm run build:debug` at the root and `cargo build` in hub/, then
// `node --test e2e/w7-telegram-seam.e2e.ts` in checks/. HELM_E2E_HUB_EXE overrides the hub binary.

import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import net from "node:net";
import path from "node:path";
import { after, before, describe, test } from "node:test";
import { FAKE_TRANSCRIPT, startFakeStt, startFakeTelegram, type FakeStt, type FakeTelegram } from "../../fakes/telegram/server.ts";
import { api, AWAY_BY_HAND, dispose, launchApp, openSettings, REPO, rows, scratchDir, tid, type App } from "./harness.ts";

const HUB_EXE =
  process.env.HELM_E2E_HUB_EXE ?? path.join(REPO, "hub", "target", "debug", process.platform === "win32" ? "helm-hub.exe" : "helm-hub");
// Made-up test tokens, used only between this test's own processes.
const LINE = "e2e-line-token-0123456789abcdefgh";
const FORWARDER = "e2e-forwarder-token-0123456789abcd";
const ALLOWED_USER = 4242;
// A made-up group the hub lists for that person, and another member of it.
const GROUP = -100777;
const MEMBER = 5151;

const profile = scratchDir("helm-e2e-profile-");
let app: App | undefined;
let hub: ChildProcess | undefined;
let hubLog = "";
let tg: FakeTelegram | undefined;
let stt: FakeStt | undefined;
let hubUrl = "";
type Json = Record<string, any>;

async function freePort(): Promise<number> {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const p = (s.address() as net.AddressInfo).port;
      s.close(() => resolve(p));
    });
  });
}

async function until<T>(what: string, f: () => T | undefined | Promise<T | undefined>, ms = 60_000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const v = await f();
    if (v !== undefined && v !== null && v !== false) return v as T;
    if (Date.now() > end) {
      throw new Error(`timed out waiting for ${what}; telegram: ${JSON.stringify(tg?.sent.slice(-10))}; hub log: ${hubLog.slice(-1500)}; app log: ${app?.log().slice(-1500)}`);
    }
    await new Promise((r) => setTimeout(r, 200));
  }
}

/** A Telegram chat's title: the profile's name when it has one, then the day. */
const TELEGRAM_TITLE = /^Telegram (.+ )?\d{4}-\d{2}-\d{2}$/;

async function telegramChats(): Promise<Json[]> {
  const all = (await api(app!.page, "chat_list", {})) as Json[];
  // The chat is titled with the profile's name and the day: "Telegram <name> <date>".
  return all.filter((c) => TELEGRAM_TITLE.test(String(c.title)));
}

const phone = () => tg!.chat(ALLOWED_USER).map((m) => m.text);

/** The Telegram settings as the host has them now. Tests that need today's direct path (no
 * screening queue in front of the phone) switch it off for their span and put everything back. */
async function telegramSettings(): Promise<Json> {
  return (await api(app!.page, "relay_telegram_get", {})) as Json;
}

async function saveTelegram(s: Json): Promise<void> {
  await api(app!.page, "relay_telegram_save", {
    maxAgeHours: s.maxAgeHours,
    maxTokens: s.maxTokens,
    awayAlerts: s.awayAlerts,
    approvals: s.approvals,
    remoteAnswers: s.remoteAnswers,
    gate: s.gate,
    digest: s.digest,
    digestAt: s.digestAt,
    quiet: s.quiet,
    quietFrom: s.quietFrom,
    quietUntil: s.quietUntil,
    model: s.model,
    effort: s.effort,
    takeTelegram: s.takeTelegram,
  });
}

describe("Telegram messages into chats, and the turn mirrored back", { timeout: 10 * 60_000 }, () => {
  let chatId = "";
  before(async () => {
    tg = await startFakeTelegram();
    stt = await startFakeStt();
    const port = await freePort();
    hub = spawn(HUB_EXE, ["serve"], {
      env: {
        ...process.env,
        HUB_DB: path.join(scratchDir("helm-e2e-hub-"), "hub.db"),
        HUB_BIND: `127.0.0.1:${port}`,
        HUB_TOKENS: `helm-line:${LINE}:relay,forwarder:${FORWARDER}:telegram`,
        HUB_TELEGRAM_BOT_TOKEN: tg.token,
        HUB_TELEGRAM_ALLOWED_USERS: String(ALLOWED_USER),
        // The group belongs to the owner, the person the line is paired as (people are named).
        HUB_TELEGRAM_GROUPS: `${GROUP}:owner:e2e`,
        HUB_TELEGRAM_API: tg.url,
        HUB_TELEGRAM_STT_URL: stt.url,
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    hub.stderr?.on("data", (d: Buffer) => (hubLog = (hubLog + d.toString()).slice(-20_000)));
    hubUrl = `http://127.0.0.1:${port}`;
    await until("the hub to listen", async () => (await fetch(`http://127.0.0.1:${port}/health`).then((r) => r.ok).catch(() => false)) || undefined);
    app = await launchApp(profile, {
      // The debug hook shortens the queue's unfiltered fallback; it stays over the 30 s hand-over
      // wait on purpose, so a check can see the batch reach the person's chat before the phone.
      env: { HELM_TEST_RELAY_URL: `ws://127.0.0.1:${port}/relay`, HELM_TEST_RELAY_TOKEN: LINE, HELM_TEST_TG_GATE_FALLBACK_MS: "45000" },
    });
    await until("the line to come up", () => (hubLog.includes("relay: line up") ? true : undefined));
  });
  after(async () => {
    await dispose(app);
    hub?.kill();
    await tg?.close();
    await stt?.close();
  });

  test("T1: the first message starts the Telegram chat and its answer arrives as a new message", async () => {
    const before = tg!.sent.length;
    tg!.message(ALLOWED_USER, "hello from the phone");
    const chats = await until("the Telegram chat", async () => {
      const c = await telegramChats();
      return c.length ? c : undefined;
    });
    assert.equal(chats.length, 1);
    assert.match(String(chats[0].title), TELEGRAM_TITLE);
    chatId = chats[0].id;
    await until("the answer on the phone", () => (phone().some((t) => t.includes("You said:") && t.includes("hello from the phone")) ? true : undefined));
    const answer = tg!.sent.slice(before).find((c) => c.method === "sendMessage" && (c.text ?? "").includes("You said:"));
    assert.ok(answer, "sent as a new message");
    assert.notEqual(answer!.silent, true, "the answer notifies");
    // Only the final state stays: no "Working…" message left on the phone.
    await until("the status to go", () => (phone().every((t) => !t.startsWith("Working")) ? true : undefined), 10_000);
  });

  test("T2: the next message attaches to the same chat", async () => {
    tg!.message(ALLOWED_USER, "second message");
    await until("the second answer", () => (phone().some((t) => t.includes("second message")) ? true : undefined));
    const chats = await telegramChats();
    assert.equal(chats.length, 1, "no second Telegram chat");
    assert.equal(chats[0].id, chatId);
  });

  test("T3: one live status while running; a steer does not abort; /stop stops", async () => {
    const mark = tg!.sent.length;
    tg!.message(ALLOWED_USER, "[E8-run] start the long one");
    // A shell call without a description shows a fixed phrase, never the command itself.
    await until("a status naming the tool call", () => (phone().some((t) => t.startsWith("Working") && t.includes("Running a command")) ? true : undefined));
    const statuses = () => phone().filter((t) => t.startsWith("Working"));
    assert.equal(statuses().length, 1, "one status message");
    tg!.message(ALLOWED_USER, "a steer while it runs");
    // The steer is stored and the turn keeps running: never an abort.
    await new Promise((r) => setTimeout(r, 3_000));
    const c = (await telegramChats())[0];
    assert.equal(c.status, "running", `still running after the steer: ${c.status}`);
    assert.equal(statuses().length, 1, "still one status message");
    tg!.message(ALLOWED_USER, "/stop");
    await until("the chat to stop", async () => {
      const s = (await telegramChats())[0]?.status;
      return s && s !== "running" && s !== "starting" && s !== "stopping" ? true : undefined;
    });
    await until("the status to go after the final", () => (statuses().length === 0 ? true : undefined), 20_000);
    const edits = tg!.sent.slice(mark).filter((x) => x.method === "editMessageText").length;
    const sends = tg!.sent.slice(mark).filter((x) => x.method === "sendMessage" && (x.text ?? "").startsWith("Working")).length;
    assert.ok(sends <= 1, `the status is edited in place, not re-sent (${sends} sends, ${edits} edits)`);
    // The steer was not read before the stop, so it opens the next turn: wait for its answer, or it
    // would arrive in the middle of the next step. The long command never answers the stop, so that
    // turn runs in a new process, where the fake says this.
    await until("the answer to the steer", () => (phone().includes("Continued after restart.") ? true : undefined));
  });

  test("T4: Settings → Hub, a fresh chat, a forwarded message and the Telegram badge", async () => {
    const page = app!.page;
    await openSettings(page, "hub");
    await page.waitForSelector(tid("hub-state", '[data-state="online"]'), { timeout: 15_000 });
    await page.waitForSelector(tid("hub-telegram-reset"), { timeout: 10_000 });
    await page.click(tid("hub-telegram-reset"));
    await until("the tag to drop", async () => ((await api(page, "relay_telegram_get", {})) as Json).chat === null || undefined);
    await page.keyboard.press("Escape");
    // A forwarder on a shared bot posts the update it received; "/helm" routes it to Helm.
    const update = {
      update_id: 9_000_001,
      message: { message_id: 9_001, date: Math.floor(Date.now() / 1000), text: "/helm from the shared bot", from: { id: ALLOWED_USER }, chat: { id: ALLOWED_USER, type: "private" } },
    };
    const post = (token: string) =>
      fetch(`${hubUrl}/telegram/update`, { method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" }, body: JSON.stringify(update) });
    assert.equal((await post(LINE)).status, 403, "the line token cannot post updates");
    assert.equal((await post(FORWARDER)).status, 200);
    await until("the answer on the phone", () => (phone().some((t) => t.includes("You said:") && t.includes("from the shared bot")) ? true : undefined));
    const chats = await telegramChats();
    assert.equal(chats.length, 2, "a new Telegram chat after the reset");
    const fresh = chats.find((c) => c.id !== chatId)!;
    // Settings → Hub now names the new chat, and Open goes to it.
    await openSettings(page, "hub");
    await page.locator(tid("hub-telegram-chat")).getByRole("button", { name: /^Open / }).click();
    await page.waitForSelector(tid("chat-view", `[data-chat-id="${fresh.id}"]`), { timeout: 15_000 });
    const user = rows(page, "user").first();
    await user.locator(tid("sender-line", '[data-from="telegram"]')).waitFor({ timeout: 15_000 });
    const shown = String(await user.locator(".bubble").textContent());
    assert.match(shown, /from the shared bot/);
    assert.doesNotMatch(shown, /Sent from Telegram|\/helm/, "the note for the agent and the routing command stay hidden");
  });

  test("T5: away alerts reach the phone while the user is away", async () => {
    const page = app!.page;
    await page.keyboard.press("Escape");
    // Screening off: this test walks the direct path as it has always been.
    const saved = await telegramSettings();
    await saveTelegram({ ...saved, gate: false });
    try {
      await api(page, "afk_settings", { settings: AWAY_BY_HAND });
      await api(page, "afk_set", { on: true });
      // The first look of an away span only records what already waits (it runs every 5 s).
      await new Promise((r) => setTimeout(r, 25_000));
      const mark = phone().length;
      const chat = (await api(page, "chat_create", { cwd: scratchDir("helm-e2e-away-") })) as Json;
      await api(page, "chat_send", { chatId: chat.id, submissionId: crypto.randomUUID(), text: "done while you were away", action: "default", draftRevision: 0 });
      const alert = await until("the away alert", () => phone().slice(mark).find((t) => t.startsWith("While you're away:")), 90_000);
      assert.equal(alert.split("\n").length, 2, `one line, for the one chat that needs you: ${alert}`);
      await api(page, "afk_set", { on: false });
    } finally {
      await saveTelegram(saved);
    }
  });
  test("T6: a voice note is transcribed by the speech-to-text server and reaches the chat", async () => {
    tg!.voice(ALLOWED_USER, new Uint8Array([79, 103, 103, 83, 0, 1, 2, 3]));
    await until("the voice note's answer", () => (phone().some((t) => t.includes("You said:") && t.includes(`[Voice note] ${FAKE_TRANSCRIPT}`)) ? true : undefined));
    assert.equal(stt!.uploads.length, 1, "one upload to the speech-to-text server");
  });

  test("T7: Approve from Telegram: a tap allows, a tap denies, and each leaves a line", async () => {
    const page = app!.page;
    // Screening off here too: the buttons go out as they always did.
    const saved = await telegramSettings();
    await saveTelegram({ ...saved, gate: false, approvals: true });
    // Said to be away: otherwise anyone typing at this PC during the check keeps the ask in Helm.
    await api(page, "afk_settings", { settings: AWAY_BY_HAND });
    await api(page, "afk_set", { on: true });
    try {
      const mark = tg!.sent.length;
      tg!.message(ALLOWED_USER, "[E2] tidy the folder");
      type Button = { text: string; callback_data: string };
      const ask = async (n: number) =>
        until(`approval ask ${n}`, () => {
          const asks = tg!.sent.slice(mark).filter((c) => c.method === "sendMessage" && c.replyMarkup);
          return asks.length >= n ? asks[n - 1] : undefined;
        });
      const tap = (a: { messageId: number; replyMarkup?: unknown }, label: string) => {
        const rows = (a.replyMarkup as { inline_keyboard: Button[][] }).inline_keyboard;
        const b = rows.flat().find((x) => x.text === label);
        assert.ok(b, `a "${label}" button: ${JSON.stringify(rows)}`);
        tg!.tap(ALLOWED_USER, a.messageId, b!.callback_data);
      };
      const first = await ask(1);
      assert.match(String(first.text), /needs your approval/);
      tap(first, "Allow once");
      tap(await ask(2), "Deny");
      await until("the turn's answer", () => (phone().some((t) => t.includes("second call denied")) ? true : undefined));
      const chatId = ((await api(page, "relay_telegram_get", {})) as Json).chat.id;
      const tPage = (await api(page, "transcript_page", { chatId })) as Json;
      const lines = (tPage.messages as Json[]).filter((r) => r.role === "context" && r.details?.contextKind === "telegram").map((r) => r.text);
      assert.deepEqual(lines.filter((t: string) => t.startsWith("Answered from Telegram")), ["Answered from Telegram: Allow once", "Answered from Telegram: Deny"]);
    } finally {
      await api(page, "afk_set", { on: false });
      await saveTelegram(saved);
    }
  });

  test("T8: with screening on, an away alert goes to the Telegram chat first and falls back unfiltered", async () => {
    const page = app!.page;
    await page.keyboard.press("Escape");
    const saved = await telegramSettings();
    // Quiet hours are off, so that the check runs the same at any time of day.
    await saveTelegram({ ...saved, gate: true, quiet: false });
    try {
      const tagged = (await telegramSettings()).chat?.id as string | undefined;
      assert.ok(tagged, "the person already has a Telegram chat to screen through");
      await api(page, "afk_settings", { settings: AWAY_BY_HAND });
      await api(page, "afk_set", { on: true });
      // The first look of an away span only records what already waits (it runs every 5 s).
      await new Promise((r) => setTimeout(r, 25_000));
      const mark = phone().length;
      const chat = (await api(page, "chat_create", { cwd: scratchDir("helm-e2e-gated-") })) as Json;
      await api(page, "chat_send", { chatId: chat.id, submissionId: crypto.randomUUID(), text: "done while you were away", action: "default", draftRevision: 0 });
      // The alert does not go to the phone: it is queued and handed to the person's Telegram chat.
      const batch = await until("the hand-over into the Telegram chat", async () => {
        const tPage = (await api(page, "transcript_page", { chatId: tagged })) as Json;
        return ((tPage.messages ?? []) as Json[]).find((r) => r.role === "user" && String(r.text ?? "").startsWith("[Helm · Telegram gate]")) ?? undefined;
      }, 150_000);
      assert.match(String(batch.text), /While you're away/);
      const direct = phone().slice(mark).filter((t) => t.includes("While you're away:") && !t.startsWith("(unfiltered)"));
      assert.equal(direct.length, 0, `nothing went to the phone ahead of its chat: ${JSON.stringify(direct)}`);
      assert.equal(phone().slice(mark).some((t) => t.startsWith("(unfiltered)")), false, "the hand-over was seen before any fallback send");
      // The fake claude answers the batch without deciding anything, so when the row's wait runs
      // out the phone gets the alert as it came.
      const raw = await until("the unfiltered fallback on the phone", () => phone().slice(mark).find((t) => t.startsWith("(unfiltered) ")), 90_000);
      assert.match(raw, /While you're away:/);
      assert.equal(phone().slice(mark).filter((t) => t.startsWith("(unfiltered)")).length, 1, "the fallback sends it once");
    } finally {
      await api(page, "afk_set", { on: false });
      await saveTelegram(saved);
    }
  });

  test("T9: a group in mention mode: one chat, the mention carries what came before", async () => {
    const page = app!.page;
    await page.keyboard.press("Escape");
    const saved = (await api(page, "relay_groups_save", {
      groups: [{ groupId: String(GROUP), name: "E2E team", mode: "mention", instructions: "Answer in one line.", enabled: true }],
    })) as Json;
    assert.equal(saved.groups.length, 1);
    let nextId = 9_200;
    const post = async (text: string, from: Json, extra: Json = {}): Promise<string[]> => {
      const id = nextId++;
      const update = {
        update_id: 9_100_000 + id,
        message: { message_id: id, date: Math.floor(Date.now() / 1000), text, from, chat: { id: GROUP, type: "supergroup", title: "E2E team" }, ...extra },
      };
      const r = await fetch(`${hubUrl}/telegram/update`, {
        method: "POST",
        headers: { authorization: `Bearer ${FORWARDER}`, "content-type": "application/json" },
        body: JSON.stringify(update),
      });
      assert.equal(r.status, 200);
      return ((await r.json()) as Json).handled as string[];
    };
    const member = { id: MEMBER, is_bot: false, first_name: "Ana" };
    const groupChats = async () => ((await api(page, "chat_list", {})) as Json[]).filter((c) => c.title === "E2E team · Telegram group");
    const userRows = async (chatId: string) =>
      (((await api(page, "transcript_page", { chatId })) as Json).messages as Json[]).filter((r) => r.role === "user").map((r) => String(r.text ?? ""));

    // Not addressed to the bot: the hub forwards it, and Helm keeps it as context only.
    assert.deepEqual(await post("we meet at noon on the roof", member), ["group"]);
    // Another bot's message never leaves the hub.
    assert.deepEqual(await post("I am a bot", { id: 777, is_bot: true, first_name: "Other" }), ["ignored"]);
    await new Promise((r) => setTimeout(r, 4_000));
    assert.equal((await groupChats()).length, 0, "no chat for a message that does not mention the bot");

    // A mention: the group's own chat, carrying the earlier message first.
    const mention = "@helm_fake_bot where do we meet?";
    assert.deepEqual(await post(mention, member, { entities: [{ type: "mention", offset: 0, length: 14 }] }), ["group"]);
    const chats = await until("the group's chat", async () => {
      const c = await groupChats();
      return c.length ? c : undefined;
    });
    assert.equal(chats.length, 1);
    const first = await until("the mention in the group's chat", async () => (await userRows(chats[0].id)).find((t) => t.includes(mention)));
    assert.match(first, /\[Earlier in the group, not addressed to you:\n\d\d:\d\d Ana: we meet at noon on the roof\]/);
    assert.match(first, /\[Telegram group "E2E team" · Ana · .* · message \d+ · mentions you\]/);
    assert.doesNotMatch(first, /I am a bot/);
    const view = (await api(page, "relay_groups_get", {})) as Json;
    assert.equal(view.chats[0]?.chatId, chats[0].id, "Settings names the group's chat");

    // A second mention lands in the same chat, without the context it already had.
    assert.deepEqual(await post("thanks helm_fake_bot", member), ["group"]);
    const second = await until("the second mention", async () => (await userRows(chats[0].id)).find((t) => t.includes("thanks helm_fake_bot")));
    assert.doesNotMatch(second, /Earlier in the group/);
    assert.equal((await groupChats()).length, 1, "one chat for the group");

    // The chat's own answers stay in Helm: nothing reached the group.
    await new Promise((r) => setTimeout(r, 3_000));
    assert.equal(tg!.sent.filter((c) => c.chatId === GROUP).length, 0, `nothing said in the group: ${JSON.stringify(tg!.chat(GROUP))}`);
  });
});
