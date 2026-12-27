// The roll-over display, shot at three widths for the visual pass. Not part of the e2e run: it
// drives the real debug app (after `npm run build:debug`) and writes pictures, nothing asserts.
// The roll-over is the automatic one — the notice only the automatic path leaves: the size is set
// to the setting's floor and the fake's first reply reports a context past it (the fixture
// fakes/claude/fixtures/auto-rollover.json), so the chat rolls itself over at the turn's end.
//
// Run from checks/: `node e2e/rollover-capture.ts` (HELM_E2E_OUT picks the folder; the scratch
// profile is removed at the end).

import fs from "node:fs";
import path from "node:path";
import { api, dispose, FAKE_CLAUDE, launchApp, newChat, REPO, scratchDir, send, shot, tid, waitStatus, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-rollover-cap-out-");
const profile = scratchDir("helm-rollover-cap-profile-");
const fixture = path.join(REPO, "fakes", "claude", "fixtures", "auto-rollover.json");
const WIDTHS: [number, number][] = [
  [900, 700],
  [1280, 800],
  [1600, 900],
];

let app: App | undefined;

try {
  app = await launchApp(profile, {
    env: { HELM_TEST_CLAUDE: JSON.stringify({ command: process.execPath, args: [FAKE_CLAUDE, fixture] }) },
  });
  const page = app.page;
  // The size the chat rolls over at: the setting's own floor, which the fixture's first reply
  // (60,000 tokens of context) is past.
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
  // The roll-over's own rows sit where the sessions meet: scroll to the top, as a reader meets it.
  await page.locator(tid("transcript")).hover();
  await page.mouse.wheel(0, -20_000);
  await page.waitForSelector(tid("session-divider"), { timeout: 20_000 });
  // The notice is the one sentence above the divider: put it in view for the shots.
  await page.locator(tid("rollover-notice")).scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  for (const [width, height] of WIDTHS) {
    await page.setViewportSize({ width, height });
    await page.waitForTimeout(400);
    console.log(`viewport innerWidth=${await page.evaluate(() => window.innerWidth)}`);
    await shot(page, OUT, `rollover-${width}-collapsed`);
    const toggle = page.locator(tid("rollover-collapse-toggle")).last();
    await toggle.click();
    await page.waitForTimeout(300);
    await shot(page, OUT, `rollover-${width}-open`);
    await toggle.click();
    await page.waitForTimeout(200);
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