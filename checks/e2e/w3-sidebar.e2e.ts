// The sidebar end to end in the real debug app: one read-only sync from fakes/board, board groups
// in the board's order, a three-level local tree, a local rename that survives a second sync, a
// chat nested by drag, chats nested five levels, geometry, read-only Tasks (its overview, a list, one task, Ctrl+K and a
// new chat for a task), and no write ever sent to the board.
//
// Run: `npm run build:debug` at the root, then `npm run e2e -w checks`.

import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { fixtureProjects, startFakeBoard, type FakeBoard } from "../../fakes/board/server.ts";
import { api, dispose, launchApp, newChat, scratchDir, seedBoardChats, shot, tid, waitBoardSync, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-e2e-out-");
const profile = scratchDir("helm-e2e-profile-");
let app: App | undefined;
let board: FakeBoard | undefined;
const page = () => app!.page;

interface Node {
  id: string;
  name: string;
  revision: number;
  kind: string;
  board: { boardProjectId: string } | null;
}

async function boardGroups(): Promise<{ id: string; title: string; depth: string; height: number }[]> {
  return page().$$eval('[data-testid="sidebar-group"][data-kind="board"]', (els) =>
    els.map((e) => ({
      id: e.getAttribute("data-project-id") ?? "",
      title: e.querySelector(".sb-title")?.textContent ?? "",
      depth: e.getAttribute("data-depth") ?? "",
      height: Math.round(e.getBoundingClientRect().height),
    })),
  );
}

describe("sidebar: Agent Standup sync, groups and nesting", { timeout: 10 * 60_000 }, () => {
  before(async () => {
    board = await startFakeBoard();
    app = await launchApp(profile, { env: { HELM_TEST_STANDUP_URL: board.url, HELM_TEST_STANDUP_TOKEN: board.token } });
  });
  after(async () => {
    await dispose(app);
    await board?.close();
  });

  test("S1: one sync shows the board's projects as top-level groups, in order, read-only", async () => {
    try {
      await waitBoardSync(page());
      await seedBoardChats(page());
      const fixtures = fixtureProjects();
      await page().waitForFunction((n) => document.querySelectorAll('[data-testid="sidebar-group"][data-kind="board"]').length >= n, fixtures.length, { timeout: 20_000 });
      const groups = await boardGroups();
      assert.deepEqual(groups.map((g) => g.title), fixtures.map((f) => f.title), "board order and titles");
      assert.ok(groups.every((g) => g.depth === "0"), "Agent Standup projects are top level");
      assert.ok(groups.every((g) => g.height === 40), `header slot 40 px (the 38 px header and its gap): ${groups.map((g) => g.height)}`);
      const width = await page().$eval(".shell-sidebar", (e) => Math.round(e.getBoundingClientRect().width));
      assert.equal(width, 480, "sidebar 480 px by default");
      assert.deepEqual(board!.violations, [], "no request but GET reached the board");
      assert.ok(board!.requests.every((r) => r.authorized), "every request carried the token");
    } finally {
      await shot(page(), OUT, "S1");
    }
  });

  test("S2: local nesting makes a three-level tree; a local rename survives a second sync", async () => {
    try {
      const nodes = (await api(page(), "project_list", {})) as Node[];
      const byBoard = (id: string) => nodes.find((n) => n.board?.boardProjectId === id)!;
      const [a, b, c] = [byBoard("fb-desktop"), byBoard("fb-website"), byBoard("fb-home")];
      await api(page(), "project_update", { projectId: b.id, revision: b.revision, parentId: a.id });
      const c1 = (await api(page(), "project_update", { projectId: c.id, revision: c.revision, parentId: b.id })) as Node;
      await page().waitForSelector(`[data-testid="sidebar-group"][data-project-id="${c.id}"][data-depth="2"]`, { timeout: 15_000 });
      const depth = (id: string) => page().getAttribute(`[data-testid="sidebar-group"][data-project-id="${id}"]`, "data-depth");
      assert.deepEqual([await depth(a.id), await depth(b.id), await depth(c.id)], ["0", "1", "2"]);
      // Rename locally, then sync again: the new name is written back to the board once and stays.
      await api(page(), "project_update", { projectId: c.id, revision: c1.revision, name: "My home automations" });
      await waitBoardSync(page());
      await page().waitForFunction((id) => document.querySelector(`[data-testid="sidebar-group"][data-project-id="${id}"] .sb-title`)?.textContent === "My home automations", c.id, { timeout: 15_000 });
      assert.equal(await depth(c.id), "2", "nesting survives the sync");
      for (let i = 0; i < 100 && board!.titles.length === 0; i++) await new Promise((r) => setTimeout(r, 100));
      assert.deepEqual(board!.titles, [{ id: "fb-home", title: "My home automations" }], "one title write");
      assert.deepEqual(board!.violations, []);
    } finally {
      await shot(page(), OUT, "S2");
    }
  });

  test("S3: chat rows fill a 36 px slot; a chat dragged under another nests at depth 1", async () => {
    try {
      const folder = scratchDir("helm-e2e-chat-");
      const first = await newChat(page(), folder);
      const second = await newChat(page(), folder);
      const row = (id: string) => page().locator(tid("chat-item", `[data-chat-id="${id}"]`));
      // The newer chat is listed first and fills a whole 36 px slot; the older one is the last of its
      // block, whose slot is 4 px shorter (the gap to the next block).
      const h = await row(second).evaluate((e) => Math.round(e.getBoundingClientRect().height));
      assert.equal(h, 36);
      const last = await row(first).evaluate((e) => Math.round(e.getBoundingClientRect().height));
      assert.equal(last, 32);
      // Drag the lower (older) chat onto the lower half of the one above it, so nothing above the
      // target moves while it is dragged.
      const src = await row(first).boundingBox();
      const dst = await row(second).boundingBox();
      assert.ok(src && dst);
      await page().mouse.move(src.x + 40, src.y + src.height / 2);
      await page().mouse.down();
      await page().mouse.move(src.x + 40, src.y + src.height / 2 + 8, { steps: 4 });
      await page().mouse.move(dst.x + 60, dst.y + dst.height - 4, { steps: 8 });
      await page().mouse.up();
      await page().waitForSelector(tid("chat-item", `[data-chat-id="${first}"][data-depth="1"]`), { timeout: 15_000 });
      // Collapsing the parent hides it.
      await page().click(`.sb-chat-wrap[data-chat-id="${second}"] .sb-children`);
      await page().waitForSelector(tid("chat-item", `[data-chat-id="${first}"]`), { state: "detached", timeout: 10_000 });
      assert.deepEqual(await app!.cspViolations(), []);
    } finally {
      await shot(page(), OUT, "S3");
    }
  });

  test("S3b: chats nest five levels and no deeper", async () => {
    try {
      const folder = scratchDir("helm-e2e-deep-");
      const chain: string[] = [];
      for (let i = 0; i < 6; i++) chain.push(await newChat(page(), folder));
      for (let i = 1; i < 5; i++) await api(page(), "chat_organize", { chatId: chain[i], parentChatId: chain[i - 1] });
      for (let i = 0; i < 4; i++) {
        const toggle = page().locator(`.sb-chat-wrap[data-chat-id="${chain[i]}"] .sb-children`);
        if ((await toggle.getAttribute("aria-expanded")) === "false") await toggle.click();
      }
      await page().waitForSelector(tid("chat-item", `[data-chat-id="${chain[4]}"][data-depth="4"]`), { timeout: 15_000 });
      await assert.rejects(api(page(), "chat_organize", { chatId: chain[5], parentChatId: chain[4] }));
    } finally {
      await shot(page(), OUT, "S3b");
    }
  });

  test("S4: Tasks reads the board in the side panel: overview, a project's list, one task; Ctrl+K finds the task; a new chat for it starts with its details", async () => {
    const MERGE = "5c9e2a41-0f0b-4d6e-9d1f-0a7c1e3b9a10";
    const text = async (id: string, extra = "") => (await page().textContent(tid(id, extra))) ?? "";
    try {
      // With the board connected, Tasks sits in the More menu.
      await page().click(tid("tile-more"));
      await page().locator(tid("tile-more-menu")).getByText("Tasks").click();
      await page().waitForSelector(tid("tasks-view", '[data-loaded="true"]'), { timeout: 30_000 });
      const stats = await page().$$eval(tid("tasks-stat"), (els) => els.map((e) => e.textContent?.replace(/\s+/g, " ").trim()));
      assert.deepEqual(stats.slice(0, 3), ["1Need you", "2In progress", "32To do"]);
      assert.ok((await text("tasks-overview")).includes("Waiting on the logo files"), "what needs a person is on the overview");

      // Every task to do: 30, then the rest.
      await page().locator(tid("tasks-stat")).nth(2).click();
      const cards = () => page().locator(`${tid("tasks-column", '[data-column="backlog"]')} ${tid("tasks-card")}`).count();
      assert.equal(await cards(), 30);
      await page().click(tid("tasks-column-more"));
      await page().waitForFunction((sel) => document.querySelectorAll(sel).length === 32, tid("tasks-card"), { timeout: 15_000 });
      await page().click(tid("place-back"));

      // A project's tasks, then one of them: description, one safe link and one inert, and its history,
      // 20 of the 25 entries, once it is unfolded.
      await page().click(tid("tasks-project", ':has([data-project-id="fb-desktop"])'));
      await page().waitForSelector(tid("tasks-column", '[data-column="in_progress"]'), { timeout: 15_000 });
      await page().locator(tid("tasks-card", `[data-item-id="${MERGE}"]`)).locator(".ui-item-open").click();
      await page().waitForSelector(tid("task-page", `[data-item-id="${MERGE}"]`), { timeout: 15_000 });
      assert.ok((await text("task-body")).includes("merge queue stops"));
      const links = `${tid("task-page")} .tk-links`;
      assert.deepEqual(await page().$$eval(`${links} a.tk-link`, (els) => els.map((e) => e.getAttribute("href"))), ["https://github.com/example/desktop/pull/12"]);
      assert.ok(((await page().textContent(`${links} .tk-link-inert`)) ?? "").includes("javascript:alert(1)"));
      assert.equal(await page().locator(`${links} .tk-link-inert a, ${tid("task-page")} a[href^="javascript:"]`).count(), 0);
      await page().click(`${tid("task-section", '[data-section="history"]')} summary`);
      await page().waitForFunction((sel) => document.querySelector(sel)?.textContent?.includes("20 of 25"), `${tid("task-section", '[data-section="history"]')} summary`, { timeout: 15_000 });

      // Back goes one step at a time: the task, the project, the overview.
      await page().click(tid("place-back"));
      await page().waitForSelector(tid("tasks-column"), { timeout: 10_000 });
      await page().click(tid("place-back"));
      await page().waitForSelector(tid("tasks-overview"), { timeout: 10_000 });

      // Ctrl+K: the Board group finds the task and choosing it opens it.
      await page().keyboard.press("Control+K");
      await page().waitForSelector(tid("search-dialog"), { timeout: 10_000 });
      await page().fill(tid("search-input"), "merge queue");
      await page().waitForSelector(tid("search-hit", '[data-group="board"]'), { timeout: 15_000 });
      await page().keyboard.press("Enter");
      await page().waitForSelector(tid("task-page", `[data-item-id="${MERGE}"]`), { timeout: 15_000 });

      // A chat on this task: the draft carries the details, and nothing is sent.
      await page().click(tid("task-start-chat"));
      await page().waitForFunction((id) => document.querySelector('[data-testid="composer"]')?.textContent?.includes(id), MERGE, { timeout: 15_000 });
      const draft = (await page().textContent(tid("composer"))) ?? "";
      assert.ok(draft.includes("Task board item") && draft.includes("Fix the merge queue"), draft);

      assert.deepEqual(board!.violations, [], "no request but GET and the one title write reached the board");
      assert.equal(board!.titles.length, 1, "the rename was written once, never again");
      assert.ok(board!.requests.every((r) => r.authorized), "every request carried the token");
      assert.deepEqual(await app!.cspViolations(), []);
    } finally {
      await shot(page(), OUT, "S4");
    }
  });
});
