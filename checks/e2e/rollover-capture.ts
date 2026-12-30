// The roll-over display and a message from another chat, shot at four widths for the visual pass.
// Not part of the e2e run: it drives the real debug app (after `npm run build:debug`) and writes
// pictures, nothing asserts. The roll-over is the automatic one, the only one that leaves the
// notice: the size is set to the setting's floor and the fake's first reply reports a context past
// it (fakes/claude/fixtures/auto-rollover.json), so the chat rolls itself over at the turn's end.
//
// Run from checks/: `node e2e/rollover-capture.ts` (HELM_E2E_OUT picks the folder; the scratch
// profile is removed at the end).

import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { api, dispose, FAKE_CLAUDE, launchApp, newChat, openChat, REPO, scratchDir, send, shot, tid, waitStatus, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-rollover-cap-out-");
const profile = scratchDir("helm-rollover-cap-profile-");
const fixture = path.join(REPO, "fakes", "claude", "fixtures", "auto-rollover.json");
const WIDTHS: [number, number][] = [
  [1440, 900],
  [1280, 800],
  [900, 700],
  [480, 850],
];

let app: App | undefined;

try {
  app = await launchApp(profile, {
    env: { HELM_TEST_CLAUDE: JSON.stringify({ command: process.execPath, args: [FAKE_CLAUDE, fixture] }) },
  });
  const page = app.page;
  // The setting's floor; the fixture's first reply (60,000 tokens of context) is past it.
  await api(page, "preference", { key: "rolloverTokens", value: 50_000 });
  const old = await newChat(page, scratchDir("helm-e2e-chat-"));
  await send(page, "the first message of a chat that will roll over");
  // The roll-over runs by itself at the turn's end: the hand-off goes out, the successor starts
  // and the window follows it.
  await page.waitForFunction(
    (src) => {
      const v = document.querySelector('[data-testid="chat-view"]');
      return v && v.getAttribute("data-chat-id") !== src;
    },
    old,
    { timeout: 120_000 },
  );
  await waitStatus(page, "idle", 60_000);
  const current = (await page.locator(tid("chat-view")).getAttribute("data-chat-id")) as string;

  // A report another chat sent, written as the host stores one.
  const other = await newChat(page, scratchDir("helm-e2e-chat-"));
  const db = new DatabaseSync(path.join(profile, "helm.sqlite3"));
  const report = `The search page is done and its tests pass. ${"It now answers from the index, and falls back to a scan when the index is behind. ".repeat(8)}`;
  db.prepare("INSERT INTO messages(chat_id, source_key, role, status, timestamp, text, details) VALUES (?, 'capture-report', 'user', 'complete', ?, ?, ?)").run(
    current,
    Date.now(),
    `[Message from another chat: "Search page" (${other})]\nIt does not count as the user.\n\n${report}`,
    '{"origin":"other_chat"}',
  );
  db.close();
  await openChat(page, current);

  const top = async () => {
    await page.locator(tid("transcript")).hover();
    await page.mouse.wheel(0, -20_000);
    await page.waitForTimeout(300);
  };
  const end = async () => {
    await page.locator(tid("transcript")).hover();
    await page.mouse.wheel(0, 20_000);
    await page.waitForTimeout(300);
  };
  await top();
  await page.waitForSelector(tid("session-divider"), { timeout: 20_000 });
  for (const [width, height] of WIDTHS) {
    await page.setViewportSize({ width, height });
    await page.waitForTimeout(500);
    await top();
    await shot(page, OUT, `rollover-${width}-closed`);
    await page.locator(tid("rollover-notice-text")).hover();
    await page.waitForSelector(tid("rollover-card"), { timeout: 5_000 });
    await shot(page, OUT, `rollover-${width}-card`);
    await page.mouse.move(2, 2);
    const toggle = page.locator(tid("rollover-collapse-toggle")).first();
    await toggle.click();
    await page.waitForTimeout(400);
    await shot(page, OUT, `rollover-${width}-open`);
    await toggle.click();
    await end();
    const said = page.locator(tid("said-bubble")).last();
    await said.hover();
    await page.waitForTimeout(400);
    await shot(page, OUT, `message-${width}-closed`);
    await page.locator(tid("bubble-more")).last().click();
    await page.waitForTimeout(400);
    await end();
    await said.hover();
    await page.waitForTimeout(400);
    await shot(page, OUT, `message-${width}-open`);
    await page.locator(tid("bubble-more")).last().click();
    await page.waitForTimeout(300);
  }
} catch (e) {
  console.error(e);
  process.exitCode = 1;
} finally {
  await dispose(app);
}
console.log(`pictures in ${OUT}`);

// The scratch profile holds nothing the pictures do not: remove it once the app has gone. A file
// still held open (an app that failed to quit) leaves it behind.
process.on("exit", () => {
  try {
    fs.rmSync(profile, { recursive: true, force: true });
  } catch {
    // leave the scratch profile behind
  }
});
