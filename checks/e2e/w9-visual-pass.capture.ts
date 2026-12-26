// Design shots of the four screens the 3.0.1 line adds — the Queue's two tabs, the Tasks
// overview, the Pages covers and the Library gallery — at three window widths, for a person to
// judge the layout by eye. It asserts nothing but that each screen rendered; the pictures are the
// point, and the layout notes go to whoever asked for them.
//
// Deliberately not part of `npm run e2e` (whose glob is e2e/*.e2e.ts): it writes pictures for a
// review, and its timing leans on the hub's mirror and the build queue's minute look, so it would
// only add a slow, occasionally restless run to the gate. Run it by hand:
//
//   npm run dev -w ui          (at the root; the served UI must be the same tree as the binaries)
//   HELM_EXE=<helm.exe> HELM_E2E_HUB_EXE=<helm-hub.exe> HELM_E2E_OUT=<folder> \
//     node --test e2e/w9-visual-pass.capture.ts          (in checks/)
//
// HELM_E2E_OUT defaults to a scratch folder. Shots are named <screen>-<width>.png, the Queue's To
// build tab as queue-build-<width>.png. Each screen is opened at the first width and stays open
// across the three: the sidebar hides by itself in a frame under 900 px, which is the layout a
// narrow window shows, and the place covers the window there.
//
// What is seeded: two folder projects holding four pinned pages (one of every cover kind); three
// features in the build line, the last held, so its row shows a held state; six pictures and two
// files shared the way a phone's share sheet shares them; and one chat working, so the Queue's
// Chats tab has a Working row. The build queue's look comes round every minute and starts the
// front waiting feature, so the Queue is captured first and right after its seeding; a row may
// still change state between two widths, which is a real state of the screen.

import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import zlib from "node:zlib";
import { after, before, describe, test } from "node:test";
import { startFakeBoard, type FakeBoard } from "../../fakes/board/server.ts";
import { api, dispose, launchApp, newChat, REPO, scratchDir, send, shot, tid, waitBoardSync, type App } from "./harness.ts";

const HUB_EXE =
  process.env.HELM_E2E_HUB_EXE ?? path.join(REPO, "hub", "target", "debug", process.platform === "win32" ? "helm-hub.exe" : "helm-hub");
// Made-up test tokens, used only between this run's own processes. The line's token carries peer
// as a production PC's does (the Library needs it); the phone token is the voice one a share
// sheet uses.
const LINE = "shots-line-token-0123456789abcdefgh";
const PHONE = "shots-phone-token-0123456789abcdefghij";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-301-shots-");
const profile = scratchDir("helm-301-profile-");
const work = scratchDir("helm-301-work-");
let app: App | undefined;
let hub: ChildProcess | undefined;
let hubLog = "";
let hubUrl = "";
let board: FakeBoard | undefined;
const page = () => app!.page;
type Json = Record<string, any>;

/** The widths to shoot, widest first: the screen is opened at the first and stays open across all. */
const WIDTHS: { w: number; h: number }[] = [
  { w: 1440, h: 900 },
  { w: 768, h: 1000 },
  { w: 480, h: 850 },
];

const captured: string[] = [];

async function freePort(): Promise<number> {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const p = (s.address() as net.AddressInfo).port;
      s.close(() => resolve(p));
    });
  });
}

async function until<T>(what: string, f: () => T | undefined | Promise<T | undefined>, ms = 30_000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const v = await f();
    if (v !== undefined && v !== null && v !== false) return v as T;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}; hub log: ${hubLog.slice(-2000)}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

/** One file shared the way a phone's share sheet shares it: the bytes with a base64url description. */
async function share(clientId: string, name: string, mime: string, bytes: Buffer, caption: string): Promise<string> {
  const meta = Buffer.from(JSON.stringify({ clientId, part: "original", name, caption })).toString("base64url");
  const r = await fetch(`${hubUrl}/library/upload`, {
    method: "POST",
    headers: { authorization: `Bearer ${PHONE}`, "content-type": mime, "x-library-meta": meta },
    body: bytes,
  });
  const body = (await r.json()) as Json;
  assert.equal(r.status, 201, JSON.stringify(body));
  const id = body.item?.id;
  assert.ok(typeof id === "string" && id.length > 0, "the item has an id");
  return id;
}

// ---- the pictures the Library shows ----------------------------------------------------------

let crcTable: Int32Array | undefined;
function crc32(buf: Buffer): number {
  const t = (crcTable ??= (() => {
    const t = new Int32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
      t[n] = c;
    }
    return t;
  })());
  let c = ~0;
  for (const b of buf) c = t[(c ^ b) & 0xff]! ^ (c >>> 8);
  return ~c >>> 0;
}

function chunk(type: string, data: Buffer): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([len, body, crc]);
}

/** A two-colour gradient picture, so the gallery has something to show in its tiles and covers. */
function gradientPng(w: number, h: number, from: readonly [number, number, number], to: readonly [number, number, number]): Buffer {
  const raw = Buffer.alloc(h * (1 + w * 3));
  let o = 0;
  for (let y = 0; y < h; y++) {
    raw[o++] = 0; // every scanline unfiltered
    for (let x = 0; x < w; x++) {
      const t = (x / (w - 1) + y / (h - 1)) / 2;
      for (let c = 0; c < 3; c++) raw[o++] = Math.round(from[c]! + (to[c]! - from[c]!) * t);
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // truecolour
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", zlib.deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

const PICTURES: [name: string, caption: string, from: [number, number, number], to: [number, number, number]][] = [
  ["sunset-ridge.png", "the sunset from the trail", [255, 138, 92], [96, 42, 110]],
  ["meadow.png", "the garden in spring", [126, 196, 96], [34, 88, 72]],
  ["ocean.png", "the lake at noon", [96, 168, 232], [24, 48, 112]],
  ["dusk.png", "the hills after rain", [198, 128, 208], [58, 36, 96]],
  ["amber.png", "lamp light on the desk", [238, 188, 92], [148, 66, 40]],
  ["slate.png", "the morning fog", [156, 176, 196], [52, 62, 84]],
];

// ---- navigation ------------------------------------------------------------------------------

/** The More menu's entry for each tile: the tile's own title (ui/src/sidebar/SidebarTop.tsx),
 *  short enough to match a substring of the menu's label, badge or no badge. */
const MENU_LABEL: Record<string, string> = {
  "nav-queue": "Chats waiting for a place to open",
  "nav-tasks": "Tasks",
  "nav-pages": "Pages",
  "nav-library": "Library: pictures and files",
};

/** Opens a place the way its tile does: the tile where it fits in the row, else through More. In
 *  a frame under 900 px the sidebar hides by itself, so the top bar's toggle comes first. */
async function openPlace(navId: string): Promise<void> {
  const shown = async (): Promise<boolean> => {
    const tile = page().locator(tid(navId));
    return (await tile.count()) > 0 && (await tile.first().isVisible().catch(() => false));
  };
  if (!(await shown())) {
    const show = page().locator(tid("show-sidebar"));
    if ((await show.count()) > 0 && (await show.first().isVisible().catch(() => false))) {
      await show.first().click();
      await page().waitForTimeout(350);
    }
  }
  if (await shown()) {
    await page().locator(tid(navId)).first().click();
  } else {
    await page().click(tid("tile-more"));
    await page().locator(tid("tile-more-menu")).getByText(MENU_LABEL[navId]!).first().click();
  }
}

async function closePlace(): Promise<void> {
  await page().click(tid("place-close"));
  await page().waitForTimeout(300);
}

/** Resizes to each width in turn and shoots the open screen. The reflow and any thumbnails get a
 *  moment; the sidebar's own fitting follows the frame on its own. */
async function captureWidths(name: string, settleMs = 500): Promise<void> {
  for (const { w, h } of WIDTHS) {
    await page().setViewportSize({ width: w, height: h }).catch(() => undefined);
    await page().waitForTimeout(settleMs);
    await shot(page(), OUT, `${name}-${w}`);
    captured.push(`${name}-${w}`);
    process.stderr.write(`w9: shot ${name}-${w}\n`);
  }
}

// ---- the run ----------------------------------------------------------------------------------

describe("the four 3.0.1 screens, shot at three widths", { timeout: 10 * 60_000 }, () => {
  before(async () => {
    const step = (s: string) => process.stderr.write(`w9: ${s}\n`);
    step("starting the fake board");
    board = await startFakeBoard();
    const port = await freePort();
    hubUrl = `http://127.0.0.1:${port}`;
    step(`starting the hub on ${hubUrl}`);
    hub = spawn(HUB_EXE, ["serve"], {
      env: {
        ...process.env,
        HUB_DB: path.join(scratchDir("helm-301-hub-"), "hub.db"),
        HUB_BIND: `127.0.0.1:${port}`,
        HUB_TOKENS: `helm-line:${LINE}:relay+peer,phone:${PHONE}:voice`,
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    hub.stdout?.on("data", (d: Buffer) => (hubLog = (hubLog + d.toString()).slice(-20_000)));
    hub.stderr?.on("data", (d: Buffer) => (hubLog = (hubLog + d.toString()).slice(-20_000)));
    hub.on("error", (e: Error) => (hubLog += `hub error: ${e.message}\n`));
    // The app reaches for the line as it starts: give the hub a moment to bind before it does.
    await until(
      "the hub to bind",
      async () => {
        const up = await new Promise<boolean>((resolve) => {
          const s = net.connect({ port, host: "127.0.0.1" });
          s.once("connect", () => { s.destroy(); resolve(true); });
          s.once("error", () => { s.destroy(); resolve(false); });
        });
        return up ? true : undefined;
      },
      15_000,
    );
    step("launching the app");
    app = await launchApp(profile, {
      env: {
        HELM_TEST_STANDUP_URL: board.url,
        HELM_TEST_STANDUP_TOKEN: board.token,
        HELM_TEST_RELAY_URL: `ws://127.0.0.1:${port}/relay`,
        HELM_TEST_RELAY_TOKEN: LINE,
      },
    });
    // The Library waits for the line: it is what carries the phone's shares here.
    await until("the line to come up", async () => {
      const v = (await api(app!.page, "relay_connection_get", {})) as Json;
      return v.state === "online" ? true : undefined;
    }, 60_000);
    step("syncing the board");
    await waitBoardSync(app!.page);
    step("seeding the screens");
    await seed();
    step("starting the working chat");
    await startWorkingChat();
    step("ready");
  });

  after(async () => {
    await dispose(app);
    hub?.kill();
    await board?.close();
    process.stderr.write(`w9: ${captured.length} shots in ${OUT}\n`);
    // Something the app or its workers leave behind can keep this process's loop alive after the
    // clean-up above (the run has been seen to linger for minutes with every shot already taken).
    // A normal run ends the moment its loop empties; this only ends a lingering one, with the
    // outcome the run earned — the reporter has the results by now either way.
    setTimeout(() => process.exit(process.exitCode ?? 0), 2_000);
  });

  /** Everything the four screens show, put in place before the first shot. */
  async function seed(): Promise<void> {
    // Two folder projects, each holding pages, so the Pages place draws two groups.
    const web = path.join(work, "website");
    const notes = path.join(work, "notes");
    fs.mkdirSync(web, { recursive: true });
    fs.mkdirSync(notes, { recursive: true });
    await api(page(), "project_create", { name: "Website", path: web });
    await api(page(), "project_create", { name: "Notes", path: notes });

    // Four pinned pages, one of every cover kind: a chart, a calendar, tiles and lines.
    const pins: [dir: string, file: string, title: string][] = [
      [web, "usage-dashboard.html", "Usage dashboard"],
      [web, "team-rota.html", "Team rota"],
      [notes, "meeting-notes.html", "Meeting notes"],
      [notes, "design-gallery.html", "Design gallery"],
    ];
    for (const [dir, file, title] of pins) {
      const p = path.join(dir, file);
      fs.writeFileSync(p, `<!doctype html><html><head><title>${title}</title></head><body><h1>${title}</h1></body></html>`);
      await api(page(), "page_pin", { path: p, title });
    }

    // Three features in the build line, the last held, so the To build tab shows its states.
    const builds: [title: string, brief: string, hold?: boolean][] = [
      ["Weekly usage report", "Pull the week's numbers into the usage dashboard page."],
      ["Dark mode pass", "Check every screen in the dark theme and fix what the light eye missed."],
      ["Backup reminder", "A weekly nudge to check the hub's backups.", true],
    ];
    for (const [title, brief, hold] of builds) {
      const list = (await api(page(), "build_queue_add", { title, brief })) as Json[];
      const entry = list.find((e) => e.title === title);
      assert.ok(entry, `the build line took "${title}"`);
      if (hold) await api(page(), "build_queue_pause", { id: entry.id });
    }

    // The Library: pictures and files shared the way a phone's share sheet shares them. The hub
    // wants an id of 8 to 64 letters, digits, `_` or `-` for each share's client.
    const ids: string[] = [];
    for (const [i, [name, caption, from, to]] of PICTURES.entries()) {
      ids.push(await share(`shots-img-${i + 1}`, name, "image/png", gradientPng(320, 240, from, to), caption));
    }
    ids.push(await share("shots-doc-7", "meeting-notes.pdf", "application/pdf", Buffer.from("%PDF-1.4 the minutes of Monday"), "the minutes of Monday"));
    ids.push(await share("shots-doc-8", "shopping-list.txt", "text/plain", Buffer.from("milk\nbread\nolive oil\n"), "one more thing"));
    // The hub announces the change on the line and the mirror picks it up.
    await until(
      "the items in the mirror",
      async () => {
        const v = (await api(page(), "library_list", {})) as Json;
        const have = new Set((v.items as Json[]).map((i) => i.id));
        return ids.every((id) => have.has(id)) ? true : undefined;
      },
      90_000,
    );
  }

  /** A chat that is working, so the Queue's Chats tab has a Working row. Best effort: if the
   *  fake does not get it going, the tab shows what it shows and the shot still stands. */
  async function startWorkingChat(): Promise<void> {
    try {
      const id = await newChat(page(), scratchDir("helm-301-chat-"));
      await send(page(), "[E8-run] keep working");
      await page().waitForSelector(tid("stop"), { timeout: 20_000 });
      await api(page(), "chat_rename", { chatId: id, title: "Usage report draft" });
    } catch {
      process.stderr.write("w9: the working chat never started; the Chats tab may be empty\n");
    }
  }

  test("the Queue: its two tabs, at three widths", async () => {
    await page().setViewportSize({ width: WIDTHS[0]!.w, height: WIDTHS[0]!.h }).catch(() => undefined);
    await openPlace("nav-queue");
    await page().waitForSelector(tid("queue-panel"), { timeout: 20_000 });
    // The Chats tab first, at every width; then the To build tab, so the two stay close in time
    // (the build queue's look may move a waiting feature on to its chat between the two).
    await page().click(`${tid("queue-tabs")} [data-tab="chats"]`);
    // The store re-reads the line on a timer (every 8s), so a turn that began a moment before the
    // place opened can still be missing from the first answer on screen. Wait for the working row
    // so the shots show the tab with its content; if it never arrives, the shots still stand.
    await page()
      .waitForSelector(tid("queue-active-row"), { timeout: 15_000 })
      .catch(() => process.stderr.write("w9: no Working row appeared; the Chats tab shot empty\n"));
    await captureWidths("queue", 700);
    await page().click(`${tid("queue-tabs")} [data-tab="build"]`);
    await page().waitForSelector(tid("build-queue-add"), { timeout: 10_000 });
    await captureWidths("queue-build", 700);
    await closePlace();
  });

  test("the Tasks overview, at three widths", async () => {
    await page().setViewportSize({ width: WIDTHS[0]!.w, height: WIDTHS[0]!.h }).catch(() => undefined);
    await openPlace("nav-tasks");
    await page().waitForSelector(tid("tasks-view", '[data-loaded="true"]'), { timeout: 30_000 });
    await page().waitForFunction(() => document.querySelector('[data-testid="tasks-view"]')?.getAttribute("data-connection") === "ready", undefined, { timeout: 30_000 });
    await captureWidths("tasks");
    await closePlace();
  });

  test("the Pages covers, at three widths", async () => {
    await page().setViewportSize({ width: WIDTHS[0]!.w, height: WIDTHS[0]!.h }).catch(() => undefined);
    await openPlace("nav-pages");
    await page().waitForSelector(tid("pages-group"), { timeout: 15_000 });
    await captureWidths("pages");
    await closePlace();
  });

  test("the Library gallery, at three widths", async () => {
    await page().setViewportSize({ width: WIDTHS[0]!.w, height: WIDTHS[0]!.h }).catch(() => undefined);
    await openPlace("nav-library");
    await page().waitForSelector(tid("library-view", '[data-state="ready"][data-loaded="true"]'), { timeout: 30_000 });
    await page().waitForSelector(tid("library-overview"), { timeout: 15_000 });
    // The covers draw their pictures from the mirror; give the first width a moment longer.
    await captureWidths("library", 900);
    await closePlace();
  });
});