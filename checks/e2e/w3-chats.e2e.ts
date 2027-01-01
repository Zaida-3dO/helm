// Chats end to end with the fake claude: fork from a reply, edit and resend, mute, unread marks,
// the attention summary and a roll over that carries the half-written message, in the real debug app.
//
// Run: `npm run build:debug` at the root, then `npm run e2e -w checks`.

import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import { after, before, describe, test } from "node:test";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { api, dispose, launchApp, newChat, openChat, REPO, scratchDir, send, shot, tid, waitRowText, waitStatus, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-e2e-out-");
const profile = scratchDir("helm-e2e-profile-");
let app: App | undefined;
const page = () => app!.page;

interface Chat {
  id: string;
  title: string;
  muted: boolean;
  unread: { markToken: string | null; completionId: string | null };
}

describe("chats: fork, edit and resend, mute, unread", { timeout: 10 * 60_000 }, () => {
  before(async () => {
    app = await launchApp(profile);
  });
  after(async () => {
    await dispose(app);
  });

  test("C1: fork from a reply opens a fork carrying the history; back, forward and a copied link find the way", async () => {
    try {
      const source = await newChat(page(), scratchDir("helm-e2e-chat-"));
      await send(page(), "first question for the fork");
      await waitStatus(page(), "idle");
      await page().waitForSelector(tid("transcript-row", '[data-role="assistant"]'), { timeout: 20_000 });
      // The automatic title may replace the fallback a moment after the turn ends: the fork is
      // named after whatever the source is called when the fork is made, before or after that.
      const title = async () => ((await api(page(), "chat_list", {})) as Chat[]).find((c) => c.id === source)?.title;
      const before = await title();
      assert.ok(before, "the source has a title");
      await page().locator(tid("transcript-row", '[data-role="assistant"]')).last().locator('[data-action="fork-from-here"]').click();
      await page().waitForFunction(
        (src) => {
          const v = document.querySelector('[data-testid="chat-view"]');
          return v && v.getAttribute("data-chat-id") !== src;
        },
        source,
        { timeout: 20_000 },
      );
      await waitRowText(page(), "first question for the fork");
      await waitRowText(page(), "Forked from");
      const forks = (await api(page(), "chat_list", {})) as Chat[];
      const named = [before, await title()].map((t) => `Fork · ${t}`);
      assert.ok(forks.some((c) => named.includes(c.title)), `titled ${named.join(" or ")}`);
      // The arrows walk the two chats, and a message's link, sent in the fork, opens it in the source.
      const shows = (id: string) =>
        page().waitForFunction((want) => document.querySelector('[data-testid="chat-view"]')?.getAttribute("data-chat-id") === want, id, { timeout: 20_000 });
      const fork = (await page().locator(tid("chat-view")).getAttribute("data-chat-id")) as string;
      await page().locator(tid("history-back")).click();
      await shows(source);
      await page().evaluate(() => {
        const w = window as unknown as { copied?: string };
        navigator.clipboard.writeText = async (t: string) => void (w.copied = t);
      });
      await page().locator(tid("transcript-row", '[data-role="user"]')).first().click({ button: "right" });
      await page().locator(tid("row-menu")).getByText("Copy link").click();
      const link = (await page().evaluate(() => (window as unknown as { copied?: string }).copied)) ?? "";
      assert.ok(link.includes(source), `a link to the message: ${link}`);
      await page().locator(tid("history-forward")).click();
      await shows(fork);
      await send(page(), `[that message](${link})`);
      await waitStatus(page(), "idle");
      await page().locator(tid("transcript-row", '[data-role="user"]')).last().locator("a").first().click();
      await shows(source);
      // Back twice without scrolling returns to the same message both times, not one higher.
      const longChat = await newChat(page(), scratchDir("helm-e2e-chat-"));
      const words = "a line of a long message that fills the window\n".repeat(12);
      for (let i = 1; i <= 5; i++) {
        await send(page(), `message ${i}\n${words}`);
        await waitStatus(page(), "idle");
      }
      await page().locator(tid("transcript")).hover();
      await page().mouse.wheel(0, -900);
      const reading = () =>
        page().evaluate(() => {
          const el = document.querySelector('[data-testid="transcript"]')!;
          const line = el.getBoundingClientRect().top + el.clientHeight / 3 + 2;
          const above = [...el.querySelectorAll<HTMLElement>("[data-row-id]")].filter((r) => r.getBoundingClientRect().top <= line);
          return above.at(-1)?.dataset.rowId;
        });
      await page().waitForTimeout(500);
      const left = await reading();
      await page().locator(tid("history-back")).click();
      await shows(source);
      for (const visit of ["first", "second"]) {
        await page().locator(tid("history-forward")).click();
        await shows(longChat);
        await page().waitForFunction((id) => document.querySelector(`[data-testid="transcript"] [data-row-id="${id}"]`), left, { timeout: 20_000 });
        await page().waitForTimeout(800);
        assert.equal(await reading(), left, `the message left at, on the ${visit} return`);
        await page().locator(tid("history-back")).click();
        await shows(source);
      }
      await shot(page(), OUT, "C1");
    } catch (e) {
      await shot(page(), OUT, "C1-FAILED");
      throw new Error(`${(e as Error).message}\n--- app log tail ---\n${app?.log().slice(-3000)}`);
    }
  });

  test("C2: edit and resend replaces the message and what came after it", async () => {
    try {
      await newChat(page(), scratchDir("helm-e2e-chat-"));
      await send(page(), "the original wording");
      await waitStatus(page(), "idle");
      await page().waitForSelector(tid("transcript-row", '[data-role="assistant"]'), { timeout: 20_000 });
      await page().locator(tid("transcript-row", '[data-role="user"]')).first().locator(tid("edit-message-button")).click();
      await page().waitForSelector(tid("edit-message"), { timeout: 10_000 });
      await page().fill(`${tid("edit-message")} textarea`, "the edited wording");
      await page().click(tid("edit-resend"));
      await waitRowText(page(), "the edited wording");
      await waitStatus(page(), "idle", 30_000);
      // The transcript re-reads its page after the edit is applied; the old branch then leaves it.
      await page().waitForFunction(
        () => ![...document.querySelectorAll('[data-testid="transcript-row"][data-role="user"]')].some((e) => (e.textContent ?? "").includes("the original wording")),
        undefined,
        { timeout: 20_000 },
      );
      await shot(page(), OUT, "C2");
    } catch (e) {
      await shot(page(), OUT, "C2-FAILED");
      throw new Error(`${(e as Error).message}\n--- app log tail ---\n${app?.log().slice(-3000)}`);
    }
  });

  test("C3: unread marks and mute feed the attention summary", async () => {
    try {
      const chat = await newChat(page(), scratchDir("helm-e2e-chat-"));
      const marked = (await api(page(), "unread_mark", { chatId: chat })) as Chat;
      assert.ok(marked.unread.markToken);
      let a = (await api(page(), "attention_get", {})) as { badge: number; unread: { chatId: string; reason: string }[] };
      assert.ok(a.unread.some((r) => r.chatId === chat && r.reason === "Marked unread"));
      const muted = (await api(page(), "chat_mute", { chatId: chat, muted: true })) as Chat;
      assert.equal(muted.muted, true);
      a = (await api(page(), "attention_get", {})) as { badge: number; unread: { chatId: string; reason: string }[] };
      assert.ok(!a.unread.some((r) => r.chatId === chat), "a muted chat leaves the groups");
      await api(page(), "chat_mute", { chatId: chat, muted: false });
      // A stale token never clears the newer mark.
      await api(page(), "unread_mark", { chatId: chat });
      const after = (await api(page(), "unread_clear", { chatId: chat, token: marked.unread.markToken })) as Chat;
      assert.ok(after.unread.markToken && after.unread.markToken !== marked.unread.markToken);
    } catch (e) {
      throw new Error(`${(e as Error).message}\n--- app log tail ---\n${app?.log().slice(-3000)}`);
    }
  });

  test("C4: a roll over carries the draft and staged picture, and the earlier session's picture still shows", async () => {
    const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    try {
      const old = await newChat(page(), scratchDir("helm-e2e-chat-"));
      // A picture sent in the first session.
      const sent = (await api(page(), "attachment_put", { chatId: old, name: "sent.png", mime: "image/png", bytes: png })) as { attachmentId: string };
      await api(page(), "chat_send", { chatId: old, submissionId: randomUUID(), text: "look at the picture", action: "default", draftRevision: 0, attachments: [sent.attachmentId] });
      await waitStatus(page(), "idle", 30_000);
      await page().waitForSelector(tid("transcript-row", '[data-role="assistant"]'), { timeout: 20_000 });
      // What is half done in the composer when the roll over happens: a draft and a staged picture.
      await api(page(), "attachment_put", { chatId: old, name: "staged.png", mime: "image/png", bytes: png });
      await api(page(), "draft_save", { chatId: old, text: "half a thought", revision: Date.now() });
      await api(page(), "chat_roll_over", { chatId: old });
      await page().waitForFunction(
        (src) => {
          const v = document.querySelector('[data-testid="chat-view"]');
          return v && v.getAttribute("data-chat-id") !== src;
        },
        old,
        { timeout: 120_000 },
      );
      // The window now shows the successor: its composer holds the draft and the staged picture ...
      await page().waitForFunction(() => (document.querySelector('[data-testid="composer"]')?.textContent ?? "").includes("half a thought"), undefined, { timeout: 20_000 });
      await page().waitForSelector(tid("attachment-thumb"), { timeout: 20_000 });
      // ... and the first session's picture, scrolled back to, loads like any other. While the new
      // session's first reply comes in the chat follows it, away from the picture: wait for its end.
      await page().locator(tid("transcript-row", '[data-role="assistant"]')).filter({ hasText: "You said: This chat continues" }).first().waitFor({ timeout: 30_000 });
      await waitStatus(page(), "idle", 30_000);
      await page().locator(tid("transcript")).hover();
      for (let i = 0; i < 40 && !(await page().locator(tid("message-image")).count()); i++) {
        await page().mouse.wheel(0, -400);
        await page().waitForTimeout(100);
      }
      await page().waitForSelector(tid("message-image", '[data-state="ready"]'), { timeout: 20_000 });
      assert.equal(await page().locator(tid("message-image", '[data-state="failed"]')).count(), 0, "no picture is unavailable");
      // The file menu on the picture in the image viewer opens above the viewer, not behind it, and
      // Escape closes the menu first, then the viewer.
      // Scrolled to with the wheel, as a reader does: a scripted scroll is taken back to the newest message.
      await page().locator(tid("transcript")).hover();
      await page().mouse.wheel(0, -20_000);
      await page().locator(tid("message-image", '[data-state="ready"]')).first().click();
      await page().waitForSelector(tid("message-image-full"), { timeout: 20_000 });
      await page().locator(tid("message-image-full")).click({ button: "right" });
      await page().waitForSelector(tid("image-file-menu"), { timeout: 5_000 });
      const menuOnTop = await page().evaluate(() => {
        const m = document.querySelector('[data-testid="image-file-menu"]');
        if (!m) return false;
        const r = m.getBoundingClientRect();
        const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return !!hit && m.contains(hit);
      });
      assert.ok(menuOnTop, "the file menu is the element at its own centre, above the viewer");
      const items = await page().locator(tid("image-file-menu") + ' [role="menuitem"]').allInnerTexts();
      assert.deepEqual(items.slice(0, 3), ["Copy image", "Show in File Explorer", "Open in Photos"], "Copy image comes first");
      await page().keyboard.press("Escape");
      await page().waitForSelector(tid("image-file-menu"), { state: "detached", timeout: 5_000 });
      assert.equal(await page().locator(tid("message-image-viewer")).count(), 1, "the viewer is still open");
      await page().keyboard.press("Escape");
      await page().waitForSelector(tid("message-image-viewer"), { state: "detached", timeout: 5_000 });
      // The roll-over's own display: the divider says where the new session starts and its date
      // hovers for the full time; the roll-over's own words (the request in the old session, the
      // brief that opens the successor) are collapsed lines, not screens of text.
      const divider = page().locator(tid("session-divider"));
      await divider.waitFor({ timeout: 10_000 });
      assert.ok((await divider.innerText()).includes("New session starts here"), await divider.innerText());
      assert.ok((await page().locator(tid("session-divider-date")).getAttribute("title"))?.length, "the date hovers for the full time");
      const collapses = page().locator(tid("rollover-collapse"));
      assert.ok((await collapses.count()) >= 2, "the request and the brief are both collapsed lines");
      const request = collapses.first();
      assert.equal(await request.locator(tid("rollover-collapse-toggle")).getAttribute("aria-expanded"), "false", "collapsed by default");
      await request.locator(tid("rollover-collapse-toggle")).click();
      assert.ok((await request.locator(tid("rollover-collapse-body")).innerText()).includes("being rolled over into a fresh one"));
      const brief = collapses.last();
      await brief.locator(tid("rollover-collapse-toggle")).click();
      assert.ok((await brief.locator(tid("rollover-collapse-body")).innerText()).includes("This chat continues"));
      await shot(page(), OUT, "C4");

      // A long message far up the earlier session, past the page the chat opens with: "Show all" and
      // "Show less" work there as anywhere, and the pages the reader scrolled up through stay loaded.
      const current = (await page().locator(tid("chat-view")).getAttribute("data-chat-id")) as string;
      const elsewhere = await newChat(page(), scratchDir("helm-e2e-chat-"));
      const db = new DatabaseSync(path.join(profile, "helm.sqlite3"));
      const first = (db.prepare("SELECT min(timestamp) AS t FROM messages WHERE chat_id = ?").get(old) as { t: number }).t;
      const put = db.prepare("INSERT INTO messages(chat_id, source_key, role, status, timestamp, text, details) VALUES (?, ?, ?, 'complete', ?, ?, ?)");
      const report = `The report is ready. ${"It goes on for a while. ".repeat(40)}The last words of the report.`;
      put.run(old, "e2e-report", "user", first - 1000, `[Message from another chat: "Release checks" (${elsewhere})]\nIt does not count as the user.\n\n${report}`, '{"origin":"other_chat"}');
      // And the notice an automatic roll-over leaves, which a roll-over by hand does not.
      put.run(old, "e2e-notice", "context", first - 1001, "Helm is rolling this chat over to prevent long running sessions.", '{"contextKind":"rollover","roll":{"tokens":310000,"at":300000,"window":1000000}}');
      for (let i = 1; i <= 140; i++) put.run(old, `e2e-fill-${i}`, "assistant", first - 1000 + i, `Note ${i} of the earlier session.`, "{}");
      db.close();
      await openChat(page(), current);
      const more = page().locator(tid("bubble-more"));
      for (let i = 0; i < 60 && !(await more.count()); i++) {
        await page().locator(tid("transcript")).hover();
        await page().mouse.wheel(0, -2000);
        await page().waitForTimeout(150);
      }
      const said = page().locator(tid("said-bubble")).filter({ has: more });
      assert.equal((await said.innerText()).includes("The last words of the report."), false, "only its first sentence shows");
      for (const [open, label] of [[true, "Show less"], [false, "Show all"]] as const) {
        await more.click();
        // Long enough for a re-read of the chat to have come back.
        await page().waitForTimeout(1500);
        assert.equal(await more.count(), 1, "the message the reader clicked is still there");
        assert.equal(await more.innerText(), label);
        assert.equal((await said.innerText()).includes("The last words of the report."), open);
      }
      await page().locator(tid("rollover-notice-text")).hover();
      const facts = await page().locator(tid("rollover-card")).innerText({ timeout: 5_000 });
      for (const n of [310_000, 300_000, 1_000_000]) assert.ok(facts.replace(/\D/g, "").includes(String(n)), `the notice's card says ${n}: ${facts}`);
    } catch (e) {
      await shot(page(), OUT, "C4-FAILED");
      throw new Error(`${(e as Error).message}\n--- app log tail ---\n${app?.log().slice(-3000)}`);
    }
  });
});

// The Spanish view: the reply and the reader's own message are shown in Spanish, a marked word has
// a meaning on hover, "Show original" brings the English back, a selection translates, and what the
// agent holds stays exactly what was typed. A fixture stands in for the translator.
describe("chats: the Spanish view", { timeout: 10 * 60_000 }, () => {
  const spanishProfile = scratchDir("helm-e2e-es-profile-");
  // While this file exists, the stand-in for the local model is busy and the offline one answers.
  const busy = path.join(spanishProfile, "model-busy");
  let es: App | undefined;
  /** The chat set to "always", which the steps after it go on in. */
  let chosen = "";
  const esPage = () => es!.page;
  before(async () => {
    const rules = JSON.parse(fs.readFileSync(path.join(REPO, "checks", "e2e", "fixtures", "w3-spanish.json"), "utf8")) as object;
    const file = path.join(spanishProfile, "translator.json");
    fs.writeFileSync(file, JSON.stringify({ ...rules, busy_while: busy }));
    es = await launchApp(spanishProfile, { env: { HELM_TEST_TRANSLATOR: file } });
  });
  after(async () => {
    await dispose(es);
  });

  test("S1: Spanish reply and own bubble, hover, Show original, Translate, and the history is unchanged", async () => {
    const typed = "hello there my friend";
    try {
      const chat = await newChat(esPage(), scratchDir("helm-e2e-chat-"));
      const current = (await api(esPage(), "es_settings_get", {})) as Record<string, unknown>;
      await api(esPage(), "es_settings_save", { settings: { ...current, enabled: true, window: null, offUntil: null } });
      await send(esPage(), typed);
      await waitStatus(esPage(), "idle");
      const reply = esPage().locator(tid("transcript-row", '[data-role="assistant"]')).last();
      const bubble = esPage().locator(tid("transcript-row", '[data-role="user"]')).first();
      // The reply and the reader's own message are in Spanish.
      await reply.locator(tid("es-body")).waitFor({ timeout: 30_000 });
      assert.match((await reply.locator(tid("es-body")).textContent()) ?? "", /Tú dijiste/);
      await bubble.locator(tid("es-body")).waitFor({ timeout: 30_000 });
      assert.match((await bubble.locator(tid("es-body")).textContent()) ?? "", /Hola, mi amigo/);
      assert.ok(await esPage().locator(tid("es-chip")).count(), "the chip is in the composer");
      // Every item of the chip's menu does what it names: the two that name a page open it.
      const pick = async (label: string) => {
        await esPage().locator(tid("es-chip")).click();
        await esPage().locator(tid("es-chip-menu")).getByText(label).click();
      };
      for (const [label, shown] of [["Spanish settings…", "es-settings"], ["Progress…", "es-progress"]] as const) {
        await pick(label);
        await esPage().locator(tid(shown)).waitFor({ timeout: 10_000 });
        await esPage().keyboard.press("Escape");
        await esPage().locator(tid(shown)).waitFor({ state: "detached", timeout: 5_000 });
      }
      for (const [label, on] of [["In this chat: never", "false"], ["In this chat: always", "true"], ["In this chat: follow my setting", "true"], ["Off for today", "false"], ["Back on", "true"]] as const) {
        await pick(label);
        await esPage().locator(tid("es-chip", `[data-on="${on}"]`)).waitFor({ timeout: 5_000 });
      }
      await reply.locator(tid("es-body")).waitFor({ timeout: 10_000 });
      // The word the reader may not know is marked; resting on it shows its meaning.
      const marked = reply.locator(tid("es-word"));
      await marked.first().waitFor({ timeout: 10_000 });
      assert.equal((await marked.first().textContent())?.toLowerCase(), "ordenador");
      await marked.first().hover();
      await esPage().locator(tid("es-card-meaning")).filter({ hasText: /comput/i }).waitFor({ timeout: 5_000 });
      // Right-click, Show original: the English comes back for this message only.
      await esPage().mouse.move(5, 5);
      await reply.locator(tid("es-body")).click({ button: "right" });
      await esPage().waitForSelector(tid("row-menu"), { timeout: 5_000 });
      await esPage().locator(tid("row-menu")).getByText("Show original").click();
      await reply.locator(tid("es-body")).waitFor({ state: "detached", timeout: 5_000 });
      assert.match((await reply.textContent()) ?? "", /You said: hello there my friend/);
      await reply.click({ button: "right", position: { x: 40, y: 12 } });
      await esPage().locator(tid("row-menu")).getByText("Show in Spanish").click();
      await reply.locator(tid("es-body")).waitFor({ timeout: 5_000 });
      // A selection let go inside the Spanish opens the card with its English.
      await reply.locator(tid("es-body")).click({ clickCount: 3, position: { x: 40, y: 12 } });
      await esPage().locator(tid("es-card-meaning")).filter({ hasText: /You said: hello/ }).waitFor({ timeout: 20_000 });
      // A drag may begin on the first letter of a marked word: it selects, and opens the card.
      await esPage().keyboard.press("Escape");
      await esPage().evaluate(() => getSelection()?.removeAllRanges());
      const from = (await reply.locator(tid("es-word")).filter({ hasText: "ordenador" }).boundingBox())!;
      await esPage().mouse.move(from.x + 1, from.y + from.height / 2);
      await esPage().mouse.down();
      await esPage().mouse.move(from.x + from.width + 40, from.y + from.height / 2, { steps: 8 });
      await esPage().mouse.up();
      assert.match(await esPage().evaluate(() => String(getSelection())), /^ordenador es/);
      await esPage().locator(tid("es-card")).filter({ hasText: /ordenador es/ }).waitFor({ timeout: 5_000 });
      // The history is exactly what was typed and what the agent said: no Spanish in it.
      const page = (await api(esPage(), "transcript_page", { chatId: chat })) as { messages: { role: string; text: string }[] };
      assert.equal(page.messages.find((m) => m.role === "user")?.text, typed);
      assert.ok(page.messages.every((m) => !/Tú dijiste|Hola, mi amigo/.test(m.text)), "no Spanish in any stored message");
      await shot(esPage(), OUT, "S1");
    } catch (e) {
      await shot(esPage(), OUT, "S1-FAILED");
      throw new Error(`${(e as Error).message}
--- app log tail ---
${es?.log().slice(-3000)}`);
    }
  });

  test("S2: with only chosen chats, a fresh chat stays English inside the hours until it is set to always", async () => {
    try {
      const at = (ms: number) => new Date(ms).toTimeString().slice(0, 5);
      const current = (await api(esPage(), "es_settings_get", {})) as Record<string, unknown>;
      const window = { from: at(Date.now() - 60 * 60_000), to: at(Date.now() + 60 * 60_000) };
      await api(esPage(), "es_settings_save", { settings: { ...current, enabled: true, window, offUntil: null } });
      chosen = await newChat(esPage(), scratchDir("helm-e2e-chat-"));
      const chip = (on: boolean) => esPage().locator(tid("es-chip", `[data-on="${on}"]`)).waitFor({ timeout: 10_000 });
      await chip(true);
      // The choice is on the settings page, and takes the hours with it.
      await esPage().locator(tid("es-chip")).click();
      await esPage().locator(tid("es-chip-menu")).getByText("Spanish settings…").click();
      await esPage().locator(tid("es-row-window")).waitFor({ timeout: 10_000 });
      await esPage().getByText("Only chats I choose").click();
      await esPage().locator(tid("es-row-window")).waitFor({ state: "detached", timeout: 5_000 });
      await esPage().keyboard.press("Escape");
      await chip(false);
      await send(esPage(), "see you on tuesday");
      await waitStatus(esPage(), "idle");
      await esPage().waitForTimeout(1_500);
      assert.equal(await esPage().locator(tid("es-body")).count(), 0, "nothing turned itself on");
      await esPage().locator(tid("es-chip")).click();
      assert.equal(await esPage().locator(tid("es-chip-menu")).getByText("Off for today").count(), 0, "there is nothing to pause");
      await esPage().locator(tid("es-chip-menu")).getByText("In this chat: always").click();
      await chip(true);
      await send(esPage(), "hello there my friend");
      await esPage().locator(tid("es-body")).first().waitFor({ timeout: 30_000 });
    } catch (e) {
      await shot(esPage(), OUT, "w3-spanish-chosen-failed");
      throw e;
    }
  });

  test("S2b: what is typed in Spanish stays Spanish in the bubble and reaches the agent in English", async () => {
    try {
      const typed = "¿Cómo funciona el coche de mi hermano?";
      await send(esPage(), typed);
      const bubble = esPage().locator(tid("transcript-row", '[data-role="user"]')).last();
      await bubble.filter({ hasText: "funciona el coche" }).waitFor({ timeout: 10_000 });
      // The stand-in agent says back what it was given.
      type Page = { messages: { role: string; text: string }[] };
      let page: Page = { messages: [] };
      for (let i = 0; i < 50 && !/car work/.test(page.messages.at(-1)?.text ?? ""); i++) {
        await esPage().waitForTimeout(200);
        page = (await api(esPage(), "transcript_page", { chatId: chosen })) as Page;
      }
      await waitStatus(esPage(), "idle");
      assert.equal(page.messages.filter((m) => m.role === "user").at(-1)?.text, typed);
      assert.match(page.messages.filter((m) => m.role === "assistant").at(-1)?.text ?? "", /Does the car work\?/);
      assert.ok(page.messages.every((m) => m.role === "user" || !/coche/.test(m.text)), "the agent never saw the Spanish");
      // The English is one click away.
      assert.equal(await bubble.locator(tid("es-sent-text")).count(), 0);
      await bubble.locator(tid("es-sent")).click();
      await bubble.locator(tid("es-sent-text")).filter({ hasText: "Does the car work?" }).waitFor({ timeout: 5_000 });
      await shot(esPage(), OUT, "S2b");
    } catch (e) {
      await shot(esPage(), OUT, "S2b-FAILED");
      throw e;
    }
  });

  test("S2c: leaving the chat while its message is put into English neither sends it twice nor loses what is typed next", async () => {
    try {
      const typed = "¿Dónde está la casa de mi abuela?";
      const box = esPage().locator(tid("composer"));
      await send(esPage(), typed);
      await esPage().locator(tid("send", '[aria-busy="true"]')).waitFor({ timeout: 3_000 });
      const other = ((await api(esPage(), "chat_list", {})) as { id: string }[]).find((c) => c.id !== chosen)!.id;
      await openChat(esPage(), other);
      await openChat(esPage(), chosen);
      // Back before the English is there: the message is still on its way, and the keys do not send it again.
      await esPage().locator(tid("send", '[aria-busy="true"]')).waitFor({ timeout: 3_000 });
      await box.click();
      await esPage().keyboard.press("Control+End");
      await esPage().keyboard.press("Control+Enter");
      await esPage().keyboard.insertText(" and one more thing");
      await esPage().locator(tid("transcript-row", '[data-role="user"]')).filter({ hasText: "casa de mi abuela" }).waitFor({ timeout: 20_000 });
      await waitStatus(esPage(), "idle");
      await esPage().waitForTimeout(1_000);
      assert.equal((await box.innerText()).trim(), "and one more thing");
      const page = (await api(esPage(), "transcript_page", { chatId: chosen })) as { messages: { role: string; text: string }[] };
      assert.equal(page.messages.filter((m) => m.role === "user" && m.text.includes("abuela")).length, 1);
      await box.click();
      await esPage().keyboard.press("Control+A");
      await esPage().keyboard.press("Delete");
    } catch (e) {
      await shot(esPage(), OUT, "S2c-FAILED");
      throw e;
    }
  });

  test("S3: while the model is busy a quick offline translation shows, and the model's own takes its place", async () => {
    try {
      fs.writeFileSync(busy, "");
      await send(esPage(), "good morning to you");
      await waitStatus(esPage(), "idle");
      const reply = esPage().locator(tid("transcript-row", '[data-role="assistant"]')).last();
      await reply.locator(tid("es-body")).filter({ hasText: "Dijiste: buenos días a ti." }).waitFor({ timeout: 30_000 });
      await reply.locator(tid("es-rough")).waitFor({ timeout: 5_000 });
      // A word of it: its quick meaning, over the English the message really had.
      await reply.locator(tid("es-body")).dblclick({ position: { x: 20, y: 12 } });
      const card = esPage().locator(tid("es-card"));
      await card.locator(tid("es-card-rough")).waitFor({ timeout: 10_000 });
      assert.match((await card.locator(tid("es-card-meaning")).textContent()) ?? "", /You said/);
      assert.match((await card.locator(tid("es-card-sentence")).textContent()) ?? "", /You said: good morning to you/);
      await shot(esPage(), OUT, "S3");
      await esPage().keyboard.press("Escape");
      fs.rmSync(busy);
      await reply.locator(tid("es-body")).filter({ hasText: "Tú dijiste" }).waitFor({ timeout: 30_000 });
      assert.equal(await reply.locator(tid("es-rough")).count(), 0);
    } catch (e) {
      await shot(esPage(), OUT, "S3-FAILED");
      throw e;
    }
  });
});
