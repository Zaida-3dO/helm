// Pay as you go, end to end in the real debug app, with the real Claude Code program and a stand-in
// for both services (fakes/paid): nothing is billed and no plan usage is spent, because the chat
// only ever talks to Helm's own relay. The keys are typed in Settings; a chat is put on a paid model
// and answers; the model asks for a clip and a picture; nothing is made before the card is
// approved; the finished clip plays in the chat, its note reaches the chat and the spend shows.
//
// Run: `npm run build:debug` at the root, then `npm run e2e -w checks -- --files w12-paid`.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { after, before, describe, test } from "node:test";
import { startFakePaid, type FakePaid } from "../../fakes/paid/server.ts";
import type { ReplyScript } from "../../fakes/local-model/server.ts";
import { api, dispose, launchApp, newChat, openSettings, scratchDir, send, shot, tid, waitText, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-e2e-out-");
const profile = scratchDir("helm-e2e-profile-");
const folder = scratchDir("helm-e2e-work-");
const made = scratchDir("helm-e2e-made-");
const MODEL = "openrouter/z-ai/glm-5.4";
const KEYS = { openrouter: "sk-or-made-up-for-this-check", fal: "made-up:fal-key-for-this-check" };
const start = path.join(folder, "start.png");

/** The model behind the stand-in: asks for a clip and a picture when told to, and is brief. */
function reply(request: Record<string, unknown>): string | ReplyScript {
  const messages = request.messages as { role: string; content: unknown }[];
  const last = JSON.stringify(messages.at(-1)?.content ?? "");
  if (last.includes("tool_result")) return "I have asked for them.";
  if (last.includes("2 of 2 ready")) return "They are ready.";
  if (!last.includes("make the clips")) return "Hello from the stand-in.";
  const items = [
    { model: "kling-4", prompt: "A slow pan over the harbour", startImage: start },
    { model: "seedream-5.5", prompt: "The harbour at night" },
  ];
  return { text: "Asking.", toolUse: { name: "mcp__helm__app_mcp_call", input: { name: "app_make_media", arguments: { action: "make", title: "Harbour at dawn", items } } } };
}

/** A short clip a player can play, where ffmpeg is there to make one. */
function clip(): Buffer | undefined {
  const at = path.join(folder, "clip.mp4");
  spawnSync("ffmpeg", ["-y", "-f", "lavfi", "-i", "testsrc=size=640x360:rate=12:duration=2", "-pix_fmt", "yuv420p", "-movflags", "+faststart", at], { stdio: "ignore", timeout: 60_000 });
  return fs.existsSync(at) ? fs.readFileSync(at) : undefined;
}

let fake: FakePaid;
let app: App | undefined;
const page = () => app!.page;
const posts = (at: string) => fake.requests.filter((r) => r.method === "POST" && r.path.startsWith(at));

/** Both looks of what is on the screen, dark first. */
async function looks(name: string): Promise<void> {
  for (const scheme of ["dark", "light"] as const) {
    await api(page(), "preference", { key: "appearance", value: scheme });
    await page().waitForTimeout(300);
    await shot(page(), OUT, `paid-${name}-${scheme}`);
  }
  await api(page(), "preference", { key: "appearance", value: "dark" });
}

describe("pay as you go", { timeout: 8 * 60_000 }, () => {
  before(async () => {
    fs.writeFileSync(start, picture(640, 360));
    fake = await startFakePaid({ clip: clip(), reply });
    app = await launchApp(profile, { fake: false, skipPermissions: true, env: { HELM_TEST_PAID_BASE: fake.url } });
  });
  after(async () => {
    await dispose(app);
    await fake?.close();
  });

  test("keys are typed in Settings, tried for nothing, and never come back", async () => {
    await openSettings(page(), "payg");
    await page().waitForSelector(tid("settings-payg"));
    for (const [service, key] of Object.entries(KEYS)) {
      const row = `${tid(`payg-key-${service}`)} `;
      await page().fill(row + tid("payg-key-input"), key);
      await page().click(row + tid("payg-key-save"));
      await page().click(row + tid("payg-key-test"));
      await page().waitForSelector(row + tid("payg-key-tested", '[data-ok="true"]'), { timeout: 15_000 });
    }
    const view = JSON.stringify(await api(page(), "paid_save", { outputFolder: made }));
    for (const key of Object.values(KEYS)) assert.equal(view.includes(key), false);
    assert.equal(posts("/").length, 0, "trying a key asks for nothing that costs money");
    await looks("settings");
    await page().keyboard.press("Control+Comma");
  });

  test("a chat put on a paid model answers through Helm's relay", async () => {
    const chat = await newChat(page(), folder);
    await page().click(tid("model-picker"));
    await page().click(`${tid("model-picker-pop")} ${tid("model-group-toggle", '[data-group="Pay as you go"]')}`);
    await looks("picker");
    await page().click(`${tid("model-picker-pop")} [role="option"][data-value="${MODEL}"]`);
    await page().keyboard.press("Escape");
    await send(page(), "Say hello");
    await waitText(page(), "Hello from the stand-in.", 90_000);
    const asked = posts("/openrouter/api/v1/messages");
    assert.ok(asked.length >= 1);
    for (const r of asked) {
      assert.equal(r.authorization, `Bearer ${KEYS.openrouter}`, "the relay adds the key");
      assert.equal(r.body?.model, "z-ai/glm-5.4");
      assert.equal("metadata" in (r.body ?? {}), false);
    }
    const view = (await api(page(), "paid_get", {})) as { spentUsd: number; recent: { chatId?: string }[] };
    assert.ok(view.spentUsd > 0 && view.recent[0]?.chatId === chat, JSON.stringify(view));
  });

  test("clips wait for a yes, play when they are done and are counted once", async () => {
    await send(page(), "Now make the clips");
    await page().waitForSelector(tid("allow-card"), { timeout: 90_000 });
    const card = (await page().textContent(tid("allow-card"))) ?? "";
    for (const words of ["Spend about $1.23 on 1 clip and 1 picture", "Kling 4, 5 s, 1080p, from start.png: $1.18", "Seedream 5.5, 2K: $0.05"]) assert.ok(card.includes(words), card);
    await page().waitForSelector(tid("media-card", '[data-state="waiting"]'));
    await looks("asking");
    assert.equal(posts("/fal/").length, 0, "nothing left this PC before the yes");

    await page().click(`[data-settled="true"] ${tid("allow-allow")}`);
    await page().waitForSelector(`${tid("media-card", '[data-state="making"]')} ${tid("media-item", '[data-state="making"]')}`, { timeout: 30_000 });
    await looks("making");
    fake.finish();
    await page().waitForSelector(tid("media-card", '[data-state="done"]'), { timeout: 60_000 });
    assert.equal(posts("/fal/queue/").length, 2);
    await page().waitForSelector(tid("media-picture"));
    await page().waitForFunction((s) => (document.querySelector(s) as HTMLVideoElement | null)?.readyState ?? 0, tid("media-video"), { timeout: 20_000 }).catch(() => assert.fail("the clip does not play in the chat"));
    await waitText(page(), "They are ready.", 90_000);
    await looks("done");
    assert.deepEqual(fs.readdirSync(made).sort(), ["Harbour at dawn 1.mp4", "Harbour at dawn 2.png"]);

    const view = (await api(page(), "paid_get", {})) as { spentUsd: number; reservedUsd: number; recent: { what: string; usd: number }[] };
    assert.ok(view.spentUsd > 1.22 && view.spentUsd < 1.4 && view.reservedUsd < 0.01, JSON.stringify(view));
    assert.equal(view.recent.filter((r) => r.what.startsWith("Kling 4")).length, 1);
    assert.equal(holding(KEYS.openrouter).length + holding(KEYS.fal).length, 0, "no key is readable in the profile");
  });
});

/** A plain grey PNG of this size. */
function picture(w: number, h: number): Buffer {
  const r = spawnSync("ffmpeg", ["-y", "-f", "lavfi", "-i", `color=gray:size=${w}x${h}`, "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "-"], { timeout: 60_000 });
  if (r.status === 0 && r.stdout.length > 0) return r.stdout;
  // Without ffmpeg: a header is enough for Helm's checks, and the stand-in reads no pictures.
  const size = Buffer.alloc(8);
  size.writeUInt32BE(w, 0);
  size.writeUInt32BE(h, 4);
  return Buffer.concat([Buffer.from("\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "latin1"), size, Buffer.from([8, 2, 0, 0, 0, 0, 0, 0, 0])]);
}

/** The files of the profile that hold `needle` as it was typed. */
function holding(needle: string, dir = profile): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const at = path.join(dir, e.name);
    // The web view's own store is not Helm's.
    if (e.isDirectory()) return /webview/i.test(e.name) ? [] : holding(needle, at);
    try {
      const bytes = fs.readFileSync(at);
      return bytes.includes(needle) || bytes.includes(Buffer.from(needle, "utf16le")) ? [at] : [];
    } catch {
      return [];
    }
  });
}
