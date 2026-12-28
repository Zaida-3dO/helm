// The four new screens of the 3.0.1 line, walked the way a user walks them, in one flow:
//
// - Q1  the Queue place's two tabs: nothing working or waiting on a fresh install, a feature added
//       through the form that opens inside the place, held, carried on and taken off the list;
// - T1  the Tasks overview: the four counts, what needs a person, every project with its progress,
//       and a project's card opening its tasks (the board is the read-only fake);
// - P1  the Pages place: a pinned page as a card under the project that holds its file, and the
//       "Updated" mark once its file changed since it was last on screen;
// - L1  the Library gallery: the tile's count of arrivals, what the phone sent as the newest
//       strip and the albums as covers, a list opened one level down as a grid by month, a tap
//       that enlarges a picture and shows a file's details;
// - C1  no CSP violation across all four.
//
// The Queue walk goes first on purpose: the tile row keeps its views most-recently-used and only
// the first few fit, so opening Tasks moves the Queue tile under More. The build queue is also
// walked early: the host looks at it every minute, and a waiting entry must be taken off the list
// before that look can start its chat.
//
// Run: `npm run build:debug` at the root and a hub build, then `node --test
// e2e/w8-screens.e2e.ts` in checks/ (or `npm run e2e -w checks`). HELM_E2E_HUB_EXE overrides the
// hub binary.

import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import net from "node:net";
import path from "node:path";
import fs from "node:fs";
import { after, before, describe, test } from "node:test";
import { startFakeBoard, type FakeBoard } from "../../fakes/board/server.ts";
import { api, dispose, launchApp, REPO, scratchDir, shot, tid, waitBoardSync, type App } from "./harness.ts";

const HUB_EXE =
  process.env.HELM_E2E_HUB_EXE ?? path.join(REPO, "hub", "target", "debug", process.platform === "win32" ? "helm-hub.exe" : "helm-hub");
// Made-up test tokens, used only between this test's own processes. The line's token carries peer
// as a production PC's does (the Library needs it); the phone token is the voice one a share
// sheet uses.
const LINE = "e2e-line-token-0123456789abcdefgh";
const PHONE = "e2e-phone-token-0123456789abcdefghij";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-e2e-out-");
const profile = scratchDir("helm-e2e-profile-");
const work = scratchDir("helm-e2e-work-");
let app: App | undefined;
let hub: ChildProcess | undefined;
let hubLog = "";
let hubUrl = "";
let board: FakeBoard | undefined;
const page = () => app!.page;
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

describe("the 3.0.1 screens: queue tabs, tasks overview, pages covers and the library gallery", { timeout: 10 * 60_000 }, () => {
  before(async () => {
    board = await startFakeBoard();
    const port = await freePort();
    hubUrl = `http://127.0.0.1:${port}`;
    hub = spawn(HUB_EXE, ["serve"], {
      env: {
        ...process.env,
        HUB_DB: path.join(scratchDir("helm-e2e-hub-"), "hub.db"),
        HUB_BIND: `127.0.0.1:${port}`,
        HUB_TOKENS: `helm-line:${LINE}:relay+peer,phone:${PHONE}:voice`,
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    hub.stdout?.on("data", (d: Buffer) => (hubLog = (hubLog + d.toString()).slice(-20_000)));
    hub.stderr?.on("data", (d: Buffer) => (hubLog = (hubLog + d.toString()).slice(-20_000)));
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
  });
  after(async () => {
    await dispose(app);
    hub?.kill();
    await board?.close();
  });

  test("Q1: the Queue place: its two tabs, a feature added from the form, held, carried on and taken off", async () => {
    try {
      // A folder project to build in: the form only offers places with a folder.
      await api(page(), "project_create", { name: "E2E project", path: work });
      await page().click(tid("nav-queue"));
      await page().waitForSelector(tid("queue-panel"), { timeout: 20_000 });
      // Two tabs, the Chats one open; on a fresh install nothing is working or waiting.
      const chats = page().locator(`${tid("queue-tabs")} [data-tab="chats"]`);
      const build = page().locator(`${tid("queue-tabs")} [data-tab="build"]`);
      assert.equal(await chats.count(), 1);
      assert.equal(await build.count(), 1);
      assert.equal(await chats.getAttribute("aria-selected"), "true");
      assert.equal(await page().locator(tid("queue-row")).count(), 0);
      assert.equal(await page().locator(tid("queue-active-row")).count(), 0);
      // The To build tab: the line is empty, and Add opens the form inside the place.
      await build.click();
      assert.equal(await build.getAttribute("aria-selected"), "true");
      await page().waitForSelector(tid("build-queue-add"), { timeout: 10_000 });
      assert.equal(await page().locator(tid("build-queue-row")).count(), 0);
      await page().click(tid("build-queue-add"));
      await page().waitForSelector(tid("build-queue-form"), { timeout: 10_000 });
      // A name and something to build are needed before the form can add.
      const save = page().locator(tid("build-queue-add-save"));
      assert.ok(await save.isDisabled());
      await page().fill(tid("build-queue-add-title"), "E2E build feature");
      assert.ok(await save.isDisabled(), "a name alone is not enough");
      await page().fill(tid("build-queue-add-brief"), "A small feature, built in its own chat.");
      assert.ok(!(await save.isDisabled()));
      await save.click();
      // The form closes and the feature stands in the line, waiting its turn.
      await page().waitForSelector(tid("build-queue-form"), { state: "detached", timeout: 10_000 });
      const row = page().locator(tid("build-queue-row"));
      await row.waitFor({ timeout: 10_000 });
      assert.equal(await row.count(), 1);
      assert.equal(await row.getAttribute("data-state"), "waiting");
      assert.ok((await row.getAttribute("data-entry-id"))?.length > 0);
      assert.ok(((await row.textContent()) ?? "").includes("E2E build feature"));
      // Hold it, then carry it on.
      await row.locator(tid("build-queue-hold")).click();
      await page().waitForFunction(
        () => document.querySelector('[data-testid="build-queue-row"]')?.getAttribute("data-state") === "paused",
        undefined,
        { timeout: 10_000 },
      );
      await page().click(tid("build-queue-resume"));
      await page().waitForFunction(
        () => document.querySelector('[data-testid="build-queue-row"]')?.getAttribute("data-state") === "waiting",
        undefined,
        { timeout: 10_000 },
      );
      // Take it off the list for good.
      const id = (await row.getAttribute("data-entry-id"))!;
      await api(page(), "build_queue_remove", { id });
      await page().waitForSelector(tid("build-queue-row"), { state: "detached", timeout: 10_000 });
      await page().click(tid("place-close"));
    } finally {
      await shot(page(), OUT, "w8-queue");
    }
  });

  test("T1: the Tasks overview: four counts, what needs a person, and a project's card into its tasks", async () => {
    try {
      await waitBoardSync(page());
      // With the board connected, Tasks sits in the More menu at the default sidebar width.
      await page().click(tid("tile-more"));
      await page().locator(tid("tile-more-menu")).getByText("Tasks").click();
      await page().waitForSelector(tid("tasks-view", '[data-loaded="true"]'), { timeout: 30_000 });
      assert.equal(await page().getAttribute(tid("tasks-view"), "data-connection"), "ready");
      const stats = await page().$$eval(tid("tasks-stat"), (els) => els.map((e) => e.textContent?.replace(/\s+/g, " ").trim()));
      assert.equal(stats.length, 4);
      assert.deepEqual(stats.slice(0, 3), ["1Need you", "2In progress", "32To do"]);
      assert.ok(stats[3]!.includes("Done this week"), stats[3]);
      const overview = (await page().textContent(tid("tasks-overview"))) ?? "";
      assert.ok(overview.includes("Waiting on the logo files"), "what needs a person is on the overview");
      assert.ok(overview.includes("Projects"));
      // A project's card opens its tasks, as tabs over one list or as four columns; Back returns.
      const card = page().locator(tid("tasks-project", ':has([data-project-id="fb-desktop"])'));
      assert.ok((await card.count()) > 0, "the board's project has a card");
      await card.first().click();
      await page().waitForSelector(tid("tasks-column"), { timeout: 15_000 });
      assert.ok(
        (await page().locator(tid("tasks-tabs")).count()) + (await page().locator(tid("tasks-board")).count()) > 0,
        "the project's tasks draw as tabs or as four columns",
      );
      await page().click(tid("place-back"));
      await page().waitForSelector(tid("tasks-overview"), { timeout: 10_000 });
      await page().click(tid("place-close"));
      assert.deepEqual(board!.violations, [], "Tasks only reads the board");
      assert.ok(board!.requests.every((r) => r.authorized), "every request carried the token");
    } finally {
      await shot(page(), OUT, "w8-tasks");
    }
  });

  test("P1: the Pages place: a pinned page as a card under its project, and the Updated mark", async () => {
    try {
      const html = path.join(work, "e2e-dashboard.html");
      fs.writeFileSync(html, "<!doctype html><html><head><title>Usage dashboard</title></head><body><h1>Usage dashboard</h1></body></html>");
      const pinned = (await api(page(), "page_pin", { path: html, title: "Usage dashboard" })) as Json;
      const pageId = pinned.page?.id;
      assert.ok(typeof pageId === "string" && pageId.length > 0);
      await page().click(tid("nav-pages"));
      await page().waitForSelector(tid("pages-group"), { timeout: 15_000 });
      // The card sits under the project that holds its file.
      assert.ok(((await page().locator(tid("pages-group")).first().textContent()) ?? "").includes("E2E project"));
      const card = page().locator(tid("pages-card"));
      assert.equal(await card.count(), 1);
      const cardText = (await card.textContent()) ?? "";
      assert.ok(cardText.includes("Usage dashboard"), cardText);
      // The freshly pinned page does not say Updated: the pin is the moment it counts as seen,
      // and the mark appears only once its file has really changed.
      assert.ok(!cardText.includes("Updated"), `the fresh pin reads as Updated: ${cardText}`);
      // Opening the card shows the page as a tab beside the chat: the page is on screen, and that
      // is looking at it.
      await card.locator(tid("pages-row")).click();
      await page().waitForSelector(tid("page-frame-root"), { timeout: 15_000 });
      // The page stands as a tab of its own over the place; the panel's Back returns to it.
      await page().click(tid("panel-back"));
      await page().waitForSelector(tid("pages-group"), { timeout: 15_000 });
      // Nothing has changed since it was on screen, so the card does not say it has.
      const seen = await until(
        "the card to stop saying Updated",
        async () => {
          const t = (await card.textContent()) ?? "";
          return t.includes("Updated") ? undefined : t;
        },
        15_000,
      );
      assert.ok(!seen.includes("Updated"), seen);
      // Its file changes, and the place says so when it is read again.
      await page().click(tid("place-close"));
      fs.appendFileSync(html, "\n<!-- changed since it was last on screen -->\n");
      await page().click(tid("nav-pages"));
      await page().waitForSelector(tid("pages-group"), { timeout: 15_000 });
      const fresh = await until(
        "the card to say Updated",
        async () => {
          const t = (await card.textContent()) ?? "";
          return t.includes("Updated") ? t : undefined;
        },
        15_000,
      );
      assert.ok(fresh.includes("Updated"), fresh);
      // Unpinning takes the card away, and the place says there are no pages yet.
      await api(page(), "page_unpin", { id: pageId });
      await page().click(tid("place-close"));
      await page().click(tid("nav-pages"));
      await page().waitForSelector(tid("pages-empty"), { timeout: 15_000 });
    } finally {
      await shot(page(), OUT, "w8-pages");
    }
  });

  test("L1: the Library gallery: the newest from the phone, the albums as covers, a grid by month, a tap that enlarges", async () => {
    try {
      // The row keeps the views most recently used and only some fit, so by this point of the
      // walk the Library tile sits under More. Open it from there and close it again: the count
      // below is watched on the tile, and the tile has to be in the row for that.
      await page().click(tid("tile-more"));
      await page().locator(tid("tile-more-menu")).getByText("Library").click();
      await page().waitForSelector(tid("library-view"), { timeout: 20_000 });
      await page().click(tid("place-close"));
      // A real 1x1 PNG and a small file, shared the way a phone's share sheet shares them.
      const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==", "base64");
      const pdf = Buffer.from("%PDF-1.4 e2e");
      const pngId = await share("e2e-gallery-1", "e2e-gallery.png", "image/png", png, "the gallery picture");
      const pdfId = await share("e2e-gallery-2", "e2e-note.pdf", "application/pdf", pdf, "the gallery file");
      // The hub announces the change on the line and the mirror picks it up. On a fresh install
      // the mirror is established before the phone shares, so the first batch is what lights
      // the tile's count while the Library stays closed — not a later arrival.
      await until("the items in the mirror", async () => {
        const v = (await api(page(), "library_list", {})) as Json;
        const ids = (v.items as Json[]).map((i) => i.id);
        return ids.includes(pngId) && ids.includes(pdfId) ? true : undefined;
      }, 60_000);
      await until("the tile's count of the first arrivals", async () => {
        const n = await page().locator(tid("nav-library-count")).count();
        return n > 0 ? true : undefined;
      }, 60_000);
      await share("e2e-gallery-3", "e2e-list.txt", "text/plain", Buffer.from("e2e\n"), "one more file");
      await page().click(tid("nav-library"));
      await page().waitForSelector(tid("library-view", '[data-state="ready"][data-loaded="true"]'), { timeout: 20_000 });
      // The gallery opens on the newest from the phone and the albums as covers.
      await page().waitForSelector(tid("library-overview"), { timeout: 15_000 });
      const recent = page().locator(tid("library-recent"));
      assert.equal(await recent.locator(tid("library-item", `[data-item-id="${pngId}"]`)).count(), 1, "the picture is the newest from the phone");
      assert.equal(await recent.locator(tid("library-item", `[data-item-id="${pdfId}"]`)).count(), 1, "so is the file");
      const overview = (await page().textContent(tid("library-overview"))) ?? "";
      assert.ok(overview.includes("New from your phone"), overview);
      const all = page().locator(tid("library-album", '[data-album-id="all"]'));
      assert.equal(await all.count(), 1, "everything together is a cover");
      assert.ok(((await all.textContent()) ?? "").includes("All pictures"));
      assert.equal(await page().locator(tid("library-album", '[data-album-id="chats"]')).count(), 0, "nothing filed by a chat, no cover");
      // The list opens one level down, a grid by month.
      await all.click();
      await page().waitForSelector(tid("library-grid"), { timeout: 15_000 });
      const grid = page().locator(tid("library-grid"));
      await until("the grid's items", async () => {
        const n = await grid.locator(tid("library-item")).count();
        return n >= 3 ? n : undefined;
      }, 20_000);
      const now = new Date();
      const month = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}`;
      assert.equal(await page().locator(tid("library-month", `[data-month="${month}"]`)).count(), 1, "one section for this month");
      assert.equal(await grid.locator(tid("library-item")).count(), 3);
      // A tap enlarges a picture.
      await grid.locator(tid("library-item", `[data-item-id="${pngId}"]`)).locator(tid("library-item-open")).click();
      await page().waitForSelector(tid("library-viewer"), { timeout: 10_000 });
      await page().waitForSelector(tid("library-viewer-image", '[data-state="ready"]'), { timeout: 60_000 });
      await page().keyboard.press("Escape");
      await page().waitForSelector(tid("library-viewer"), { state: "detached", timeout: 10_000 });
      // A tap shows a file's details.
      await grid.locator(tid("library-item", `[data-item-id="${pdfId}"]`)).locator(tid("library-item-open")).click();
      const drawer = page().locator(tid("library-drawer", `[data-item-id="${pdfId}"]`));
      await drawer.waitFor({ timeout: 10_000 });
      assert.ok(((await drawer.textContent()) ?? "").includes("e2e-note.pdf"));
      await page().click(tid("library-drawer-close"));
      await page().waitForSelector(tid("library-drawer"), { state: "detached", timeout: 10_000 });
      // Back up to the gallery.
      await page().click(tid("place-back"));
      await page().waitForSelector(tid("library-overview"), { timeout: 10_000 });
      await page().click(tid("place-close"));
    } finally {
      await shot(page(), OUT, "w8-library");
    }
  });

  test("C1: no CSP violation across the four screens", async () => {
    assert.deepEqual(await app!.cspViolations(), []);
  });
});