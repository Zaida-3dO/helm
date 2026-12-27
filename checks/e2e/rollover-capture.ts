// The roll-over display, shot at three widths for the visual pass. Not part of the e2e run: it
// drives the real debug app (after `npm run build:debug`) and writes pictures, nothing asserts.
//
// Run from checks/: `node e2e/rollover-capture.ts` (HELM_E2E_OUT picks the folder; HELM_E2E_KEEP
// is not used, the scratch profile is removed at the end).

import { api, dispose, launchApp, newChat, scratchDir, send, shot, tid, waitStatus, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-rollover-cap-out-");
const profile = scratchDir("helm-rollover-cap-profile-");
const WIDTHS: [number, number][] = [
  [900, 700],
  [1280, 800],
  [1600, 900],
];

let app: App | undefined;

try {
  app = await launchApp(profile);
  const page = app.page;
  const old = await newChat(page, scratchDir("helm-e2e-chat-"));
  await send(page, "the first message of a chat that will roll over");
  await waitStatus(page, "idle", 30_000);
  await page.waitForSelector(tid("transcript-row", '[data-role="assistant"]'), { timeout: 20_000 });
  await api(page, "chat_roll_over", { chatId: old });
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